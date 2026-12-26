//! The rows of SQL that a session of the node locks and writes by itself (033 FR-021, `spec/tla/SharedRows.tla`): the leader
//! finds them as if it had been asked, and whatever is in the way sends the session to it.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_lsm::{LsmConfig, ViewCache};
use teseladb_range::host::{RangeError, Reply, ReqId, TxnOp, TxnReq};
use teseladb_range::intents::TxnId;
use teseladb_range::rows::{
    Expect, Left, LockMode, Refusal, RowEnd, RowOp, RowReply, RowWrite, Sight, Writer,
};
use teseladb_range::view::RangeView;
use teseladb_range::view::writes::{Asks, Looked};
use teseladb_types::{GroupId, Nanos};
use txn_node::*;

const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
const MODE: LockMode = LockMode::NoKeyUpdate;
const T3: TxnId = TxnId(33);
/// Longer than a view holds.
const LATE: Nanos = Nanos::from_millis(60_000);

fn by(txn: TxnId, order: u32) -> Writer {
    Writer { txn, order, undone: Vec::new(), keep: Vec::new(), in_memory: true, had: Vec::new() }
}

fn write_op(by: Writer, rows: &[(&[u8], &[u8])]) -> RowOp {
    let one = |(key, v): &(&[u8], &[u8])| RowWrite {
        key: key.to_vec(),
        op: put(v),
        expect: Expect::Any,
        mode: MODE,
    };
    RowOp::Write { by, writes: rows.iter().map(one).collect() }
}

fn lock_op(by: Writer, keys: &[&[u8]], mode: LockMode) -> RowOp {
    let keys = keys.iter().map(|k| k.to_vec()).collect();
    RowOp::Lock { by, mode, keys, expect: Vec::new(), give: false }
}

fn view(n: &Node) -> std::sync::Arc<RangeView> {
    n.host.views().get(G).expect("a view")
}

/// What a session of the node does by itself.
fn hold(n: &Node, op: &RowOp) -> Result<RowReply, Asks> {
    view(n).hold(&mut ViewCache::default(), op, || n.now, n.wall())
}

fn look(n: &Node, op: &RowOp) -> (std::sync::Arc<RangeView>, Looked) {
    let view = view(n);
    let looked = view.look(&mut ViewCache::default(), op).expect("it reads its keys");
    (view, looked)
}

fn send(n: &mut Node, op: RowOp) -> ReqId {
    let (now, wall) = (n.now, n.wall());
    let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op)), wc: MAJORITY };
    n.host.txn(&mut n.core, req, now, wall)
}

/// The same through the core of the range.
fn asked(n: &mut Node, op: RowOp) -> Result<RowReply, RangeError> {
    match n.txn(TxnOp::Rows(Box::new(op)))? {
        Reply::Rows(r) => Ok(*r),
        other => panic!("{other:?}"),
    }
}

fn wrote(key: &[u8], order: u32) -> Left {
    Left { key: key.to_vec(), mode: MODE, order: Some(order) }
}

fn held(key: &[u8], mode: LockMode) -> Left {
    Left { key: key.to_vec(), mode, order: None }
}

fn commit(n: &mut Node, txn: TxnId, left: &[Left]) -> Option<Hlc> {
    let op = RowOp::Commit { txn, left: left.to_vec(), undone: Vec::new(), floor: ZERO };
    match asked(n, op) {
        Ok(RowReply::Committed(at)) => at,
        other => panic!("{other:?}"),
    }
}

fn release(n: &mut Node, txn: TxnId, keys: &[&[u8]]) {
    let keys = keys.iter().map(|k| k.to_vec()).collect();
    let r = asked(n, RowOp::Release { txn, end: RowEnd::Aborted, keys });
    assert!(matches!(r, Ok(RowReply::Released)), "{r:?}");
}

fn entries(n: &Node) -> u64 {
    n.core.last_index(G).unwrap()
}

fn is_written(r: &Result<RowReply, Asks>) -> bool {
    matches!(r, Ok(RowReply::Written(_)))
}

