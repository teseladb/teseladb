//! 025 T103 (FR-024, FR-025, FR-038, FR-044): the node that receives a fragment checks it against its catalogue and
//! authorizes the user with its own authorization state, also after a revocation; it runs it into the exchange,
//! telling the coordinator its pieces first and its end last; it ends it when the statement's deadline passes or when
//! liveness holds the coordinator's node dead; `SqlEnd` ends it; and a `killOp` or the deadline on the coordinator
//! send `SqlEnd` to every node with a fragment of the statement. T102 (FR-045): a fragment hands its pieces to the
//! node's common queue, at most [`MOST_PIECES_AWAY`] at once, and passes on what each gives in the order of its
//! pieces, whatever order they end in; a piece that fails away ends the fragment with its code; a queue that takes no
//! piece leaves the fragment reading them where it runs.
#![cfg(target_os = "linux")]

mod sql_frag_host;

use std::cell::RefCell;
use std::rc::Rc;

use sql_frag_host::*;
use teseladb_io::peer::{SqlBatch, SqlBatchBody, SqlEndReason, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_server::sql_fragments::FragmentSpill;
use teseladb_server::sql_fragments::{
    Coordination, FragmentRun, MOST_PIECES_AWAY, Outcome, PieceOut, Progress, Verdict, end_frame,
    next_tick, read_mark,
};
use teseladb_sqlexec::counters::RemoteCounters;
use teseladb_sqlexec::driver::MemorySpillStore;
use teseladb_sqlexec::error::{CodedError, code_of};
use teseladb_sqlexec::fragment::OutKind;
use teseladb_sqlexec::fragment_mark::fragment_read_mark;
use teseladb_sqlexec::operator::{IoRequest, IoResult};
use teseladb_types::{Bytes, NodeId};

fn open(host: &mut Host, kind: OutKind, partitions: u32) -> FragmentRun {
    FragmentRun::open(COORDINATOR, frame(&spec(kind, partitions), 0), host).expect("opened")
}

#[test]
fn a_fragment_gives_every_row_of_its_range_once_telling_its_pieces_first_and_its_end_last() {
    let mut host = Host::new(10_000, 1_000);
    let mut fragment = open(&mut host, OutKind::Hash, 3);
    assert_eq!(fragment.pieces().len(), 10);
    let mut exchange = Exchange::new(3, 1);
    exchange.open(&mut fragment);
    let progress = run(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert_eq!(exchange.numbers(), (0..10_000).collect::<Vec<_>>());
    let first = exchange.to_coordinator.first().expect("a first frame");
    let SqlFrame::Batch(SqlBatch { body: SqlBatchBody::Pieces(pieces), sender: 0, .. }) = first
    else {
        panic!("the pieces first: {first:?}")
    };
    assert_eq!(pieces.len(), 10);
    let last = exchange.to_coordinator.last().expect("a last frame");
    assert!(
        matches!(last, SqlFrame::End { fragment: Some(0), reason: SqlEndReason::Done, .. }),
        "{last:?}"
    );
    for receiver in &exchange.receivers {
        assert!(receiver.is_finished());
    }
}

/// A fragment of `spec(kind, partitions)` of an `EXPLAIN ANALYZE`: its specification tells it to count.
fn open_analyzed(host: &mut Host, kind: OutKind, partitions: u32) -> FragmentRun {
    let mut analyzed = spec(kind, partitions);
    analyzed.statement.analyze = true;
    FragmentRun::open(COORDINATOR, frame(&analyzed, 0), host).expect("opened")
}

/// The counters of the `SqlEnd` a fragment ended well with, last of what it sent its coordinator.
fn end_counters(exchange: &Exchange) -> &Bytes {
    let last = exchange.to_coordinator.last().expect("a last frame");
    let SqlFrame::End { reason: SqlEndReason::Done, counters, .. } = last else {
        panic!("its end last: {last:?}")
    };
    counters
}

/// FR-039: the `SqlEnd` of a fragment of an `EXPLAIN ANALYZE` that ends well carries what its operators did over
/// every piece, by their number; that of any other statement carries none, and its fragment counted nothing.
#[test]
fn only_a_fragment_of_an_explain_analyze_tells_its_coordinator_what_its_operators_did() {
    let mut host = Host::new(10_000, 1_000);
    let mut fragment = open(&mut host, OutKind::Gather, 1);
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    let progress = run(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert!(end_counters(&exchange).is_empty(), "a plain statement's end carries no counters");
    assert!(fragment.counters().operators.is_empty(), "and its fragment counted nothing");

    let mut host = Host::new(10_000, 1_000);
    let mut fragment = open_analyzed(&mut host, OutKind::Gather, 1);
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    let progress = run(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    let counters =
        RemoteCounters::decode(end_counters(&exchange)).expect("counters of this version");
    assert_eq!(&counters, fragment.counters());
    let reader = counters.operators.first().expect("the reader counted");
    assert_eq!(reader.rows, 10_000, "every row of the ten pieces");
    assert!(reader.batches >= 10, "{reader:?}");
    assert!(counters.operators.iter().all(|op| op.steps > 0), "{counters:?}");
    // What its top operator gave is what it sent.
    let top = counters.operators.last().expect("a top operator");
    assert_eq!(top.rows, exchange.numbers().len() as u64);
}

#[test]
fn a_fragment_cuts_and_reads_its_range_at_the_mark_the_fragment_mark_seam_gives() {
    for fragment in [0, 1, 5] {
        let mut host = Host::new(1_000, 100);
        let opened = frame(&spec(OutKind::Gather, 1), fragment);
        let want = fragment_read_mark(MARK, fragment as usize, next_tick);
        assert_eq!(read_mark(&opened), want);
        let mut reader = FragmentRun::open(COORDINATOR, opened, &mut host).expect("opened");
        let mut exchange = Exchange::new(1, fragment + 1);
        exchange.open(&mut reader);
        let progress = run(&mut reader, &mut host, &mut exchange, 100_000);
        assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
        let marks = host.marks.borrow();
        assert_eq!(marks.len(), 11, "the cut and ten pieces: {marks:?}");
        assert!(marks.iter().all(|mark| *mark == want), "fragment {fragment}: {marks:?}");
        if fragment != 0 {
            assert_eq!(want, MARK, "only the first fragment can move, and only in the variant");
        }
    }
    assert_eq!(next_tick(MARK), Hlc { physical: MARK.physical, logical: MARK.logical + 1 });
    let last = Hlc { physical: 7, logical: u32::MAX };
    assert_eq!(next_tick(last), Hlc { physical: 8, logical: 0 });
}

/// What a fragment did with the store the node gave it.
#[derive(Debug, Default)]
struct StoreLog {
    requests: usize,
    clears: usize,
}

/// A store in memory that tells what reached it.
#[derive(Debug)]
struct LoggedStore {
    inner: MemorySpillStore,
    log: Rc<RefCell<StoreLog>>,
}

impl FragmentSpill for LoggedStore {
    fn execute(&mut self, request: IoRequest) -> IoResult {
        self.log.borrow_mut().requests += 1;
        self.inner.execute(request)
    }

    fn clear(&mut self) {
        self.log.borrow_mut().clears += 1;
    }
}

#[test]
fn a_fragment_spills_to_the_store_the_node_gives_it_and_clears_it_when_it_ends() {
    // 025 FR-035: a leaf fragment on a remote node spills to the shard's disk store, which the node hands in with
    // `with_spill`; every request of its operators reaches it and the store is cleared at the end.
    let mut host = Host::new(1_000, 100);
    host.spill = true;
    let log = Rc::new(RefCell::new(StoreLog::default()));
    let store = LoggedStore { inner: MemorySpillStore::default(), log: Rc::clone(&log) };
    let mut fragment = open(&mut host, OutKind::Hash, 2).with_spill(Box::new(store));
    let mut exchange = Exchange::new(2, 1);
    exchange.open(&mut fragment);
    let progress = run(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert_eq!(
        exchange.numbers(),
        (0..1_000).collect::<Vec<_>>(),
        "every row once, through the spill"
    );
    // Ten pieces of one batch of 100 rows each: a write and a read per batch.
    assert_eq!(log.borrow().requests, 20);
    assert!(log.borrow().clears >= 1, "the store is cleared when the fragment ends");
    drop(fragment);
    assert!(log.borrow().clears >= 2, "and again, finding nothing, when the node lets it go");
}

/// 025 FR-086: the steps of a fragment and what its operators spill count in the node's metrics
/// (`teseladb_sql_step_micros`, `teseladb_sql_spill_bytes_total`) as a statement's own do.
#[test]
fn a_fragment_s_steps_and_spills_count_in_the_node_s_metrics() {
    use teseladb_server::sql::metrics::{shard_steps, spilled_by_operator};
    let spilled = || spilled_by_operator().values().sum::<u64>();
    let mut host = Host::new(1_000, 100);
    host.spill = true;
    let (steps, bytes) = (shard_steps().steps, spilled());
    let mut fragment = open(&mut host, OutKind::Hash, 2).with_spill(Box::new(LoggedStore {
        inner: MemorySpillStore::default(),
        log: Rc::default(),
    }));
    let mut exchange = Exchange::new(2, 1);
    exchange.open(&mut fragment);
    let progress = run(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert!(shard_steps().steps > steps, "the fragment's steps were not counted");
    assert!(spilled() > bytes, "what the fragment spilled was not counted");
}

#[test]
fn a_fragment_without_credit_reads_no_piece() {
    let mut host = Host::new(1_000, 100);
    let mut fragment = open(&mut host, OutKind::Gather, 1);
    let mut out = Vec::new();
    for _ in 0..10 {
        assert_eq!(fragment.step(&mut host, &env(), 1_000, &mut out), Progress::Waiting);
    }
    assert!(host.planned.borrow().is_empty(), "no piece was planned");
    assert_eq!(out.len(), 1, "only the pieces went: {out:?}");
}

#[test]
fn a_fragment_of_a_table_the_node_does_not_know_or_of_another_schema_version_is_refused() {
    let mut host = Host::new(100, 10);
    let mut other = spec(OutKind::Gather, 1);
    other.scan.collection = "missing".into();
    let error = FragmentRun::open(COORDINATOR, frame(&other, 0), &mut host).expect_err("refused");
    assert_eq!(code_of(&error), Some(26));
    host.schema_version = SCHEMA_VERSION + 1;
    let error = FragmentRun::open(COORDINATOR, frame(&spec(OutKind::Gather, 1), 0), &mut host)
        .expect_err("refused");
    assert_eq!(code_of(&error), Some(115));
    let SqlFrame::End { fragment: Some(0), reason: SqlEndReason::Error { code: 115, .. }, .. } =
        end_frame(STATEMENT, 0, &error)
    else {
        panic!("the coordinator hears the error")
    };
}

#[test]
fn the_node_authorizes_the_user_with_its_own_state_also_after_a_revocation() {
    let mut host = Host::new(100, 10);
    let mut stranger = frame(&spec(OutKind::Gather, 1), 0);
    stranger.user = "eve".into();
    let error = FragmentRun::open(COORDINATOR, stranger, &mut host).expect_err("refused");
    assert_eq!(code_of(&error), Some(13));
    FragmentRun::open(COORDINATOR, frame(&spec(OutKind::Gather, 1), 0), &mut host)
        .expect("ana may read");
    // The coordinator's node still thinks ana may read; this node revoked it.
    host.readers.clear();
    let error = FragmentRun::open(COORDINATOR, frame(&spec(OutKind::Gather, 1), 1), &mut host)
        .expect_err("refused after the revocation");
    assert_eq!(code_of(&error), Some(13));
}

#[test]
fn bytes_that_are_not_a_specification_are_refused_without_a_fault() {
    let mut host = Host::new(100, 10);
    let mut bad = frame(&spec(OutKind::Gather, 1), 0);
    bad.spec = Bytes::copy_from_slice(&[9, 0, 0, 0, 1, 2, 3, 4, 5]);
    FragmentRun::open(COORDINATOR, bad, &mut host).expect_err("refused");
}

#[test]
fn a_fragment_frame_without_a_destination_is_refused_instead_of_faulting_the_node() {
    // Before, the fragment opened and its first batch indexed the empty list of destinations: a panic on the node.
    let mut host = Host::new(1_000, 100);
    for kind in [OutKind::Gather, OutKind::Hash, OutKind::Broadcast] {
        let mut lost = frame(&spec(kind, 2), 0);
        lost.outputs.clear();
        let error = FragmentRun::open(COORDINATOR, lost, &mut host).expect_err("refused");
        assert_eq!(code_of(&error), Some(teseladb_sqlexec::error::INTERNAL_ERROR), "{error}");
    }
}

#[test]
fn a_fragment_frame_of_an_attempt_the_coordinator_never_runs_is_refused() {
    let mut host = Host::new(1_000, 100);
    for attempt in [0, teseladb_server::sql_fragments::MAX_ATTEMPTS + 1, u8::MAX] {
        let mut wrong = frame(&spec(OutKind::Gather, 1), 0);
        wrong.attempt = attempt;
        FragmentRun::open(COORDINATOR, wrong, &mut host).expect_err("refused");
    }
}

#[test]
fn a_retry_whose_pieces_leave_the_span_of_its_specification_is_refused() {
    let mut host = Host::new(1_000, 100);
    let mut narrow = spec(OutKind::Gather, 1);
    narrow.scan.start = key(100);
    narrow.scan.end = key(200);
    let inside = teseladb_io::peer::KeySpan { start: key(100), end: key(150) };
    let mut retry = frame(&narrow, 0);
    retry.attempt = 2;
    retry.pieces = vec![inside.clone()];
    FragmentRun::open(COORDINATOR, retry, &mut host).expect("a piece inside its span");
    for outside in [
        teseladb_io::peer::KeySpan { start: key(50), end: key(150) },
        teseladb_io::peer::KeySpan { start: key(150), end: key(250) },
        teseladb_io::peer::KeySpan { start: key(150), end: Vec::new() },
        teseladb_io::peer::KeySpan { start: key(180), end: key(120) },
        // Keys of another collection, which the user was not authorized on.
        teseladb_io::peer::KeySpan { start: vec![0xff; 9], end: vec![0xff; 10] },
    ] {
        let mut retry = frame(&narrow, 0);
        retry.attempt = 2;
        retry.pieces = vec![inside.clone(), outside.clone()];
        let error = FragmentRun::open(COORDINATOR, retry, &mut host).expect_err("refused");
        assert_eq!(code_of(&error), Some(teseladb_sqlexec::error::INTERNAL_ERROR), "{outside:?}");
    }
}

#[test]
fn a_span_lies_within_another_when_both_its_ends_do_and_an_empty_end_is_the_end_of_the_keys() {
    use teseladb_server::sql_fragments::span_within;
    assert!(span_within(b"b", b"c", b"a", b"d"));
    assert!(span_within(b"a", b"d", b"a", b"d"));
    assert!(span_within(b"b", b"", b"a", b""));
    assert!(span_within(b"b", b"z", b"a", b""));
    assert!(!span_within(b"b", b"", b"a", b"d"));
    assert!(!span_within(b"0", b"c", b"a", b"d"));
    assert!(!span_within(b"b", b"e", b"a", b"d"));
    assert!(!span_within(b"c", b"b", b"a", b"d"));
}

#[test]
fn a_fragment_ends_when_the_deadline_of_its_statement_passes() {
    let mut host = Host::new(10_000, 100);
    let mut fragment = open(&mut host, OutKind::Gather, 1);
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    assert_eq!(run(&mut fragment, &mut host, &mut exchange, 20), None);
    host.now_ms = 60_000;
    let progress = run(&mut fragment, &mut host, &mut exchange, 1);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Failed(50))));
    let last = exchange.to_coordinator.last().expect("its end");
    assert!(
        matches!(last, SqlFrame::End { reason: SqlEndReason::Error { code: 50, .. }, .. }),
        "{last:?}"
    );
}

#[test]
fn a_fragment_ends_when_liveness_holds_its_coordinator_dead() {
    let mut host = Host::new(10_000, 100);
    let mut fragment = open(&mut host, OutKind::Gather, 1);
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    assert_eq!(run(&mut fragment, &mut host, &mut exchange, 20), None);
    let sent = exchange.to_coordinator.len();
    host.dead.insert(COORDINATOR);
    let progress = run(&mut fragment, &mut host, &mut exchange, 1);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Cancelled)));
    assert_eq!(exchange.to_coordinator.len(), sent, "nothing goes to a dead node");
}

