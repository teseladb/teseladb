//! Transactions on the host of a range (008 T005, FR-002 to FR-005): `PutIntents` with its
//! conflicts, `EndTxn` and `PushTxn` over the record, and `ResolveIntents`, each taking its
//! latches, reading the newest versions and answering once applied. One replica that leads on
//! its own, driven as an embedder would.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_lsm::ViewCache;
use teseladb_multiraft::StateMachine;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::host::Reply;
use teseladb_range::host::{RangeError, TxnOp, TxnReq, WriteReq};
use teseladb_range::intents::{
    IntentOp, IntentOwner, Push, RecordOp, TxnId, TxnRecord, TxnStatus, record_key,
};
use teseladb_range::read::ReadConcern;
use teseladb_range::view::Part;
use teseladb_types::GroupId;
use txn_node::*;

#[test]
fn put_intents_conflict_with_newer_versions_and_other_transactions() {
    let mut n = Node::new();
    let written = n.write(A, b"v1");
    // A version newer than the read mark: WriteConflict.
    let before = Hlc { physical: written.physical - 1, logical: 0 };
    assert_eq!(n.txn(intents(T1, before, &[(A, put(b"x"))])), Err(RangeError::WriteConflict));
    // A deletion newer than the read mark too.
    let deleted = n.delete(A);
    assert_eq!(n.txn(intents(T1, written, &[(A, put(b"x"))])), Err(RangeError::WriteConflict));
    // At or above the newest version: the intents go in, above the read cache.
    let at = intents_mark(n.txn(intents(T1, deleted, &[(A, put(b"x")), (B, IntentOp::Delete)])));
    assert!(at > deleted);
    // Another transaction gets the owner of the intent, whatever its read mark.
    let owner = IntentOwner { txn: T1, record_key: record_key(T1), key: B.to_vec(), ts: at };
    let r = n.txn(intents(T2, far(), &[(B, put(b"y"))]));
    assert_eq!(r, Err(RangeError::IntentConflict(owner)));
    // The transaction writes its own key again.
    let again = intents_mark(n.txn(intents(T1, deleted, &[(A, put(b"x2"))])));
    assert!(again > at);
}

/// Intents answered once they are in the leader's log (FR-021, D-160) are no versions a read
/// sees, and their transaction commits after it checked that they are applied: a scan outside
/// the core does not wait for them (005 FR-031). Once applied, the intent itself sends the scan
/// of its key to the core.
#[test]
fn intents_answered_in_the_log_do_not_hold_back_a_scan_outside_the_core() {
    let mut n = Node::new();
    let base = n.write(A, b"v1");
    let w1 = WriteConcern { w: W::Nodes(1), j: false };
    let (now, wall) = (n.now, n.wall());
    let op = intents(T1, base, &[(B, put(b"x"))]);
    let id = n.host.txn(&mut n.core, TxnReq { g: G, op, wc: w1 }, now, wall);
    n.host.poll(&mut n.core, now, wall);
    let answered = n.host.take_replies();
    assert!(answered.iter().any(|(r, a)| *r == id && a.is_ok()), "in the log: {answered:?}");
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    assert!(view.holds(&view.begin()), "no scan has to see an intent");
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let mut cache = ViewCache::default();
    let read = view
        .scan(&mut cache, (A, END), part, || n.now, ReadConcern::Local, |_| false)
        .expect("served outside");
    assert_eq!(read.rows, vec![(A.to_vec(), (DOC, b"v1".to_vec()))]);
    n.settle();
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let read = view.scan(&mut cache, (A, END), part, || n.now, ReadConcern::Local, |_| false);
    assert!(read.is_none(), "{read:?}");
    // No evaluation is prepared on a key with an intent either (FR-035): its core decides it.
    let newest = view.newest(&mut cache, &[B.to_vec()]);
    assert!(matches!(newest, teseladb_range::view::Newest::No), "{newest:?}");
}

/// 005 FR-044: a command over several ranges reads them all at one mark of the node's clock, which the view of a
/// range serves above its closed mark once it holds every transactional entry at or below it. With the intents of
/// a transaction in the log and not applied, a view serves no command's mark from the intents' mark on: their
/// transaction may commit at it, and the view of another of its ranges would show the commit while this one shows
/// nothing (F004 of the 026 tester: sums of 4,987 or 5,046 where 5,000 was right). Below that mark it serves it,
/// and so does every view once the intents are applied. A view published before the intents went into the log
/// cannot tell their mark, and serves none above its closed mark from then on. A statement's mark, which other
/// reads repeat, is served only up to the closed mark all along (025 FR-023). A view that serves a command's mark
/// above its closed one leaves it in the leader's read cache, as a read at a mark of the clock does: the
/// transaction's intents, proposed after such a read, take a mark above it.
#[test]
fn a_view_serves_a_command_s_mark_only_with_every_transactional_entry_at_or_below_it() {
    use teseladb_range::view::At;

    let mut n = Node::new();
    let base = n.write(A, b"v1");
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let mut cache = ViewCache::default();
    let mut served = |view: &teseladb_range::view::RangeView, at: At, now| {
        let local = ReadConcern::Local;
        view.scan_at_pausing(&mut cache, (A, END), part, at, || now, local, |_| false, || {})
            .map(|read| read.rows)
    };
    let row = vec![(A.to_vec(), (DOC, b"v1".to_vec()))];
    // A mark between the write and whatever the clock gives next: above the view's closed mark, and
    // one the node's clock had given by now, as a command's is.
    let between = Hlc { physical: base.physical, logical: base.logical + 1 };

    // No transactional entry so far: the view holds them all at any mark the clock gave, above its
    // closed mark too.
    let quiet = n.host.views().get(G).expect("the view of a range this node leads");
    assert!(quiet.closed_mark() < between, "a view without readers closes at what it applied");
    assert_eq!(
        served(&quiet, At::from(between), n.now),
        None,
        "a statement's mark above the closed one"
    );
    assert!(quiet.holds_transactions_at(between));
    assert!(quiet.serves_command(&quiet.begin(), between, || n.now));
    assert_eq!(served(&quiet, At::command(between), n.now), Some(row.clone()));

    // The intents of a transaction in the log, not applied.
    let w1 = WriteConcern { w: W::Nodes(1), j: false };
    let (now, wall) = (n.now, n.wall());
    let op = intents(T1, base, &[(B, put(b"x"))]);
    let id = n.host.txn(&mut n.core, TxnReq { g: G, op, wc: w1 }, now, wall);
    n.host.poll(&mut n.core, now, wall);
    let answered = n.host.take_replies();
    let reply = answered.into_iter().find(|(r, _)| *r == id).expect("in the log").1;
    let intent = intents_mark(reply);
    let later = n.host_mark();
    assert!(between < intent && intent <= later);
    let pending = n.host.views().get(G).expect("the view of a range this node leads");
    assert!(pending.closed_mark() < between);
    assert!(pending.holds_transactions_at(between), "below the intents' mark");
    assert_eq!(served(&pending, At::command(between), n.now), Some(row.clone()));
    for at in [intent, later] {
        assert!(!pending.holds_transactions_at(at), "{at:?}");
        assert!(!pending.serves_command(&pending.begin(), at, || n.now), "{at:?}");
        assert_eq!(served(&pending, At::command(at), n.now), None, "{at:?}");
    }
    // The view of before the intents does not know their mark.
    assert!(!quiet.holds_transactions_at(between));
    assert_eq!(served(&quiet, At::command(between), n.now), None);

    // Applied: the view holds them at any mark the clock gave, and the intent sends the scan of its
    // key to the core.
    n.settle();
    let applied = n.host.views().get(G).expect("the view of a range this node leads");
    let now_mark = n.host_mark();
    assert!(applied.holds_transactions_at(now_mark));
    assert!(applied.serves_command(&applied.begin(), now_mark, || n.now));
    assert_eq!(served(&applied, At::command(now_mark), n.now), None, "the scan meets the intent");
}