fn is_locked(r: &Result<RowReply, Asks>) -> bool {
    matches!(r, Ok(RowReply::Locked(_, refused, _)) if refused.is_empty())
}

/// Who holds a key, as the leader tells another transaction.
fn holders(n: &mut Node, key: &[u8]) -> Vec<(TxnId, LockMode)> {
    match asked(n, lock_op(by(T3, 1), &[key], LockMode::Update)) {
        Ok(RowReply::Locked(_, refused, _)) => match refused.first() {
            Some((_, holders)) => holders.iter().map(|h| (h.txn, h.mode)).collect(),
            None => {
                release(n, T3, &[key]);
                Vec::new()
            }
        },
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_transaction_writes_by_itself_and_only_its_commit_is_a_request() {
    let mut n = Node::new();
    n.write(A, b"old");
    let before = entries(&n);
    assert!(is_locked(&hold(&n, &lock_op(by(T1, 1), &[A], MODE))));
    let goes_on = Writer { had: vec![held(A, MODE)], ..by(T1, 2) };
    let r = hold(&n, &write_op(goes_on, &[(A, b"one"), (B, b"two")]));
    assert!(matches!(r, Ok(RowReply::Written(at)) if at.physical >= n.wall()), "{r:?}");
    assert_eq!(n.get(A), Some(b"old".to_vec()), "nothing of it is committed");

    // Everyone finds it, by itself and through the core.
    assert_eq!(hold(&n, &write_op(by(T2, 1), &[(A, b"x")])), Err(Asks::Refused));
    let r = asked(&mut n, write_op(by(T2, 1), &[(A, b"x")]));
    let Ok(RowReply::Refused(0, Refusal::Held(who))) = r else { panic!("{r:?}") };
    assert_eq!((who[0].txn, who[0].mode), (T1, MODE));

    let at = commit(&mut n, T1, &[wrote(A, 2), wrote(B, 2)]).expect("committed");
    assert_eq!(entries(&n), before + 1, "one entry");
    assert_eq!((n.get(A), n.get(B)), (Some(b"one".to_vec()), Some(b"two".to_vec())));
    assert_eq!(commit(&mut n, T1, &[wrote(A, 2), wrote(B, 2)]), Some(at), "it is told again");
    // The next one starts from what it left.
    assert!(is_written(&hold(&n, &write_op(by(T2, 1), &[(A, b"three")]))));
    commit(&mut n, T2, &[wrote(A, 1)]).expect("committed");
    assert_eq!(n.get(A), Some(b"three".to_vec()));
}

#[test]
fn it_answers_what_the_leader_would() {
    let old = (DOC, b"old".to_vec());
    let ops: [fn(TxnId) -> RowOp; 5] = [
        |txn| lock_op(by(txn, 1), &[A, B], LockMode::Share),
        |txn| RowOp::Lock {
            by: by(txn, 1),
            mode: MODE,
            keys: vec![A.to_vec(), B.to_vec()],
            expect: vec![Expect::Write(b"other".to_vec()), Expect::Absent],
            give: true,
        },
        |txn| RowOp::Lock {
            by: by(txn, 1),
            mode: LockMode::KeyShare,
            keys: vec![A.to_vec()],
            expect: vec![Expect::Any],
            give: true,
        },
        |txn| RowOp::Write {
            by: by(txn, 1),
            writes: vec![RowWrite {
                key: B.to_vec(),
                op: put(b"new"),
                expect: Expect::Absent,
                mode: LockMode::Update,
            }],
        },
        |txn| write_op(by(txn, 1), &[(A, b"new"), (B, b"new")]),
    ];
    for (at, op) in ops.into_iter().enumerate() {
        let started = || {
            let mut n = Node::new();
            n.write(A, &old.1);
            n
        };
        let (mut there, itself) = (started(), started());
        let (of_leader, own) = (asked(&mut there, op(T1)).expect("told"), hold(&itself, &op(T1)));
        match (of_leader, own.expect("alone with its keys")) {
            (RowReply::Written(_), RowReply::Written(_)) => {}
            (RowReply::Locked(_, none, told), RowReply::Locked(_, nobody, own)) => {
                assert!(none.is_empty() && nobody.is_empty(), "{at}");
                assert_eq!(told, own, "{at}");
            }
            (of_leader, own) => panic!("{at}: {of_leader:?} and {own:?}"),
        }
    }
    // What was not expected is what the leader tells.
    let mut n = Node::new();
    n.write(A, &old.1);
    let expect = Expect::Absent;
    let insert = RowWrite { key: A.to_vec(), op: put(b"new"), expect, mode: LockMode::Update };
    let op = RowOp::Write { by: by(T1, 1), writes: vec![insert] };
    assert_eq!(hold(&n, &op), Err(Asks::Refused));
    assert!(matches!(asked(&mut n, op), Ok(RowReply::Refused(0, Refusal::Exists(_)))));
}

/// The modes that let others through do so here too, and all of them end together.
#[test]
fn several_hold_a_key_by_themselves_and_through_the_leader() {
    let mut n = Node::new();
    n.write(A, b"old");
    let share = |txn| lock_op(by(txn, 1), &[A], LockMode::KeyShare);
    assert!(is_locked(&hold(&n, &share(T1))));
    assert!(matches!(asked(&mut n, share(T2)), Ok(RowReply::Locked(..))));
    // The one that writes a value that keeps the key goes along with them.
    assert!(is_written(&hold(&n, &write_op(by(T3, 1), &[(A, b"new")]))));
    commit(&mut n, T3, &[wrote(A, 1)]).expect("committed");
    assert_eq!(n.get(A), Some(b"new".to_vec()));
    let mode = LockMode::KeyShare;
    assert_eq!(holders(&mut n, A), [(T1, mode), (T2, mode)]);
    release(&mut n, T1, &[A]);
    assert_eq!(holders(&mut n, A), [(T2, mode)]);
    assert!(commit(&mut n, T2, &[held(A, mode)]).is_some());
    assert_eq!(holders(&mut n, A), []);
}

/// Of the keys of a request, all or none.
#[test]
fn one_key_in_the_way_leaves_them_all() {
    let mut n = Node::new();
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(B, b"one")]))));
    assert_eq!(hold(&n, &write_op(by(T2, 1), &[(A, b"x"), (B, b"x")])), Err(Asks::Refused));
    assert_eq!(hold(&n, &lock_op(by(T2, 1), &[A, B], LockMode::Share)), Err(Asks::Refused));
    assert_eq!(holders(&mut n, A), []);
}