#[test]
fn sql_end_ends_a_fragment() {
    let mut host = Host::new(10_000, 100);
    let mut fragment = open(&mut host, OutKind::Gather, 1);
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    assert_eq!(run(&mut fragment, &mut host, &mut exchange, 5), None);
    let end = SqlFrame::End {
        statement: STATEMENT,
        fragment: None,
        reason: SqlEndReason::Cancelled,
        counters: Bytes::default(),
    };
    fragment.on_frame(&end).expect("taken");
    assert_eq!(
        run(&mut fragment, &mut host, &mut exchange, 1),
        Some(Progress::Ended(Outcome::Cancelled))
    );
}

#[test]
fn kill_op_or_the_deadline_on_the_coordinator_end_every_fragment_with_sql_end() {
    let mut coordination = Coordination::new(STATEMENT);
    let gather = spec(OutKind::Gather, 1);
    let (to, opened) = coordination.open(NodeId(2), frame(&gather, 0));
    assert_eq!(to, NodeId(2));
    assert!(matches!(opened, SqlFrame::Fragment(_)));
    coordination.open(NodeId(3), frame(&gather, 1));
    coordination.open(NodeId(3), frame(&gather, 2));
    coordination.inner_stage_on(NodeId(4));
    let ends = coordination.kill(SqlEndReason::Cancelled);
    let nodes: Vec<NodeId> = ends.iter().map(|(node, _)| *node).collect();
    assert_eq!(nodes, vec![NodeId(2), NodeId(3), NodeId(4)], "one SqlEnd per node");
    for (_, end) in &ends {
        assert!(matches!(
            end,
            SqlFrame::End { fragment: None, reason: SqlEndReason::Cancelled, .. }
        ));
    }
    let Verdict::Failed(error) = coordination.verdict() else { panic!("killed") };
    assert_eq!(error.code, 11601);

    let mut late = Coordination::new(STATEMENT);
    late.open(NodeId(2), frame(&gather, 0));
    let reason = SqlEndReason::Error { code: 50, message: "operation exceeded time limit".into() };
    let ends = late.kill(reason);
    assert_eq!(ends.len(), 1);
    let Verdict::Failed(error) = late.verdict() else { panic!("expired") };
    assert_eq!(error.code, 50);
}