/// A transaction commits once each range it wrote in answered `CheckIntents` (FR-021), and its
/// client reads right after the commit. A view published before the intents were applied reads
/// at a mark below the commit's: a scan outside the core that begins once the check is answered
/// reads a view that applied them (005 FR-031), where the intent sends it to the core.
#[test]
fn a_scan_outside_the_core_that_begins_after_the_check_of_the_intents_reads_a_view_with_them() {
    let mut n = Node::new();
    let base = n.write(A, b"v1");
    let w1 = WriteConcern { w: W::Nodes(1), j: false };
    let (now, wall) = (n.now, n.wall());
    let op = intents(T1, base, &[(B, put(b"x"))]);
    let id = n.host.txn(&mut n.core, TxnReq { g: G, op, wc: w1 }, now, wall);
    n.host.poll(&mut n.core, now, wall);
    let answered = n.host.take_replies();
    assert!(answered.iter().any(|(r, a)| *r == id && a.is_ok()), "in the log: {answered:?}");
    let before = n.host.views().get(G).expect("the view of a range this node leads");
    assert!(before.holds(&before.begin()), "its transaction has not checked them yet");
    let check = TxnOp::CheckIntents { txn: T1, keys: vec![B.to_vec()] };
    let checks = teseladb_range::host::intent_checks();
    assert!(matches!(n.txn(check), Ok(Reply::Intents { .. })));
    assert!(teseladb_range::host::intent_checks() > checks, "the check is counted");
    assert!(!before.holds(&before.begin()), "published before the intents were applied");
    let after = n.host.views().get(G).expect("the view of a range this node leads");
    assert!(after.holds(&after.begin()));
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let mut cache = ViewCache::default();
    let read = after.scan(&mut cache, (A, END), part, || n.now, ReadConcern::Local, |_| false);
    assert!(read.is_none(), "the intent sends the scan to the core: {read:?}");
}

/// A committed resolution of `keys` of transaction `txn` at mark `commit_ts`.
fn committed(txn: TxnId, commit_ts: Hlc, keys: &[&[u8]]) -> TxnOp {
    let keys = keys.iter().map(|k| k.to_vec()).collect();
    TxnOp::ResolveIntents { txn, status: TxnStatus::Committed, commit_ts, keys }
}

/// A resolution takes the intent away and writes the committed version at the commit's mark,
/// which is below the marks the range gives by then and may be above the mark of a view
/// published before it (FR-005). That view would read below the commit without finding the
/// intent: it serves no scan once the resolution starts to be applied, not even one that began
/// before (005 FR-031): its transaction may have committed before the scan began. The view
/// published after the resolution reads above the commit.
#[test]
fn a_view_published_before_a_resolution_serves_no_scan_after_it() {
    let mut n = Node::new();
    n.write(A, b"v1");
    let at = intents_mark(n.txn(intents(T1, far(), &[(B, put(b"x"))])));
    let before = n.host.views().get(G).expect("the view of a range this node leads");
    let (then, begun) = (n.now, before.begin());
    // Committed above the intent's mark, the view's: another range's intent was written later.
    let commit = Hlc { physical: at.physical, logical: at.logical + 1 };
    intents_mark(n.txn(committed(T1, commit, &[B])));
    let part = Part { docs: 10, backward: false, blocks: 64 };
    let mut cache = ViewCache::default();
    let most = (part, &begun);
    let read =
        before.scan_begun(&mut cache, (A, END), most, || then, ReadConcern::Local, |_| false);
    assert!(read.is_none(), "below the commit and without the intent: {read:?}");
    let after = n.host.views().get(G).expect("the view of a range this node leads");
    let read = after
        .scan(&mut cache, (A, END), part, || n.now, ReadConcern::Local, |_| false)
        .expect("served outside");
    let docs = vec![(A.to_vec(), (DOC, b"v1".to_vec())), (B.to_vec(), (DOC, b"x".to_vec()))];
    assert_eq!(read.rows, docs);
}

/// A scan outside the core reads the memtable the core writes to. A resolution applied while
/// the scan runs retracts an intent ahead of it and writes a version the scan's mark may not
/// reach: the scan that ends after a resolution began gives nothing and goes to the core (005
/// FR-031).
#[test]
fn a_scan_outside_the_core_gives_nothing_when_a_resolution_was_applied_while_it_ran() {
    let mut n = Node::new();
    let docs = teseladb_range::view::MATCH_BATCH + 6;
    for k in 0..docs {
        n.write(format!("\x01k{k:03}").as_bytes(), b"v");
    }
    let last: &[u8] = b"\x01z";
    let at = intents_mark(n.txn(intents(T1, far(), &[(last, put(b"x"))])));
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let (then, begun) = (n.now, view.begin());
    let commit = Hlc { physical: at.physical, logical: at.logical + 1 };
    let part = Part { docs: docs + 10, backward: false, blocks: 64 };
    let mut cache = ViewCache::default();
    let mut resolved = false;
    let read = view.scan_begun_pausing(
        &mut cache,
        (START, END),
        (part, &begun),
        || then,
        ReadConcern::Local,
        |_| false,
        || {
            if !std::mem::replace(&mut resolved, true) {
                intents_mark(n.txn(committed(T1, commit, &[last])));
            }
        },
    );
    assert!(resolved, "the scan paused");
    assert!(read.is_none(), "it read past a key whose intent went meanwhile: {read:?}");
}

