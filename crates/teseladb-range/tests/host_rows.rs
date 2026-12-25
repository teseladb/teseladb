//! The rows of SQL on the host of a range (033, contract `range-commands-sql.md`): one replica that leads on its own.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::host::{RangeError, Reply, TxnOp, TxnReq};
use teseladb_range::intents::{IntentOp, TxnId, TxnRecord, TxnStatus};
use teseladb_range::push::{Known, TxnView, read_visible};
use teseladb_range::rows::record::RecordChange;
use teseladb_range::rows::sequence::{Options, State};
use teseladb_range::rows::{
    Expect, Holder, LockMode, Refusal, RowEnd, RowOp, RowReply, RowWrite, Writer,
};
use txn_node::*;

const T3: TxnId = TxnId(3);

fn by(txn: TxnId, order: u32) -> Writer {
    Writer { txn, order, undone: Vec::new(), keep: Vec::new() }
}

fn rows(n: &mut Node, op: RowOp) -> RowReply {
    match n.txn(TxnOp::Rows(Box::new(op))) {
        Ok(Reply::Rows(r)) => *r,
        other => panic!("{other:?}"),
    }
}

fn record(n: &mut Node, txn: TxnId, op: RecordChange) -> Result<TxnRecord, RangeError> {
    match n.txn(TxnOp::Rows(Box::new(RowOp::Record { txn, op })))? {
        Reply::Record(r) => Ok(r),
        other => panic!("{other:?}"),
    }
}

fn write(n: &mut Node, by: Writer, key: &[u8], v: &[u8], mode: LockMode) -> RowReply {
    let w = RowWrite { key: key.to_vec(), op: put(v), expect: Expect::Any, mode };
    rows(n, RowOp::Write { by, writes: vec![w] })
}

fn lock(n: &mut Node, by: Writer, key: &[u8], mode: LockMode) -> RowReply {
    rows(n, RowOp::Lock { by, mode, keys: vec![key.to_vec()] })
}

fn release(n: &mut Node, txn: TxnId, end: RowEnd, key: &[u8]) -> RowReply {
    rows(n, RowOp::Release { txn, end, keys: vec![key.to_vec()] })
}

fn mark(r: RowReply) -> Hlc {
    match r {
        RowReply::Written(ts) => ts,
        RowReply::Locked(ts, held) if held.is_empty() => ts,
        other => panic!("{other:?}"),
    }
}

fn above(ts: Hlc) -> Hlc {
    Hlc { physical: ts.physical, logical: ts.logical + 1 }
}

fn read(n: &Node, key: &[u8], at: Hlc, view: &TxnView) -> Option<Vec<u8>> {
    let read = read_visible(n.host.lsm(), key, (at, None), view).expect("in memory");
    read.expect("readable").map(|(_, v)| v)
}

#[test]
fn a_transaction_sees_its_orders_and_others_see_its_commit() {
    let mut n = Node::new();
    let old = n.write(A, b"old");
    mark(write(&mut n, by(T1, 1), A, b"one", LockMode::Update));
    let kept = Writer { keep: vec![2], ..by(T1, 3) };
    let ts = mark(write(&mut n, kept, A, b"two", LockMode::Update));
    let mut view = TxnView { own: Some(T1), ..TxnView::default() };
    assert_eq!(read(&n, A, old, &view), Some(b"two".to_vec()));
    // The command that wrote does not see its own write.
    view.rows.below = Some(3);
    assert_eq!(read(&n, A, old, &view), Some(b"one".to_vec()));
    view.rows.below = Some(1);
    assert_eq!(read(&n, A, old, &view), Some(b"old".to_vec()));
    // Back to the savepoint: undone, the value goes also before anyone takes it away.
    view.rows.below = None;
    view.rows.undone.insert(T1, vec![(2, 4)]);
    assert_eq!(read(&n, A, old, &view), Some(b"one".to_vec()));
    let commit = above(ts);
    let mut other =
        TxnView { known: [(T1, Known::Committed(commit))].into(), ..TxnView::default() };
    other.rows.undone.insert(T1, vec![(2, 4)]);
    assert_eq!(read(&n, A, commit, &other), Some(b"one".to_vec()));
    let end = RowEnd::Committed(commit, vec![(2, 4)]);
    assert_eq!(release(&mut n, T1, end, A), RowReply::Released);
    let nobody = TxnView::default();
    assert_eq!(read(&n, A, commit, &nobody), Some(b"one".to_vec()));
    assert_eq!(read(&n, A, ts, &nobody), Some(b"old".to_vec()));
}

