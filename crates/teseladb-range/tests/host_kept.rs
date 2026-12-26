//! What a leader keeps in its memory of the transactions of SQL (033 FR-004, `spec/tla/KeptWrites.tla`): it is there for
//! everyone, its commit is one entry, and it goes to the log before the range changes hands.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::host::{RangeError, Reply, ReqId, TxnOp, TxnReq};
use teseladb_range::intents::TxnId;
use teseladb_range::rows::{
    Expect, Left, LockMode, Refusal, RowEnd, RowOp, RowReply, RowWrite, Sight, Writer,
};
use teseladb_types::{GroupId, Nanos};
use txn_node::*;

const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
const C: &[u8] = b"\x01c";

fn by(txn: TxnId, order: u32) -> Writer {
    Writer { txn, order, undone: Vec::new(), keep: Vec::new(), in_memory: true, had: Vec::new() }
}

fn ask(n: &mut Node, op: RowOp) -> Result<RowReply, RangeError> {
    match n.txn(TxnOp::Rows(Box::new(op)))? {
        Reply::Rows(r) => Ok(*r),
        other => panic!("{other:?}"),
    }
}

fn rows(n: &mut Node, op: RowOp) -> RowReply {
    ask(n, op).expect("an answer")
}

fn write(n: &mut Node, by: Writer, key: &[u8], v: &[u8]) -> RowReply {
    let mode = LockMode::NoKeyUpdate;
    let w = RowWrite { key: key.to_vec(), op: put(v), expect: Expect::Any, mode };
    rows(n, RowOp::Write { by, writes: vec![w] })
}

fn lock(n: &mut Node, by: Writer, key: &[u8], mode: LockMode) -> RowReply {
    rows(n, RowOp::Lock { by, mode, keys: vec![key.to_vec()], expect: Vec::new(), give: false })
}

fn wrote(key: &[u8], order: u32) -> Left {
    Left { key: key.to_vec(), mode: LockMode::NoKeyUpdate, order: Some(order) }
}

fn held(key: &[u8], mode: LockMode) -> Left {
    Left { key: key.to_vec(), mode, order: None }
}

fn commit(n: &mut Node, txn: TxnId, left: &[Left], undone: &[(u32, u32)]) -> Option<Hlc> {
    let op = RowOp::Commit { txn, left: left.to_vec(), undone: undone.to_vec(), floor: ZERO };
    match rows(n, op) {
        RowReply::Committed(at) => at,
        other => panic!("{other:?}"),
    }
}

fn decided(n: &mut Node, txn: TxnId) -> Option<Hlc> {
    match rows(n, RowOp::Decided { txn, key: A.to_vec() }) {
        RowReply::Committed(at) => at,
        other => panic!("{other:?}"),
    }
}

fn proved(n: &mut Node, txn: TxnId, left: &[Left]) -> Option<Hlc> {
    match rows(n, RowOp::Prove { txn, left: left.to_vec() }) {
        RowReply::Proved(at) => at,
        other => panic!("{other:?}"),
    }
}

fn is_written(r: &RowReply) -> bool {
    matches!(r, RowReply::Written(_))
}

fn is_locked(r: &RowReply) -> bool {
    matches!(r, RowReply::Locked(_, refused, _) if refused.is_empty())
}

fn entries(n: &Node) -> u64 {
    n.core.last_index(G).unwrap()
}

#[test]
fn a_transaction_of_one_range_is_one_entry() {
    let mut n = Node::new();
    n.write(A, b"old");
    let before = entries(&n);
    assert!(is_locked(&lock(&mut n, by(T1, 1), A, LockMode::NoKeyUpdate)));
    let had = vec![held(A, LockMode::NoKeyUpdate)];
    assert!(is_written(&write(&mut n, Writer { had, ..by(T1, 2) }, A, b"one")));
    assert!(is_written(&write(&mut n, by(T1, 3), B, b"two")));
    assert_eq!(entries(&n), before, "nothing went to the log");
    assert_eq!(n.get(A), Some(b"old".to_vec()));
    assert_eq!(decided(&mut n, T1), None);

    let left = [wrote(A, 2), wrote(B, 3)];
    let at = commit(&mut n, T1, &left, &[]).expect("committed");
    assert_eq!(entries(&n), before + 1);
    assert_eq!(n.get(A), Some(b"one".to_vec()));
    assert_eq!(n.get(B), Some(b"two".to_vec()));
    // Its answer was lost and it is asked for again: it is as it was, and nothing is written.
    assert_eq!(commit(&mut n, T1, &left, &[]), Some(at));
    assert_eq!(decided(&mut n, T1), Some(at));
    assert_eq!(entries(&n), before + 1);
    // It holds nothing.
    assert!(is_locked(&lock(&mut n, by(T2, 1), A, LockMode::Update)));
}