/// Before its commit a coordinator asks each range whether its intents were applied (FR-021,
/// D-160): the keys holding them answer with their highest mark; a key without one of the
/// transaction's intents (a change of leader lost it, or another transaction's is there) answers
/// `NoSuchTransaction`, and the commit fails. It writes nothing.
#[test]
fn check_intents_says_whether_every_intent_of_the_transaction_is_applied() {
    let mut n = Node::new();
    let base = n.write(A, b"v1");
    let at = intents_mark(n.txn(intents(T1, base, &[(A, put(b"x")), (B, IntentOp::Delete)])));
    let check = |txn, keys: &[&[u8]]| TxnOp::CheckIntents {
        txn,
        keys: keys.iter().map(|k| k.to_vec()).collect(),
    };
    assert_eq!(n.txn(check(T1, &[A, B])), Ok(Reply::Intents { ts: at }));
    // A key it did not write, or another transaction asking: something is missing.
    assert_eq!(n.txn(check(T1, &[A, b"\x01zz"])), Err(RangeError::NoSuchTransaction));
    assert_eq!(n.txn(check(T2, &[A])), Err(RangeError::NoSuchTransaction));
    // Nothing was written: the intents are still there.
    assert_eq!(n.txn(check(T1, &[A, B])), Ok(Reply::Intents { ts: at }));
}

#[test]
fn the_record_moves_through_begin_push_and_commit() {
    let mut n = Node::new();
    let rec = record(n.txn(TxnOp::EndTxn { txn: T1, op: begin(Hlc { physical: 5, logical: 0 }) }));
    assert_eq!(rec.status, TxnStatus::Pending);
    let push_to = Hlc { physical: far().physical, logical: 3 };
    let pushed = record(n.txn(TxnOp::PushTxn { txn: T1, push: Push::To(push_to) }));
    assert_eq!((pushed.status, pushed.min_commit_ts), (TxnStatus::Pending, push_to));
    // Alive: a writer's push does not abort it, and writes nothing, as whoever waits asks again and again.
    let applied = |n: &Node| n.core.state_machine(G).unwrap().applied_index();
    let before = applied(&n);
    let alive = record(n.txn(TxnOp::PushTxn {
        txn: T1,
        push: Push::AbortIfAbandoned { intent_ts: Hlc { physical: 0, logical: 0 } },
    }));
    assert_eq!(alive.status, TxnStatus::Pending);
    assert_eq!(applied(&n), before);
    let commit = RecordOp::Commit { ts: Hlc { physical: 9, logical: 0 }, spans: vec![] };
    let done = record(n.txn(TxnOp::EndTxn { txn: T1, op: commit.clone() }));
    assert_eq!((done.status, done.commit_ts), (TxnStatus::Committed, push_to));
    // A retried commit sees the same record.
    assert_eq!(record(n.txn(TxnOp::EndTxn { txn: T1, op: commit })), done);
    // A record pushed before it exists is aborted, and its coordinator then fails.
    let gone = record(n.txn(TxnOp::PushTxn {
        txn: T2,
        push: Push::AbortIfAbandoned { intent_ts: Hlc { physical: 0, logical: 0 } },
    }));
    assert_eq!(gone.status, TxnStatus::Aborted);
    let late = n.txn(TxnOp::EndTxn { txn: T2, op: begin(Hlc { physical: 5, logical: 0 }) });
    assert_eq!(late, Err(RangeError::NoSuchTransaction));
}

#[test]
fn resolving_turns_intents_into_versions_or_drops_them() {
    let mut n = Node::new();
    let first = n.write(A, b"old");
    let live = n.live();
    intents_mark(n.txn(intents(T1, first, &[(A, put(b"newer")), (B, put(b"bb"))])));
    let rec = record(n.txn(TxnOp::EndTxn { txn: T1, op: begin(first) }));
    let commit = RecordOp::Commit { ts: n.host_mark(), spans: vec![] };
    let done = record(n.txn(TxnOp::EndTxn { txn: T1, op: commit }));
    assert_eq!(rec.txn, done.txn);
    let resolve = |status, keys: &[&[u8]]| TxnOp::ResolveIntents {
        txn: T1,
        status,
        commit_ts: done.commit_ts,
        keys: keys.iter().map(|k| k.to_vec()).collect(),
    };
    // A pending transaction is not resolved.
    let r = n.txn(resolve(TxnStatus::Pending, &[A]));
    assert!(matches!(r, Err(RangeError::Mutation(_))), "{r:?}");
    // A key without an intent of the transaction, or with another one's, is left as it is.
    let other = TxnId(44);
    intents_mark(n.txn(intents(other, far(), &[(b"\x01c", put(b"c"))])));
    intents_mark(n.txn(resolve(TxnStatus::Committed, &[A, B, b"\x01c", b"\x01none"])));
    let still = n.txn(intents(T2, far(), &[(b"\x01c", put(b"x"))]));
    assert!(matches!(still, Err(RangeError::IntentConflict(IntentOwner { txn: TxnId(44), .. }))));
    assert_eq!(n.get(A), Some(b"newer".to_vec()));
    assert_eq!(n.get(B), Some(b"bb".to_vec()));
    // `newer` replaced `old` (two bytes more) and `bb` is new: key, type and value.
    assert_eq!(n.live(), live + 2 + (B.len() as u64 + 1 + 2));
    // An aborted transaction's intent goes and the version below shows again.
    intents_mark(n.txn(intents(T2, far(), &[(A, IntentOp::Delete)])));
    let abort = TxnOp::ResolveIntents {
        txn: T2,
        status: TxnStatus::Aborted,
        commit_ts: Hlc { physical: 0, logical: 0 },
        keys: vec![A.to_vec()],
    };
    intents_mark(n.txn(abort));
    assert_eq!(n.get(A), Some(b"newer".to_vec()));
    // A committed deletion takes the version's bytes away.
    let before = n.live();
    let t3 = TxnId(33);
    intents_mark(n.txn(intents(t3, far(), &[(A, IntentOp::Delete)])));
    let del = TxnOp::ResolveIntents {
        txn: t3,
        status: TxnStatus::Committed,
        commit_ts: n.host_mark(),
        keys: vec![A.to_vec()],
    };
    intents_mark(n.txn(del));
    assert_eq!(n.get(A), None);
    assert_eq!(n.live(), before - (A.len() as u64 + 1 + 5));
}

