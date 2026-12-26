//! What a leader was taking from its memory to the log when another leader took the index of that entry (033 FR-004,
//! `spec/tla/KeptWrites.tla`): it never happens, it is not seen again, and it leaves its room in the memory of the core.

mod common;

use common::*;
use teseladb_hlc::Hlc;
use teseladb_range::command::Command;
use teseladb_range::host::{LostRows, RangeError, TxnOp, TxnReq};
use teseladb_range::intents::{IntentOp, TxnId};
use teseladb_range::rows::{Expect, Left, LockMode, RowOp, RowReply, RowWrite, Writer};

const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
const MODE: LockMode = LockMode::NoKeyUpdate;
const OLD: TxnId = TxnId(1);
const OTHER: TxnId = TxnId(2);
const NEW: TxnId = TxnId(3);
/// Two of these do not fit in the memory of a core.
const LARGE: usize = 12 << 20;

fn send(c: &mut Cluster, n: NodeId, op: RowOp) -> ReqId {
    let (now, wall) = (c.now, c.wall_of(n));
    let node = c.nodes.get_mut(&n).unwrap();
    let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op)), wc: MAJORITY };
    node.host.txn(&mut node.core, req, now, wall)
}

fn rows(c: &mut Cluster, n: NodeId, op: RowOp) -> RowReply {
    let r = send(c, n, op);
    c.ticks(5);
    match c.reply(n, r) {
        Some(Ok(Reply::Rows(r))) => *r,
        other => panic!("{other:?}"),
    }
}

fn write(txn: TxnId, value: Vec<u8>) -> RowOp {
    let (undone, keep, had) = (Vec::new(), Vec::new(), Vec::new());
    let by = Writer { txn, order: 1, undone, keep, in_memory: true, had };
    let op = IntentOp::Put { value_type: 1, value };
    RowOp::Write {
        by,
        writes: vec![RowWrite { key: KEY.to_vec(), op, expect: Expect::Any, mode: MODE }],
    }
}

fn left() -> Vec<Left> {
    vec![Left { key: KEY.to_vec(), mode: MODE, order: Some(1) }]
}

fn commit(txn: TxnId) -> RowOp {
    RowOp::Commit { txn, left: left(), undone: Vec::new(), floor: ZERO }
}

/// Who is changing the keys of the range.
fn changing(c: &mut Cluster, n: NodeId) -> Vec<TxnId> {
    match rows(c, n, RowOp::Peek { span: (START.to_vec(), END.to_vec()), limit: 9 }) {
        RowReply::Peeked(keys, None) => {
            keys.iter().filter_map(|k| k.writing.as_ref().map(|w| w.0)).collect()
        }
        other => panic!("{other:?}"),
    }
}

fn last_index(c: &Cluster, n: NodeId) -> u64 {
    c.nodes[&n].core.last_index(G).unwrap()
}

fn leads(c: &mut Cluster, among: &[NodeId]) -> NodeId {
    for _ in 0..2_000 {
        c.ticks(1);
        let leader = among.iter().find(|n| {
            let s = c.nodes[n].core.status(G).unwrap();
            s.role == Role::Leader && s.applied >= s.hard_state.commit
        });
        if let Some(n) = leader {
            return *n;
        }
    }
    panic!("nobody leads");
}

/// The entry with what `OLD` had in memory never leaves its leader, which is cut off for `cut` ticks and leads again later.
fn another_leader_takes_its_index(cut: u32) {
    let mut c = Cluster::standard();
    let old = c.elect();
    assert!(matches!(rows(&mut c, old, write(OLD, vec![7; LARGE])), RowReply::Written(_)));
    c.isolate(old);
    let before = last_index(&c, old);
    let lost = send(&mut c, old, commit(OLD));
    c.settle();
    assert_eq!((last_index(&c, old), c.reply(old, lost)), (before + 1, None));

    let rest = c.others(old);
    let other = leads(&mut c, &rest);
    assert!(matches!(rows(&mut c, other, write(OTHER, vec![2])), RowReply::Written(_)));
    assert!(matches!(rows(&mut c, other, commit(OTHER)), RowReply::Committed(Some(_))));
    c.ticks(cut);
    c.cut.clear();
    c.ticks(50);
    assert!(matches!(c.reply(old, lost), Some(Err(_))), "{:?}", c.reply(old, lost));

    // The old leader leads again.
    let node = c.nodes.get_mut(&other).unwrap();
    assert!(node.core.transfer_leader(G, old));
    assert_eq!(leads(&mut c, &[old]), old);
    assert_eq!(changing(&mut c, old), []);
    let r = c.get(old, KEY, ReadConcern::Linearizable);
    c.ticks(5);
    assert_eq!(value(c.reply(old, r)), Some(2));

    // There is room for as much again, and what is on its way to the log in this term is seen until it is there.
    let before = last_index(&c, old);
    assert!(matches!(rows(&mut c, old, write(NEW, vec![9; LARGE])), RowReply::Written(_)));
    assert_eq!(last_index(&c, old), before, "it is only in memory");
    let rest = c.others(old);
    c.slow.extend(rest);
    let proving = send(&mut c, old, RowOp::Prove { txn: NEW, left: left() });
    assert_eq!(changing(&mut c, old), [NEW]);
    assert_eq!(c.reply(old, proving), None);
    c.slow.clear();
    c.ticks(20);
    assert!(matches!(c.reply(old, proving), Some(Ok(_))), "{:?}", c.reply(old, proving));
    assert_eq!(changing(&mut c, old), [NEW]);
}

#[test]
fn an_entry_whose_index_another_leader_took_leaves_nothing_behind() {
    another_leader_takes_its_index(0);
}

