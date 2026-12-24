//! The commands' backend against scripted cores (006 FR-014, FR-027): what it retries, what it
//! gives up on and how it reports each answer.
#![cfg(target_os = "linux")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use teseladb_hlc::Hlc;
use teseladb_io::engine::{CoreInput, core_channel};
use teseladb_meta::catalog::{Catalog, CatalogCommand, CollectionEntry, Namespace};
use teseladb_meta::group0::{Group0Error, RangeDesc, ReplicaRole};
use teseladb_meta::indexes::{IndexEntry, IndexState};
use teseladb_meta::tenants::TenantState;
use teseladb_multiraft::{Done, NodeClock, OpError, OpId};
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::host::{MutationError, RangeError};
use teseladb_range::read::ReadConcern;
use teseladb_server::authz_lease::{DEADLINE_SKEW, LATE_EVALUATION};
use teseladb_server::backend::{NodeHandle, ServerBackend};
use teseladb_server::catalog_ops::{Applied, CatalogAnswer, CatalogOps, encode_applied};
use teseladb_server::coresm::CoreOutput;
use teseladb_server::data::{DataReply, DataReq};
use teseladb_server::data_wire::RemoteReply;
use teseladb_server::data_wire::RemoteReq;
use teseladb_server::logic::NodeMsg;
use teseladb_server::routes::SharedRoutes;
use teseladb_session::retry::StatementKey;
use teseladb_types::{Bytes, GroupId, Nanos, NodeId};
use teseladb_wire::commands::{Backend, WriteOp};

/// The wall clock in milliseconds.
fn wall_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

/// How long a core's compaction takes here: more than the deadline of a request.
const COMPACTION: Duration = Duration::from_millis(600);

type DataScript = Arc<Mutex<VecDeque<Result<DataReply, RangeError>>>>;
type CatalogScript = Arc<Mutex<VecDeque<CatalogAnswer>>>;
type KillScript = Arc<Mutex<VecDeque<bool>>>;
type OpsScript = Arc<Mutex<VecDeque<Option<Vec<Vec<u8>>>>>>;

/// Two cores that answer from their scripts (nothing left: no answer).
fn cores(data: DataScript, catalog: CatalogScript, kills: KillScript) -> NodeHandle {
    cores_with_ops(data, catalog, kills, OpsScript::default())
}

/// [`cores`], with core 0 answering `currentOp` of the other nodes from `ops`.
fn cores_with_ops(
    data: DataScript,
    catalog: CatalogScript,
    kills: KillScript,
    ops: OpsScript,
) -> NodeHandle {
    let mut senders = Vec::new();
    for core in 0..2 {
        let (tx, mut rx) = core_channel::<NodeMsg>();
        senders.push(tx.senders());
        let (data, catalog, kills) = (data.clone(), catalog.clone(), kills.clone());
        let ops = ops.clone();
        thread::spawn(move || {
            let mut inbox = Vec::new();
            for _ in 0..4000 {
                rx.drain_into(&mut inbox);
                for m in inbox.drain(..) {
                    match m {
                        // A replica's state comes from the next state of the script, any other
                        // request's answer from the next other answer.
                        CoreInput::App(NodeMsg::Data(req, reply)) if core == 1 => {
                            let status = matches!(req, DataReq::Status(_));
                            let mut script = data.lock().unwrap();
                            let next = script
                                .iter()
                                .position(|a| matches!(a, Ok(DataReply::Status(_))) == status);
                            if let Some(a) = next.and_then(|i| script.remove(i)) {
                                let _ = reply.send(a);
                            }
                        }
                        CoreInput::App(NodeMsg::KillSessions(_, reply)) if core == 0 => {
                            if let Some(a) = kills.lock().unwrap().pop_front() {
                                let _ = reply.send(a);
                            }
                        }
                        CoreInput::App(NodeMsg::CurrentOps(reply)) if core == 0 => {
                            if let Some(a) = ops.lock().unwrap().pop_front() {
                                let _ = reply.send(a);
                            }
                        }
                        CoreInput::App(NodeMsg::Catalog(_, reply)) if core == 0 => {
                            if let Some(a) = catalog.lock().unwrap().pop_front() {
                                let _ = reply.send(a);
                            }
                        }
                        // Each core frees its megabytes once its compaction ends.
                        CoreInput::App(NodeMsg::Compact(reply)) => {
                            let freed: u64 = if core == 0 { 1 << 20 } else { 2 << 20 };
                            thread::spawn(move || {
                                thread::sleep(COMPACTION);
                                let _ = reply.send(freed);
                            });
                        }
                        _ => {}
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
        });
    }
    let routes = SharedRoutes::default();
    routes.publish(&[range(1, &[1], &[2]), range(2, &[2], &[4])]);
    NodeHandle {
        node: NodeId(3),
        senders,
        clock: NodeClock::for_node(NodeId(3)),
        sessions: Arc::default(),
        routes,
        auth: Arc::default(),
        shutdown: Arc::default(),
        views: Vec::new(),
        origin: std::time::Instant::now(),
        data_dir: None,
        folds: None,
        fold_pieces: 0,
        fold_spans: false,
    }
}

/// Range `g` over `[start, end)` on core 1.
fn range(g: u64, start: &[u8], end: &[u8]) -> RangeDesc {
    RangeDesc {
        group: GroupId(g),
        start: start.to_vec(),
        end: end.to_vec(),
        core: 1,
        replicas: vec![(NodeId(3), ReplicaRole::Voter)],
        replica_epoch: 1,
        generation: 1,
        leader_hint: None,
        leader_term: 0,
        pending_split: None,
        settling: false,
        moved_ms: 0,
    }
}

fn backend(data: Vec<Result<DataReply, RangeError>>, catalog: Vec<CatalogAnswer>) -> ServerBackend {
    let h = cores(
        Arc::new(Mutex::new(data.into())),
        Arc::new(Mutex::new(catalog.into())),
        Arc::new(Mutex::new(vec![true, false].into())),
    );
    ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300))
}

fn op(dedup: bool) -> WriteOp {
    WriteOp {
        keys: vec![vec![1]],
        mutation: vec![],
        dedup: dedup.then_some(StatementKey { lsid: 1, txn_number: 2, stmt_id: 3 }),
        wc: WriteConcern { w: W::Majority, j: true },
    }
}

fn written(result: &[u8]) -> Result<DataReply, RangeError> {
    Ok(DataReply::Remote(RemoteReply::Written {
        ts: Hlc { physical: 1, logical: 0 },
        result: result.to_vec(),
        entry: None,
    }))
}

fn ns() -> Namespace {
    Namespace { db: "d".into(), coll: "c".into() }
}

#[test]
fn writes_retry_what_was_not_proposed() {
    let mut b = backend(
        vec![
            Err(RangeError::NotLeader { hint: NodeId(2) }),
            Err(RangeError::Overloaded),
            // Behind a split: the table is looked up again.
            Err(RangeError::OutOfRange),
            written(&[9]),
        ],
        vec![],
    );
    assert_eq!(b.write(op(false)), Ok(vec![9]));
    // A timeout may have been proposed: only a retryable write tries again.
    let mut b = backend(vec![Err(RangeError::Timeout), written(&[8])], vec![]);
    assert_eq!(b.write(op(false)).unwrap_err().code.code, 89);
    let mut b = backend(vec![Err(RangeError::Timeout), written(&[8])], vec![]);
    assert_eq!(b.write(op(true)), Ok(vec![8]));
    // An index build's backfill writes the same entries again: it goes again after a timeout,
    // and after a range that stopped while it was proposed (026 T192, a unique `createIndexes`
    // that answered 89 after a forward of 5 s).
    let backfill = || {
        let rules = teseladb_wire::commands::mutation::Rules::default();
        let mutation = teseladb_wire::commands::mutation::DocMutation::Backfill { rules };
        let bound = teseladb_wire::commands::mutation::Bound { mutation, keys: vec![vec![1]] };
        WriteOp { mutation: bound.encode().unwrap(), ..op(false) }
    };
    for unknown in [RangeError::Timeout, RangeError::Unavailable] {
        let mut b = backend(vec![Err(unknown), written(&[7])], vec![]);
        assert_eq!(b.write(backfill()), Ok(vec![7]));
    }
    // A write in doubt after a change of leader (F025): a backfill and a retryable write go
    // again; any other write answers 11602, never 11600, since no node is shutting down.
    let mut b = backend(vec![Err(RangeError::EntryLost), written(&[6])], vec![]);
    assert_eq!(b.write(backfill()), Ok(vec![6]));
    let mut b = backend(vec![Err(RangeError::EntryLost), written(&[5])], vec![]);
    assert_eq!(b.write(op(true)), Ok(vec![5]));
    let mut b = backend(vec![Err(RangeError::EntryLost), written(&[4])], vec![]);
    assert_eq!(b.write(op(false)).unwrap_err().code.code, 11602);
    let mut b = backend(vec![Err(RangeError::Mutation(MutationError("66\u{0}no".into())))], vec![]);
    assert_eq!(b.write(op(false)).unwrap_err().code.code, 66);
    let mut b = backend(vec![Ok(DataReply::Remote(RemoteReply::Rows(vec![])))], vec![]);
    assert_eq!(b.write(op(false)).unwrap_err().code.code, 1);
    let mut b = backend(vec![Ok(DataReply::Put(Hlc { physical: 1, logical: 0 }))], vec![]);
    assert_eq!(b.write(op(false)).unwrap_err().code.code, 1);
    // No answer at all within the deadline.
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.write(op(true)).unwrap_err().code.code, 89);
}

/// F025: the parts of an index build's step go to their ranges at once; one whose outcome is
/// unknown (a leader that handed its leadership over, a range that moved, a forward that did not
/// answer in time) goes again, as a single backfill write does, instead of failing the build
/// with 89 or 11600.
#[test]
fn the_parts_of_a_backfill_in_doubt_go_again() {
    let part = |key: u8| {
        let rules = teseladb_wire::commands::mutation::Rules::default();
        let mutation = teseladb_wire::commands::mutation::DocMutation::Backfill { rules };
        let bound = teseladb_wire::commands::mutation::Bound { mutation, keys: vec![vec![key]] };
        WriteOp { keys: vec![vec![key]], mutation: bound.encode().unwrap(), ..op(false) }
    };
    for unknown in [RangeError::Timeout, RangeError::Unavailable, RangeError::EntryLost] {
        let mut b = backend(vec![Err(unknown.clone()), written(&[2]), written(&[1])], vec![]);
        let all = b.write_all(vec![part(1), part(2)]);
        assert_eq!(all, vec![Ok(vec![1]), Ok(vec![2])], "{unknown:?}");
    }
    // A plain write's part in doubt is not sent again.
    let plain = |key: u8| WriteOp { keys: vec![vec![key]], ..op(false) };
    let mut b = backend(vec![Err(RangeError::EntryLost), written(&[2]), written(&[1])], vec![]);
    let all = b.write_all(vec![plain(1), plain(2)]);
    assert_eq!(all[0].as_ref().unwrap_err().code.code, 11602);
    assert_eq!(all[1], Ok(vec![2]));
}