#[test]
fn the_end_of_a_statement_reaches_every_node_it_sent_a_fragment_to_also_once_they_ended() {
    // A node forgets a statement only at its `SqlEnd`; one left out keeps, for an endpoint that never comes back, the
    // frames that reach it after its fragments ended: the credit given back for their last chunks.
    let mut coordination = Coordination::new(STATEMENT);
    let gather = spec(OutKind::Gather, 1);
    coordination.open(NodeId(2), frame(&gather, 0));
    coordination.open(NodeId(3), frame(&gather, 1));
    let ended = |fragment, reason| SqlFrame::End {
        statement: STATEMENT,
        fragment: Some(fragment),
        reason,
        counters: Bytes::default(),
    };
    coordination.on_frame(NodeId(2), &ended(0, SqlEndReason::Done), &|_| None);
    // Fragment 1 fails with a retryable error on node 3 and runs again on node 5, where it ends.
    let failed = SqlEndReason::Error { code: 11602, message: "stepped down".into() };
    let retry = coordination.on_frame(NodeId(3), &ended(1, failed), &|_| Some(NodeId(5)));
    assert!(retry.iter().any(|(to, f)| *to == NodeId(5) && matches!(f, SqlFrame::Fragment(_))));
    coordination.on_frame(NodeId(5), &ended(1, SqlEndReason::Done), &|_| None);
    assert_eq!(coordination.verdict(), Verdict::Done);
    let ends = coordination.kill(SqlEndReason::Done);
    let nodes: Vec<NodeId> = ends.iter().map(|(node, _)| *node).collect();
    assert_eq!(nodes, vec![NodeId(2), NodeId(3), NodeId(5)], "one SqlEnd per node reached");
    assert!(ends.iter().all(|(_, end)| matches!(end, SqlFrame::End { fragment: None, .. })));
}