#[test]
fn others_find_what_is_only_in_memory() {
    let mut n = Node::new();
    n.write(A, b"old");
    write(&mut n, by(T1, 1), A, b"new");
    write(&mut n, by(T1, 1), B, b"born");
    let mode = LockMode::NoKeyUpdate;
    let RowReply::Refused(0, Refusal::Held(holders)) = write(&mut n, by(T2, 1), A, b"x") else {
        panic!("not held")
    };
    assert_eq!((holders[0].txn, holders[0].mode), (T1, mode));
    let RowReply::Locked(_, refused, _) = lock(&mut n, by(T2, 1), A, LockMode::Share) else {
        panic!("not held")
    };
    assert_eq!(refused[0].1[0].txn, T1);
    // Whoever looks at the key sees who writes it, also when it has nothing committed.
    let span = (A.to_vec(), END.to_vec());
    let RowReply::Peeked(keys, None) = rows(&mut n, RowOp::Peek { span: span.clone(), limit: 9 })
    else {
        panic!("not looked at")
    };
    let seen: Vec<_> = keys.iter().map(|p| (p.key.as_slice(), p.writing.clone())).collect();
    let value = |v: &[u8]| Some((T1, vec![(1, Some(v.to_vec()))]));
    assert_eq!(seen, [(A, value(b"new")), (B, value(b"born"))]);
    assert_eq!(keys[0].committed.as_ref().and_then(|(_, v)| v.clone()), Some(b"old".to_vec()));
    // One that looks for whoever may change what it read, whatever the mark.
    let now = Hlc { physical: n.wall(), logical: 0 };
    let refresh = |ever| RowOp::Refresh {
        txn: T2,
        spans: vec![span.clone()],
        from: now,
        to: now,
        above: Vec::new(),
        ever,
    };
    let RowReply::Meets(met) = rows(&mut n, refresh(true)) else { panic!("nobody met") };
    assert_eq!(met[0].txn, T1);
    // A lock that goes with it is there beside its writer's, and the two end on their own.
    assert!(is_locked(&lock(&mut n, by(T2, 1), A, LockMode::KeyShare)));
    assert!(commit(&mut n, T1, &[wrote(A, 1), wrote(B, 1)], &[]).is_some());
    let RowReply::Locked(_, refused, _) = lock(&mut n, by(TxnId(33), 1), A, LockMode::Update)
    else {
        panic!("not held")
    };
    assert_eq!(refused[0].1[0].txn, T2);
}

/// What goes from the memory to the log is found while its entry is not applied. A SERIALIZABLE transaction that missed the
/// name of one that is being prepared would commit against its reads.
#[test]
fn what_is_on_its_way_to_the_log_is_found() {
    let mut n = Node::new();
    n.write(A, b"old");
    write(&mut n, by(T1, 1), B, b"new");
    let send = |n: &mut Node, op: RowOp| {
        let (now, wall) = (n.now, n.wall());
        let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op)), wc: MAJORITY };
        let id = n.host.txn(&mut n.core, req, now, wall);
        n.host.poll(&mut n.core, now, wall);
        id
    };
    let answer = |n: &mut Node, id| match n.answer(id) {
        Ok(Reply::Rows(r)) => *r,
        other => panic!("{other:?}"),
    };
    let span = (A.to_vec(), END.to_vec());
    let mark = Hlc { physical: n.wall(), logical: 0 };
    let proved = send(&mut n, RowOp::Prove { txn: T1, left: vec![wrote(B, 1)] });
    let peeked = send(&mut n, RowOp::Peek { span: span.clone(), limit: 9 });
    // One that is being prepared looks for whoever changes what it read, whatever the mark.
    let refresh = RowOp::Refresh {
        txn: T2,
        spans: vec![span.clone()],
        from: mark,
        to: mark,
        above: Vec::new(),
        ever: true,
    };
    let refreshed = send(&mut n, refresh);
    let writers = |r: RowReply| match r {
        RowReply::Peeked(keys, None) => keys
            .iter()
            .map(|p| (p.writing.as_ref().map(|w| w.0), p.locks.len()))
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(writers(answer(&mut n, peeked)), [(None, 0), (Some(T1), 1)]);
    let RowReply::Meets(met) = answer(&mut n, refreshed) else { panic!("nobody met") };
    assert_eq!(met[0].txn, T1);
    assert!(matches!(answer(&mut n, proved), RowReply::Proved(Some(_))));
    // And once when it is in the log.
    let peek = rows(&mut n, RowOp::Peek { span, limit: 9 });
    assert_eq!(writers(peek), [(None, 0), (Some(T1), 1)]);
}