#[test]
fn scans_return_rows() {
    let rows = vec![(vec![1], vec![2])];
    let mut b = backend(vec![Ok(DataReply::Remote(RemoteReply::Rows(rows.clone())))], vec![]);
    assert_eq!(b.scan(&[1], &[1, 9], 10, ReadConcern::Local), Ok(rows.clone()));
    // A scan over two ranges asks each in key order and stops at the limit.
    let more = vec![(vec![2, 1], vec![3])];
    let both = [rows.clone(), more.clone()].concat();
    let answers = [&rows, &more].map(|r| Ok(DataReply::Remote(RemoteReply::Rows(r.clone()))));
    let mut b = backend(answers.to_vec(), vec![]);
    assert_eq!(b.scan(&[1], &[3], 10, ReadConcern::Local), Ok(both));
    let mut b = backend(vec![Ok(DataReply::Remote(RemoteReply::Rows(rows.clone())))], vec![]);
    assert_eq!(b.scan(&[1], &[3], 1, ReadConcern::Local), Ok(rows));
    let mut b = backend(vec![written(&[1])], vec![]);
    assert!(b.scan(&[1], &[3], 10, ReadConcern::Local).is_err());
    // A key outside every range waits for the table until the deadline.
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.scan(&[5], &[6], 10, ReadConcern::Local).unwrap_err().code.code, 89);
    assert_eq!(b.node(), 3);
    assert_ne!(b.random(), b.random());
    let _ = b.now_ms();
}

/// A range that keeps refusing a key as outside it while the routing table names it unchanged (a request for a
/// collection number the range holds no documents of) ends the request at the bound of its refusals, with the range
/// and the collection number, long before the command's time.
#[test]
fn a_range_that_keeps_refusing_a_key_fails_the_request_fast_with_the_range_and_its_collection() {
    use teseladb_server::backend::{OUT_OF_RANGE_MOST, OUT_OF_RANGE_WAIT};
    let deadline = Duration::from_secs(30);
    let refusing = || {
        let most = usize::try_from(OUT_OF_RANGE_MOST).unwrap() + 10;
        let refusals: VecDeque<_> = (0..most).map(|_| Err(RangeError::OutOfRange)).collect();
        let h = cores(
            Arc::new(Mutex::new(refusals)),
            Arc::default(),
            Arc::new(Mutex::new(vec![true, false].into())),
        );
        ServerBackend::new(h, 7).with_deadline(deadline)
    };
    // A data key of collection number 41 of tenant 7, in range 1.
    let start = [1_u8, 0, 0, 0, 7, 0, 0, 0, 41, 0, 0, 0, 0];
    let end = [1_u8, 0, 0, 0, 7, 0, 0, 0, 41, 0, 0, 0, 1];
    let began = std::time::Instant::now();
    let e = refusing().scan(&start, &end, 10, ReadConcern::Local).unwrap_err();
    let took = began.elapsed();
    assert!(took < OUT_OF_RANGE_WAIT + Duration::from_secs(2), "it waited {took:?}");
    // `StaleConfig`, which a driver and a SQL coordinator send again.
    assert_eq!(e.code.code, 13_388, "{e:?}");
    assert!(e.labels.contains(&"RetryableError"), "{e:?}");
    assert!(e.errmsg.contains("range 1 "), "{}", e.errmsg);
    assert!(e.errmsg.contains("collection number 41"), "{}", e.errmsg);
    // A count of the collection's documents in the range gives up as fast: the caller reads them instead.
    let began = std::time::Instant::now();
    assert_eq!(refusing().doc_tally((7, 41), (&start, &end)), Ok(None));
    assert!(began.elapsed() < OUT_OF_RANGE_WAIT + Duration::from_secs(2));
}

/// A range whose cut Group 0 recorded and has not completed refuses the keys past the cut until this node's copy of
/// Group 0 completes it: its refusals say the table is behind, not that the request is wrong, so the request goes
/// on to its deadline instead of failing with `StaleConfig` after [`OUT_OF_RANGE_WAIT`] (026 T192: the ruby driver's
/// `find` gave up after 2 s on a range cut at its collection's edge while the node had not applied the cut).
#[test]
fn a_range_whose_cut_is_pending_is_asked_again_past_the_bound_of_its_refusals() {
    use teseladb_server::backend::{OUT_OF_RANGE_MOST, OUT_OF_RANGE_WAIT};
    let rows = vec![(vec![1, 5], vec![2])];
    // More than the bound of refusals, over more than its wait (each retry pauses 20 ms); fewer than the 4,000 turns
    // of the scripted core.
    let refusals = usize::try_from(OUT_OF_RANGE_MOST).unwrap() + 20;
    let mut script: VecDeque<_> = (0..refusals).map(|_| Err(RangeError::OutOfRange)).collect();
    script.push_back(Ok(DataReply::Remote(RemoteReply::Rows(rows.clone()))));
    let h = cores(
        Arc::new(Mutex::new(script)),
        Arc::default(),
        Arc::new(Mutex::new(vec![true, false].into())),
    );
    // Range 1 is being cut at [1, 3]: Group 0 recorded the cut and the range applied it.
    let cutting = RangeDesc { pending_split: Some(vec![1, 3]), ..range(1, &[1], &[2]) };
    h.routes.publish(&[cutting, range(2, &[2], &[4])]);
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(30));
    let began = std::time::Instant::now();
    assert_eq!(b.scan(&[1], &[1, 9], 10, ReadConcern::Local), Ok(rows));
    assert!(began.elapsed() > OUT_OF_RANGE_WAIT, "{refusals} refusals took {:?}", began.elapsed());
}

/// 026 drivers' battery (scala, r1b, 7-12-2026): a node's routing table was behind its ranges; range 175 had applied
/// a cut the table did not have yet, and rightly refused a key past it, while the table named 175 unchanged with no
/// cut in progress: after [`OUT_OF_RANGE_WAIT`] the `$merge` ended with `StaleConfig` (13388). A range whose replica
/// on this node no longer holds the key the table gives it is ahead of the table: the request waits for the table,
/// up to its own deadline.
#[test]
fn a_range_ahead_of_a_stale_table_is_asked_again_past_the_bound_of_its_refusals() {
    use teseladb_server::backend::{OUT_OF_RANGE_MOST, OUT_OF_RANGE_WAIT};
    use teseladb_server::data::DataStatus;
    let rows = vec![(vec![1, 6], vec![2])];
    let refusals = usize::try_from(OUT_OF_RANGE_MOST).unwrap() + 20;
    let mut script: VecDeque<_> = (0..refusals).map(|_| Err(RangeError::OutOfRange)).collect();
    script.push_back(Ok(DataReply::Remote(RemoteReply::Rows(rows.clone()))));
    // This node's replica of range 1 applied a cut at [1, 5]: it holds [1], [1, 5) and no longer [1, 6].
    let ahead = DataStatus {
        role: Some(teseladb_raft::Role::Leader),
        bounds: (vec![1], vec![1, 5]),
        ..DataStatus::default()
    };
    script.extend((0..5).map(|_| Ok(DataReply::Status(ahead.clone()))));
    let h = cores(
        Arc::new(Mutex::new(script)),
        Arc::default(),
        Arc::new(Mutex::new(vec![true, false].into())),
    );
    // The table still names range 1 over [1], [2), with no cut recorded.
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(30));
    let began = std::time::Instant::now();
    assert_eq!(b.scan(&[1, 6], &[1, 9], 10, ReadConcern::Local), Ok(rows));
    assert!(began.elapsed() > OUT_OF_RANGE_WAIT, "{refusals} refusals took {:?}", began.elapsed());
}

/// The other side: a replica that still holds the key it refuses is not ahead of the table, and the request ends at
/// the bound of its refusals as before.
#[test]
fn a_range_that_refuses_a_key_it_holds_still_ends_the_request_at_the_bound() {
    use teseladb_server::backend::{OUT_OF_RANGE_MOST, OUT_OF_RANGE_WAIT};
    use teseladb_server::data::DataStatus;
    let refusals = usize::try_from(OUT_OF_RANGE_MOST).unwrap() + 20;
    let mut script: VecDeque<_> = (0..refusals).map(|_| Err(RangeError::OutOfRange)).collect();
    let same = DataStatus { bounds: (vec![1], vec![2]), ..DataStatus::default() };
    script.extend((0..5).map(|_| Ok(DataReply::Status(same.clone()))));
    let h = cores(
        Arc::new(Mutex::new(script)),
        Arc::default(),
        Arc::new(Mutex::new(vec![true, false].into())),
    );
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(30));
    let began = std::time::Instant::now();
    let e = b.scan(&[1, 6], &[1, 9], 10, ReadConcern::Local).unwrap_err();
    assert_eq!(e.code.code, 13_388, "{e:?}");
    assert!(began.elapsed() < OUT_OF_RANGE_WAIT + Duration::from_secs(2), "{:?}", began.elapsed());
}

#[test]
fn the_catalog_is_read_and_changed_through_core_zero() {
    let entry =
        CollectionEntry { id: 1, uuid: [2; 16], options: vec![], created_index: 3, tenant: 0 };
    let mut catalog = Catalog::default();
    catalog.collections.insert(ns(), entry.clone());
    let mut b = backend(
        vec![],
        vec![CatalogAnswer::Unavailable, CatalogAnswer::Catalog(Arc::new(catalog.clone()))],
    );
    assert_eq!(b.collection(&ns()), Ok(Some(entry.clone())));
    let mut b = backend(vec![], vec![CatalogAnswer::Catalog(Arc::new(catalog))]);
    assert_eq!(b.collections().map(|c| c.len()), Ok(1));
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.collections().unwrap_err().code.code, 202);
    let index = IndexEntry {
        id: 4,
        collection: 1,
        name: "a_1".into(),
        spec: vec![5, 0, 0, 0, 0],
        buckets: 0,
        state: IndexState::Ready,
    };
    let mut b = backend(
        vec![],
        vec![CatalogAnswer::Unavailable, CatalogAnswer::Indexes(vec![index.clone()], 1)],
    );
    assert_eq!(b.indexes(1), Ok(vec![index]));
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.indexes(1).unwrap_err().code.code, 202);
    let drop = CatalogCommand::Drop { ns: ns() };
    for (answer, code) in [
        (CatalogAnswer::Refused(Group0Error::NamespaceExists), 48),
        (CatalogAnswer::Refused(Group0Error::NamespaceNotFound), 26),
        (CatalogAnswer::Refused(Group0Error::BadSplit), 1),
    ] {
        let mut b = backend(vec![], vec![answer]);
        assert_eq!(b.catalog_write(drop.clone()).unwrap_err().code.code, code);
    }
    let mut b =
        backend(vec![], vec![CatalogAnswer::Unavailable, CatalogAnswer::Done(Some(entry.clone()))]);
    assert_eq!(b.catalog_write(drop.clone()), Ok(Some(entry)));
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.catalog_write(drop).unwrap_err().code.code, 202);
}