#[test]
fn a_request_outside_the_range_or_with_a_corrupt_record_fails() {
    let mut n = Node::new();
    let out = n.txn(intents(T1, far(), &[(b"\x05x", put(b"v"))]));
    assert_eq!(out, Err(RangeError::OutOfRange));
    // A value that is no record at a record's key.
    n.write(&record_key(T1), b"garbage");
    let r = n.txn(TxnOp::PushTxn { txn: T1, push: Push::To(far()) });
    assert_eq!(r, Err(RangeError::Unavailable));
}

fn record(r: Result<Reply, RangeError>) -> TxnRecord {
    match r {
        Ok(Reply::Record(rec)) => rec,
        other => panic!("not a record: {other:?}"),
    }
}

fn begin(read_ts: Hlc) -> RecordOp {
    RecordOp::Begin { lsid: 1, txn_number: 1, read_ts }
}

impl Node {
    /// A mark above everything the node wrote so far.
    fn host_mark(&self) -> Hlc {
        Hlc { physical: self.wall() + 1_000, logical: 0 }
    }
}

#[test]
fn a_plain_write_that_finds_an_intent_stops_with_its_owner() {
    // 008 FR-002 (T032): the layer above waits for the owner (or pushes it if abandoned) and
    // writes again; the range never takes the intent's payload for the document.
    let mut n = Node::new();
    let first = n.write(A, b"old");
    let at = intents_mark(n.txn(intents(T1, first, &[(A, put(b"held"))])));
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(Set(A.to_vec(), b"plain".to_vec()));
    let w = WriteReq { g: G, keys: vec![A.to_vec()], m, dedup: None, wc: MAJORITY };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    let owner = IntentOwner { txn: T1, record_key: record_key(T1), key: A.to_vec(), ts: at };
    assert_eq!(n.answer(id), Err(RangeError::IntentConflict(owner)));
    // Once the owner aborts and its intent is resolved, the write goes through.
    let abort = TxnOp::ResolveIntents {
        txn: T1,
        status: TxnStatus::Aborted,
        commit_ts: Hlc { physical: 0, logical: 0 },
        keys: vec![A.to_vec()],
    };
    intents_mark(n.txn(abort));
    n.write(A, b"plain");
    assert_eq!(n.get(A), Some(b"plain".to_vec()));
}

/// A transaction's request the leader reaches only after its deadline writes nothing (009
/// FR-006): a late commit would make visible entries written with an old list of indexes.
#[test]
fn a_transaction_request_past_its_deadline_is_not_evaluated() {
    let mut n = Node::new();
    let req = |op| teseladb_range::host::TxnReq { g: G, op, wc: MAJORITY };
    let one_phase = TxnOp::OnePhase {
        txn: T1,
        read_ts: far(),
        writes: vec![(A.to_vec(), put(b"v"))],
        session: None,
    };
    let (now, wall) = (n.now, n.wall());
    let late = n.host.txn_until(&mut n.core, req(one_phase.clone()), wall - 1, (now, wall));
    assert_eq!(n.answer(late), Err(RangeError::Timeout));
    assert_eq!(n.get(A), None, "the late commit wrote nothing");
    let begin_late = TxnOp::EndTxn { txn: T2, op: begin(far()) };
    let (now, wall) = (n.now, n.wall());
    let late = n.host.txn_until(&mut n.core, req(begin_late), wall - 1, (now, wall));
    assert_eq!(n.answer(late), Err(RangeError::Timeout));
    let (now, wall) = (n.now, n.wall());
    let on_time = n.host.txn_until(&mut n.core, req(one_phase), wall + 60_000, (now, wall));
    assert!(n.answer(on_time).is_ok());
    assert_eq!(n.get(A), Some(b"v".to_vec()));
}

#[test]
fn the_record_mark_moves_only_with_entries_that_touch_the_records() {
    // 008 FR-007, H-040: the reaper reads no range whose mark did not move since it found it empty.
    let mut n = Node::new();
    let views = n.host.views();
    let start = views.txn_mark(G).expect("published as the range opened");
    n.write(A, b"x");
    assert_eq!(views.txn_mark(G), Some(start), "a document write leaves it");
    record(n.txn(TxnOp::EndTxn { txn: T1, op: begin(Hlc { physical: 5, logical: 0 }) }));
    let moved = views.txn_mark(G).expect("published");
    assert!(moved > start, "a record moves it: {start} {moved}");
    n.write(B, b"y");
    assert_eq!(views.txn_mark(G), Some(moved));
    assert_eq!(views.txn_mark(GroupId(999)), None, "not a range of the core");
}

/// The leader's commit of a transaction says how it changes each collection's documents, from
/// the version below each intent (007 FR-039): a replaced document adds none, a new one adds one
/// and a deleted one takes one away, and the counts stay exact with no recount (H-051 of the
/// native tests).
#[test]
fn a_commit_counts_the_documents_it_replaces_adds_and_deletes() {
    const COLL: (u32, u32) = (0x6100_0000, 4);
    let doc = |pk: &[u8]| {
        teseladb_keys::space::KeyBuilder::document_of_pk(COLL.0, COLL.1, pk).as_bytes().to_vec()
    };
    let (a, b, c) = (doc(b"a"), doc(b"b"), doc(b"c"));
    let mut n = Node::new();
    n.host.set_counted_writes(true);
    n.host.set_counted_resolutions(true);
    n.write(&a, b"a1");
    let first = n.write(&c, b"c1");
    let counts = |n: &Node| n.core.state_machine(G).unwrap().doc_counts().cloned();
    assert_eq!(counts(&n), Some([(COLL, 2)].into()));
    let writes =
        [(a.as_slice(), put(b"a2")), (b.as_slice(), put(b"b1")), (c.as_slice(), IntentOp::Delete)];
    intents_mark(n.txn(intents(T1, first, &writes)));
    record(n.txn(TxnOp::EndTxn { txn: T1, op: begin(first) }));
    let commit = RecordOp::Commit { ts: n.host_mark(), spans: vec![] };
    let done = record(n.txn(TxnOp::EndTxn { txn: T1, op: commit }));
    let keys = vec![a.clone(), b.clone(), c.clone()];
    let resolve = TxnOp::ResolveIntents {
        txn: T1,
        status: TxnStatus::Committed,
        commit_ts: done.commit_ts,
        keys,
    };
    intents_mark(n.txn(resolve));
    assert_eq!(n.get(&b), Some(b"b1".to_vec()));
    assert_eq!(counts(&n), Some([(COLL, 2)].into()), "a replaced, b added, c deleted");
}