/// The time of the request was over before its leader heard of the other one.
#[test]
fn one_of_unknown_outcome_whose_index_another_leader_took_leaves_nothing_behind() {
    another_leader_takes_its_index(600);
}

/// A part of what it did was in the log and the rest went with the leader. No leader commits it in one entry, the one that
/// comes with what is in the log nor the old one when it leads again, also once the lost part is written again.
#[test]
fn what_is_in_the_log_does_not_commit_in_one_entry_after_a_change_of_leader() {
    let mut c = Cluster::standard();
    let old = c.elect();
    let lost = [KEY, b"lost"].concat();
    let also = |op: RowOp| match op {
        RowOp::Write { by, mut writes } => {
            writes[0].key = lost.clone();
            RowOp::Write { by, writes }
        }
        other => other,
    };
    let there = Left { key: lost.clone(), mode: MODE, order: Some(1) };
    let both = [left(), vec![there]].concat();
    let commit = RowOp::Commit { txn: OLD, left: both, undone: Vec::new(), floor: ZERO };
    assert!(matches!(rows(&mut c, old, write(OLD, vec![1])), RowReply::Written(_)));
    let logged = rows(&mut c, old, RowOp::Prove { txn: OLD, left: left() });
    assert!(matches!(logged, RowReply::Proved(Some(_))));
    assert!(matches!(rows(&mut c, old, also(write(OLD, vec![2]))), RowReply::Written(_)));
    c.isolate(old);
    let rest = c.others(old);
    let new = leads(&mut c, &rest);
    assert!(matches!(rows(&mut c, new, commit.clone()), RowReply::Committed(None)));
    assert!(matches!(rows(&mut c, new, also(write(OLD, vec![2]))), RowReply::Written(_)));
    assert!(matches!(rows(&mut c, new, commit.clone()), RowReply::Committed(None)));

    c.cut.clear();
    c.ticks(50);
    assert!(c.nodes.get_mut(&new).unwrap().core.transfer_leader(G, old));
    assert_eq!(leads(&mut c, &[old]), old);
    assert!(matches!(rows(&mut c, old, commit), RowReply::Committed(None)));
    assert_eq!(changing(&mut c, old)[0], OLD, "what was in the log waits for its record");
}

/// What a leader had only in its memory when it stopped leading, or when its range left the core, is told once: the node's
/// log says why those transactions do not commit.
#[test]
fn a_leader_that_goes_with_rows_in_its_memory_says_so() {
    let mut c = Cluster::standard();
    let old = c.elect();
    let lost = |c: &mut Cluster, n: NodeId| c.nodes.get_mut(&n).unwrap().host.take_lost_rows();
    assert!(matches!(rows(&mut c, old, write(OLD, vec![1])), RowReply::Written(_)));
    let term = c.nodes[&old].core.status(G).unwrap().hard_state.term;
    c.isolate(old);
    let rest = c.others(old);
    let new = leads(&mut c, &rest);
    c.cut.clear();
    c.ticks(50);
    assert_eq!(lost(&mut c, old), [LostRows { range: G, term, transactions: 1 }]);
    assert_eq!(lost(&mut c, old), []);

    // One that has nothing there goes in silence, and one whose range leaves the core does not.
    assert_eq!(lost(&mut c, new), []);
    assert!(matches!(rows(&mut c, new, write(NEW, vec![1])), RowReply::Written(_)));
    let term = c.nodes[&new].core.status(G).unwrap().hard_state.term;
    assert!(c.nodes.get_mut(&new).unwrap().host.remove_range(G));
    assert_eq!(lost(&mut c, new), [LostRows { range: G, term, transactions: 1 }]);
}

/// A leader finds in its log the cut of a move to another core that the leader before it proposed, and stops with it (007
/// FR-011): what it took in its memory from then on was lost when it handed the range to another voter.
#[test]
fn a_leader_whose_range_stopped_takes_nothing_in_its_memory() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let now = c.now;
    let node = c.nodes.get_mut(&l).unwrap();
    let cut = Command::Relocate { core: 3, intent: 40 }.encode();
    node.core.propose(G, &cut, now).unwrap();
    c.ticks(5);
    assert!(c.nodes[&l].core.state_machine(G).unwrap().halted());
    assert_eq!(c.nodes[&l].core.status(G).unwrap().role, Role::Leader);
    let r = send(&mut c, l, write(OLD, vec![1]));
    c.ticks(5);
    let answer = c.reply(l, r);
    assert!(matches!(answer, Some(Err(RangeError::NotLeader { .. }))), "{answer:?}");
}

/// While Raft hands a range to another voter its leader puts nothing in the log, and what it took in its memory would go
/// with it. The write waits for whoever leads: this one, if the other does not catch up.
#[test]
fn a_leader_that_hands_its_range_over_takes_nothing_in_its_memory() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let to = c.others(l)[0];
    c.isolate(to);
    assert!(matches!(rows(&mut c, l, write(OTHER, vec![2])), RowReply::Written(_)));
    assert!(matches!(rows(&mut c, l, commit(OTHER)), RowReply::Committed(Some(_))));
    assert!(c.nodes.get_mut(&l).unwrap().core.transfer_leader(G, to), "once it has caught up");
    let r = send(&mut c, l, write(OLD, vec![1]));
    c.settle();
    let answer = c.reply(l, r);
    assert!(matches!(answer, Some(Err(_))), "{answer:?}");
    c.ticks(50);
    assert_eq!(c.nodes[&l].core.status(G).unwrap().role, Role::Leader, "it was given up");
    let before = last_index(&c, l);
    assert!(matches!(rows(&mut c, l, write(OLD, vec![1])), RowReply::Written(_)));
    assert_eq!(last_index(&c, l), before, "it is in memory again");
}