/// The lock of another on a row that is being written does not move its value: a reader above the commit and below the
/// lock would miss it.
#[test]
fn a_reader_between_a_write_and_the_lock_of_another_finds_the_write() {
    let mut n = Node::new();
    n.write(A, b"old");
    let written = mark(write(&mut n, by(T1, 1), A, b"new", LockMode::NoKeyUpdate));
    mark(lock(&mut n, by(T2, 1), A, LockMode::KeyShare));
    let commit = above(written);
    let view = TxnView { known: [(T1, Known::Committed(commit))].into(), ..TxnView::default() };
    assert_eq!(read(&n, A, commit, &view), Some(b"new".to_vec()));
    release(&mut n, T1, RowEnd::Committed(commit, Vec::new()), A);
    assert_eq!(read(&n, A, commit, &TxnView::default()), Some(b"new".to_vec()));
    // The other still holds its lock.
    let held = lock(&mut n, by(T3, 1), A, LockMode::Update);
    let RowReply::Locked(_, held) = held else { panic!("{held:?}") };
    assert_eq!((held.len(), held[0].1[0].txn), (1, T2));
    release(&mut n, T2, RowEnd::Aborted, A);
    mark(lock(&mut n, by(T3, 1), A, LockMode::Update));
}

#[test]
fn a_batch_is_written_whole_or_not_at_all() {
    let mut n = Node::new();
    n.write(B, b"there");
    let w = |key: &[u8], expect| RowWrite {
        key: key.to_vec(),
        op: put(b"x"),
        expect,
        mode: LockMode::Update,
    };
    let writes = vec![w(A, Expect::Absent), w(B, Expect::Absent)];
    let r = rows(&mut n, RowOp::Write { by: by(T1, 1), writes });
    assert_eq!(r, RowReply::Refused(1, Refusal::Exists(b"there".to_vec())));
    let r = rows(&mut n, RowOp::Peek { span: (A.to_vec(), END.to_vec()), limit: 10 });
    let RowReply::Peeked(keys, None) = r else { panic!("{r:?}") };
    assert_eq!(keys.len(), 1);
    assert!(keys[0].writing.is_none() && keys[0].key == B);
}

fn ask(n: &mut Node, op: RowOp) -> u64 {
    let wc = WriteConcern { w: W::Majority, j: true };
    let (now, wall) = (n.now, n.wall());
    let op = TxnOp::Rows(Box::new(op));
    n.host.txn(&mut n.core, TxnReq { g: G, op, wc }, now, wall)
}

#[test]
fn those_who_wait_go_in_the_order_they_came() {
    let mut n = Node::new();
    n.write(A, b"v");
    mark(lock(&mut n, by(T1, 1), A, LockMode::Update));
    let wait = |txn| RowOp::Wait {
        txn,
        key: A.to_vec(),
        mode: LockMode::Update,
        for_ms: 60_000,
        in_turn: false,
    };
    let second = ask(&mut n, wait(T2));
    n.settle();
    let third = ask(&mut n, wait(T3));
    n.settle();
    assert!(n.replies.is_empty());
    let span = (A.to_vec(), END.to_vec());
    let r = rows(&mut n, RowOp::Waiting { span });
    let RowReply::Waiting(waits) = r else { panic!("{r:?}") };
    let on: Vec<_> = waits.iter().map(|w| (w.txn, w.on.clone())).collect();
    assert_eq!(on, [(T2, vec![T1]), (T3, vec![T1])]);
    release(&mut n, T1, RowEnd::Aborted, A);
    assert_eq!(n.answer(second), Ok(Reply::Rows(Box::new(RowReply::Turn(true)))));
    // The third does not go before it, though nobody holds the row.
    let r = lock(&mut n, by(T3, 1), A, LockMode::Update);
    let RowReply::Locked(_, held) = r else { panic!("{r:?}") };
    assert_eq!(held[0].1[0].txn, T2);
    mark(lock(&mut n, by(T2, 1), A, LockMode::Update));
    release(&mut n, T2, RowEnd::Aborted, A);
    assert_eq!(n.answer(third), Ok(Reply::Rows(Box::new(RowReply::Turn(true)))));
}

#[test]
fn a_wait_ends_at_its_time() {
    let mut n = Node::new();
    mark(lock(&mut n, by(T1, 1), A, LockMode::Update));
    let began = n.wall();
    let id = ask(
        &mut n,
        RowOp::Wait { txn: T2, key: A.to_vec(), mode: LockMode::Share, for_ms: 30, in_turn: false },
    );
    assert_eq!(n.answer(id), Ok(Reply::Rows(Box::new(RowReply::Turn(false)))));
    let waited = n.wall() - began;
    assert!((30..60).contains(&waited), "{waited}");
}