/// 007 FR-039 and 025 (the original's `AggregateStatistics`): a transaction whose record and
/// decision are in another range, led by another node, put an intent here and committed at the
/// intent's mark, at or below a reader's; the intent is not resolved yet. The counts lack its
/// document, so neither `count` without a filter (the range's counts) nor a SQL count at the
/// reader's mark (the view's) takes them: the read goes to the documents, where the scan of the
/// view meets the intent and goes to the core, which resolves it. Once resolved, the count stands
/// again and is the number the scan gives.
#[test]
fn a_commit_decided_elsewhere_whose_intent_is_not_resolved_keeps_the_count_from_answering() {
    const COLL: (u32, u32) = (0x6100_0000, 4);
    let doc = |pk: &[u8]| {
        teseladb_keys::space::KeyBuilder::document_of_pk(COLL.0, COLL.1, pk).as_bytes().to_vec()
    };
    let docs_of = |index: u32| {
        teseladb_keys::space::KeyBuilder::index_prefix(COLL.0, COLL.1, index).as_bytes().to_vec()
    };
    let (start, end) = (docs_of(0), docs_of(1));
    let span = (start.as_slice(), end.as_slice());
    let (a, b) = (doc(b"a"), doc(b"b"));
    let mut n = Node::new();
    n.host.set_counted_writes(true);
    n.host.set_counted_resolutions(true);
    let first = n.write(&a, b"a1");
    let range_counts = |n: &Node| n.core.state_machine(G).unwrap().doc_counts().cloned();
    assert_eq!(range_counts(&n), Some([(COLL, 1)].into()));
    // The intent; its transaction commits at the intent's own mark, in its record's range.
    let commit = intents_mark(n.txn(intents(T1, first, &[(b.as_slice(), put(b"b1"))])));
    n.settle();
    assert_eq!(n.core.state_machine(G).unwrap().unresolved_intents(), Some(1));
    assert_eq!(range_counts(&n), None, "count without a filter reads the documents");
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let part = Part { docs: 100, backward: false, blocks: 64 };
    let mut cache = ViewCache::default();
    for at in [view.applied_mark(), view.closed_mark()] {
        assert!(commit <= at, "the commit is at or below the reader's mark");
        assert_eq!(view.count_at(COLL, (span, span), at, || n.now), None, "{at:?}");
        let scan = view.scan_at_pausing(
            &mut cache,
            span,
            part,
            at,
            || n.now,
            ReadConcern::Local,
            |_| false,
            || {},
        );
        assert!(scan.is_none(), "the scan meets the intent and goes to the core: {scan:?}");
    }
    let from = teseladb_keys::space::KeyBuilder::document_of_pk(COLL.0, COLL.1, b"");
    let count = view.count(COLL, from.as_bytes(), (n.wall(), || n.now), ReadConcern::Local);
    assert_eq!(count, None);
    // Resolved as the core resolves it: the count stands again, and equals the scan.
    intents_mark(n.txn(committed(T1, commit, &[b.as_slice()])));
    n.settle();
    assert_eq!(n.core.state_machine(G).unwrap().unresolved_intents(), Some(0));
    assert_eq!(range_counts(&n), Some([(COLL, 2)].into()));
    let view = n.host.views().get(G).expect("the view of a range this node leads");
    let at = view.applied_mark();
    let read = view
        .scan_at_pausing(&mut cache, span, part, at, || n.now, ReadConcern::Local, |_| false, || {})
        .expect("served by the view");
    let scanned = read.rows.iter().filter(|(_, (t, _))| *t == DOC).count();
    assert_eq!(scanned, 2);
    assert_eq!(view.count_at(COLL, (span, span), at, || n.now), Some(2));
}

/// A request reads all its keys in one pass: with none of their blocks in the cache it asks for
/// every one of them at once, and waits once (H-051 of the native tests: one block at a time,
/// a transaction of 600 keys waited more than 10 s behind the disk's other work).
#[test]
fn a_request_asks_for_every_block_its_keys_miss_at_once() {
    const KEYS: usize = 32;
    let lcfg = teseladb_lsm::LsmConfig {
        dir: "core-00/lsm".into(),
        cache_bytes: 4 << 10,
        block_bytes: 4 << 10,
        ..teseladb_lsm::LsmConfig::default()
    };
    let mut n = Node::with_lsm(lcfg);
    let keys: Vec<Vec<u8>> = (0..KEYS).map(|i| format!("\x01k{i:03}").into_bytes()).collect();
    let mut last = Hlc { physical: 0, logical: 0 };
    for k in &keys {
        // A block of its own for each document.
        last = n.write(k, &[7; 3000]);
    }
    n.host.lsm().borrow_mut().flush();
    n.settle();
    let writes: Vec<(&[u8], IntentOp)> = keys.iter().map(|k| (k.as_slice(), put(b"x"))).collect();
    let (now, wall) = (n.now, n.wall());
    let op = intents(T1, last, &writes);
    let req = teseladb_range::host::TxnReq { g: G, op, wc: MAJORITY };
    let id = n.host.txn(&mut n.core, req, now, wall);
    // The first batch of reads of the LSM, before any of them is done.
    let mut reads = 0;
    let mut done = Vec::new();
    while let Some(op) = n.host.lsm().borrow_mut().poll_io(now) {
        if matches!(op, teseladb_raftlog::IoOp::ReadAt { .. }) {
            reads += 1;
        }
        done.push(teseladb_raftlog::Disk::execute(&mut n.disk, op));
    }
    for d in done {
        n.host.lsm().borrow_mut().on_io_done(d, now);
    }
    assert!(reads >= KEYS, "{reads} blocks asked for at once, {KEYS} keys");
    assert!(matches!(n.answer(id), Ok(Reply::Intents { .. })));
}