#[test]
fn the_coordinator_is_done_once_every_leaf_fragment_ended() {
    let mut coordination = Coordination::new(STATEMENT);
    let gather = spec(OutKind::Gather, 1);
    coordination.open(NodeId(2), frame(&gather, 0));
    coordination.open(NodeId(3), frame(&gather, 1));
    let done = |fragment| SqlFrame::End {
        statement: STATEMENT,
        fragment: Some(fragment),
        reason: SqlEndReason::Done,
        counters: Bytes::default(),
    };
    let leader = |_| None;
    coordination.on_frame(NodeId(2), &done(0), &leader);
    assert_eq!(coordination.verdict(), Verdict::Running);
    // The end of fragment 1 from a node that does not run it does not count.
    coordination.on_frame(NodeId(2), &done(1), &leader);
    assert_eq!(coordination.verdict(), Verdict::Running);
    coordination.on_frame(NodeId(3), &done(1), &leader);
    assert_eq!(coordination.verdict(), Verdict::Done);
}

fn ended(fragment: u32, reason: SqlEndReason) -> SqlFrame {
    SqlFrame::End {
        statement: STATEMENT,
        fragment: Some(fragment),
        reason,
        counters: Bytes::default(),
    }
}

#[test]
fn a_fragment_whose_range_dropped_the_statements_mark_ends_it_with_snapshot_too_old() {
    // FR-023: the GC threshold passed the mark on the range; another attempt would not find it either.
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open(NodeId(2), frame(&spec(OutKind::Gather, 1), 0));
    let gone = SqlEndReason::Error { code: 239, message: "older than the history".into() };
    let out = coordination.on_frame(NodeId(2), &ended(0, gone), &|_| Some(NodeId(3)));
    assert!(out.is_empty(), "no retry: {out:?}");
    let Verdict::Failed(error) = coordination.verdict() else { panic!("failed") };
    assert_eq!((error.code, error.name), (239, "SnapshotTooOld"));
}