/// What goes straight to the log is found from when it is answered, though its entry is not applied. A range that is about
/// to change hands keeps nothing: the name of one that was being prepared went to the log and was missed, and a SERIALIZABLE
/// transaction committed against its reads (26-12-2026, seed 18 of `rel-txn`).
#[test]
fn what_went_straight_to_the_log_is_found_since_it_was_answered() {
    let mut n = Node::new();
    n.write(A, b"old");
    let mark = Hlc { physical: n.wall(), logical: 0 };
    let mode = LockMode::NoKeyUpdate;
    let straight = |order| Writer { in_memory: false, ..by(T1, order) };
    let write = RowWrite { key: B.to_vec(), op: put(b"new"), expect: Expect::Any, mode };
    let lock = RowOp::Lock {
        by: straight(2),
        mode,
        keys: vec![C.to_vec()],
        expect: Vec::new(),
        give: false,
    };
    for op in [RowOp::Write { by: straight(1), writes: vec![write] }, lock] {
        let answered = send_soon(&mut n, op);
        let r = reply(&mut n, answered).expect("it does not wait for the disk");
        assert!(matches!(r, Ok(Reply::Rows(r)) if is_written(&r) || is_locked(&r)));
    }
    let there = [(None, 0), (Some(T1), 1), (None, 1)];
    let look = send(&mut n, peek());
    let found = reply(&mut n, look).expect("nor does who looks").unwrap();
    assert_eq!(seen(found), there);
    // One that is being prepared looks for whoever changes what it read, whatever the mark.
    let refresh = RowOp::Refresh {
        txn: T2,
        spans: vec![(START.to_vec(), END.to_vec())],
        from: mark,
        to: mark,
        above: Vec::new(),
        ever: true,
    };
    let refreshed = send(&mut n, refresh);
    let Some(Ok(Reply::Rows(r))) = reply(&mut n, refreshed) else { panic!("no answer") };
    let RowReply::Meets(met) = *r else { panic!("nobody met: {r:?}") };
    assert_eq!(met.iter().map(|h| h.txn).collect::<Vec<_>>(), [T1]);
    // And once when it is applied.
    n.settle();
    let RowReply::Peeked(keys, None) = rows(&mut n, peek()) else { panic!("not looked at") };
    assert_eq!(seen(Reply::Rows(Box::new(RowReply::Peeked(keys, None)))), there);
}

#[test]
fn what_was_undone_goes_and_what_was_before_comes_back() {
    let mut n = Node::new();
    let before = entries(&n);
    write(&mut n, by(T1, 1), A, b"one");
    let again = Writer { keep: vec![2], had: vec![wrote(A, 1)], ..by(T1, 3) };
    write(&mut n, again, A, b"two");
    write(&mut n, by(T1, 3), B, b"gone");
    for key in [A, B] {
        let end = RowEnd::Undone(vec![(2, 4)]);
        let release = RowOp::Release { txn: T1, end, keys: vec![key.to_vec()] };
        assert_eq!(rows(&mut n, release), RowReply::Released);
    }
    assert_eq!(entries(&n), before);
    assert!(is_locked(&lock(&mut n, by(T2, 1), B, LockMode::Update)), "its lock went too");
    assert!(commit(&mut n, T1, &[wrote(A, 1)], &[(2, 4)]).is_some());
    assert_eq!(n.get(A), Some(b"one".to_vec()));
    assert_eq!(n.get(B), None);

    // And one that is undone whole leaves nothing.
    write(&mut n, by(TxnId(33), 1), A, b"three");
    let keys = vec![A.to_vec()];
    rows(&mut n, RowOp::Release { txn: TxnId(33), end: RowEnd::Aborted, keys });
    assert_eq!(commit(&mut n, TxnId(33), &[wrote(A, 1)], &[]), None);
    assert_eq!(n.get(A), Some(b"one".to_vec()));
}