/// What a savepoint undid goes, and what was before it stays.
#[test]
fn what_was_undone_goes() {
    let mut n = Node::new();
    n.write(A, b"old");
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(A, b"one")]))));
    let again = Writer { had: vec![wrote(A, 1)], keep: vec![2], ..by(T1, 3) };
    assert!(is_written(&hold(&n, &write_op(again, &[(A, b"three")]))));
    // The savepoint is undone, which the leader is told as always, and then it writes another key.
    let undone = vec![(2, 4)];
    let end = RowEnd::Undone(undone.clone());
    let released = asked(&mut n, RowOp::Release { txn: T1, end, keys: vec![A.to_vec()] });
    assert!(matches!(released, Ok(RowReply::Released)));
    let goes_on = Writer { undone: undone.clone(), ..by(T1, 5) };
    assert!(is_written(&hold(&n, &write_op(goes_on, &[(B, b"five")]))));
    let left = vec![wrote(A, 1), wrote(B, 5)];
    let committed = asked(&mut n, RowOp::Commit { txn: T1, left, undone, floor: ZERO });
    assert!(matches!(committed, Ok(RowReply::Committed(Some(_)))), "{committed:?}");
    assert_eq!((n.get(A), n.get(B)), (Some(b"one".to_vec()), Some(b"five".to_vec())));
}

