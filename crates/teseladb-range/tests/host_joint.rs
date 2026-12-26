//! The part of a range in the commit of a transaction over several ranges of its node (033 FR-022,
//! `spec/tla/JointCommit.tla`): every range writes its entry at one mark or none does, a range that cannot do its part
//! says so at once, and one that is ready keeps its keys and its bounds until its part is applied.

mod txn_node;

use std::sync::Arc;

use teseladb_hlc::Hlc;
use teseladb_lsm::LsmConfig;
use teseladb_multiraft::{Joint, Stands};
use teseladb_range::host::{
    JOINT_WAIT, JoinRefusal, JoinReq, RangeError, Reply, ReqId, TxnOp, TxnReq,
};
use teseladb_range::intents::TxnId;
use teseladb_range::read::ReadConcern;
use teseladb_range::rows::{Expect, Left, LockMode, RowOp, RowReply, RowWrite, Writer};
use teseladb_types::GroupId;
use txn_node::*;

const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
/// The second range of the core, over `[02, 03)`, and where the first one ends.
const H: GroupId = GroupId(9);
const MID: &[u8] = b"\x02";
const C: &[u8] = b"\x02c";

/// A core that leads two ranges, `G` over `[01, 02)` and `H` over `[02, 03)`.
fn node() -> Node {
    let lsm = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
    let mut n = Node::over(lsm, (START, MID));
    n.add_range(H, (MID, END));
    n
}

/// A commit of the two ranges, with something to write in each.
fn both(name: u128) -> Arc<Joint> {
    Arc::new(Joint::new(name, vec![0], 2, 2))
}

fn by(txn: TxnId, order: u32) -> Writer {
    Writer { txn, order, undone: Vec::new(), keep: Vec::new(), in_memory: true, had: Vec::new() }
}

fn said(r: Result<Reply, RangeError>) -> RowReply {
    match r {
        Ok(Reply::Rows(r)) => *r,
        other => panic!("{other:?}"),
    }
}

fn committed(r: Result<Reply, RangeError>) -> Option<Hlc> {
    match said(r) {
        RowReply::Committed(at) => at,
        other => panic!("{other:?}"),
    }
}

/// Sends a request to a range and does not run the disk: what is proposed stays on its way to the log.
fn send(n: &mut Node, g: GroupId, op: RowOp) -> ReqId {
    let (now, wall) = (n.now, n.wall());
    let req = TxnReq { g, op: TxnOp::Rows(Box::new(op)), wc: MAJORITY };
    let id = n.host.txn(&mut n.core, req, now, wall);
    step(n);
    id
}

fn ask(n: &mut Node, g: GroupId, op: RowOp) -> RowReply {
    let id = send(n, g, op);
    said(n.answer(id))
}

fn write(n: &mut Node, g: GroupId, by: Writer, key: &[u8], value: &[u8]) {
    let mode = LockMode::NoKeyUpdate;
    let w = RowWrite { key: key.to_vec(), op: put(value), expect: Expect::Any, mode };
    let r = ask(n, g, RowOp::Write { by, writes: vec![w] });
    assert!(matches!(r, RowReply::Written(_)), "{r:?}");
}

fn lock(n: &mut Node, g: GroupId, by: Writer, key: &[u8]) -> RowReply {
    let mode = LockMode::Update;
    ask(n, g, RowOp::Lock { by, mode, keys: vec![key.to_vec()], expect: Vec::new(), give: false })
}

fn is_locked(r: &RowReply) -> bool {
    matches!(r, RowReply::Locked(_, refused, _) if refused.is_empty())
}

fn wrote(key: &[u8], order: u32) -> Left {
    Left { key: key.to_vec(), mode: LockMode::NoKeyUpdate, order: Some(order) }
}

fn proved(n: &mut Node, g: GroupId, txn: TxnId, left: Left) -> Option<Hlc> {
    match ask(n, g, RowOp::Prove { txn, left: vec![left] }) {
        RowReply::Proved(at) => at,
        other => panic!("{other:?}"),
    }
}

fn decided(n: &mut Node, g: GroupId, txn: TxnId, key: &[u8]) -> Option<Hlc> {
    match ask(n, g, RowOp::Decided { txn, key: key.to_vec() }) {
        RowReply::Committed(at) => at,
        other => panic!("{other:?}"),
    }
}