#[test]
fn forwarded_catalog_answers_wait_for_this_copy() {
    let mut ops = CatalogOps::default();
    let (tx, rx) = teseladb_io::engine::answer::channel();
    ops.local(Ok(OpId(1)), true, tx);
    assert!(ops.owns(OpId(1)));
    let body = encode_applied(Some(&Applied { index: 10, result: Ok(None) }));
    assert_eq!(ops.on_done(OpId(1), Ok(Done::Forwarded(Bytes::from_vec(body))), 0), Some(None));
    assert!(rx.try_recv().is_err());
    ops.poll(9, 0);
    assert!(rx.try_recv().is_err());
    ops.poll(10, 0);
    assert_eq!(rx.try_recv(), Ok(CatalogAnswer::Done(None)));
    // A refused proposal, a local one, another node's and one that is not this module's.
    // A leader that refuses it for now gives no answer: the sender goes and the change goes again
    // after a pause (said as "no leader", it ended with `NotWritablePrimary`, lane LOAD).
    let (tx, rx) = teseladb_io::engine::answer::channel();
    ops.local(Err(OpError::Overloaded), false, tx);
    assert!(rx.try_recv().is_err(), "no answer");
    let (tx, rx) = teseladb_io::engine::answer::channel();
    ops.local(Err(OpError::NotLeader { hint: NodeId(0) }), false, tx);
    assert_eq!(rx.try_recv(), Ok(CatalogAnswer::Unavailable));
    let (tx, rx) = teseladb_io::engine::answer::channel();
    ops.local(Ok(OpId(2)), false, tx);
    let applied = Ok(Done::Applied(CoreOutput::Group0(teseladb_meta::group0::Group0Result::Err(
        Group0Error::NamespaceExists,
    ))));
    assert_eq!(ops.on_done(OpId(2), applied, 4), Some(None));
    // Its answer, as every answer with a result, waits for the poll after the copy is published.
    assert!(rx.try_recv().is_err());
    ops.poll(4, 0);
    assert_eq!(rx.try_recv(), Ok(CatalogAnswer::Refused(Group0Error::NamespaceExists)));
    assert_eq!(ops.remote(None, (NodeId(2), 1)), Some(encode_applied(None)));
    assert_eq!(ops.remote(Some(OpId(3)), (NodeId(2), 1)), None);
    let out = ops.on_done(OpId(3), Err(OpError::Timeout), 4);
    assert!(matches!(out, Some(Some((NodeId(2), 1, _)))));
    assert_eq!(ops.on_done(OpId(9), Err(OpError::Timeout), 4), None);
    let (tx, rx) = teseladb_io::engine::answer::channel();
    ops.local(Ok(OpId(4)), true, tx);
    assert_eq!(ops.on_done(OpId(4), Err(OpError::Timeout), 4), Some(None));
    assert_eq!(rx.try_recv(), Ok(CatalogAnswer::Unavailable));
}

#[test]
fn a_kill_reaches_the_other_nodes_or_reports_that_one_did_not_answer() {
    use teseladb_wire::commands::session::{KillScope, SessionMatch};
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.kill_everywhere(&KillScope::All), Ok(()));
    let e =
        b.kill_everywhere(&KillScope::Sessions(vec![SessionMatch::one(1, [0; 32])])).unwrap_err();
    assert_eq!(e.code.code, 89);
    // No answer at all.
    assert_eq!(b.kill_everywhere(&KillScope::All).unwrap_err().code.code, 89);
}

#[test]
fn a_command_deadline_cuts_the_waits_short() {
    // No answers: without a deadline each call waits the request deadline (300 ms here).
    let mut b = ServerBackend::new(cores(Arc::default(), Arc::default(), Arc::default()), 7)
        .with_deadline(Duration::from_secs(20));
    let now = b.now_ms();
    b.set_deadline(Some(now + 30));
    let start = std::time::Instant::now();
    assert!(b.collections().is_err());
    let e = b.scan(&[1], &[2], 10, ReadConcern::Local).unwrap_err();
    assert_eq!(e.code.code, 50, "{e:?}");
    assert!(b.cluster_parameters().is_err());
    assert!(b.set_cluster_parameter("p", vec![]).is_err());
    assert!(start.elapsed() < Duration::from_secs(10));
    b.set_deadline(None);
}

/// A statement that proposes the SQL schema of a collection while Group 0 has no leader to answer fails with the
/// error of its time, `MaxTimeMSExpired` (50), once its time ends (025 FR-019, T058).
#[test]
fn a_schema_proposal_without_an_answer_from_group_0_ends_with_the_error_of_its_time() {
    let mut b = ServerBackend::new(cores(Arc::default(), Arc::default(), Arc::default()), 7)
        .with_deadline(Duration::from_secs(20));
    let now = b.now_ms();
    b.set_deadline(Some(now + 30));
    let record = teseladb_meta::sql_schema::SqlSchemaRecord {
        source: teseladb_meta::sql_schema::SqlSchemaSource::Sampled,
        json_schema: teseladb_bson::Document::new()
            .with("bsonType", "object")
            .to_bytes()
            .expect("BSON"),
        sampled_at: Some(now),
    };
    let start = std::time::Instant::now();
    let e = b.propose_sql_schema(1, 0, Some(record), 7).unwrap_err();
    assert_eq!(e.code.code, 50, "{e:?}");
    assert!(start.elapsed() < Duration::from_secs(10));
    b.set_deadline(None);
}

/// A backend of a periodic task ends its waits once the task's port stops (023 FR-019): a
/// request that starts then gives up at its first look, instead of waiting its whole deadline
/// for ranges that have no leader. The statistics' pass did, with the node stopping, and the
/// engine, which waits for its background work, did not end in the 30 s its stop has (the
/// `sessions` test, one run in three).
#[test]
fn a_cancelled_backend_gives_up_its_waits_at_once() {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // No answers: each call would wait the request deadline, twenty seconds here.
    let mut b = ServerBackend::new(cores(Arc::default(), Arc::default(), Arc::default()), 7)
        .with_deadline(Duration::from_secs(20))
        .cancelled_by(flag.clone());
    flag.store(true, std::sync::atomic::Ordering::Release);
    let start = std::time::Instant::now();
    assert!(b.collections().is_err());
    assert!(b.scan(&[1], &[2], 10, ReadConcern::Local).is_err());
    assert!(b.route_entries().is_ok());
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

#[test]
fn cluster_parameters_are_group_0_settings() {
    use std::collections::BTreeMap;
    use teseladb_server::backend::{PARAMETER_PREFIX, parameters_of};
    let mut settings = BTreeMap::new();
    settings.insert([PARAMETER_PREFIX, b"defaultMaxTimeMS"].concat(), vec![5]);
    settings.insert(b"replicationFactor".to_vec(), vec![3]);
    settings.insert([PARAMETER_PREFIX, &[0xff][..]].concat(), vec![1]);
    let mut b = backend(
        vec![],
        vec![
            CatalogAnswer::Unavailable,
            CatalogAnswer::Settings(settings.clone()),
            CatalogAnswer::Done(None),
        ],
    );
    let expected: BTreeMap<String, Vec<u8>> = [("defaultMaxTimeMS".to_owned(), vec![5])].into();
    assert_eq!(parameters_of(&settings), expected);
    assert_eq!(b.cluster_parameters(), Ok(expected));
    assert_eq!(b.set_cluster_parameter("defaultMaxTimeMS", vec![1]), Ok(()));
}

#[test]
fn users_and_roles_are_read_and_changed_through_core_zero() {
    use teseladb_meta::security::{Principal, SecurityError};
    let doc = vec![5, 0, 0, 0, 0];
    let answers = vec![CatalogAnswer::Unavailable, CatalogAnswer::Principals(vec![doc.clone()])];
    let mut b = backend(vec![], answers);
    assert_eq!(b.principal(Principal::User, "admin", "u"), Ok(Some(doc.clone())));
    let mut b = backend(vec![], vec![CatalogAnswer::Principals(vec![doc.clone(), doc.clone()])]);
    assert_eq!(b.principals(Principal::Role, Some("d")).map(|d| d.len()), Ok(2));
    let mut b = backend(vec![], vec![CatalogAnswer::Principals(vec![])]);
    assert_eq!(b.principal(Principal::Role, "d", "r"), Ok(None));
    // No copy of Group 0 answers before the deadline.
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.principals(Principal::User, None).unwrap_err().code.code, 202);
    for (answer, want) in [
        (CatalogAnswer::Done(None), Ok(Ok(()))),
        (
            CatalogAnswer::Refused(Group0Error::PrincipalExists(Principal::User)),
            Ok(Err(SecurityError::Exists(Principal::User))),
        ),
        (
            CatalogAnswer::Refused(Group0Error::PrincipalNotFound(Principal::Role)),
            Ok(Err(SecurityError::NotFound(Principal::Role))),
        ),
        (CatalogAnswer::Refused(Group0Error::SecurityConflict), Ok(Err(SecurityError::Conflict))),
    ] {
        let mut b = backend(vec![], vec![answer]);
        assert_eq!(b.security_write(vec![]).map_err(|e| e.code.code), want);
    }
    let mut b = backend(vec![], vec![CatalogAnswer::Refused(Group0Error::BadSplit)]);
    assert_eq!(b.security_write(vec![]).unwrap_err().code.code, 1);
}

/// `compact` waits for the compaction of every core however long it takes: the deadline of a
/// request does not bound it, and the order's `maxTimeMS` does (007 FR-018).
#[test]
fn compact_waits_for_every_core_past_the_deadline_of_a_request() {
    let h = cores(Arc::default(), Arc::default(), Arc::default());
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(50));
    assert_eq!(b.compact(), Ok(3 << 20), "the bytes the two cores freed");
    let soon = b.now_micros() / 1000 + 100;
    b.set_deadline(Some(soon));
    let e = b.compact().unwrap_err();
    assert_eq!(e.code.code, teseladb_wire::error::MAX_TIME_MS_EXPIRED.code, "{e:?}");
}

#[test]
fn a_scan_into_the_last_range_reads_to_the_end_of_the_scan() {
    let rows = vec![(vec![2, 5], vec![1])];
    let data = vec![Ok(DataReply::Remote(RemoteReply::Rows(rows.clone())))];
    let h = cores(Arc::new(Mutex::new(data.into())), Arc::default(), Arc::default());
    h.routes.publish(&[range(1, &[1], &[2]), range(2, &[2], &[])]);
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
    assert_eq!(b.scan(&[2], &[9], 10, ReadConcern::Local), Ok(rows));
}

#[test]
fn reads_of_the_indexes_hold_back_their_changes_until_the_operation_ends() {
    let script: CatalogScript = Arc::default();
    let h = cores(Arc::default(), script.clone(), Arc::default());
    let auth = h.auth.clone();
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
    // Core 0 pins each read when it answers it (009 FR-006).
    let read = |at: u64| CatalogAnswer::Indexes(vec![], auth.pins.pin(at));
    script.lock().unwrap().push_back(read(3));
    assert_eq!(b.indexes(1), Ok(vec![]));
    assert_eq!(auth.pins.acked(10, auth.now()), 3);
    b.end_operation();
    assert_eq!(auth.pins.acked(10, auth.now()), 10, "the operation ended");
    // A change of the indexes releases the operation's own reads before it waits.
    script.lock().unwrap().extend([read(4), CatalogAnswer::Done(None)]);
    assert_eq!(b.indexes(1), Ok(vec![]));
    let ready = teseladb_meta::indexes::IndexCommand::SetState { id: 1, state: IndexState::Ready };
    assert_eq!(b.index_write(ready), Ok(()));
    assert_eq!(auth.pins.acked(10, auth.now()), 10);
    // So does a change of users and roles, and a backend that goes away.
    script.lock().unwrap().extend([read(5), CatalogAnswer::Done(None)]);
    assert_eq!(b.indexes(1), Ok(vec![]));
    assert_eq!(b.security_write(vec![]), Ok(Ok(())));
    assert_eq!(auth.pins.acked(10, auth.now()), 10);
    script.lock().unwrap().push_back(read(6));
    assert_eq!(b.indexes(1), Ok(vec![]));
    drop(b);
    assert_eq!(auth.pins.acked(10, auth.now()), 10);
}

/// A core that keeps the data requests it gets and answers them from `answers` (nothing left: no
/// answer).
fn recording_core(
    seen: Arc<Mutex<Vec<RemoteReq>>>,
    catalog: CatalogScript,
    answers: DataScript,
) -> NodeHandle {
    let (tx, mut rx) = core_channel::<NodeMsg>();
    thread::spawn(move || {
        let mut inbox = Vec::new();
        for _ in 0..4000 {
            rx.drain_into(&mut inbox);
            for m in inbox.drain(..) {
                if let CoreInput::App(NodeMsg::Data(DataReq::Remote(_, r), reply)) = m {
                    seen.lock().unwrap().push(r);
                    if let Some(a) = answers.lock().unwrap().pop_front() {
                        let _ = reply.send(a);
                    }
                }
            }
            thread::sleep(Duration::from_millis(1));
        }
    });
    let mut h = cores(Arc::default(), catalog, Arc::default());
    h.senders[1] = tx.senders();
    h
}