/// The leader takes the latch of a key before it looks at who has it: from there on nobody else changes it.
#[test]
fn a_request_with_the_latch_goes_first() {
    let mut n = Node::new();
    n.write(A, b"old");
    let op = write_op(by(T2, 1), &[(A, b"two")]);
    let (seen, looked) = look(&n, &op);
    // A write in the log has its latch until it is applied.
    let logged = Writer { in_memory: false, ..by(T1, 1) };
    let id = send(&mut n, write_op(logged, &[(A, b"one")]));
    assert_eq!(seen.take(&op, looked, || n.now, n.wall()), Err(Asks::Latched));
    assert_eq!(hold(&n, &op), Err(Asks::Latched));
    let other = write_op(by(T2, 1), &[(B, b"two")]);
    assert!(is_written(&hold(&n, &other)), "of another key it has none");
    n.answer(id).expect("written");
    // Then it is in the log, where only the core looks.
    assert_eq!(hold(&n, &op), Err(Asks::Provisional));
}

/// A write that was applied while the session read is in what it read or let its latch go since.
#[test]
fn a_write_let_go_while_it_read_sends_it_to_the_leader() {
    let mut n = Node::new();
    n.write(A, b"old");
    let op = write_op(by(T2, 1), &[(A, b"two")]);
    let (seen, looked) = look(&n, &op);
    let other = write_op(by(T2, 1), &[(b"\x01c", b"two")]);
    let (_, beside) = look(&n, &other);
    n.write(A, b"new");
    assert_eq!(seen.take(&op, looked, || n.now, n.wall()), Err(Asks::Latched));
    assert!(is_written(&seen.take(&other, beside, || n.now, n.wall())), "its key is another");
    assert!(is_written(&hold(&n, &op)), "it reads what there is now");
}

/// Those who wait for a key have it in the order they came, and one that comes later goes behind them.
#[test]
fn it_goes_before_nobody_who_waits() {
    let mut n = Node::new();
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(A, b"one")]))));
    let wait = RowOp::Wait { txn: T2, mode: MODE, key: A.to_vec(), in_turn: true, for_ms: 60_000 };
    let id = send(&mut n, wait);
    n.settle();
    let write = |txn| write_op(by(txn, 1), &[(A, b"next")]);
    assert_eq!(hold(&n, &write(T3)), Err(Asks::Awaited));
    release(&mut n, T1, &[A]);
    n.answer(id).expect("woken");
    // The key is free, and it is the turn of the one that waits.
    assert_eq!(hold(&n, &write(T3)), Err(Asks::Awaited));
    assert!(matches!(asked(&mut n, write(T2)), Ok(RowReply::Written(_))));
    commit(&mut n, T2, &[wrote(A, 1)]).expect("committed");
    assert!(is_written(&hold(&n, &write(T3))), "nobody waits any more");
}

/// Lets some time go by, with sessions that read outside the core of the range as they do then.
fn go_by(n: &mut Node, ms: u64) {
    let until = n.now + Nanos::from_millis(ms);
    while n.now < until {
        let now = n.now;
        n.host.read_outside(G, now);
        n.settle();
    }
}

/// One that stopped waiting without a word is in the way for a while.
#[test]
fn one_that_waited_and_went_is_forgotten() {
    let mut n = Node::new();
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(A, b"one")]))));
    let wait = RowOp::Wait { txn: T2, mode: MODE, key: A.to_vec(), in_turn: true, for_ms: 50 };
    send(&mut n, wait);
    n.settle();
    release(&mut n, T1, &[A]);
    let write = write_op(by(T3, 1), &[(A, b"next")]);
    assert_eq!(hold(&n, &write), Err(Asks::Awaited));
    go_by(&mut n, 1_500);
    assert!(is_written(&hold(&n, &write)));
}