#[test]
fn one_that_has_something_in_the_log_does_not_commit_in_one_entry() {
    let mut n = Node::new();
    let logged = Writer { in_memory: false, ..by(T1, 1) };
    write(&mut n, logged, A, b"one");
    write(&mut n, by(T1, 2), B, b"two");
    let left = [wrote(A, 1), wrote(B, 2)];
    let before = entries(&n);
    assert_eq!(commit(&mut n, T1, &left, &[]), None);
    assert_eq!(entries(&n), before);
    // All of it is there once it is proved, and its commit goes by its record.
    assert!(proved(&mut n, T1, &left).is_some());
    assert_eq!(entries(&n), before + 1);
    assert_eq!(commit(&mut n, T1, &left, &[]), None);
    // The same key goes on in the log, with what the others keep of it untouched.
    let had = vec![wrote(B, 2)];
    assert!(is_written(&write(&mut n, Writer { had, ..by(T1, 3) }, B, b"three")));
    assert_eq!(entries(&n), before + 2);
}

/// What it has goes to the log while its commit travels. Whichever of the two gets first to the leader, the other one finds
/// it done before it looks: all of it is committed with that entry, or nothing is.
#[test]
fn what_goes_to_the_log_while_its_commit_travels_does_not_commit_in_one_entry() {
    let left = || vec![wrote(A, 1), wrote(B, 2)];
    let commit = || RowOp::Commit { txn: T1, left: left(), undone: Vec::new(), floor: ZERO };
    let prove = || RowOp::Prove { txn: T1, left: vec![wrote(A, 1)] };
    let started = || {
        let mut n = Node::new();
        write(&mut n, by(T1, 1), A, b"one");
        write(&mut n, by(T1, 2), B, b"two");
        let before = entries(&n);
        (n, before)
    };
    let said = |n: &mut Node, id| match n.answer(id) {
        Ok(Reply::Rows(r)) => match *r {
            RowReply::Committed(at) | RowReply::Proved(at) => at,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    // One of its keys is on its way to the log.
    let (mut n, before) = started();
    let (proving, committing) = (send(&mut n, prove()), send(&mut n, commit()));
    assert_eq!((entries(&n), reply(&mut n, committing)), (before + 1, None), "it waits for it");
    assert!(said(&mut n, proving).is_some());
    assert_eq!(said(&mut n, committing), None);
    assert_eq!((entries(&n), decided(&mut n, T1)), (before + 1, None));
    let look = send(&mut n, peek());
    assert_eq!(seen(n.answer(look).unwrap()), [(Some(T1), 1); 2], "none of it is committed");
    assert!(proved(&mut n, T1, &left()).is_some(), "it is all there for its record");
    // The entry of its commit is: there is nothing left to take to the log.
    let (mut n, before) = started();
    let (committing, proving) = (send(&mut n, commit()), send(&mut n, prove()));
    assert_eq!(said(&mut n, proving), None);
    assert!(said(&mut n, committing).is_some());
    assert_eq!(entries(&n), before + 1);
    assert_eq!((n.get(A), n.get(B)), (Some(b"one".to_vec()), Some(b"two".to_vec())));
}

/// The one that is about to go gives nothing to lose: each way for a range to change hands puts it first in the log.
#[test]
fn what_is_kept_is_in_the_log_before_the_range_changes_hands() {
    type Leave = fn(&mut Node);
    let ways: [(&str, Leave); 4] = [
        ("a handover", |n| {
            let now = n.now;
            assert!(!n.host.may_leave(G, now));
        }),
        ("a split", |n| assert!(n.host.split(G, b"\x01m", GroupId(8)))),
        ("a merge", |n| assert!(n.host.freeze(G, 5))),
        ("another core", |n| n.host.set_moving([G])),
    ];
    for (name, leave) in ways {
        let mut n = Node::new();
        write(&mut n, by(T1, 1), A, b"one");
        lock(&mut n, by(T1, 2), b"\x01z", LockMode::Share);
        let before = entries(&n);
        leave(&mut n);
        n.settle();
        assert!(entries(&n) > before, "{name}");
        let now = n.now;
        assert!(n.host.may_leave(G, now), "{name}");
        let view = teseladb_range::push::TxnView { own: Some(T1), ..Default::default() };
        let at = Hlc { physical: u64::MAX, logical: 0 };
        let read = teseladb_range::push::read_visible(n.host.lsm(), A, (at, None), &view);
        assert_eq!(read.unwrap().unwrap().map(|(_, v)| v), Some(b"one".to_vec()), "{name}");
    }
    // And nothing new stays in memory meanwhile.
    let mut n = Node::new();
    let now = n.now;
    assert!(n.host.may_leave(G, now));
    let before = entries(&n);
    write(&mut n, by(T1, 1), A, b"one");
    assert_eq!(entries(&n), before + 1);
}

/// Raft may know who leads a range before the host does. It would take rows in its memory while Raft hands the range over, so
/// who asks then has to ask again.
#[test]
fn a_range_whose_leader_the_host_has_not_seen_does_not_go_yet() {
    let mut n = Node::new();
    let now = n.now;
    assert!(n.host.remove_range(G));
    assert!(n.host.may_leave(G, now), "a range it does not have keeps nothing here");
    n.host.add_range(G, Vec::new(), Vec::new());
    assert!(!n.host.may_leave(G, now));
    n.settle();
    assert!(n.host.may_leave(G, now));
    let before = entries(&n);
    write(&mut n, by(T1, 1), A, b"one");
    assert_eq!(entries(&n), before + 1, "nothing stays in memory");
}

#[test]
fn what_lasts_and_what_does_not_fit_go_to_the_log() {
    let mut n = Node::new();
    write(&mut n, by(T1, 1), A, b"one");
    let before = entries(&n);
    n.now = n.now + Nanos::from_millis(1_100);
    n.settle();
    assert_eq!(entries(&n), before + 1);
    assert_eq!(commit(&mut n, T1, &[wrote(A, 1)], &[]), None);

    // The bytes are of all the core: what one ends with is room for the next.
    let mut n = Node::new();
    let big = vec![7; 1 << 20];
    let before = entries(&n);
    let mut txn = 0;
    while entries(&n) == before {
        txn += 1;
        assert!(txn < 40, "it keeps everything");
        let key = [A, &[txn]].concat();
        write(&mut n, by(TxnId(100 + u128::from(txn)), 1), &key, &big);
    }
    assert_eq!(txn, 17);
    let key = [A, &[1][..]].concat();
    assert!(commit(&mut n, TxnId(101), &[wrote(&key, 1)], &[]).is_some());
    let now = entries(&n);
    write(&mut n, by(T1, 1), B, b"small");
    assert_eq!(entries(&n), now);
}

#[test]
fn one_whose_lock_is_gone_does_not_write() {
    let mut n = Node::new();
    let had = vec![held(A, LockMode::NoKeyUpdate)];
    let gone = Writer { had: had.clone(), ..by(T1, 2) };
    assert_eq!(write(&mut n, gone, A, b"one"), RowReply::Proved(None));
    assert_eq!(commit(&mut n, T1, &had, &[]), None);
    assert_eq!(proved(&mut n, T1, &had), None);
}

#[test]
fn who_waits_for_what_is_in_memory_goes_on_when_it_ends() {
    let mut n = Node::new();
    let waits = |n: &mut Node| {
        let mode = LockMode::Update;
        let wait = RowOp::Wait { txn: T2, key: A.to_vec(), mode, for_ms: 60_000, in_turn: false };
        let op = TxnOp::Rows(Box::new(wait));
        let (now, wall) = (n.now, n.wall());
        let id = n.host.txn(&mut n.core, TxnReq { g: G, op, wc: MAJORITY }, now, wall);
        n.settle();
        assert!(n.replies.is_empty());
        id
    };
    let turn = Ok(Reply::Rows(Box::new(RowReply::Turn(true))));
    for txn in [T1, TxnId(33)] {
        write(&mut n, by(txn, 1), A, b"one");
        let id = waits(&mut n);
        let since = n.now;
        match txn == T1 {
            true => assert!(commit(&mut n, txn, &[wrote(A, 1)], &[]).is_some()),
            false => {
                let keys = vec![A.to_vec()];
                rows(&mut n, RowOp::Release { txn, end: RowEnd::Aborted, keys });
            }
        }
        assert_eq!(n.answer(id), turn);
        assert!(n.now.0 - since.0 < Nanos::from_millis(100).0, "it was told, it did not look");
        let give_up = RowOp::Wait {
            txn: T2,
            key: A.to_vec(),
            mode: LockMode::Update,
            for_ms: 0,
            in_turn: false,
        };
        rows(&mut n, give_up);
    }
}

/// Sends a request and does not run the disk: what is proposed stays on its way to the log.
fn send(n: &mut Node, op: RowOp) -> ReqId {
    send_as(n, op, MAJORITY)
}

/// Sends what is answered once it is in the log of the leader, as a session does with what it proves before it commits.
fn send_soon(n: &mut Node, op: RowOp) -> ReqId {
    send_as(n, op, WriteConcern { w: W::Nodes(1), j: false })
}

fn send_as(n: &mut Node, op: RowOp, wc: WriteConcern) -> ReqId {
    let (now, wall) = (n.now, n.wall());
    let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op)), wc };
    let id = n.host.txn(&mut n.core, req, now, wall);
    step(n);
    id
}