#[test]
fn the_coordinator_takes_the_pieces_and_the_ends_of_a_fragment_only_from_the_node_that_runs_it() {
    let mut coordination = Coordination::new(STATEMENT);
    let leader = |_| None;
    coordination.open(NodeId(2), frame(&spec(OutKind::Gather, 1), 0));
    coordination.open_stage(NodeId(3), frame(&spec(OutKind::Gather, 1), 1));
    // Before, any node could tell the pieces of fragment 0, which its next attempt reads, or end partition 1.
    let forged = SqlFrame::Batch(SqlBatch {
        statement: STATEMENT,
        exchange: EXCHANGE,
        sender: 0,
        partition: 0,
        attempt: 1,
        piece: 0,
        seq: 0,
        last_of_piece: false,
        last_of_sender: false,
        body: SqlBatchBody::Pieces(vec![(0, teseladb_io::peer::KeySpan::default())]),
    });
    coordination.on_frame(NodeId(9), &forged, &leader);
    let full = SqlEndReason::Error { code: 146, message: "forged".into() };
    coordination.on_frame(NodeId(9), &ended(1, full), &leader);
    coordination.on_frame(NodeId(9), &ended(1, SqlEndReason::Done), &leader);
    assert_eq!(coordination.verdict(), Verdict::Running);
    // The retry carries no forged piece: it cuts its range again.
    let retry = coordination.leader_moved(0, NodeId(4));
    let reopened = retry
        .iter()
        .find_map(|(_, frame)| match frame {
            SqlFrame::Fragment(f) => Some(f.clone()),
            _ => None,
        })
        .expect("a retry");
    assert!(reopened.pieces.is_empty(), "{:?}", reopened.pieces);
    coordination.on_frame(NodeId(4), &ended(0, SqlEndReason::Done), &leader);
    coordination.on_frame(NodeId(3), &ended(1, SqlEndReason::Done), &leader);
    assert_eq!(coordination.verdict(), Verdict::Done);
}