/// A write reads each of its keys once while the blocks they miss come back one by one: what it
/// read stays read under its latch, and each step reads only the keys still missing (H-051 of the
/// native tests: re-reading every key at each block made the writes of many keys take half of a
/// busy core).
#[test]
fn a_write_reads_each_key_once_while_its_blocks_come_back_one_by_one() {
    const KEYS: usize = 32;
    let lcfg = teseladb_lsm::LsmConfig {
        dir: "core-00/lsm".into(),
        cache_bytes: 4 << 10,
        block_bytes: 4 << 10,
        ..teseladb_lsm::LsmConfig::default()
    };
    let mut n = Node::with_lsm(lcfg);
    let keys: Vec<Vec<u8>> = (0..KEYS).map(|i| format!("\x01k{i:03}").into_bytes()).collect();
    for k in &keys {
        n.write(k, &[7; 3000]);
    }
    n.host.lsm().borrow_mut().flush();
    n.settle();
    let gets = |n: &Node| n.host.lsm().borrow().metrics().gets_total;
    let before = gets(&n);
    // One write that reads every key and writes the first.
    let m = Box::new(Set(keys[0].clone(), b"x".to_vec()));
    let w = WriteReq { g: G, keys: keys.clone(), m, dedup: None, wc: MAJORITY };
    let (now, wall) = (n.now, n.wall());
    let id = n.host.mutate(&mut n.core, w, now, wall);
    // The blocks come back one at a time, and the host steps after each. Reading every key again
    // at each step, with a cache this small, asked for blocks without end.
    let mut reads = 0;
    loop {
        let op = n.host.lsm().borrow_mut().poll_io(now);
        let Some(op) = op else { break };
        reads += 1;
        assert!(reads <= 10 * KEYS, "{reads} reads of the disk for {KEYS} keys");
        let done = teseladb_raftlog::Disk::execute(&mut n.disk, op);
        n.host.lsm().borrow_mut().on_io_done(done, now);
        n.host.poll(&mut n.core, now, wall);
    }
    assert!(matches!(n.answer(id), Ok(Reply::Mutated { .. })));
    let read = gets(&n) - before;
    assert!(read <= 2 * KEYS as u64, "{read} point reads for {KEYS} keys");
}

fn lock(txn: TxnId, read_ts: Hlc, keys: &[&[u8]]) -> TxnOp {
    TxnOp::LockKeys { txn, read_ts, keys: keys.iter().map(|k| k.to_vec()).collect() }
}

/// A plain write of `key`, with whatever the range answers.
fn try_write(n: &mut Node, key: &[u8]) -> Result<Reply, RangeError> {
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(Set(key.to_vec(), b"plain".to_vec()));
    let w = WriteReq { g: G, keys: vec![key.to_vec()], m, dedup: None, wc: MAJORITY };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    n.answer(id)
}

/// A transaction that holds its writes until the commit locks its keys on the leader (008
/// FR-022): the lock is refused as an intent is, another transaction's writes and locks conflict
/// with it, a write outside a transaction is told to wait, and nothing reaches the log.
#[test]
fn a_lock_stops_other_writers_until_its_transaction_commits_in_one_phase() {
    let mut n = Node::new();
    let written = n.write(A, b"v1");
    let applied = n.core.status(G).unwrap().last_index;
    // A version newer than the read mark refuses the lock, as it refuses an intent.
    let before = Hlc { physical: written.physical - 1, logical: 0 };
    assert_eq!(n.txn(lock(T1, before, &[A])), Err(RangeError::WriteConflict));
    assert_eq!(n.txn(lock(T1, written, &[A, B])), Ok(Reply::Intents { ts: written }));
    // Asked again by its owner it is granted again.
    assert_eq!(n.txn(lock(T1, written, &[A])), Ok(Reply::Intents { ts: written }));
    // Another transaction can neither lock the keys nor write them, in intents or in one phase.
    assert_eq!(n.txn(lock(T2, far(), &[B])), Err(RangeError::WriteConflict));
    assert_eq!(n.txn(intents(T2, far(), &[(B, put(b"y"))])), Err(RangeError::WriteConflict));
    let one = |txn, read_ts, v: &[u8]| TxnOp::OnePhase {
        txn,
        read_ts,
        writes: vec![(A.to_vec(), put(v)), (B.to_vec(), put(v))],
        session: None,
    };
    assert_eq!(n.txn(one(T2, far(), b"theirs")), Err(RangeError::WriteConflict));
    // A write outside a transaction waits for the lock.
    assert_eq!(try_write(&mut n, A), Err(RangeError::KeyLocked));
    // None of this wrote an entry.
    assert_eq!(n.core.status(G).unwrap().last_index, applied);
    // The owner commits in one phase, and its locks go with the commit.
    intents_mark(n.txn(one(T1, written, b"mine")));
    assert_eq!(n.get(A), Some(b"mine".to_vec()));
    assert!(matches!(try_write(&mut n, A), Ok(Reply::Mutated { .. })));
    // What the other transaction read is older than the commit now.
    assert_eq!(n.txn(lock(T2, written, &[B])), Err(RangeError::WriteConflict));
}

/// The locks of a transaction go when it asks (an abort) and when it stays idle for as long as
/// a transaction without a heartbeat counts as abandoned.
#[test]
fn locks_go_with_an_unlock_and_after_five_idle_seconds() {
    let mut n = Node::new();
    let base = n.write(A, b"v1");
    assert_eq!(n.txn(lock(T1, base, &[A])), Ok(Reply::Intents { ts: base }));
    let unlock = TxnOp::UnlockKeys { txn: T1, keys: vec![A.to_vec()] };
    assert!(n.txn(unlock).is_ok());
    assert_eq!(n.txn(lock(T2, far(), &[A])), Ok(Reply::Intents { ts: far() }));
    // T2 stays idle: its lock stops counting, and T1 takes the key.
    n.now = n.now + teseladb_types::Nanos::from_millis(teseladb_range::intents::ABANDONED_AFTER_MS);
    n.settle();
    assert_eq!(n.txn(lock(T1, far(), &[A])), Ok(Reply::Intents { ts: far() }));
    assert_eq!(n.txn(lock(T2, far(), &[A])), Err(RangeError::WriteConflict));
}