/// The part of a range in a commit: the request, which is answered once the commit ended.
fn part(n: &mut Node, g: GroupId, left: Left, joint: &Arc<Joint>) -> ReqId {
    let writes = left.order.is_some();
    let req = JoinReq {
        g,
        txn: T1,
        left: vec![left],
        undone: Vec::new(),
        floor: ZERO,
        joint: joint.clone(),
        writes,
        wc: MAJORITY,
    };
    let (now, wall) = (n.now, n.wall());
    let id = n.host.join(&mut n.core, req, None, (now, wall));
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

fn entries(n: &Node) -> (u64, u64) {
    (n.core.last_index(G).unwrap(), n.core.last_index(H).unwrap())
}

fn read(n: &mut Node, g: GroupId, key: &[u8]) -> ReqId {
    let (now, wall) = (n.now, n.wall());
    n.host.get(&mut n.core, g, key, ReadConcern::Majority, now, wall)
}

fn value(r: Result<Reply, RangeError>) -> Option<Vec<u8>> {
    match r {
        Ok(Reply::Value { value, .. }) => value.map(|(_, v)| v),
        other => panic!("{other:?}"),
    }
}

/// Why the ranges of the core refused their parts since the last time.
fn refusals(n: &mut Node) -> Vec<JoinRefusal> {
    n.host.take_joint_refusals().into_iter().map(|(_, why)| why).collect()
}

#[test]
fn a_transaction_over_two_ranges_commits_with_an_entry_in_each_at_one_mark() {
    let mut n = node();
    write(&mut n, G, by(T1, 1), A, b"one");
    write(&mut n, H, by(T1, 2), C, b"two");
    let before = entries(&n);
    let joint = both(1);
    let first = part(&mut n, G, wrote(A, 1), &joint);
    assert_eq!(joint.stands(), Stands::Open);
    assert!(reply(&mut n, first).is_none(), "it waits for the other range");
    assert_eq!(entries(&n), before, "nothing is in the log yet");

    let second = part(&mut n, H, wrote(C, 2), &joint);
    assert_eq!(joint.stands(), Stands::Complete);
    let at = committed(n.answer(first)).expect("committed");
    assert_eq!(committed(n.answer(second)), Some(at));
    assert_eq!(entries(&n), (before.0 + 1, before.1 + 1));
    let (a, c) = (read(&mut n, G, A), read(&mut n, H, C));
    assert_eq!(value(n.answer(a)), Some(b"one".to_vec()));
    assert_eq!(value(n.answer(c)), Some(b"two".to_vec()));
    // Who lost its answer finds how it ended in either range.
    assert_eq!(decided(&mut n, G, T1, A), Some(at));
    assert_eq!(decided(&mut n, H, T1, C), Some(at));
    assert!(refusals(&mut n).is_empty());
    // It holds nothing.
    assert!(is_locked(&lock(&mut n, G, by(T2, 1), A)));
    assert!(is_locked(&lock(&mut n, H, by(T2, 2), C)));
}

/// Its entry there is on its way to the log with the latch of the key: the part does not wait for it. The range that was
/// ready lets go, and what the transaction has in its memory is there for its record.
#[test]
fn a_part_that_finds_a_key_latched_refuses_and_no_range_commits() {
    let mut n = node();
    write(&mut n, G, by(T1, 1), A, b"one");
    write(&mut n, H, by(T1, 2), C, b"two");
    let joint = both(1);
    let ready = part(&mut n, H, wrote(C, 2), &joint);
    let proving = send(&mut n, G, RowOp::Prove { txn: T1, left: vec![wrote(A, 1)] });
    let before = entries(&n);

    let refused = part(&mut n, G, wrote(A, 1), &joint);
    assert_eq!(joint.stands(), Stands::Refused);
    assert_eq!(reply(&mut n, refused).map(committed), Some(None), "it is told at once");
    assert_eq!(committed(n.answer(ready)), None, "the one that was ready lets go");
    assert!(matches!(said(n.answer(proving)), RowReply::Proved(Some(_))));
    assert_eq!(entries(&n), before);
    assert_eq!(refusals(&mut n), [JoinRefusal::Latched, JoinRefusal::Elsewhere]);
    assert!(proved(&mut n, H, T1, wrote(C, 2)).is_some(), "it is all there for its record");
    assert_eq!(decided(&mut n, H, T1, C), None);
}

#[test]
fn a_part_of_a_transaction_with_something_in_the_log_refuses() {
    let mut n = node();
    write(&mut n, G, Writer { in_memory: false, ..by(T1, 1) }, A, b"one");
    write(&mut n, H, by(T1, 2), C, b"two");
    let before = entries(&n);
    let joint = both(1);
    let first = part(&mut n, G, wrote(A, 1), &joint);
    assert_eq!(reply(&mut n, first).map(committed), Some(None));
    assert_eq!(joint.stands(), Stands::Refused);
    // A range gets ready for no commit that another one refused.
    let second = part(&mut n, H, wrote(C, 2), &joint);
    assert_eq!(reply(&mut n, second).map(committed), Some(None));
    assert_eq!(entries(&n), before);
    assert_eq!(refusals(&mut n), [JoinRefusal::Lost, JoinRefusal::Elsewhere]);
}

#[test]
fn a_range_where_it_only_locked_rows_writes_nothing_and_lets_go_of_them() {
    let mut n = node();
    write(&mut n, G, by(T1, 1), A, b"one");
    assert!(is_locked(&lock(&mut n, H, by(T1, 2), C)));
    let before = entries(&n);
    let joint = Arc::new(Joint::new(1, vec![0], 2, 1));
    let held = Left { key: C.to_vec(), mode: LockMode::Update, order: None };
    let locked = part(&mut n, H, held, &joint);
    let written = part(&mut n, G, wrote(A, 1), &joint);
    let at = committed(n.answer(written)).expect("committed");
    assert_eq!(committed(n.answer(locked)), Some(at));
    assert_eq!(entries(&n), (before.0 + 1, before.1));
    assert!(is_locked(&lock(&mut n, H, by(T2, 1), C)), "its lock went");
}

/// A leader may refuse until every range is ready, and not after: a range that had a part ready and changed hands would
/// leave the commit in some ranges only.
#[test]
fn a_range_with_a_part_does_not_change_hands_until_it_is_applied() {
    type Leaves = fn(&mut Node) -> bool;
    let ways: [(&str, Leaves); 2] = [
        ("a handover", |n| {
            let now = n.now;
            n.host.may_leave(G, now)
        }),
        ("a split", |n| {
            n.host.split(G, b"\x01m", GroupId(8));
            n.host.split_phase(G) != Some("draining")
        }),
    ];
    for (name, leaves) in ways {
        let mut n = node();
        write(&mut n, G, by(T1, 1), A, b"one");
        write(&mut n, H, by(T1, 2), C, b"two");
        let joint = both(1);
        let ready = part(&mut n, G, wrote(A, 1), &joint);
        assert!(!leaves(&mut n), "{name}");
        step(&mut n);
        assert!(!leaves(&mut n), "{name}: it waits for the part that is ready");
        // Every range is ready: its part is in the log, and the memory of the leader no longer has it.
        let other = part(&mut n, H, wrote(C, 2), &joint);
        assert_eq!(joint.stands(), Stands::Complete, "{name}");
        assert!(!leaves(&mut n), "{name}: it waits for the part that is not applied");
        let at = committed(n.answer(ready)).expect(name);
        assert_eq!(committed(n.answer(other)), Some(at), "{name}");
        n.settle();
        assert!(leaves(&mut n), "{name}: its part is applied");
    }
}

#[test]
fn a_range_that_is_about_to_change_hands_gets_ready_for_no_commit() {
    let mut n = node();
    write(&mut n, G, by(T1, 1), A, b"one");
    let now = n.now;
    assert!(!n.host.may_leave(G, now));
    let joint = both(1);
    let first = part(&mut n, G, wrote(A, 1), &joint);
    assert_eq!(reply(&mut n, first).map(committed), Some(None));
    assert_eq!(joint.stands(), Stands::Refused);
    assert_eq!(refusals(&mut n), [JoinRefusal::Leaving]);
}

#[test]
fn a_part_that_waits_long_for_the_others_refuses_and_lets_go_of_its_keys() {
    let mut n = node();
    write(&mut n, G, by(T1, 1), A, b"one");
    let before = entries(&n);
    let joint = both(1);
    let ready = part(&mut n, G, wrote(A, 1), &joint);
    n.now = n.now + JOINT_WAIT;
    assert_eq!(committed(n.answer(ready)), None);
    assert_eq!((joint.stands(), entries(&n)), (Stands::Refused, before));
    assert_eq!(refusals(&mut n), [JoinRefusal::Waited]);
    // Its keys are free and what it had is in the memory: it commits there by itself.
    let alone = RowOp::Commit { txn: T1, left: vec![wrote(A, 1)], undone: Vec::new(), floor: ZERO };
    assert!(matches!(ask(&mut n, G, alone), RowReply::Committed(Some(_))));
    assert_eq!(entries(&n).0, before.0 + 1);
}

/// The commit takes its mark once every range is ready, and nobody knows before that whether a read that comes meanwhile is
/// above it or below: it waits for the part. The view of the range counts the part as an entry that is not applied, so no
/// session reads without it either.
#[test]
fn who_reads_after_a_part_got_ready_waits_for_it() {
    let mut n = node();
    n.write(A, b"old");
    write(&mut n, G, by(T1, 1), A, b"new");
    write(&mut n, H, by(T1, 2), C, b"two");
    let joint = both(1);
    let ready = part(&mut n, G, wrote(A, 1), &joint);
    let reading = read(&mut n, G, A);
    step(&mut n);
    assert!(reply(&mut n, reading).is_none(), "it waits for the part");
    let view = n.host.views().get(G).expect("a view of the range");
    assert!(!view.holds_transactions_at(far()));

    let other = part(&mut n, H, wrote(C, 2), &joint);
    assert!(committed(n.answer(other)).is_some());
    assert!(committed(n.answer(ready)).is_some());
    // Its mark is from before that of the commit, which was taken when every range was ready: it reads what was there.
    assert_eq!(value(n.answer(reading)), Some(b"old".to_vec()));
    let later = read(&mut n, G, A);
    assert_eq!(value(n.answer(later)), Some(b"new".to_vec()));
    n.settle();
    let view = n.host.views().get(G).expect("a view of the range");
    assert!(view.holds_transactions_at(far()), "nothing of it is left to apply");
}