/// A transaction that is undone while it waits, or that gives up, was found in the way for up to two seconds more.
#[test]
fn one_that_waits_no_more_is_not_in_the_way() {
    let mut n = Node::new();
    mark(lock(&mut n, by(T1, 1), A, LockMode::Update));
    let wait = |txn, for_ms| RowOp::Wait {
        txn,
        key: A.to_vec(),
        mode: LockMode::Update,
        for_ms,
        in_turn: false,
    };
    for ends in [false, true] {
        ask(&mut n, wait(T2, 60_000));
        n.settle();
        let next = ask(&mut n, wait(T3, 60_000));
        n.settle();
        release(&mut n, T1, RowEnd::Aborted, A);
        assert!(matches!(lock(&mut n, by(T3, 1), A, LockMode::Update),
            RowReply::Locked(_, held) if held[0].1[0].txn == T2));
        if ends {
            release(&mut n, T2, RowEnd::Aborted, A);
        } else {
            assert_eq!(rows(&mut n, wait(T2, 0)), RowReply::Turn(false));
        }
        assert_eq!(n.answer(next), Ok(Reply::Rows(Box::new(RowReply::Turn(true)))));
        mark(lock(&mut n, by(T3, 1), A, LockMode::Update));
        release(&mut n, T3, RowEnd::Aborted, A);
        mark(lock(&mut n, by(T1, 1), A, LockMode::Update));
    }
}

#[test]
fn reads_are_validated_up_to_the_commit() {
    let mut n = Node::new();
    let from = n.write(A, b"v");
    let span = (A.to_vec(), B.to_vec());
    let refresh = |to, above: Vec<TxnId>| RowOp::Refresh {
        txn: T1,
        spans: vec![span.clone()],
        from,
        to,
        above,
        ever: false,
    };
    let to = Hlc { physical: n.wall(), logical: 0 };
    assert_eq!(rows(&mut n, refresh(to, Vec::new())), RowReply::Fresh);
    // Nobody writes there at or below the mark any more.
    let written = mark(write(&mut n, by(T2, 1), A, b"w", LockMode::Update));
    assert!(written > to);
    let to = above(written);
    let meets = Holder { txn: T2, mode: LockMode::Update, ts: written, ahead: false };
    assert_eq!(rows(&mut n, refresh(to, Vec::new())), RowReply::Meets(vec![meets]));
    assert_eq!(rows(&mut n, refresh(to, vec![T2])), RowReply::Fresh);
    let commit = above(to);
    release(&mut n, T2, RowEnd::Committed(commit, Vec::new()), A);
    assert_eq!(rows(&mut n, refresh(to, Vec::new())), RowReply::Fresh);
    assert_eq!(rows(&mut n, refresh(commit, Vec::new())), RowReply::Stale);
}

#[test]
fn a_commit_above_the_validated_mark_is_refused() {
    let mut n = Node::new();
    let read_ts = n.write(A, b"v");
    record(&mut n, T1, RecordChange::Begin { read_ts }).unwrap();
    let to = Hlc { physical: n.wall(), logical: 0 };
    let pushed = n.txn(TxnOp::PushByRead { txn: T1, at: to });
    let Ok(Reply::Record(pushed)) = pushed else { panic!("{pushed:?}") };
    let commit = |validated| RecordChange::Commit {
        ts: read_ts,
        spans: Vec::new(),
        undone: vec![(1, 2)],
        validated: Some(validated),
    };
    let refused = record(&mut n, T1, commit(read_ts));
    let Err(RangeError::ReadUncertain { ts }) = refused else { panic!("{refused:?}") };
    assert!(ts >= pushed.min_commit_ts);
    let done = record(&mut n, T1, commit(ts)).unwrap();
    assert_eq!((done.status, done.commit_ts), (TxnStatus::Committed, ts));
    let none = record(&mut n, T2, commit(ts));
    assert_eq!(none, Err(RangeError::NoSuchTransaction));
}