#[test]
fn the_partitions_of_a_keyed_stage_count_until_they_end_and_an_error_of_one_ends_the_statement() {
    // T225: a partition is not retried; the statement is done once its leaves and its partitions ended.
    let mut coordination = Coordination::new(STATEMENT);
    let leader = |_| None;
    coordination.open(NodeId(2), frame(&spec(OutKind::Hash, 2), 0));
    coordination.open_stage(NodeId(2), frame(&spec(OutKind::Gather, 1), 1));
    coordination.open_stage(NodeId(3), frame(&spec(OutKind::Gather, 1), 2));
    coordination.on_frame(NodeId(2), &ended(0, SqlEndReason::Done), &leader);
    coordination.on_frame(NodeId(2), &ended(1, SqlEndReason::Done), &leader);
    assert_eq!(coordination.verdict(), Verdict::Running);
    coordination.on_frame(NodeId(3), &ended(2, SqlEndReason::Done), &leader);
    assert_eq!(coordination.verdict(), Verdict::Done);
    // A partition's error fails the statement; its node's fall too.
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open_stage(NodeId(3), frame(&spec(OutKind::Gather, 1), 0));
    let full = SqlEndReason::Error { code: 146, message: "over the memory limit".into() };
    coordination.on_frame(NodeId(3), &ended(0, full), &leader);
    let Verdict::Failed(error) = coordination.verdict() else { panic!("failed") };
    assert_eq!(error.code, 146);
    let mut coordination = Coordination::new(STATEMENT);
    coordination.open_stage(NodeId(3), frame(&spec(OutKind::Gather, 1), 0));
    assert!(coordination.node_down(NodeId(3), &leader).is_empty());
    let Verdict::Failed(error) = coordination.verdict() else { panic!("failed") };
    assert!(error.retryable);
}