/// A write that got no answer may still be evaluated by the range's leader until the deadline it
/// carries (009 FR-006): the operation's reads of the indexes stay pinned until then, and the
/// leader refuses the write after it.
#[test]
fn a_write_without_an_answer_keeps_the_reads_of_the_indexes_pinned_past_its_deadline() {
    let seen: Arc<Mutex<Vec<RemoteReq>>> = Arc::default();
    let catalog: CatalogScript = Arc::default();
    let h = recording_core(seen.clone(), catalog.clone(), Arc::default());
    let auth = h.auth.clone();
    let clock = h.clock.clone();
    let wait = Duration::from_millis(300);
    let mut b = ServerBackend::new(h, 7).with_deadline(wait);
    // Core 0 pins the operation's read when it answers it.
    catalog.lock().unwrap().push_back(CatalogAnswer::Indexes(vec![], auth.pins.pin(3)));
    assert_eq!(b.indexes(1), Ok(vec![]));
    let sent = clock.0.peek().physical.max(wall_ms());
    assert!(b.write(op(false)).is_err());
    let after = wall_ms();
    let deadline = match seen.lock().unwrap().first() {
        Some(RemoteReq::Write { deadline: Some(d), .. }) => *d,
        other => panic!("no write with a deadline: {other:?}"),
    };
    // The node's clock when it sent the write, plus the wait (less what went by in between) and
    // the room for a leader's clock ahead of it.
    let skew = u64::try_from(DEADLINE_SKEW.as_millis()).unwrap();
    let sent = sent + skew;
    assert!((sent + 299..=after + skew + 300).contains(&deadline), "{deadline} {sent} {after}");
    b.end_operation();
    assert_eq!(auth.pins.acked(10, auth.now()), 3, "the write may still be evaluated");
    // The wait may not be over yet when the write fails (its reply was dropped): its end, then.
    let late = u64::try_from((wait + LATE_EVALUATION).as_millis()).unwrap();
    let later = auth.now() + Nanos::from_millis(late);
    assert_eq!(auth.pins.acked(10, later), 10, "no leader evaluates it any more");
}

/// A write across ranges reads at a mark the first range's leader gives, under the clock rule,
/// and its other keys at that mark (009 FR-003; D-003, D-069): never at a mark the node's clock
/// last saw, which may lag far behind and make every later write a conflict.
#[test]
fn reads_across_ranges_take_their_mark_from_the_first_leader() {
    let seen: Arc<Mutex<Vec<RemoteReq>>> = Arc::default();
    let ts = Hlc { physical: 1_800_000_000_123, logical: 4 };
    let value = Some((2, vec![7]));
    let read = Ok(DataReply::Remote(RemoteReply::Value { ts, value: value.clone() }));
    let answers: DataScript = Arc::new(Mutex::new(vec![read.clone(), read].into()));
    let h = recording_core(seen.clone(), Arc::default(), answers);
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
    let (at, got) = b.read_versions(&[vec![1, 1], vec![2, 1]]).expect("read");
    assert_eq!((at, got), (ts, vec![value.clone(), value]));
    let marks: Vec<Option<Hlc>> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| match r {
            RemoteReq::Read { at, .. } => *at,
            other => panic!("not a read: {other:?}"),
        })
        .collect();
    assert_eq!(marks, vec![None, Some(ts)]);
}

/// Which answers leave a write possibly still to be evaluated (009 FR-006): a timeout or a lost
/// forwarded answer does, a refusal or a read does not.
#[test]
fn only_writes_without_a_trustworthy_answer_hold_the_reads_of_the_indexes() {
    use teseladb_range::intents::IntentOp;
    let held = |answers: Vec<Result<DataReply, RangeError>>, run: &dyn Fn(&mut ServerBackend)| {
        let catalog: CatalogScript = Arc::default();
        let h = cores(Arc::new(Mutex::new(answers.into())), catalog.clone(), Arc::default());
        let auth = h.auth.clone();
        let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
        catalog.lock().unwrap().push_back(CatalogAnswer::Indexes(vec![], auth.pins.pin(3)));
        assert_eq!(b.indexes(1), Ok(vec![]));
        run(&mut b);
        b.end_operation();
        auth.pins.acked(10, auth.now()) == 3
    };
    let ts = Hlc { physical: 9, logical: 1 };
    let put = || vec![(vec![1, 1], IntentOp::Put { value_type: 1, value: vec![5] })];
    let write = |b: &mut ServerBackend| assert!(b.write(op(false)).is_err());
    let txn = |b: &mut ServerBackend| assert!(b.transact(ts, put(), None).is_err());
    let read = |b: &mut ServerBackend| assert!(b.read_versions(&[vec![1, 1]]).is_err());
    assert!(held(vec![Err(RangeError::Timeout)], &write));
    assert!(held(vec![Err(RangeError::Unavailable)], &txn));
    assert!(held(vec![], &txn), "no answer at all");
    assert!(!held(vec![Err(RangeError::Unsatisfiable)], &write));
    assert!(!held(vec![Err(RangeError::WriteConflict)], &txn));
    assert!(!held(vec![Err(RangeError::Timeout)], &read));
}

#[test]
fn a_commit_quorum_counts_the_fewest_voters_of_the_ranges() {
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.voters(&[1], &[4]), Ok(1));
    assert_eq!(b.voters(&[3], &[3, 1]), Ok(1));
    // A span the table never fills waits for it until the deadline, as a write waits for its
    // key's range, and gets the ranges' time-out (NetworkTimeout).
    assert_eq!(b.voters(&[9], &[10]).unwrap_err().code.code, 89, "no range there");
}

#[test]
fn writes_across_ranges_read_at_one_mark_and_commit_as_a_transaction() {
    use teseladb_range::intents::IntentOp;
    let ts = Hlc { physical: 9, logical: 1 };
    let value = Some((2, vec![7]));
    let read = Ok(DataReply::Remote(RemoteReply::Value { ts, value: value.clone() }));
    let mut b = backend(vec![read.clone(), read], vec![]);
    let (at, got) = b.read_versions(&[vec![1, 1], vec![2, 1]]).expect("read");
    assert_eq!(got, vec![value.clone(), value]);
    assert_eq!(b.read_versions(&[vec![1, 1]]).unwrap_err().code.code, 89, "no answer: {at:?}");
    // Keys of one range commit in one phase; a conflict is `WriteConflict`.
    let put = || vec![(vec![1, 1], IntentOp::Put { value_type: 1, value: vec![5] })];
    let one = Ok(DataReply::Remote(RemoteReply::Intents { ts }));
    let mut b = backend(vec![one], vec![]);
    assert_eq!(b.transact(ts, put(), None), Ok(ts));
    let mut b = backend(vec![Err(RangeError::WriteConflict)], vec![]);
    assert_eq!(b.transact(ts, put(), None).unwrap_err().code.code, 112);
    // A key no range holds has no route.
    let mut b = backend(vec![], vec![]);
    let nowhere = vec![(vec![9], IntentOp::Delete)];
    assert_eq!(b.transact(ts, nowhere, None).unwrap_err().code.code, 1);
}

#[test]
fn a_transaction_over_two_ranges_commits_and_resolves_its_intents() {
    use teseladb_range::intents::{IntentOp, TxnId, TxnRecord, TxnStatus};
    let ts = |p| Hlc { physical: p, logical: 0 };
    let record = |status, commit| {
        Ok(DataReply::Remote(RemoteReply::Record(TxnRecord {
            txn: TxnId(1),
            lsid: 0,
            txn_number: 0,
            status,
            read_ts: ts(1),
            min_commit_ts: ts(1),
            commit_ts: commit,
            heartbeat_ts: ts(1),
            spans: vec![],
            sql: None,
        })))
    };
    let intents = || Ok(DataReply::Remote(RemoteReply::Intents { ts: ts(3) }));
    let answers = vec![
        // The record's range has no leader at first: the request goes again.
        Err(RangeError::NotLeader { hint: teseladb_types::NodeId(0) }),
        record(TxnStatus::Pending, ts(0)),
        intents(),
        intents(),
        // Each range says its intents are applied before the commit (008 FR-021).
        intents(),
        intents(),
        record(TxnStatus::Committed, ts(7)),
        intents(),
        intents(),
    ];
    let data: DataScript = Arc::new(Mutex::new(answers.into()));
    let h = cores(
        data.clone(),
        Arc::new(Mutex::new(Vec::new().into())),
        Arc::new(Mutex::new(vec![true, false].into())),
    );
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
    let writes = vec![
        (vec![1, 1], IntentOp::Put { value_type: 1, value: vec![5] }),
        (vec![2, 1], IntentOp::Delete),
    ];
    assert_eq!(b.transact(ts(1), writes, Some(TxnId(1))), Ok(ts(7)));
    // The answer comes once the record is committed: the resolution of the two intents is the
    // resolvers' (008 FR-005), and its two answers are still to be asked.
    assert_eq!(data.lock().unwrap().len(), 2);
    // Without answers the transaction gives up at the deadline.
    let mut b = backend(vec![], vec![]);
    let writes = vec![(vec![1, 1], IntentOp::Delete), (vec![2, 1], IntentOp::Delete)];
    assert_eq!(b.transact(ts(1), writes, None).unwrap_err().code.code, 89);
}

/// A read at a mark from the clock that meets a version in its uncertainty window reads again at
/// that version's mark, transparently, and the command learns the mark it read at (008 FR-008,
/// T023); past its restarts it fails with the version's `WriteConflict`.
#[test]
fn a_read_in_its_uncertainty_window_goes_again_above_the_version() {
    use teseladb_txn::causal::ReadMark;
    let data: DataScript = Arc::default();
    let h = cores(data.clone(), Arc::default(), Arc::default());
    let mut b = ServerBackend::new(h, 1);
    let at = Hlc { physical: 1_000, logical: 0 };
    let version = Hlc { physical: 1_100, logical: 2 };
    let window = Some(Hlc { physical: 1_250, logical: u32::MAX });
    b.set_read_mark(Some(ReadMark { at, learned: true, uncertain_to: window }));
    {
        let mut q = data.lock().unwrap();
        q.push_back(Err(RangeError::ReadUncertain { ts: version }));
        q.push_back(Ok(DataReply::Remote(RemoteReply::Rows(vec![(vec![1, 1], vec![9])]))));
    }
    let rows = b.scan(&[1], &[2], 10, ReadConcern::Majority).unwrap();
    assert_eq!(rows, vec![(vec![1, 1], vec![9])]);
    assert_eq!(b.read_mark().map(|m| m.at), Some(version));
    // Always uncertain: it gives up with the error.
    {
        let mut q = data.lock().unwrap();
        for _ in 0..=teseladb_txn::uncertainty::MAX_RESTARTS {
            q.push_back(Err(RangeError::ReadUncertain { ts: version }));
        }
    }
    let e = b.scan(&[1], &[2], 10, ReadConcern::Majority).unwrap_err();
    assert_eq!(e.code.code, 112, "{e:?}");
}

fn owner(key: &[u8]) -> teseladb_range::intents::IntentOwner {
    use teseladb_range::intents::{IntentOwner, TxnId};
    IntentOwner {
        txn: TxnId(6),
        record_key: vec![1, 5],
        key: key.to_vec(),
        ts: Hlc { physical: 1, logical: 0 },
    }
}