/// The one-phase commit of a client transaction leaves its decision in its range (008 FR-022):
/// sent again it answers the commit's mark without writing twice, and a recovery finds it.
#[test]
fn a_client_one_phase_commit_is_answered_again_from_its_record() {
    let mut n = Node::new();
    let base = n.write(A, b"v1");
    let one = |v: &[u8]| TxnOp::OnePhase {
        txn: T1,
        read_ts: base,
        writes: vec![(A.to_vec(), put(v))],
        session: Some((7, 3)),
    };
    let at = intents_mark(n.txn(one(b"mine")));
    assert_eq!(n.get(A), Some(b"mine".to_vec()));
    let applied = n.core.status(G).unwrap().last_index;
    // The same commit again, even with other bytes: its record answers, and nothing is written.
    assert_eq!(n.txn(one(b"again")), Ok(Reply::Intents { ts: at }));
    assert_eq!(n.get(A), Some(b"mine".to_vec()));
    assert_eq!(n.core.status(G).unwrap().last_index, applied);
    // A recovery from another node reads the decision there.
    let decide = |number| TxnOp::DecideOnePhase { lsid: 7, txn_number: number, at: A.to_vec() };
    assert_eq!(n.txn(decide(3)), Ok(Reply::Intents { ts: at }));
    assert_eq!(n.core.status(G).unwrap().last_index, applied);
}

/// A recovery that finds no commit of a transaction in a range refuses it from then on: the
/// commit that comes later writes nothing, and the session's older transactions cannot commit
/// once a newer one left its record.
#[test]
fn a_decision_asked_first_refuses_the_one_phase_commit_that_comes_later() {
    let mut n = Node::new();
    let base = n.write(A, b"v1");
    let decide = |number| TxnOp::DecideOnePhase { lsid: 7, txn_number: number, at: A.to_vec() };
    let one = |number| TxnOp::OnePhase {
        txn: T1,
        read_ts: far(),
        writes: vec![(A.to_vec(), put(b"late"))],
        session: Some((7, number)),
    };
    assert_eq!(n.txn(decide(3)), Ok(Reply::Batch(Vec::new())));
    assert_eq!(n.txn(decide(3)), Err(RangeError::NoSuchTransaction));
    assert_eq!(n.txn(one(3)), Err(RangeError::NoSuchTransaction));
    assert_eq!(n.get(A), Some(b"v1".to_vec()));
    // The session's next transaction commits, and an older number is then too old to.
    intents_mark(n.txn(one(4)));
    assert_eq!(n.get(A), Some(b"late".to_vec()));
    assert_eq!(n.txn(one(2)), Err(RangeError::NoSuchTransaction));
    assert_eq!(n.txn(decide(2)), Err(RangeError::NoSuchTransaction));
    assert!(base < far());
}

/// D-192: intents asked settled, with the range's majority, answer that they are applied, and
/// their transaction commits without asking for them again. Asked without the majority they
/// answer from the leader's log, as the intents of a statement do (D-160), and so do those not
/// asked settled, whatever they wait for.
#[test]
fn settled_intents_answer_applied_at_the_range_s_majority() {
    const C: &[u8] = b"\x01c";
    let mut n = Node::new();
    let base = n.write(A, b"a0");
    let settled = |txn, key: &[u8]| TxnOp::PutIntents {
        txn,
        read_ts: base,
        writes: vec![(key.to_vec(), put(b"x"))],
        settled: true,
    };
    // With the majority: applied, and said so.
    let Ok(Reply::IntentsApplied { ts }) = n.txn(settled(T1, A)) else {
        panic!("settled intents at the majority did not answer applied")
    };
    assert!(ts > base);
    // The check that would have followed finds them, at their mark.
    let check = TxnOp::CheckIntents { txn: T1, keys: vec![A.to_vec()] };
    assert_eq!(n.txn(check), Ok(Reply::Intents { ts }));
    // Not asked settled: as any intents, also at the majority.
    assert!(matches!(n.txn(intents(T2, base, &[(B, put(b"y"))])), Ok(Reply::Intents { .. })));
    // Settled, but answered from the leader's log: nothing says they are applied.
    let piped = WriteConcern { w: W::Nodes(1), j: false };
    let (now, wall) = (n.now, n.wall());
    let id = n.host.txn(&mut n.core, TxnReq { g: G, op: settled(T2, C), wc: piped }, now, wall);
    assert!(matches!(n.answer(id), Ok(Reply::Intents { .. })));
}

#[test]
fn a_write_that_waits_for_latches_too_long_names_the_request_that_holds_them() {
    let mut n = Node::new();
    n.write(A, b"v1");
    let (now, wall) = (n.now, n.wall());
    let op = intents(T1, far(), &[(A, put(b"x"))]);
    n.host.txn(&mut n.core, TxnReq { g: G, op, wc: MAJORITY }, now, wall);
    let m = Box::new(Set(A.to_vec(), b"v2".to_vec()));
    let w = WriteReq { g: G, keys: vec![A.to_vec()], m, dedup: None, wc: MAJORITY };
    n.host.mutate(&mut n.core, w, now, wall);
    n.host.poll(&mut n.core, now, wall);
    let limit = teseladb_types::Nanos::from_secs(1);
    assert!(n.host.long_waits(now, limit).is_empty());
    let mut waits = n.host.long_waits(now + limit, limit);
    waits.sort();
    let holder = "transaction PutIntents of range 7 proposed, key 0161, 1 keys";
    let waiting = format!(
        "write of range 7 waiting for latches, key 0161, 1 keys; held by latch 2 (pipelined false, uncertain: no, \
         leader term 1) of {holder}"
    );
    assert_eq!(waits, vec![holder.to_owned(), waiting]);
    n.settle();
    assert!(n.host.idle());
}

/// Writes a document's value and an entry of one of its indexes, as an update that moves the entry: the write reads
/// the document only, so an intent on the entry does not stop it.
struct SetWithEntry {
    doc: Vec<u8>,
    entry: Vec<u8>,
}

impl teseladb_range::host::Mutation for SetWithEntry {
    fn eval(
        &self,
        _: &[Option<(u8, &[u8])>],
        _: Hlc,
    ) -> Result<teseladb_range::mutate::Outcome, teseladb_range::host::MutationError> {
        Ok(teseladb_range::mutate::Outcome {
            puts: vec![teseladb_range::command::Put {
                key: self.doc.clone(),
                value_type: DOC,
                value: b"plain".to_vec(),
            }],
            deletes: vec![self.entry.clone()],
            change: vec![],
            result: vec![],
        })
    }
}