/// Steps `run` until it ends, or `steps` steps, carrying its frames; the pieces in the node's queue are read away
/// in batches of what waits, the last queued first, and what each gives reaches the fragment.
fn run_with_queue(
    run: &mut FragmentRun,
    host: &mut Host,
    exchange: &mut Exchange,
    steps: usize,
) -> Option<Progress> {
    let env = env();
    let mut most_away = 0;
    for _ in 0..steps {
        let mut out = Vec::new();
        let progress = run.step(host, &env, 1_000, &mut out);
        exchange.carry(run, out).expect("carried");
        if let Progress::Ended(_) = progress {
            assert!(most_away <= MOST_PIECES_AWAY, "{most_away} pieces away at once");
            return Some(progress);
        }
        let queued = host.take_queued();
        most_away = most_away.max(queued.len());
        for piece in queued.iter().rev() {
            for out in host.read_away(piece) {
                run.on_piece(out);
            }
        }
    }
    None
}

#[test]
fn pieces_read_away_in_any_order_give_every_row_once_and_end_their_fragment() {
    for (kind, partitions) in [(OutKind::Hash, 3), (OutKind::Gather, 1), (OutKind::Broadcast, 2)] {
        let mut host = Host::new(10_000, 1_000).with_queue(usize::MAX);
        let mut fragment = open(&mut host, kind.clone(), partitions);
        let mut exchange = Exchange::new(partitions as usize, 1);
        exchange.open(&mut fragment);
        let progress = run_with_queue(&mut fragment, &mut host, &mut exchange, 100_000);
        assert_eq!(progress, Some(Progress::Ended(Outcome::Done)), "{kind:?}");
        let copies = if kind == OutKind::Broadcast { partitions as usize } else { 1 };
        let want: Vec<i64> = (0..10_000).flat_map(|n| std::iter::repeat_n(n, copies)).collect();
        assert_eq!(exchange.numbers(), want, "{kind:?}");
        for receiver in &exchange.receivers {
            assert!(receiver.is_finished());
        }
        // Every piece was read away: ten plans, each at the fragment's mark, after the cut.
        assert_eq!(host.marks.borrow().len(), 11);
    }
}