fn record(status: teseladb_range::intents::TxnStatus) -> Result<DataReply, RangeError> {
    use teseladb_range::intents::{TxnId, TxnRecord};
    let ts = Hlc { physical: 5, logical: 0 };
    Ok(DataReply::Remote(RemoteReply::Record(TxnRecord {
        txn: TxnId(6),
        lsid: 0,
        txn_number: 0,
        status,
        read_ts: ts,
        min_commit_ts: ts,
        commit_ts: ts,
        heartbeat_ts: ts,
        spans: vec![],
        sql: None,
    })))
}

/// A write outside a transaction that meets an intent waits a pause and goes again (008 FR-002)
/// whenever the intent is not resolved: the push has no record, the owner is running, the intent's
/// key has no range in the table, or its range refuses the resolution; once the owner is finished
/// and the intent resolved, it goes again at once.
#[test]
fn a_write_waits_for_an_intent_until_it_is_resolved() {
    use teseladb_range::intents::TxnStatus;
    let conflict = |key: &[u8]| Err(RangeError::IntentConflict(owner(key)));
    let rows = Ok(DataReply::Remote(RemoteReply::Rows(vec![])));
    let data = vec![
        conflict(&[1, 1]),
        rows.clone(),
        conflict(&[1, 1]),
        record(TxnStatus::Pending),
        conflict(&[9]),
        record(TxnStatus::Committed),
        conflict(&[1, 1]),
        record(TxnStatus::Aborted),
        Ok(DataReply::Put(Hlc { physical: 1, logical: 0 })),
        conflict(&[1, 1]),
        record(TxnStatus::Committed),
        rows,
        written(&[7]),
    ];
    let h = cores(Arc::new(Mutex::new(data.into())), Arc::default(), Arc::default());
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(5));
    assert_eq!(b.write(op(false)), Ok(vec![7]));
}

/// A read whose push of the intent's owner has no record forgets the push, so that the next reader
/// pushes again, and reads again at its mark (008 FR-003).
#[test]
fn a_read_whose_push_has_no_record_reads_again() {
    use teseladb_txn::push_cache::Lookup;
    let at = Hlc { physical: 1_000, logical: 0 };
    let rows = vec![(vec![1, 1], vec![9])];
    let data: DataScript = Arc::new(Mutex::new(
        vec![
            Err(RangeError::ReadIntent { owner: owner(&[1, 1]), at }),
            Ok(DataReply::Remote(RemoteReply::Rows(vec![]))),
            Ok(DataReply::Remote(RemoteReply::Rows(rows.clone()))),
        ]
        .into(),
    ));
    let h = cores(data, Arc::default(), Arc::default());
    let sessions = h.sessions.clone();
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(5));
    assert_eq!(b.scan(&[1], &[2], 10, ReadConcern::Majority), Ok(rows));
    let mut g = teseladb_wire::commands::lock(&sessions);
    assert!(matches!(g.pushes.lookup(owner(&[1, 1]).txn, at), Lookup::Push(_)));
}

/// A read that meets an owner another reader of the node is pushing waits for that push, and gives
/// up at its deadline if it never settles (008 SC-005).
#[test]
fn a_read_waits_for_another_reader_s_push_until_its_deadline() {
    use teseladb_txn::push_cache::Lookup;
    let at = Hlc { physical: 1_000, logical: 0 };
    let data: DataScript = Arc::new(Mutex::new(
        vec![Err(RangeError::ReadIntent { owner: owner(&[1, 1]), at })].into(),
    ));
    let h = cores(data, Arc::default(), Arc::default());
    let sessions = h.sessions.clone();
    let on_the_way = teseladb_wire::commands::lock(&sessions).pushes.lookup(owner(&[1, 1]).txn, at);
    assert!(matches!(on_the_way, Lookup::Push(_)));
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(100));
    let started = std::time::Instant::now();
    let e = b.scan(&[1], &[2], 10, ReadConcern::Majority).unwrap_err();
    assert_eq!(e.code.code, 89, "{e:?}");
    // The deadline is the operation's, not one that moves on with each round of waiting.
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
}

/// A read whose push finds the owner still running has nothing to resolve: it reads again at its
/// mark knowing the owner was pushed above it (008 FR-003).
#[test]
fn a_read_that_pushes_a_running_owner_reads_again_past_it() {
    use teseladb_range::intents::TxnStatus;
    let at = Hlc { physical: 1_000, logical: 0 };
    let rows = vec![(vec![1, 1], vec![9])];
    let data: DataScript = Arc::new(Mutex::new(
        vec![
            Err(RangeError::ReadIntent { owner: owner(&[1, 1]), at }),
            record(TxnStatus::Pending),
            Ok(DataReply::Remote(RemoteReply::Rows(rows.clone()))),
        ]
        .into(),
    ));
    let h = cores(data, Arc::default(), Arc::default());
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(5));
    assert_eq!(b.scan(&[1], &[2], 10, ReadConcern::Majority), Ok(rows));
}

/// A read that meets the intent of a committed owner resolves it and reads again at once, without
/// the pause of a refusal (008 FR-003): a statement of an encrypted insert reads the ESC position
/// the previous one just committed, so a pause there cost every insert 20 ms (017 SC-002).
#[test]
fn a_read_that_learns_its_owner_reads_again_without_a_pause() {
    use teseladb_range::intents::TxnStatus;
    const ROUNDS: usize = 25;
    let at = Hlc { physical: 1_000, logical: 0 };
    let rows = vec![(vec![1, 1], vec![9])];
    let meet = || Err(RangeError::ReadIntent { owner: owner(&[1, 1]), at });
    let resolved = Ok(DataReply::Remote(RemoteReply::Rows(vec![])));
    // The first round pushes the owner and resolves the intent; the others learn it from the
    // node's pushes.
    let mut script = vec![meet(), record(TxnStatus::Committed), resolved];
    script.extend((1..ROUNDS).map(|_| meet()));
    script.push(Ok(DataReply::Remote(RemoteReply::Rows(rows.clone()))));
    let h = cores(Arc::new(Mutex::new(script.into())), Arc::default(), Arc::default());
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(5));
    let started = std::time::Instant::now();
    assert_eq!(b.scan(&[1], &[2], 10, ReadConcern::Majority), Ok(rows));
    // With a pause of 20 ms per round it took at least 500 ms.
    let took = started.elapsed();
    assert!(took < Duration::from_millis(400), "{took:?}");
}

/// What Group 0 refuses, and what it answers late, through the backend (006 FR-014).
#[test]
fn group0_refusals_and_late_answers() {
    use teseladb_meta::indexes::IndexCommand;
    let create = CatalogCommand::CreateDatabase { db: "D".into() };
    let mut b = backend(vec![], vec![CatalogAnswer::Refused(Group0Error::DatabaseDifferCase)]);
    assert_eq!(b.catalog_write(create).unwrap_err().code.code, 13297);
    let mut catalog = Catalog::default();
    catalog.collections.insert(
        ns(),
        CollectionEntry { id: 1, uuid: [2; 16], options: vec![], created_index: 3, tenant: 0 },
    );
    let mut b = backend(vec![], vec![CatalogAnswer::Catalog(Arc::new(catalog))]);
    assert_eq!(b.databases(), Ok(vec![]));
    for (answer, code) in [
        (Group0Error::NamespaceNotFound, 26),
        (Group0Error::IndexNotFound, 27),
        (Group0Error::BadSplit, 1),
    ] {
        let mut b = backend(vec![], vec![CatalogAnswer::Refused(answer)]);
        let e = b.index_write(IndexCommand::Drop { id: 4 }).unwrap_err();
        assert_eq!(e.code.code, code, "{e:?}");
    }
    // The documents of `config` once core 0 has them, or none at the deadline.
    let mut b = backend(vec![], vec![CatalogAnswer::Unavailable, CatalogAnswer::Documents(vec![])]);
    assert_eq!(b.config_documents("shards"), Ok(vec![]));
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.config_documents("shards").unwrap_err().code.code, 202);
}

/// A transaction's reads through the backend (008 FR-003): a scan over two ranges at one mark up to
/// its limit, an answer of the wrong kind, an intent a transaction's read meets, and the pause
/// between its retries.
#[test]
fn a_transaction_s_reads_across_ranges_and_their_failures() {
    use teseladb_range::push::TxnView;
    let at = Hlc { physical: 1_000, logical: 0 };
    let view = TxnView::default();
    let rows = |r: &[(&[u8], &[u8])]| {
        let r = r.iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect();
        Ok(DataReply::Remote(RemoteReply::Rows(r)))
    };
    let mut b = backend(vec![rows(&[(&[1, 1], &[7])]), rows(&[(&[2, 1], &[8])])], vec![]);
    let both = b.txn_scan(&[1], &[3], 10, at, &view, None).unwrap();
    assert_eq!(both, vec![(vec![1, 1], vec![7]), (vec![2, 1], vec![8])]);
    // Within one range, and stopped at the limit before the end.
    let mut b = backend(vec![rows(&[(&[2, 1], &[8])])], vec![]);
    assert_eq!(b.txn_scan(&[2], &[3], 1, at, &view, None).unwrap().len(), 1);
    let mut b = backend(vec![written(&[1])], vec![]);
    assert_eq!(b.txn_scan(&[2], &[3], 1, at, &view, None).unwrap_err().code.code, 1);
    let mut b = backend(vec![rows(&[])], vec![]);
    assert_eq!(b.txn_get(&[1, 1], at, &view, None).unwrap_err().code.code, 1);
    // A transaction's read that meets an intent answers it: the transaction decides.
    let mut b = backend(vec![Err(RangeError::IntentConflict(owner(&[1, 1])))], vec![]);
    assert!(b.txn_get(&[1, 1], at, &view, None).is_err());
    let mut b = backend(vec![], vec![]);
    assert!(b.txn_pause());
    // A write without keys has no range.
    let mut no_keys = op(false);
    no_keys.keys.clear();
    assert_eq!(b.write(no_keys).unwrap_err().code.code, 1);
}

/// The node's services through the backend (013): without them each answers as the reference server
/// does without the option, and with them their failures are refusals, with the reason in the log.
#[test]
fn the_node_s_services_answer_with_or_without_them() {
    use teseladb_server::diag::Diag;
    use teseladb_server::ldap_client::{LdapOpts, LdapServer, SharedLdap};
    use teseladb_wire::commands::LdapLogin;
    let mut b = backend(vec![], vec![]);
    assert!(b.kerberos_keys().is_empty());
    assert_eq!(b.oidc_keys("https://idp", false).unwrap_err().code.code, 96);
    assert_eq!(b.aws_sts_url(), teseladb_auth::aws::DEFAULT_STS_URL);
    let req =
        teseladb_auth::aws::StsRequest { headers: vec![], body: teseladb_auth::aws::STS_BODY };
    assert_eq!(b.aws_sts(&req).unwrap_err().code.code, 96);
    assert_eq!(b.ldap_login("u", b"p"), Ok(LdapLogin::Refused));
    assert_eq!(b.ldap_groups("u"), Ok(None));
    b.invalidate_user_cache();
    assert_eq!(b.rotate_certificates(None), Ok(()));
    // Services on a port nothing listens on, reached on the engine (023 FR-024).
    #[cfg(target_os = "linux")]
    teseladb_server::outbound::test_engine::install();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let opts = LdapOpts {
        servers: Some(closed.to_string()),
        transport: Some("none".into()),
        timeout_ms: Some(500),
        authz_query_template: Some("{USER}?memberOf".into()),
        ..LdapOpts::default()
    };
    let ldap = LdapServer::from_opts(&opts).unwrap().expect("a server");
    let sts = teseladb_server::sts_client::Sts::from_url(Some(&format!("https://{closed}")), false)
        .unwrap();
    let diag = Diag::new(Default::default(), 0, Arc::default(), 1)
        .with_kerberos(Some(Arc::new(vec![])))
        .with_sts(Some(Arc::new(sts)))
        .with_ldap(Some(SharedLdap(Arc::new(ldap))));
    let mut b = backend(vec![], vec![]).with_diag(Arc::new(diag));
    assert!(b.kerberos_keys().is_empty());
    assert_eq!(b.aws_sts_url(), format!("https://{closed}"));
    assert_eq!(b.ldap_login("u", b"p"), Ok(LdapLogin::Refused));
    assert_eq!(b.ldap_groups("u").unwrap_err().code.code, 18);
    b.invalidate_user_cache();
}

