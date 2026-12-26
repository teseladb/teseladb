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
    Expect, Holder, Left, LockMode, Refusal, RowEnd, RowOp, RowReply, RowWrite, Writer,
};
use txn_node::*;

const T3: TxnId = TxnId(3);

fn by(txn: TxnId, order: u32) -> Writer {
    Writer { txn, order, undone: Vec::new(), keep: Vec::new(), in_memory: false, had: Vec::new() }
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
    rows(n, RowOp::Lock { by, mode, keys: vec![key.to_vec()], expect: Vec::new(), give: false })
}

fn release(n: &mut Node, txn: TxnId, end: RowEnd, key: &[u8]) -> RowReply {
    rows(n, RowOp::Release { txn, end, keys: vec![key.to_vec()] })
}

fn mark(r: RowReply) -> Hlc {
    match r {
        RowReply::Written(ts) => ts,
        RowReply::Locked(ts, held, _) if held.is_empty() => ts,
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
    let RowReply::Locked(_, held, _) = held else { panic!("{held:?}") };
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
    ask_with(n, op, WriteConcern { w: W::Majority, j: true })
}

fn ask_with(n: &mut Node, op: RowOp, wc: WriteConcern) -> u64 {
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
    let RowReply::Locked(_, held, _) = r else { panic!("{r:?}") };
    assert_eq!(held[0].1[0].txn, T2);
    mark(lock(&mut n, by(T2, 1), A, LockMode::Update));
    release(&mut n, T2, RowEnd::Aborted, A);
    assert_eq!(n.answer(third), Ok(Reply::Rows(Box::new(RowReply::Turn(true)))));
}

/// Who gets a row by the log is seen waiting for it until its entry is applied: at no moment is it in neither list.
#[test]
fn who_gets_a_row_is_seen_until_it_has_it() {
    let mut n = Node::new();
    n.write(B, b"v");
    let mode = LockMode::Update;
    mark(lock(&mut n, by(T1, 1), B, mode));
    ask(&mut n, RowOp::Wait { txn: T2, key: B.to_vec(), mode, for_ms: 60_000, in_turn: false });
    n.settle();
    release(&mut n, T1, RowEnd::Aborted, B);
    let keys = vec![B.to_vec()];
    ask(&mut n, RowOp::Lock { by: by(T2, 1), mode, keys, expect: Vec::new(), give: false });
    // The interval begins before the row, whose latch would make it wait.
    let span = || (A.to_vec(), END.to_vec());
    let asked = ask(&mut n, RowOp::Waiting { span: span() });
    let of = |r: Result<Reply, RangeError>| match r {
        Ok(Reply::Rows(r)) => match *r {
            RowReply::Waiting(w) => w.iter().map(|w| (w.txn, w.on.clone())).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    assert_eq!(of(n.answer(asked)), [(T2, Vec::new())]);
    n.settle();
    let after = ask(&mut n, RowOp::Waiting { span: span() });
    assert_eq!(of(n.answer(after)), []);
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

/// Runs the node as the server does when its log answers, with no tick after it: the requests are looked at first, and
/// then what the core says is applied, which lets others go on.
fn apply_without_a_tick(n: &mut Node, most: usize) {
    let (now, wall) = (n.now, n.wall());
    loop {
        let mut moved = false;
        while let Some(op) = n.core.poll_io(now) {
            let done = teseladb_raftlog::Disk::execute(&mut n.disk, op);
            n.core.on_io_done(done, now);
            n.host.poll(&mut n.core, now, wall);
            moved = true;
        }
        for (op, r) in n.core.drain_actions().done {
            moved |= n.host.on_done(&mut n.core, op, r);
        }
        let looked = n.host.go_on(&mut n.core, now, most);
        assert!(looked <= most);
        if !moved && looked == 0 {
            break;
        }
    }
    let replies = n.host.take_replies();
    n.replies.extend(replies);
}

/// 256 sessions wait for one row: each time it changes hands, the one whose turn it is looks at it and the rest sleep.
#[test]
fn a_row_let_go_wakes_the_next_one_and_leaves_the_rest_asleep() {
    const WAITING: u128 = 256;
    let mut n = Node::new();
    n.write(A, b"v");
    mark(lock(&mut n, by(T1, 1), A, LockMode::NoKeyUpdate));
    let wait = |txn| RowOp::Wait {
        txn: TxnId(txn),
        key: A.to_vec(),
        mode: LockMode::NoKeyUpdate,
        for_ms: 60_000,
        in_turn: false,
    };
    let asked: Vec<u64> = (0..WAITING).map(|i| ask(&mut n, wait(100 + i))).collect();
    n.settle();
    assert!(n.replies.is_empty());

    let keys = vec![A.to_vec()];
    for (turn, holder) in (0..20).zip([T1].into_iter().chain((100..).map(TxnId))) {
        let (before, polled) = (n.host.looked_at(), n.host.looked_at_in_polls());
        ask(&mut n, RowOp::Release { txn: holder, end: RowEnd::Aborted, keys: keys.clone() });
        apply_without_a_tick(&mut n, usize::MAX);
        let turned = Ok(Reply::Rows(Box::new(RowReply::Turn(true))));
        assert!(n.replies.contains(&(asked[turn], turned)), "turn {turn}");
        let next = TxnId(100 + turn as u128);
        ask(
            &mut n,
            RowOp::Lock {
                by: by(next, 1),
                mode: LockMode::NoKeyUpdate,
                keys: keys.clone(),
                expect: Vec::new(),
                give: false,
            },
        );
        apply_without_a_tick(&mut n, usize::MAX);
        let looked = n.host.looked_at() - before;
        assert!(looked <= 4, "{looked} looked at the row in turn {turn}");
        let polled = n.host.looked_at_in_polls() - polled;
        assert!(polled <= 8, "the polls looked at {polled} requests in turn {turn}");
    }
}

/// Who sleeps for a row of the half that a split gives away hears it at once, and not when it would look again by itself: the
/// row is of another range now.
#[test]
fn who_sleeps_for_a_row_that_a_split_gives_away_is_told_at_once() {
    let mut n = Node::new();
    for key in [A, B] {
        n.write(key, b"v");
        mark(lock(&mut n, by(T1, 1), key, LockMode::Update));
    }
    let wait = |key: &[u8]| RowOp::Wait {
        txn: T2,
        key: key.to_vec(),
        mode: LockMode::Update,
        for_ms: 60_000,
        in_turn: false,
    };
    let (stays, leaves) = (ask(&mut n, wait(A)), ask(&mut n, wait(B)));
    n.settle();
    assert!(n.replies.is_empty());
    assert!(n.host.split(G, B, teseladb_types::GroupId(8)));
    let before = n.wall();
    assert_eq!(n.answer(leaves), Err(RangeError::OutOfRange));
    assert!(n.wall() - before < 100, "{}", n.wall() - before);
    assert!(n.replies.iter().all(|(id, _)| *id != stays));
}

/// The locks of a transaction that ended are let go without anyone waiting for it, and whoever waits for the row goes on
/// just the same.
#[test]
fn a_row_let_go_for_nobody_wakes_the_next_one() {
    for wc in [WriteConcern { w: W::Zero, j: false }, WriteConcern { w: W::Nodes(1), j: false }] {
        let mut n = Node::new();
        n.write(A, b"v");
        mark(lock(&mut n, by(T1, 1), A, LockMode::Update));
        let (key, mode) = (A.to_vec(), LockMode::Update);
        let id = ask(&mut n, RowOp::Wait { txn: T2, key, mode, for_ms: 60_000, in_turn: false });
        n.settle();
        let end = RowEnd::Aborted;
        ask_with(&mut n, RowOp::Release { txn: T1, end, keys: vec![A.to_vec()] }, wc);
        apply_without_a_tick(&mut n, usize::MAX);
        let turned = Ok(Reply::Rows(Box::new(RowReply::Turn(true))));
        assert!(n.replies.contains(&(id, turned)), "{wc:?}");
    }
}

/// The holders that are left may let through one that came later, and not the first one: it goes on at once too.
#[test]
fn a_row_let_go_wakes_whoever_the_holders_left_let_through() {
    let mut n = Node::new();
    n.write(A, b"v");
    let wait =
        |txn, mode| RowOp::Wait { txn, key: A.to_vec(), mode, for_ms: 60_000, in_turn: false };
    let turned = || Ok(Reply::Rows(Box::new(RowReply::Turn(true))));
    let keys = vec![A.to_vec()];
    let (t4, t5) = (TxnId(4), TxnId(5));
    // T1 and T2 hold it; T3 wants it alone, and t4 to change it.
    mark(lock(&mut n, by(T1, 1), A, LockMode::Share));
    mark(lock(&mut n, by(T2, 1), A, LockMode::KeyShare));
    let first = ask(&mut n, wait(T3, LockMode::Update));
    let later = ask(&mut n, wait(t4, LockMode::NoKeyUpdate));
    n.settle();
    ask(&mut n, RowOp::Release { txn: T1, end: RowEnd::Aborted, keys: keys.clone() });
    apply_without_a_tick(&mut n, usize::MAX);
    assert!(n.replies.contains(&(later, turned())));
    assert!(n.replies.iter().all(|(id, _)| *id != first));
    ask(&mut n, RowOp::Release { txn: t4, end: RowEnd::Aborted, keys: keys.clone() });
    apply_without_a_tick(&mut n, usize::MAX);

    // T2, which holds it, wants more: behind T3 in the queue, and only t5 is in its way.
    mark(lock(&mut n, by(t5, 1), A, LockMode::KeyShare));
    let upgrade = ask(&mut n, wait(T2, LockMode::Update));
    n.settle();
    ask(&mut n, RowOp::Release { txn: t5, end: RowEnd::Aborted, keys });
    apply_without_a_tick(&mut n, usize::MAX);
    assert!(n.replies.contains(&(upgrade, turned())));
    assert!(n.replies.iter().all(|(id, _)| *id != first));
}

/// Those who can all go on do, however many there are, in turns that look at no more than they are told.
#[test]
fn those_who_can_share_a_row_go_on_together_in_bounded_turns() {
    let mut n = Node::new();
    n.write(A, b"v");
    mark(lock(&mut n, by(T1, 1), A, LockMode::Update));
    let wait = |txn| RowOp::Wait {
        txn: TxnId(txn),
        key: A.to_vec(),
        mode: LockMode::Share,
        for_ms: 60_000,
        in_turn: false,
    };
    let asked: Vec<u64> = (100..200).map(|txn| ask(&mut n, wait(txn))).collect();
    n.settle();
    assert!(n.replies.is_empty());
    ask(&mut n, RowOp::Release { txn: T1, end: RowEnd::Aborted, keys: vec![A.to_vec()] });
    apply_without_a_tick(&mut n, 7);
    assert!(!n.host.can_go_on());
    for id in asked {
        assert!(n.replies.iter().any(|(r, _)| *r == id), "{id}");
    }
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
            RowReply::Locked(_, held, _) if held[0].1[0].txn == T2));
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
        RowReply::Locked(_, held, _) => {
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

/// What a transaction left is there with the order it wrote it with, and a lock with one at least as strong.
#[test]
fn a_range_says_whether_what_a_transaction_left_is_there() {
    let mut n = Node::new();
    let proved = |n: &mut Node, txn, key: &[u8], mode, order| {
        let left = vec![Left { key: key.to_vec(), mode, order }];
        matches!(rows(n, RowOp::Prove { txn, left }), RowReply::Proved(Some(_)))
    };
    mark(write(&mut n, by(T1, 3), A, b"v", LockMode::Update));
    mark(lock(&mut n, by(T1, 4), B, LockMode::Share));

    assert!(proved(&mut n, T1, A, LockMode::Update, Some(3)));
    assert!(!proved(&mut n, T1, A, LockMode::Update, Some(4)));
    assert!(!proved(&mut n, T2, A, LockMode::Update, Some(3)));
    assert!(proved(&mut n, T1, B, LockMode::Share, None));
    assert!(proved(&mut n, T1, B, LockMode::KeyShare, None));
    assert!(!proved(&mut n, T1, B, LockMode::Update, None));
    assert!(!proved(&mut n, T2, B, LockMode::Share, None));

    release(&mut n, T1, RowEnd::Aborted, A);
    assert!(!proved(&mut n, T1, A, LockMode::Update, Some(3)));
}

/// A write of rows reads each of its keys once while the blocks they miss come back one by one: what it read stays read
/// under its latch. Reading every key again at each step, the thousand rows of a batch of a new catalog asked for blocks
/// without end on a node whose cache held fewer blocks than they need.
#[test]
fn a_write_of_rows_reads_each_key_once_while_its_blocks_come_back_one_by_one() {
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
        // A block of its own for each row.
        n.write(k, &[7; 3000]);
    }
    n.host.lsm().borrow_mut().flush();
    n.settle();
    let gets = |n: &Node| n.host.lsm().borrow().metrics().gets_total;
    let before = gets(&n);
    let w = |key: &Vec<u8>| RowWrite {
        key: key.clone(),
        op: put(b"x"),
        expect: Expect::Any,
        mode: LockMode::Update,
    };
    let op = RowOp::Write { by: by(T1, 1), writes: keys.iter().map(w).collect() };
    let (now, wall) = (n.now, n.wall());
    let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op)), wc: MAJORITY };
    let id = n.host.txn(&mut n.core, req, now, wall);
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
    assert!(matches!(n.answer(id), Ok(Reply::Rows(_))));
    let read = gets(&n) - before;
    assert!(read <= 2 * KEYS as u64, "{read} point reads for {KEYS} keys");
}