#[test]
fn one_that_goes_on_finds_what_it_left_or_asks() {
    let mut n = Node::new();
    let goes_on = |left: Left| Writer { had: vec![left], ..by(T1, 2) };
    // Nothing of it is there: a leader that went took it.
    let op = write_op(goes_on(wrote(A, 1)), &[(A, b"two")]);
    assert_eq!(hold(&n, &op), Err(Asks::Lost));
    assert!(matches!(asked(&mut n, op.clone()), Ok(RowReply::Proved(None))));
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(A, b"one")]))));
    assert!(is_written(&hold(&n, &op)));
    // It locked it and says that it wrote it.
    assert!(is_locked(&hold(&n, &lock_op(by(T1, 1), &[B], MODE))));
    let wrong = write_op(goes_on(wrote(B, 1)), &[(B, b"two")]);
    assert_eq!(hold(&n, &wrong), Err(Asks::Lost));
}

#[test]
fn what_is_not_here_or_not_in_memory_is_of_the_leader() {
    let mut n = Node::new();
    n.write(A, b"old");
    let ops = [
        write_op(Writer { in_memory: false, ..by(T1, 1) }, &[(A, b"one")]),
        RowOp::Decided { txn: T1, key: A.to_vec() },
        RowOp::Commit { txn: T1, left: vec![wrote(A, 1)], undone: Vec::new(), floor: ZERO },
    ];
    for op in &ops {
        assert_eq!(hold(&n, op), Err(Asks::Logged));
        assert_eq!(view(&n).look(&mut ViewCache::default(), op).err(), Some(Asks::Logged));
    }
    let (seen, looked) = look(&n, &write_op(by(T1, 1), &[(A, b"one")]));
    assert_eq!(seen.take(&ops[1], looked, || n.now, n.wall()), Err(Asks::Logged));
    let outside = write_op(by(T1, 1), &[(A, b"one"), (b"\x05", b"one")]);
    assert_eq!(hold(&n, &outside), Err(Asks::Elsewhere));
    let late = view(&n).hold(
        &mut ViewCache::default(),
        &write_op(by(T1, 1), &[(A, b"one")]),
        || LATE,
        n.wall(),
    );
    assert_eq!(late, Err(Asks::Expired));
    assert_eq!(holders(&mut n, A), [], "it did none of it");
}

/// A block that is in a file and not in memory is read by the core.
#[test]
fn a_block_that_is_not_in_memory_is_of_the_leader() {
    let lsm = LsmConfig {
        dir: "core-00/lsm".into(),
        // The flush leaves its blocks out of the cache: the first read of each asks for it.
        keep_written: false,
        ..LsmConfig::default()
    };
    let mut n = Node::with_lsm(lsm);
    n.write(A, b"one");
    n.host.lsm().borrow_mut().flush();
    n.settle();
    n.write(B, b"two");
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(B, b"new")]))), "it is in the memtable");
    let write = write_op(by(T2, 1), &[(A, b"new")]);
    assert_eq!(hold(&n, &write), Err(Asks::Blocks));
    assert!(matches!(asked(&mut n, write.clone()), Ok(RowReply::Written(_))));
    release(&mut n, T2, &[A]);
    assert!(is_written(&hold(&n, &write)), "the core left the block in the cache");
}

/// Each way for a range to change hands: from there on nobody adds anything, and what was there goes to the log.
#[test]
fn nobody_adds_anything_to_a_range_that_changes_hands() {
    type Leave = fn(&mut Node);
    let ways: [(&str, Leave); 4] = [
        ("a handover", |n| {
            let now = n.now;
            n.host.may_leave(G, now);
        }),
        ("a split", |n| assert!(n.host.split(G, b"\x01m", GroupId(8)))),
        ("a merge", |n| assert!(n.host.freeze(G, 5))),
        ("another core", |n| n.host.set_moving([G])),
    ];
    for (name, leave) in ways {
        let mut n = Node::new();
        assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(A, b"one")]))), "{name}");
        let other = write_op(by(T2, 1), &[(B, b"two")]);
        let (seen, looked) = look(&n, &other);
        leave(&mut n);
        let (now, wall) = (n.now, n.wall());
        n.host.poll(&mut n.core, now, wall);
        assert_eq!(seen.take(&other, looked, || now, wall), Err(Asks::Closed), "{name}");
        n.settle();
        // What it had is in the log.
        let read = teseladb_range::push::read_visible(
            n.host.lsm(),
            A,
            (far(), None),
            &teseladb_range::push::TxnView { own: Some(T1), ..Default::default() },
        );
        assert_eq!(read.unwrap().unwrap().map(|(_, v)| v), Some(b"one".to_vec()), "{name}");
    }
}