/// The last range of the table has no end: a transaction's scan and the count of voters read to the
/// end of what they ask for there; a scan stops at its limit before its end; a primary read
/// selects no replica (008 FR-003, 007 FR-003).
#[test]
fn reads_up_to_the_last_range_and_to_the_limit() {
    use teseladb_range::push::TxnView;
    use teseladb_router::read_pref::{Mode, ReadPreference};
    let at = Hlc { physical: 1_000, logical: 0 };
    let view = TxnView::default();
    let rows = |r: Vec<(Vec<u8>, Vec<u8>)>| Ok(DataReply::Remote(RemoteReply::Rows(r)));
    let data: DataScript = Arc::new(Mutex::new(vec![rows(vec![(vec![2, 1], vec![8])])].into()));
    let h = cores(data, Arc::default(), Arc::default());
    h.routes.publish(&[range(1, &[1], &[2]), range(2, &[2], &[])]);
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
    assert_eq!(b.txn_scan(&[2], &[9], 10, at, &view, None).unwrap().len(), 1);
    assert_eq!(b.voters(&[2], &[9]), Ok(1));
    let mut b = backend(vec![rows(vec![(vec![1, 1], vec![7])])], vec![]);
    assert_eq!(b.txn_scan(&[1], &[3], 1, at, &view, None).unwrap().len(), 1);
    let primary = ReadPreference { mode: Mode::Primary, max_staleness_ms: None, tag_sets: vec![] };
    let mut b = backend(vec![rows(vec![])], vec![]);
    b.set_read_preference(Some(primary));
    assert_eq!(b.scan(&[1], &[2], 10, ReadConcern::Local), Ok(vec![]));
}

/// A commit's wait for the clock to reach its mark (008 FR-008): at once for a mark behind, after
/// a pause for one just ahead, and not past the operation's deadline.
#[test]
fn a_commit_waits_for_the_clock_up_to_its_deadline() {
    let mut b = backend(vec![], vec![]);
    assert!(b.txn_wait_clock(wall_ms() - 1));
    assert!(b.txn_wait_clock(wall_ms() + 20));
    assert!(!b.txn_wait_clock(wall_ms() + 60_000));
}

/// A finished owner whose intent's key has no range in the table is left to the next reader; the
/// read goes on knowing the owner (008 FR-003).
#[test]
fn a_read_leaves_an_intent_without_a_range_to_the_next_reader() {
    use teseladb_range::intents::TxnStatus;
    let at = Hlc { physical: 1_000, logical: 0 };
    let data: DataScript = Arc::new(Mutex::new(
        vec![
            Err(RangeError::ReadIntent { owner: owner(&[9]), at }),
            record(TxnStatus::Committed),
            Ok(DataReply::Remote(RemoteReply::Rows(vec![]))),
        ]
        .into(),
    ));
    let h = cores(data, Arc::default(), Arc::default());
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(5));
    assert_eq!(b.scan(&[1], &[2], 10, ReadConcern::Majority), Ok(vec![]));
}

/// A change stream's read of a range: its rows up to `to`, with its oldest pending intent.
fn changes(rows: Vec<(u8, u64)>, to: u64, intent: Option<u64>) -> Result<DataReply, RangeError> {
    let ts = |p: u64| Hlc { physical: p, logical: 0 };
    let rows = rows
        .into_iter()
        .map(|(k, p)| teseladb_range::changes::Versioned {
            key: vec![k],
            ts: ts(p),
            value: Some((1, vec![k])),
        })
        .collect();
    Ok(DataReply::Remote(RemoteReply::Changes { rows, to: ts(to), oldest_intent: intent.map(ts) }))
}

#[test]
fn a_change_read_walks_every_range_and_resolves_at_the_lowest_mark() {
    let ts = |p: u64| Hlc { physical: p, logical: 0 };
    // Range 1 is resolved to 30; range 2 to 50 but holds an intent at 25: the batch stops at 24.
    let data = vec![
        changes(vec![(1, 20), (1, 28)], 30, None),
        changes(vec![(2, 22), (3, 40)], 50, Some(25)),
    ];
    let mut b = backend(data, vec![]);
    let (rows, resolved) = b.changes(&[1], &[4], ts(10)).unwrap();
    assert_eq!(resolved, Hlc { physical: 24, logical: u32::MAX });
    let seen: Vec<(u8, u64)> = rows.iter().map(|r| (r.key[0], r.ts.physical)).collect();
    assert_eq!(seen, [(1, 20), (2, 22)], "nothing above the resolved mark");
    // A range with nothing closed past the start keeps the batch at the start.
    let mut b = backend(vec![changes(vec![], 5, None), changes(vec![], 60, None)], vec![]);
    assert_eq!(b.changes(&[1], &[4], ts(10)).unwrap(), (vec![], ts(10)));
    // An interval inside one range reads only that range.
    let mut b = backend(vec![changes(vec![(2, 12)], 15, None)], vec![]);
    let (rows, resolved) = b.changes(&[2], &[3], ts(10)).unwrap();
    assert_eq!((rows.len(), resolved), (1, ts(15)));
    // A range that answers something else is an internal error.
    let mut b = backend(vec![written(b"x")], vec![]);
    assert_eq!(b.changes(&[1], &[2], ts(10)).unwrap_err().code.code, 1);
}

#[test]
fn a_change_read_moved_by_a_split_or_a_new_leader_reads_each_key_once() {
    // 014 FR-010: a range that split under the read (`OutOfRange`) or changed leader is read
    // again with the table as it is then; every key comes once and the mark is the lowest.
    let ts = |p: u64| Hlc { physical: p, logical: 0 };
    let data = vec![
        Err(RangeError::OutOfRange),
        changes(vec![(1, 20)], 30, None),
        Err(RangeError::NotLeader { hint: NodeId(2) }),
        changes(vec![(2, 22), (3, 26)], 25, None),
    ];
    let mut b = backend(data, vec![]);
    let (rows, resolved) = b.changes(&[1], &[4], ts(10)).unwrap();
    let seen: Vec<(u8, u64)> = rows.iter().map(|r| (r.key[0], r.ts.physical)).collect();
    assert_eq!((seen, resolved), (vec![(1, 20), (2, 22)], ts(25)));
    // 014 FR-018: each range read leaves its lag behind the clock in the metrics for a while.
    let lags = teseladb_server::backend::range_lags(wall_ms());
    assert!(lags.iter().any(|(_, lag)| *lag + 30 >= wall_ms()), "{lags:?}");
    assert!(teseladb_server::backend::range_lags(wall_ms() + 60_000).is_empty());
}

#[test]
fn a_change_stream_reads_the_catalog_changes_and_moves_a_quiet_group_0() {
    // 014 FR-014: the copy's changes and its last mark; a mark far behind the node's clock asks
    // Group 0 for an empty entry and reads again.
    let fresh = Hlc { physical: wall_ms() + 60_000, logical: 0 };
    let old = Hlc { physical: 1, logical: 0 };
    let floor = Hlc { physical: 0, logical: 0 };
    let answer = |at| CatalogAnswer::Ddl(Vec::new(), floor, at);
    let mut b = backend(vec![], vec![CatalogAnswer::Unavailable, answer(fresh)]);
    let batch = b.catalog_changes(floor).unwrap();
    assert_eq!((batch.records.len(), batch.floor, batch.resolved), (0, floor, fresh));
    thread::sleep(Duration::from_millis(60));
    let mut b = backend(vec![], vec![answer(old), CatalogAnswer::Done(None), answer(fresh)]);
    assert_eq!(b.catalog_changes(floor).unwrap().resolved, fresh, "after the empty entry");
    // Another read at once does not ask again: it answers what the copy has.
    let mut b = backend(vec![], vec![answer(old)]);
    assert_eq!(b.catalog_changes(floor).unwrap().resolved, old);
    thread::sleep(Duration::from_millis(60));
    let refused = CatalogAnswer::Refused(Group0Error::NotBootstrapped);
    let mut b = backend(vec![], vec![answer(old), refused]);
    assert_eq!(b.catalog_changes(floor).unwrap_err().code.code, 1);
    let mut b = backend(vec![], vec![]);
    assert_eq!(b.catalog_changes(floor).unwrap_err().code.code, 202);
}

/// 007 FR-025 and 010 T033: a tenant's number and the Group 0 settings once core 0 has Group 0, or
/// unavailable at the deadline; the other nodes' operations, a bad list or no answer.
#[test]
fn tenants_settings_and_other_operations_wait_for_core_zero() {
    use std::collections::BTreeMap;
    use teseladb_bson::{Document, Value};
    let tenants = CatalogAnswer::Tenants(vec![(4, "acme".into(), TenantState::default())], true);
    let mut b = backend(vec![], vec![CatalogAnswer::Unavailable, tenants.clone(), tenants]);
    assert_eq!(b.tenant_named("acme"), Ok(Some(4)));
    assert_eq!(b.tenant_named("other"), Ok(None));
    assert_eq!(b.tenant_named("acme").unwrap_err().code.code, 202);
    let settings: BTreeMap<Vec<u8>, Vec<u8>> =
        [(b"zone/a".to_vec(), vec![1]), (b"other".to_vec(), vec![2])].into();
    let answers = vec![CatalogAnswer::Unavailable, CatalogAnswer::Settings(settings)];
    let mut b = backend(vec![], answers);
    let zones = b.group0_settings(b"zone/").unwrap();
    assert_eq!(zones.into_iter().collect::<Vec<_>>(), vec![(b"zone/a".to_vec(), vec![1])]);
    assert_eq!(b.group0_settings(b"zone/").unwrap_err().code.code, 202);
    let op = Document::new().with("opid", 9);
    let listed = Document::new()
        .with("ops", Value::Array(vec![Value::Document(op.clone()), Value::Int32(1)]));
    let script = vec![
        Some(vec![listed.to_bytes().unwrap(), Document::new().to_bytes().unwrap()]),
        Some(vec![vec![1, 2]]),
        None,
    ];
    let h = cores_with_ops(
        Arc::default(),
        Arc::default(),
        Arc::default(),
        Arc::new(Mutex::new(script.into())),
    );
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
    assert_eq!(b.other_operations(), Ok(vec![op]));
    assert_eq!(b.other_operations().unwrap_err().errmsg, "a node answered a bad list");
    for _ in 0..2 {
        let e = b.other_operations().unwrap_err();
        assert_eq!(e.errmsg, "a node of the cluster did not answer the list of its operations");
    }
}