/// What a node does without its disk.
fn step(n: &mut Node) {
    let (now, wall) = (n.now, n.wall());
    n.core.on_tick(now, wall);
    for (op, r) in n.core.drain_actions().done {
        n.host.on_done(&mut n.core, op, r);
    }
    n.host.poll(&mut n.core, now, wall);
    let replies = n.host.take_replies();
    n.replies.extend(replies);
}

fn reply(n: &mut Node, id: ReqId) -> Option<Result<Reply, RangeError>> {
    let at = n.replies.iter().position(|(r, _)| *r == id)?;
    Some(n.replies.remove(at).1)
}

/// Who writes and how many locks there are in each key of the range.
fn seen(r: Reply) -> Vec<(Option<TxnId>, usize)> {
    match r {
        Reply::Rows(r) => match *r {
            RowReply::Peeked(keys, None) => {
                keys.iter().map(|p| (p.writing.as_ref().map(|w| w.0), p.locks.len())).collect()
            }
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn peek() -> RowOp {
    RowOp::Peek { span: (START.to_vec(), END.to_vec()), limit: 9 }
}

/// Nobody knows how an entry ended when its time is over, and the leader is the same: what it takes to the log is seen
/// until the entry is applied, and once after that.
#[test]
fn what_an_entry_of_unknown_outcome_takes_is_seen_until_it_is_applied() {
    let mut n = Node::new();
    write(&mut n, by(T1, 1), A, b"one");
    let prove = send(&mut n, RowOp::Prove { txn: T1, left: vec![wrote(A, 1)] });
    n.now = n.now + Nanos::from_secs(6);
    step(&mut n);
    assert!(matches!(reply(&mut n, prove), Some(Err(RangeError::Timeout))));
    let look = send(&mut n, peek());
    let found = reply(&mut n, look).expect("it does not wait for the disk").unwrap();
    assert_eq!(seen(found), [(Some(T1), 1)]);

    // The disk answers and the entry is applied: the log has it, and the memory no longer does.
    n.settle();
    let look = send(&mut n, peek());
    let found = n.answer(look).unwrap();
    assert_eq!(seen(found), [(Some(T1), 1)]);
    let end = RowEnd::Aborted;
    let left = vec![A.to_vec()];
    rows(&mut n, RowOp::Release { txn: T1, end, keys: left });
    let look = send(&mut n, peek());
    let found = n.answer(look).unwrap();
    assert!(seen(found).iter().all(|k| *k == (None, 0)), "it was left behind");
}

/// An entry that is refused when it is proposed takes nothing away: it is in the memory and goes in a later one.
#[test]
fn what_a_refused_entry_would_take_stays_in_memory() {
    let mut n = Node::new();
    write(&mut n, by(T1, 1), A, &vec![7; 2 << 20]);
    let before = entries(&n);
    // The log takes no more until what it has is written.
    let big = RowWrite {
        key: B.to_vec(),
        op: put(&vec![7; 31 << 20]),
        expect: Expect::Any,
        mode: LockMode::NoKeyUpdate,
    };
    send(&mut n, RowOp::Write { by: Writer { in_memory: false, ..by(T2, 1) }, writes: vec![big] });
    assert_eq!(entries(&n), before + 1);
    let left = vec![wrote(A, 1)];
    let refused = send(&mut n, RowOp::Prove { txn: T1, left: left.clone() });
    assert_eq!(entries(&n), before + 1);
    let answer = reply(&mut n, refused);
    assert!(matches!(answer, Some(Err(RangeError::Overloaded))), "{answer:?}");
    n.settle();
    assert!(commit(&mut n, T1, &left, &[]).is_some(), "it is in memory as it was");
    assert_eq!(n.get(A).map(|v| v.len()), Some(2 << 20));
}

/// What is on its way to the log is in the memory of the core as what is kept: it counts for its limit until it is applied.
#[test]
fn what_is_on_its_way_to_the_log_counts_for_the_limit_of_memory() {
    let mut n = Node::new();
    let mib = vec![7; 1 << 20];
    let key = |i: u8| [A, &[i]].concat();
    let left: Vec<Left> = (0..16).map(|i| wrote(&key(i), u32::from(i) + 1)).collect();
    for i in 0..16 {
        write(&mut n, by(T1, u32::from(i) + 1), &key(i), &mib);
    }
    let before = entries(&n);
    let prove = send(&mut n, RowOp::Prove { txn: T1, left });
    assert_eq!(entries(&n), before + 1);
    let small = |txn, key: Vec<u8>| {
        let mode = LockMode::NoKeyUpdate;
        let w = RowWrite { key, op: put(b"small"), expect: Expect::Any, mode };
        RowOp::Write { by: by(txn, 1), writes: vec![w] }
    };
    let full = send(&mut n, small(T2, key(100)));
    assert_eq!(entries(&n), before + 2, "there is no room for it");
    n.answer(prove).unwrap();
    n.answer(full).unwrap();
    // Applied, it leaves its room.
    let before = entries(&n);
    let kept = send(&mut n, small(TxnId(33), key(101)));
    n.answer(kept).unwrap();
    assert_eq!(entries(&n), before);
}

/// Whoever locks a row that it read asks for its value only once (033, `SELECT FOR UPDATE`): the lock says whether it is still
/// the one that it read, and which one is there if not, from the memory of the leader and from the log.
#[test]
fn a_lock_gives_the_value_of_a_row_that_changed() {
    let mut n = Node::new();
    n.write(A, b"n1-a");
    n.write(B, b"n1-b");
    let asks = |n: &mut Node, by: Writer, give| {
        let expect = vec![Expect::Write(b"n0".to_vec()), Expect::Write(b"n1".to_vec())];
        let keys = vec![A.to_vec(), B.to_vec()];
        match rows(n, RowOp::Lock { by, mode: LockMode::Update, keys, expect, give }) {
            RowReply::Locked(_, refused, sights) if refused.is_empty() => sights,
            other => panic!("{other:?}"),
        }
    };
    let has = |v: &[u8], own, expected| Sight::Value { value: Some(v.to_vec()), own, expected };
    assert_eq!(asks(&mut n, by(T1, 1), false), [(0, has(b"n1-a", false, false))]);
    assert!(is_written(&write(&mut n, by(T1, 2), A, b"n2")));
    let all = [(0, has(b"n2", true, false)), (1, has(b"n1-b", false, true))];
    assert_eq!(asks(&mut n, by(T1, 3), true), all);
    // The same when it is in the log.
    let direct = |order| Writer { in_memory: false, ..by(T1, order) };
    assert_eq!(asks(&mut n, direct(4), true), all);
}