/// The table opens again for the keys that a split left, and who still has the view of before does not write in it a key
/// that is of the other range now.
#[test]
fn a_view_from_before_a_split_does_not_write_in_what_is_left() {
    let mut n = Node::new();
    let (moved, stays) =
        (write_op(by(T1, 1), &[(b"\x02", b"x")]), write_op(by(T1, 1), &[(A, b"x")]));
    let (seen, looked) = look(&n, &moved);
    let (_, near) = look(&n, &stays);
    assert!(n.host.split(G, b"\x01m", GroupId(8)));
    n.settle();
    assert_eq!(n.host.take_splits().len(), 1, "it was cut");
    n.settle();
    let now = n.now;
    // As if no time had gone by: the view still holds.
    assert_eq!(seen.take(&moved, looked, || Nanos::ZERO, WALL), Err(Asks::Closed));
    assert_eq!(seen.take(&stays, near, || Nanos::ZERO, WALL), Err(Asks::Closed));
    assert!(is_written(&view(&n).hold(&mut ViewCache::default(), &stays, || now, n.wall())));
    assert_eq!(hold(&n, &moved), Err(Asks::Elsewhere));
}

/// A leader that goes takes what it had with it, and who has its view adds nothing to it.
#[test]
fn the_view_of_a_leader_that_went_takes_nothing() {
    let mut n = Node::new();
    let op = write_op(by(T1, 1), &[(A, b"one")]);
    let (seen, looked) = look(&n, &op);
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(B, b"one")]))));
    n.host.remove_range(G);
    let taken = seen.take(&op, looked, || Nanos::ZERO, WALL);
    assert!(matches!(taken, Err(Asks::Closed | Asks::Expired)), "{taken:?}");
}

/// What stays in memory for long goes to the log without anyone asking for it.
#[test]
fn what_lasts_goes_to_the_log() {
    let mut n = Node::new();
    let before = entries(&n);
    assert!(is_written(&hold(&n, &write_op(by(T1, 1), &[(A, b"one")]))));
    go_by(&mut n, 1_500);
    assert_eq!(entries(&n), before + 1);
    let more = Writer { had: vec![wrote(A, 1)], ..by(T1, 2) };
    assert_eq!(hold(&n, &write_op(more, &[(A, b"two")])), Err(Asks::Provisional));
}

/// A lock that a statement takes over a value that changed since it read it says so.
#[test]
fn it_tells_the_value_that_took_the_place_of_the_expected_one() {
    let mut n = Node::new();
    n.write(A, b"old");
    n.write(A, b"new");
    let expect = vec![Expect::Write(b"old".to_vec())];
    let op = RowOp::Lock { by: by(T1, 1), mode: MODE, keys: vec![A.to_vec()], expect, give: false };
    let Ok(RowReply::Locked(at, refused, sights)) = hold(&n, &op) else { panic!("not locked") };
    assert_eq!((at, refused), (ZERO, Vec::new()));
    let [(0, Sight::Value { value, .. })] = sights.as_slice() else { panic!("{sights:?}") };
    assert_eq!(value.as_ref().map(|v| v.as_slice()), Some(b"new".as_slice()));
}

#[test]
fn each_reason_has_its_name_and_is_counted() {
    let names: std::collections::BTreeSet<_> = Asks::ALL.iter().map(|a| a.label()).collect();
    assert_eq!(names.len(), Asks::ALL.len());
    let before = teseladb_range::view::writes::asks_counts();
    Asks::ALL.iter().for_each(|a| a.count());
    let after = teseladb_range::view::writes::asks_counts();
    assert!(before.iter().zip(after).all(|(before, after)| after > *before));
}