/// A write reads the versions of its key in several steps, each with a block of keys and one of values, and starts again
/// from the first one when a block is missing. On a node whose cache holds fewer blocks than that, each step that ended
/// let go of the blocks just read for it, so a later miss had the write read them again; with one more step than here
/// it never ended (`replicas`, 25-12-2026: 2 million waits for the blocks `150:4 232:0 149:9 233:0` with a cache of
/// 256 KiB). It holds what it read until it has read it all: no block is read twice.
#[test]
fn a_write_that_starts_its_reading_again_reads_no_block_twice() {
    let lcfg = teseladb_lsm::LsmConfig {
        dir: "core-00/lsm".into(),
        cache_bytes: 4 << 10,
        block_bytes: 4 << 10,
        value_separation_bytes: 1 << 10,
        ..teseladb_lsm::LsmConfig::default()
    };
    let mut n = Node::with_lsm(lcfg);
    let key = b"\x01k".to_vec();
    for _ in 0..3 {
        // A version in a block of its own, with its value in another.
        n.write(&key, &[7; 3000]);
        n.host.lsm().borrow_mut().flush();
        n.settle();
    }
    let write = RowWrite { key, op: put(b"x"), expect: Expect::Any, mode: LockMode::Update };
    let op = RowOp::Write { by: by(T1, 1), writes: vec![write] };
    let (now, wall) = (n.now, n.wall());
    let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op)), wc: MAJORITY };
    let id = n.host.txn(&mut n.core, req, now, wall);
    let mut read = Vec::new();
    loop {
        let op = n.host.lsm().borrow_mut().poll_io(now);
        let Some(op) = op else { break };
        if let teseladb_raftlog::IoOp::ReadAt { file, offset, .. } = &op {
            read.push((*file, *offset));
        }
        assert!(read.len() <= 40, "it does not end: {read:?}");
        let done = teseladb_raftlog::Disk::execute(&mut n.disk, op);
        n.host.lsm().borrow_mut().on_io_done(done, now);
        n.host.poll(&mut n.core, now, wall);
    }
    assert!(matches!(n.answer(id), Ok(Reply::Rows(_))));
    let blocks: std::collections::BTreeSet<_> = read.iter().copied().collect();
    assert!(blocks.len() >= 4, "the key is not in two files with its values apart: {read:?}");
    assert_eq!(read.len(), blocks.len(), "a block was read twice: {read:?}");
}