#[test]
fn a_sequence_never_gives_a_number_twice() {
    let mut n = Node::new();
    let options = Options { start: 1, increment: 1, min: 1, max: 1_000, cycle: false };
    let next = |cache| RowOp::Next { key: A.to_vec(), options, cache };
    for i in 1..=40 {
        let numbers = RowReply::Numbers { first: i, last: i };
        assert_eq!(rows(&mut n, next(1)), numbers);
    }
    assert_eq!(rows(&mut n, next(5)), RowReply::Numbers { first: 41, last: 45 });
    // The first one wrote up to 33 in the log and the 34th up to 66.
    let last = RowReply::At(Some(State { value: 45, called: true }), 66 - 45);
    assert_eq!(rows(&mut n, RowOp::Last { key: A.to_vec() }), last);
    // The log is ahead: whoever leads next goes on from there.
    let stored = read(&n, A, far(), &TxnView::default()).unwrap();
    let state = teseladb_range::rows::sequence::decode(&stored).unwrap();
    assert!(state.value >= 45 && state.called);
    rows(&mut n, RowOp::Set { key: A.to_vec(), value: 999, called: false });
    assert_eq!(rows(&mut n, next(1)), RowReply::Numbers { first: 999, last: 999 });
    assert_eq!(rows(&mut n, next(9)), RowReply::Numbers { first: 1_000, last: 1_000 });
    assert_eq!(rows(&mut n, next(1)), RowReply::Exhausted(false));
}

#[test]
fn a_delete_is_a_write_with_its_version() {
    let mut n = Node::new();
    n.write(A, b"n1-v");
    let w = |expect: &[u8]| RowWrite {
        key: A.to_vec(),
        op: IntentOp::Delete,
        expect: Expect::Write(expect.to_vec()),
        mode: LockMode::Update,
    };
    let r = rows(&mut n, RowOp::Write { by: by(T1, 1), writes: vec![w(b"n0")] });
    let changed = Refusal::Changed { value: Some(b"n1-v".to_vec()), own: false };
    assert_eq!(r, RowReply::Refused(0, changed));
    let ts = mark(rows(&mut n, RowOp::Write { by: by(T1, 1), writes: vec![w(b"n1")] }));
    release(&mut n, T1, RowEnd::Committed(ts, Vec::new()), A);
    assert_eq!(read(&n, A, ts, &TxnView::default()), None);
}

#[test]
fn a_validation_for_ever_sees_what_changed_above_its_mark() {
    let mut n = Node::new();
    let from = Hlc { physical: n.wall(), logical: 0 };
    let to = n.write(B, b"n1-v");
    assert!(n.write(A, b"n1-v") > to);
    let refresh = |ever| RowOp::Refresh {
        txn: T1,
        spans: vec![(A.to_vec(), [A, &[0]].concat())],
        from,
        to,
        above: Vec::new(),
        ever,
    };
    assert_eq!(rows(&mut n, refresh(false)), RowReply::Fresh);
    assert_eq!(rows(&mut n, refresh(true)), RowReply::Stale);
}

/// The locks of the tables and the advisory ones: who may share the key does not go before one that wants it alone and came
/// first, unless that one waits for it.
#[test]
fn what_is_taken_in_turn_is_not_shared_before_the_first() {
    let mut n = Node::new();
    let held = |r: RowReply| match r {
        RowReply::Locked(_, held) => {
            held.into_iter().flat_map(|(_, h)| h).map(|h| h.txn).collect::<Vec<_>>()
        }
        other => panic!("{other:?}"),
    };
    let wait = |txn, mode| {
        let for_ms = 60_000;
        RowOp::Wait { txn, key: A.to_vec(), mode, for_ms, in_turn: true }
    };
    mark(lock(&mut n, by(T1, 1), A, LockMode::Share));
    ask(&mut n, wait(T2, LockMode::Update));
    n.settle();
    assert_eq!(held(lock(&mut n, by(T3, 1), A, LockMode::Share)), [T2]);
    let third = ask(&mut n, wait(T3, LockMode::Share));
    n.settle();
    let r = rows(&mut n, RowOp::Waiting { span: (A.to_vec(), END.to_vec()) });
    let RowReply::Waiting(waits) = r else { panic!("{r:?}") };
    let on: Vec<_> = waits.iter().map(|w| (w.txn, w.on.clone())).collect();
    assert_eq!(on, [(T2, vec![T1]), (T3, vec![T2])]);
    assert!(n.replies.is_empty());
    // Put before it, it may share the key.
    let ahead = RowOp::Ahead { key: A.to_vec(), first: T3, second: T2 };
    assert_eq!(rows(&mut n, ahead), RowReply::Released);
    assert_eq!(n.answer(third), Ok(Reply::Rows(Box::new(RowReply::Turn(true)))));
    mark(lock(&mut n, by(T3, 1), A, LockMode::Share));
    release(&mut n, T3, RowEnd::Aborted, A);
    // The second one waits for the first, which may want more.
    assert_eq!(held(lock(&mut n, by(T1, 2), A, LockMode::Update)), []);
}