/// FR-039: what the pieces of a fragment of an `EXPLAIN ANALYZE` read away count reaches its fragment's counters.
#[test]
fn what_pieces_read_away_count_reaches_their_fragments_counters() {
    let mut host = Host::new(10_000, 1_000).with_queue(usize::MAX);
    let mut fragment = open_analyzed(&mut host, OutKind::Gather, 1);
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    let progress = run_with_queue(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert_eq!(host.marks.borrow().len(), 11, "every piece was read away");
    let counters = RemoteCounters::decode(end_counters(&exchange)).expect("counters");
    let reader = counters.operators.first().copied().unwrap_or_default();
    assert_eq!(reader.rows, 10_000);
    assert!(counters.operators.iter().all(|op| op.steps > 0), "{counters:?}");
}

#[test]
fn a_fragment_keeps_at_most_two_pieces_away_and_reads_none_where_it_runs_meanwhile() {
    let mut host = Host::new(10_000, 1_000).with_queue(usize::MAX);
    let mut fragment = open(&mut host, OutKind::Gather, 1);
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    let env = env();
    let mut progress = Progress::Working;
    for _ in 0..50 {
        let mut out = Vec::new();
        progress = fragment.step(&mut host, &env, 1_000, &mut out);
        exchange.carry(&mut fragment, out).expect("carried");
    }
    assert_eq!(progress, Progress::Waiting, "it waits for its pieces");
    let queued = host.take_queued();
    assert_eq!(queued.len(), MOST_PIECES_AWAY);
    let numbers: Vec<u32> = queued.iter().map(|piece| piece.number).collect();
    assert_eq!(numbers, (0..MOST_PIECES_AWAY as u32).collect::<Vec<_>>());
    assert!(
        queued
            .iter()
            .all(|piece| piece.mark == MARK
                && piece.span == fragment.pieces()[piece.number as usize])
    );
    assert_eq!(host.marks.borrow().len(), 1, "only the cut: no piece was planned where it runs");
    // The second piece ends first: nothing of it reaches the exchange before the first ends.
    for out in host.read_away(&queued[1]) {
        fragment.on_piece(out);
    }
    let mut out = Vec::new();
    fragment.step(&mut host, &env, 1_000, &mut out);
    exchange.carry(&mut fragment, out).expect("carried");
    assert!(exchange.numbers().is_empty(), "the second piece waits for the first");
    for out in host.read_away(&queued[0]) {
        fragment.on_piece(out);
    }
    let progress = run_with_queue(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert_eq!(exchange.numbers(), (0..10_000).collect::<Vec<_>>());
}

#[test]
fn a_piece_that_fails_away_ends_its_fragment_with_its_code() {
    let mut host = Host::new(10_000, 1_000).with_queue(usize::MAX);
    let mut fragment = open(&mut host, OutKind::Gather, 1);
    let exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    let env = env();
    let mut out = Vec::new();
    fragment.step(&mut host, &env, 1_000, &mut out);
    fragment.step(&mut host, &env, 1_000, &mut out);
    let queued = host.take_queued();
    assert!(!queued.is_empty());
    let moved = CodedError {
        code: 13_435,
        name: "NotPrimaryNoSecondaryOk",
        message: "the range's leader moved".into(),
        retryable: false,
    };
    fragment.on_piece(PieceOut::Failed { piece: queued[0].number, error: moved });
    let progress = fragment.step(&mut host, &env, 1_000, &mut out);
    assert_eq!(progress, Progress::Ended(Outcome::Failed(13_435)));
    let (to, last) = out.last().expect("its end");
    assert_eq!(*to, COORDINATOR);
    assert!(
        matches!(last, SqlFrame::End { reason: SqlEndReason::Error { code: 13_435, .. }, .. }),
        "{last:?}"
    );
    // What the other piece still gives is dropped: the fragment ended.
    for out in host.read_away(&queued[queued.len() - 1]) {
        fragment.on_piece(out);
    }
    assert_eq!(fragment.step(&mut host, &env, 1_000, &mut Vec::new()), progress);
}

#[test]
fn a_fragment_reads_its_pieces_where_it_runs_when_the_node_queue_takes_none() {
    let mut host = Host::new(10_000, 1_000).with_queue(0);
    let mut fragment = open(&mut host, OutKind::Hash, 3);
    let mut exchange = Exchange::new(3, 1);
    exchange.open(&mut fragment);
    let progress = run_with_queue(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert_eq!(exchange.numbers(), (0..10_000).collect::<Vec<_>>());
    assert!(host.take_queued().is_empty());
}

#[test]
fn a_queue_that_takes_some_pieces_and_then_none_still_gives_every_row_once() {
    // The first three pieces go away; the queue then takes none, and the rest are read where the fragment runs once
    // nothing is away.
    let mut host = Host::new(10_000, 1_000).with_queue(3);
    let mut fragment = open(&mut host, OutKind::Hash, 2);
    let mut exchange = Exchange::new(2, 1);
    exchange.open(&mut fragment);
    let progress = run_with_queue(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    assert_eq!(exchange.numbers(), (0..10_000).collect::<Vec<_>>());
}