/// The kinds and marks of every version of `key`, newest first, as a change stream reads them.
fn versions_of(n: &Node, key: &[u8]) -> Vec<(Hlc, teseladb_lsm::Kind)> {
    let lsm = n.host.lsm();
    let view = lsm.borrow().view();
    let end = [key, &[0]].concat();
    let mut scan = view.scan_time(key, &end, Hlc { physical: 0, logical: 0 }, far());
    let mut out = Vec::new();
    loop {
        match scan.next(&mut lsm.borrow_mut()) {
            teseladb_lsm::Step::Item(i) => out.push((i.ts, i.kind)),
            teseladb_lsm::Step::Done => return out,
            other => panic!("{other:?}"),
        }
    }
}

/// F018 of the functional tests: a transaction commits at its intents' mark, and a writer that met its intent on a
/// document resolves that key alone (the coordinator's `ResolveOther`) and writes the document and an index entry
/// over another of the transaction's intents, which it does not read. The transaction's own resolution comes after:
/// it finds that intent under the writer's version and resolves it all the same. Before, it resolved only an intent
/// that was the newest version of its key, left this one for good, and the change streams and search indexes of the
/// range stayed below its mark (a lag of minutes with nothing written).
#[test]
fn a_resolution_resolves_an_intent_a_later_write_buried() {
    let mut n = Node::new();
    let entry: &[u8] = b"\x02e";
    let first = n.write(A, b"v1");
    let at = intents_mark(n.txn(intents(T1, first, &[(A, put(b"t1")), (entry, IntentOp::Delete)])));
    // The writer that met the intent on the document resolves it, committed at the intents' mark.
    intents_mark(n.txn(committed(T1, at, &[A])));
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(SetWithEntry { doc: A.to_vec(), entry: entry.to_vec() });
    let w = WriteReq { g: G, keys: vec![A.to_vec()], m, dedup: None, wc: MAJORITY };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    let later = match n.answer(id) {
        Ok(Reply::Mutated { ts, .. }) => ts,
        other => panic!("not written: {other:?}"),
    };
    assert_eq!(
        versions_of(&n, entry),
        vec![(later, teseladb_lsm::Kind::Delete), (at, teseladb_lsm::Kind::Intent)],
        "the intent lies under the writer's deletion"
    );
    // The transaction's resolution of its other key.
    intents_mark(n.txn(committed(T1, at, &[entry])));
    let kinds: Vec<teseladb_lsm::Kind> =
        versions_of(&n, entry).into_iter().map(|(_, k)| k).collect();
    assert!(!kinds.contains(&teseladb_lsm::Kind::Intent), "the intent stays: {kinds:?}");
    assert_eq!(
        versions_of(&n, entry),
        vec![(later, teseladb_lsm::Kind::Delete), (at, teseladb_lsm::Kind::Delete)],
        "the commit stands over the intent, under the later write"
    );
    assert_eq!(n.get(A), Some(b"plain".to_vec()));
}

/// The same with a transaction a writer aborted (an abandoned one it pushed): its resolution, without a commit mark,
/// finds the intent under the writer's version and retracts it.
#[test]
fn an_aborted_resolution_retracts_an_intent_a_later_write_buried() {
    let mut n = Node::new();
    let entry: &[u8] = b"\x02e";
    let first = n.write(A, b"v1");
    intents_mark(n.txn(intents(T1, first, &[(A, put(b"t1")), (entry, IntentOp::Delete)])));
    let aborted = |keys: &[&[u8]]| TxnOp::ResolveIntents {
        txn: T1,
        status: TxnStatus::Aborted,
        commit_ts: Hlc { physical: 0, logical: 0 },
        keys: keys.iter().map(|k| k.to_vec()).collect(),
    };
    intents_mark(n.txn(aborted(&[A])));
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(SetWithEntry { doc: A.to_vec(), entry: entry.to_vec() });
    let w = WriteReq { g: G, keys: vec![A.to_vec()], m, dedup: None, wc: MAJORITY };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    let later = match n.answer(id) {
        Ok(Reply::Mutated { ts, .. }) => ts,
        other => panic!("not written: {other:?}"),
    };
    intents_mark(n.txn(aborted(&[entry])));
    assert_eq!(versions_of(&n, entry), vec![(later, teseladb_lsm::Kind::Delete)]);
}

/// A read at a mark between a buried intent and the write above it meets the intent and names its owner; the reader's
/// resolution of that key alone (the coordinator's `ResolveOther`) resolves it under the newer version, and the read
/// gives the committed version. Before, that resolution left the intent, and the reader met it again until its time
/// ran out.
#[test]
fn a_reader_below_a_later_write_resolves_the_buried_intent_it_meets() {
    let mut n = Node::new();
    let entry: &[u8] = b"\x02e";
    let first = n.write(A, b"v1");
    let writes = [(A, put(b"t1")), (entry, put(b"e1"))];
    let at = intents_mark(n.txn(intents(T1, first, &writes)));
    intents_mark(n.txn(committed(T1, at, &[A])));
    let (now, wall) = (n.now, n.wall());
    let m = Box::new(SetWithEntry { doc: A.to_vec(), entry: entry.to_vec() });
    let w = WriteReq { g: G, keys: vec![A.to_vec()], m, dedup: None, wc: MAJORITY };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    assert!(matches!(n.answer(id), Ok(Reply::Mutated { .. })));
    let read_at = |n: &mut Node| {
        let (now, wall) = (n.now, n.wall());
        let id = n.host.get_at(&mut n.core, G, entry, at, now, wall);
        n.answer(id)
    };
    let owner = IntentOwner { txn: T1, record_key: record_key(T1), key: entry.to_vec(), ts: at };
    assert_eq!(read_at(&mut n), Err(RangeError::ReadIntent { owners: vec![owner], at }));
    intents_mark(n.txn(committed(T1, at, &[entry])));
    match read_at(&mut n) {
        Ok(Reply::Value { value, .. }) => assert_eq!(value.map(|(_, v)| v), Some(b"e1".to_vec())),
        other => panic!("not a value: {other:?}"),
    }
}