/// 008 FR-014: the reaper reads the records of a range it leads page by page, skipping a row that
/// is not a record; a range this node does not lead is left alone.
#[test]
fn the_reaper_reads_every_page_of_the_records_it_leads() {
    use teseladb_server::data::DataStatus;
    let leader = DataStatus { role: Some(teseladb_raft::Role::Leader), ..DataStatus::default() };
    let page: Vec<(Vec<u8>, Vec<u8>)> = (0..256u16)
        .map(|i| ([2, 0].into_iter().chain(i.to_be_bytes()).collect(), vec![0xff]))
        .collect();
    let data = vec![
        Ok(DataReply::Status(leader.clone())),
        Ok(DataReply::Remote(RemoteReply::Rows(page))),
        Ok(DataReply::Remote(RemoteReply::Rows(vec![(vec![2, 1], vec![1, 2, 3])]))),
        Ok(DataReply::Status(leader.clone())),
        Ok(DataReply::Remote(RemoteReply::Rows(vec![]))),
        Ok(DataReply::Status(DataStatus::default())),
        Ok(DataReply::Status(leader)),
    ];
    let mut b = backend(data, vec![]);
    // Each pass creates the reaper of the range's core once its records are read: the second
    // pass finds its leader's answer next, so the first read both pages.
    let pass = |b: &mut ServerBackend| {
        let mut reapers = teseladb_server::backend::Reapers::default();
        let running = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(b.reap_transactions(&mut reapers, &running), 0);
        reapers.cores()
    };
    // A node that stops reads nothing: the answers stay for the passes below.
    let mut reapers = teseladb_server::backend::Reapers::default();
    let stopped = std::sync::atomic::AtomicBool::new(true);
    assert_eq!(b.reap_transactions(&mut reapers, &stopped), 0);
    assert_eq!(reapers.cores(), 0);
    assert_eq!(pass(&mut b), 1);
    assert_eq!(pass(&mut b), 1);
    // A follower, then a leader whose scan gets no answer: neither is read.
    assert_eq!(pass(&mut b), 0);
    assert_eq!(pass(&mut b), 0);
}

/// The reads of several keys of a transaction go to their ranges together and each key gets its
/// own answer; a read without one (here a leader that changed) goes again on its own (017
/// SC-002).
#[test]
fn reads_of_several_keys_go_together_and_each_gets_its_answer() {
    use teseladb_range::push::TxnView;
    let at = Hlc { physical: 1_000, logical: 0 };
    let view = TxnView::default();
    let rows = |r: Vec<(Vec<u8>, Vec<u8>)>| Ok(DataReply::Remote(RemoteReply::Rows(r)));
    let moved = Err(RangeError::NotLeader { hint: NodeId(0) });
    let keys = vec![vec![1, 1], vec![1, 2], vec![2, 5]];
    let mut b = backend(
        vec![
            rows(vec![(vec![1, 1], vec![7])]),
            rows(vec![]),
            moved,
            rows(vec![(vec![2, 5], vec![9])]),
        ],
        vec![],
    );
    let found = b.txn_points(&keys, at, &view, None).unwrap();
    assert_eq!(found, vec![Some(vec![7]), None, Some(vec![9])]);
    let value =
        |v: Option<(u8, Vec<u8>)>| Ok(DataReply::Remote(RemoteReply::Value { ts: at, value: v }));
    let mut b =
        backend(vec![value(Some((3, vec![1]))), value(None), value(Some((3, vec![2])))], vec![]);
    let found = b.txn_gets(&keys, at, &view, None).unwrap();
    assert_eq!(found, vec![Some((3, vec![1])), None, Some((3, vec![2]))]);
}

/// The reads of several spans outside a transaction go to their ranges together and each span
/// gets its own rows; a read without them (here a leader that changed) and a span that two
/// ranges hold go again on their own (010 T053).
#[test]
fn reads_of_several_spans_go_together_and_each_gets_its_rows() {
    use teseladb_wire::commands::Span;
    let rows = |r: Vec<(Vec<u8>, Vec<u8>)>| Ok(DataReply::Remote(RemoteReply::Rows(r)));
    // A span of one key read on its own goes as a point read, which the files' filters serve.
    let point = |v: &[u8]| {
        let ts = Hlc { physical: 1, logical: 0 };
        Ok(DataReply::Remote(RemoteReply::Value { ts, value: Some((1, v.to_vec())) }))
    };
    let span = |start: &[u8], end: &[u8]| Span {
        start: start.to_vec(),
        end: end.to_vec(),
        limit: 1,
        backward: false,
    };
    let spans = vec![
        span(&[1, 1], &[1, 1, 0]),
        span(&[1, 2], &[1, 2, 0]),
        span(&[2, 5], &[2, 5, 0]),
        span(&[1, 9], &[3]),
    ];
    let (one, two, three) =
        (vec![(vec![1, 1], vec![7])], vec![(vec![1, 2], vec![8])], vec![(vec![2, 5], vec![9])]);
    let mut b = backend(
        vec![
            // The three spans one range holds, sent together: the first meets a leader that
            // changed. Read one after the other, the first would take the second's rows.
            Err(RangeError::NotLeader { hint: NodeId(0) }),
            rows(two.clone()),
            rows(three.clone()),
            // The first again on its own, then the span of both ranges, range by range.
            point(&[7]),
            rows(vec![]),
            rows(vec![(vec![2, 0], vec![4])]),
        ],
        vec![],
    );
    let found = b.scan_spans(&spans, ReadConcern::Local).unwrap();
    assert_eq!(found, vec![one.clone(), two, three, vec![(vec![2, 0], vec![4])]]);
    // One span of one key alone is a point read.
    let mut b = backend(vec![point(&[7])], vec![]);
    assert_eq!(b.scan_spans(&spans[..1], ReadConcern::Local).unwrap(), vec![one]);
}

/// A commit's answer carries its mark into this node's clock: the next transaction of the node
/// reads at or above what it committed and does not write under it (017 SC-002, 008 FR-008).
#[test]
fn a_committed_mark_moves_the_clock_of_the_node() {
    use teseladb_range::host::TxnOp;
    use teseladb_range::intents::{TxnId, TxnRecord, TxnStatus};
    // A mark of another node in the same millisecond and sequence as the clock takes it.
    let ahead = Hlc { physical: u64::from(u32::MAX) * 100, logical: 9 };
    let committed = Ok(DataReply::Remote(RemoteReply::Record(TxnRecord {
        txn: TxnId(6),
        lsid: 0,
        txn_number: 0,
        status: TxnStatus::Committed,
        read_ts: ahead,
        min_commit_ts: ahead,
        commit_ts: ahead,
        heartbeat_ts: ahead,
        spans: vec![],
        sql: None,
    })));
    let mut b = backend(vec![committed], vec![]);
    assert!(b.cluster_mark() < ahead);
    let op = TxnOp::ReadRecord { txn: TxnId(6) };
    assert!(b.txn_send(GroupId(1), op).is_ok());
    assert!(b.cluster_mark() >= ahead, "{:?}", b.cluster_mark());
}

/// A write's answer carries its mark into this node's clock too: a range whose leader was just
/// elected writes up to 250 ms above the clocks, and a transaction that starts after the write
/// answered reads at or above it instead of failing with a write conflict on its document
/// (measured on 03-11-2026 in `txn-commit`, one run in three; 008 FR-008).
#[test]
fn a_written_mark_moves_the_clock_of_the_node() {
    let ahead = Hlc { physical: u64::from(u32::MAX) * 100, logical: 9 };
    let reply =
        Ok(DataReply::Remote(RemoteReply::Written { ts: ahead, result: vec![1], entry: None }));
    let mut b = backend(vec![reply], vec![]);
    assert!(b.cluster_mark() < ahead);
    assert_eq!(b.write(op(false)), Ok(vec![1]));
    assert!(b.cluster_mark() >= ahead, "{:?}", b.cluster_mark());
}

/// 025 FR-081 (lane R8): a `linearizable` SQL statement reads every range at the highest mark its leaders give once
/// they confirmed their leadership; a leader whose clock runs ahead of this coordinator's raises the mark to its own,
/// so none of the writes it confirmed is missed, and this node's clock takes it for the reply's `operationTime`.
#[test]
fn a_linearizable_statement_reads_at_the_mark_of_a_leader_whose_clock_is_ahead_of_the_coordinators()
{
    let ahead = Hlc { physical: u64::from(u32::MAX) * 100, logical: 9 };
    let behind = Hlc { physical: 1, logical: 0 };
    let value = |ts| Ok(DataReply::Remote(RemoteReply::Value { ts, value: None }));
    let mut b = backend(vec![value(behind), value(ahead)], vec![]);
    assert!(b.cluster_mark() < ahead);
    let mark = b.linearizable_mark(&[vec![1], vec![2]]).unwrap();
    assert_eq!(mark, ahead, "the leader ahead gives the statement's mark");
    assert!(b.cluster_mark() >= ahead, "{:?}", b.cluster_mark());
    // A leader behind this node's clock leaves the clock's mark.
    let mut b = backend(vec![value(behind)], vec![]);
    let now = b.cluster_mark();
    assert!(b.linearizable_mark(&[vec![1]]).unwrap() >= now);
    // No leader answers within the request's time: the statement fails instead of reading at the clock.
    let mut b = backend(vec![], vec![]);
    assert!(b.linearizable_mark(&[vec![1]]).is_err());
}

/// A backend over one range `[1, 4)` with voters 1 and 3 (this node) led by `leader`, whose core answers `data`.
fn two_replicas(leader: u64, data: Vec<Result<DataReply, RangeError>>) -> ServerBackend {
    let h = cores(
        Arc::new(Mutex::new(data.into())),
        Arc::default(),
        Arc::new(Mutex::new(VecDeque::new())),
    );
    let voters = vec![(NodeId(1), ReplicaRole::Voter), (NodeId(3), ReplicaRole::Voter)];
    h.routes.publish(&[RangeDesc {
        replicas: voters,
        leader_hint: Some(NodeId(leader)),
        ..range(1, &[1], &[4])
    }]);
    ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300))
}

/// Lane R8: `linearizable` with `nearest` or `secondaryPreferred` is refused with `NotWritablePrimary` (10107) only
/// when the node the preference picks for the range is not its leader, as the reference refuses it only when it picks
/// a secondary; when it picks the leader, the read runs there.
#[test]
fn a_linearizable_read_is_refused_only_when_the_preference_picks_a_node_that_does_not_lead() {
    use teseladb_router::read_pref::{Mode, ReadPreference};
    let pref = |mode| Some(ReadPreference { mode, max_staleness_ms: None, tag_sets: Vec::new() });
    let row = (vec![2], vec![9]);
    for mode in [Mode::Nearest, Mode::SecondaryPreferred] {
        // This node (3), the nearest replica and a follower, is picked: refused.
        let mut b = two_replicas(1, vec![]);
        b.set_read_preference(pref(mode));
        b.set_linearizable_on_chosen(true);
        let e = b.scan(&[1], &[4], 10, ReadConcern::Linearizable).unwrap_err();
        assert_eq!(e.code.code, 10107, "{mode:?}: {e:?}");
        assert_eq!(e.errmsg, "cannot satisfy linearizable read concern on non-primary node");
        // Without the rule (another read concern), the same preference reads as before: no refusal of its own.
        let mut b = two_replicas(1, vec![]);
        b.set_read_preference(pref(mode));
        b.set_linearizable_on_chosen(false);
        assert!(b.scan(&[1], &[4], 10, ReadConcern::Local).is_err_and(|e| e.code.code != 10107));
    }
    // `nearest` picks this node, which leads the range: read on the leader.
    let rows = Ok(DataReply::Remote(RemoteReply::Rows(vec![row.clone()])));
    let mut b = two_replicas(3, vec![rows]);
    b.set_read_preference(pref(Mode::Nearest));
    b.set_linearizable_on_chosen(true);
    let got = b.scan(&[1], &[4], 10, ReadConcern::Linearizable).unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
}

/// The informative commands that read the routing table (`route_entries`: shards, chunks,
/// `getShardVersion`) see the whole cluster: on a node that is starting, whose table does not hold
/// every range yet, the read waits for it as a write waits for its key's range, and only at the
/// deadline answers the ranges' time-out instead of a part of the table.
#[test]
fn the_routing_table_is_read_once_it_holds_the_whole_key_space() {
    // The data space is `[01, 04)`: a node still filling its table holds `[1, 2)` alone.
    let h = cores(Arc::default(), Arc::default(), Arc::default());
    h.routes.publish(&[range(1, &[1], &[2])]);
    let routes = h.routes.clone();
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_secs(5));
    let filler = thread::spawn(move || {
        thread::sleep(Duration::from_millis(150));
        routes.publish(&[range(1, &[1], &[2]), range(2, &[2], &[4])]);
    });
    let entries = b.route_entries().unwrap();
    filler.join().unwrap();
    assert_eq!(entries.len(), 2, "{entries:?}");
    // A table that never fills: the ranges' time-out (NetworkTimeout) at the deadline.
    let h = cores(Arc::default(), Arc::default(), Arc::default());
    h.routes.publish(&[range(1, &[1], &[2])]);
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300));
    assert_eq!(b.route_entries().unwrap_err().code.code, 89);
}

/// What a transaction's backward read asks a range: its first key, its end and the documents
/// still missing, its direction and its mark.
type BackwardRead = (Vec<u8>, Option<(Vec<u8>, u32)>, bool, Option<Hlc>);

/// A backward scan through the backend (005 FR-027, H-003): range by range from the last one
/// down, each asked for its part from its last key down with what is still missing, the rows in
/// descending order and stopped at the limit; with a read preference other than `primary` each
/// part goes to the range's candidates, and a transaction's scan carries its mark and its view.
#[test]
fn a_backward_scan_reads_the_ranges_from_the_last_one_down() {
    use teseladb_range::push::TxnView;
    use teseladb_router::read_pref::{Mode, ReadPreference};
    let rows = |r: &[(&[u8], &[u8])]| {
        let r = r.iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect();
        Ok(DataReply::Remote(RemoteReply::Rows(r)))
    };
    let start = |answers: Vec<Result<DataReply, RangeError>>| {
        let seen: Arc<Mutex<Vec<RemoteReq>>> = Arc::default();
        let h = recording_core(seen.clone(), Arc::default(), Arc::new(Mutex::new(answers.into())));
        (ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300)), seen)
    };
    let high = rows(&[(&[3, 2], &[9]), (&[2, 1], &[8])]);
    let low = rows(&[(&[1, 7], &[7])]);
    let (mut b, seen) = start(vec![high.clone(), low]);
    let got = b.scan_back(&[1], &[3, 5], 10, ReadConcern::Local).unwrap();
    let want: Vec<(Vec<u8>, Vec<u8>)> =
        vec![(vec![3, 2], vec![9]), (vec![2, 1], vec![8]), (vec![1, 7], vec![7])];
    assert_eq!(got, want);
    let parts: Vec<(Vec<u8>, Vec<u8>, u32, bool)> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| match r {
            RemoteReq::Scan { start, end, limit, backward, .. } => {
                (start.clone(), end.clone(), *limit, *backward)
            }
            other => panic!("not a scan: {other:?}"),
        })
        .collect();
    assert_eq!(parts, vec![(vec![2], vec![3, 5], 10, true), (vec![1], vec![2], 8, true)]);
    // The limit is met in the last range: the first one is not asked.
    let (mut b, seen) = start(vec![high.clone()]);
    assert_eq!(b.scan_back(&[1], &[3, 5], 2, ReadConcern::Local).unwrap().len(), 2);
    assert_eq!(seen.lock().unwrap().len(), 1);
    // With `secondaryPreferred` each part goes to the range's candidates, still backward.
    let pref =
        ReadPreference { mode: Mode::SecondaryPreferred, max_staleness_ms: None, tag_sets: vec![] };
    let (mut b, seen) = start(vec![rows(&[])]);
    b.set_read_preference(Some(pref));
    assert_eq!(b.scan_back(&[2], &[3], 10, ReadConcern::Local), Ok(vec![]));
    assert!(matches!(
        seen.lock().unwrap().as_slice(),
        [RemoteReq::FollowerScan { backward: true, .. }]
    ));
    // A transaction's scan reads at its mark with its view, from the last range down.
    let at = Hlc { physical: 1_000, logical: 0 };
    let (mut b, seen) = start(vec![rows(&[(&[2, 1], &[8])]), rows(&[(&[1, 1], &[7])])]);
    let both = b.txn_scan_back(&[1], &[3], 10, at, &TxnView::default(), None).unwrap();
    assert_eq!(both, vec![(vec![2, 1], vec![8]), (vec![1, 1], vec![7])]);
    let reads: Vec<BackwardRead> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| match r {
            RemoteReq::ReadWith { key, scan, backward, at, .. } => {
                (key.clone(), scan.clone(), *backward, *at)
            }
            other => panic!("not a read: {other:?}"),
        })
        .collect();
    let want = vec![
        (vec![2], Some((vec![3], 10)), true, Some(at)),
        (vec![1], Some((vec![2], 9)), true, Some(at)),
    ];
    assert_eq!(reads, want);
    // An answer without rows is an internal error.
    let (mut b, _) = start(vec![written(&[1])]);
    assert_eq!(b.scan_back(&[1], &[3], 10, ReadConcern::Local).unwrap_err().code.code, 1);
}

/// The statements of a command of several (005 FR-036): the backend keeps the last entry of each
/// term of each range the writes answered with, and the barrier asks each range for them at the
/// command's write concern; a leader that changed is asked again, an entry in doubt fails the
/// command with `InterruptedDueToReplStateChange`, and a `w` above the replicas confirms them at
/// `w: "majority"` and reports `UnsatisfiableWriteConcern`.
#[test]
fn a_statement_barrier_asks_each_range_for_the_last_entry_of_each_term() {
    use teseladb_range::ack::EntryId;
    let at = |term, index| Some(EntryId { term, index });
    let wrote = |entry| {
        Ok(DataReply::Remote(RemoteReply::Written {
            ts: Hlc { physical: 1, logical: 0 },
            result: vec![1],
            entry,
        }))
    };
    let settled = || Ok(DataReply::Remote(RemoteReply::Settled));
    let start = |answers: Vec<Result<DataReply, RangeError>>| {
        let seen: Arc<Mutex<Vec<RemoteReq>>> = Arc::default();
        let h = recording_core(seen.clone(), Arc::default(), Arc::new(Mutex::new(answers.into())));
        (ServerBackend::new(h, 7).with_deadline(Duration::from_millis(300)), seen)
    };
    let write_at = |b: &mut ServerBackend, key: u8| {
        let w = WriteOp { keys: vec![vec![key, 1]], ..op(false) };
        b.write(w).unwrap();
    };
    let barriers = |seen: &Arc<Mutex<Vec<RemoteReq>>>| -> Vec<(Vec<EntryId>, WriteConcern)> {
        seen.lock()
            .unwrap()
            .iter()
            .filter_map(|r| match r {
                RemoteReq::Barrier { entries, wc } => Some((entries.clone(), *wc)),
                _ => None,
            })
            .collect()
    };
    let wc = WriteConcern { w: W::Majority, j: true };
    // Range 1 written in terms 2 and 3, range 2 once; a write answered from its record has no
    // entry. A barrier refused by a deposed leader is asked again.
    let answers = vec![
        wrote(at(2, 5)),
        wrote(at(2, 6)),
        wrote(at(3, 8)),
        wrote(None),
        wrote(at(4, 2)),
        settled(),
        Err(RangeError::NotLeader { hint: NodeId(0) }),
        settled(),
    ];
    let (mut b, seen) = start(answers);
    assert!(b.begin_statements());
    for key in [1, 1, 1, 1, 2] {
        write_at(&mut b, key);
    }
    assert_eq!(b.statement_barrier(wc), Ok(()));
    let range_1 = vec![EntryId { term: 2, index: 6 }, EntryId { term: 3, index: 8 }];
    let range_2 = vec![EntryId { term: 4, index: 2 }];
    let want = vec![(range_1, wc), (range_2.clone(), wc), (range_2, wc)];
    assert_eq!(barriers(&seen), want);
    // Without statements begun, a write keeps nothing and the barrier asks no range.
    let (mut b, seen) = start(vec![wrote(at(2, 9))]);
    write_at(&mut b, 1);
    assert_eq!(b.statement_barrier(wc), Ok(()));
    assert!(barriers(&seen).is_empty());
    // An entry the leader no longer holds: the command fails as after a change of leader.
    let (mut b, _) = start(vec![wrote(at(2, 9)), Err(RangeError::EntryLost)]);
    b.begin_statements();
    write_at(&mut b, 1);
    let e = b.statement_barrier(wc).unwrap_err();
    assert_eq!(e.code, teseladb_wire::error::INTERRUPTED_DUE_TO_REPL_STATE_CHANGE);
    // A `w` above the range's replicas: confirmed at `w: "majority"`, then reported.
    let five = WriteConcern { w: W::Nodes(5), j: false };
    let (mut b, seen) = start(vec![wrote(at(2, 9)), Err(RangeError::Unsatisfiable), settled()]);
    b.begin_statements();
    write_at(&mut b, 1);
    let e = b.statement_barrier(five).unwrap_err();
    assert_eq!(e.code.code, 100);
    let asked: Vec<WriteConcern> = barriers(&seen).into_iter().map(|(_, wc)| wc).collect();
    assert_eq!(asked, vec![five, wc]);
    // An answer of another kind, and no answer until the deadline.
    let (mut b, _) = start(vec![wrote(at(2, 9)), wrote(None)]);
    b.begin_statements();
    write_at(&mut b, 1);
    assert_eq!(b.statement_barrier(wc).unwrap_err().code.code, 1);
    let (mut b, _) = start(vec![wrote(at(2, 9))]);
    b.begin_statements();
    write_at(&mut b, 1);
    assert_eq!(b.statement_barrier(wc).unwrap_err().code.code, 89);
}

/// A change of the catalog whose wait for core 0 ends is a time limit, not a missing leader
/// (009 FR-006): on 14-11-2026 a `createIndexes` held back by the fence of the indexes answered
/// `NotWritablePrimary` and the driver dropped the node for 30 s of server selection.
#[test]
fn a_catalog_change_that_gets_no_answer_in_time_is_a_time_limit() {
    use teseladb_meta::indexes::IndexCommand;
    use teseladb_wire::error::{
        MAX_TIME_MS_EXPIRED, NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT, NOT_WRITABLE_PRIMARY,
    };
    let script: CatalogScript = Arc::default();
    let h = cores(Arc::default(), script.clone(), Arc::default());
    let mut b = ServerBackend::new(h, 7).with_deadline(Duration::from_millis(100));
    let ready = || IndexCommand::SetState { id: 1, state: IndexState::Ready };
    // Core 0 holds the change (the fence of the indexes has not passed it).
    let e = b.index_write(ready()).unwrap_err();
    assert_eq!(e.code.code, NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT.code, "{e:?}");
    // A read of the catalog with nothing published waits the same way.
    let e = b.indexes(1).unwrap_err();
    assert_eq!(e.code.code, NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT.code, "{e:?}");
    // Group 0 says it has no leader until the end of the wait.
    script.lock().unwrap().extend((0..1_000).map(|_| CatalogAnswer::Unavailable));
    let e = b.index_write(ready()).unwrap_err();
    assert_eq!(e.code.code, NOT_WRITABLE_PRIMARY.code, "{e:?}");
    script.lock().unwrap().clear();
    // The command's `maxTimeMS` ends first.
    let soon = b.now_micros() / 1000 + 30;
    b.set_deadline(Some(soon));
    let e = b.index_write(ready()).unwrap_err();
    assert_eq!(e.code.code, MAX_TIME_MS_EXPIRED.code, "{e:?}");
}
