//! A write refused by its mutation (a compare that does not match) answers with what the replica
//! holds, so a deposed leader must not give that answer from its stale copy: it waits until the
//! replica confirms it still leads, as a read does (005 FR-009). Found with the simulator's
//! variant `write_below_read` and a leader cut off at the edge of the clock margin (seed 214 of
//! `range-docs`, heavy plan): the old leader refused a compare-and-swap against a value the new
//! leader had already replaced and acknowledged. What a leader holds of a transaction waits for the same: one that had just
//! handed its range over said that the record of a transaction was not there, and the one that asked, a SERIALIZABLE one that
//! was committing, went on against the reads of the other, which was being prepared (seed 755 of `rel-txn`).

mod common;

use common::*;
use teseladb_range::host::{TxnOp, TxnReq};
use teseladb_range::intents::{IntentOp, Push, RecordOp, TXN_SPACE, TxnId};

/// Fails unless the document holds `expected`.
struct Expect(u8);

impl Mutation for Expect {
    fn eval(&self, current: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        match current.first().copied().flatten() {
            Some((_, v)) if v == [self.0] => Ok(Outcome {
                puts: vec![Put { key: KEY.to_vec(), value_type: 1, value: vec![self.0 + 1] }],
                deletes: vec![],
                change: vec![],
                result: vec![],
            }),
            _ => Err(MutationError(format!("does not hold {}", self.0))),
        }
    }
}

/// Cuts a leader off until its lease runs out and the others elect another.
fn depose(c: &mut Cluster, l: NodeId) -> NodeId {
    c.isolate(l);
    for _ in 0..1_000 {
        c.ticks(1);
        let mut others = c.others(l).into_iter();
        if let Some(n) = others.find(|o| c.nodes[o].core.status(G).unwrap().role == Role::Leader) {
            return n;
        }
    }
    panic!("no new leader")
}

fn txn(c: &mut Cluster, n: NodeId, op: TxnOp) -> ReqId {
    let (now, wall) = (c.now, c.wall_of(n));
    let node = c.nodes.get_mut(&n).unwrap();
    node.host.txn(&mut node.core, TxnReq { g: G, op, wc: MAJORITY }, now, wall)
}

#[test]
fn a_deposed_leader_says_nothing_of_a_transaction_from_its_stale_copy() {
    // The records of the transactions go after the documents.
    let mut c = Cluster::over((START, &[TXN_SPACE + 1]));
    let l = c.elect();
    let w = c.mutate(l, KEY, 1, MAJORITY);
    c.settle();
    assert!(matches!(c.reply(l, w), Some(Ok(Reply::Mutated { .. }))));
    let known = TxnId(7);
    let begin = |txn| {
        let read_ts = Hlc { physical: 1, logical: 0 };
        TxnOp::EndTxn { txn, op: RecordOp::Begin { lsid: 1, txn_number: 1, read_ts } }
    };
    let began = txn(&mut c, l, begin(known));
    c.settle();
    assert!(matches!(c.reply(l, began), Some(Ok(Reply::Record(_)))));

    // The new leader has the record and the intent of one that the old leader knows nothing of, and the end of the other.
    let n = depose(&mut c, l);
    let new = TxnId(9);
    let read_ts = Hlc { physical: u64::MAX >> 1, logical: 0 };
    let writes = vec![(KEY.to_vec(), IntentOp::Put { value_type: 1, value: vec![2] })];
    let abort = RecordOp::Abort { lsid: 1, txn_number: 1, spans: Vec::new() };
    let ops = [
        begin(new),
        TxnOp::PutIntents { txn: new, read_ts, writes, settled: false },
        TxnOp::EndTxn { txn: known, op: abort },
    ];
    for op in ops {
        let r = txn(&mut c, n, op);
        c.settle();
        assert!(matches!(c.reply(n, r), Some(Ok(_))), "{:?}", c.reply(n, r));
    }
    let (start, end) = (START.to_vec(), END.to_vec());
    let asked = [
        TxnOp::ReadRecord { txn: new },
        TxnOp::ReadRecord { txn: known },
        TxnOp::FindIntents { txn: new, start, end },
        TxnOp::CheckIntents { txn: new, keys: vec![KEY.to_vec()] },
        TxnOp::PushTxn { txn: known, push: Push::To(Hlc { physical: 0, logical: 0 }) },
    ];
    for op in asked {
        let stale = txn(&mut c, l, op.clone());
        c.ticks(20);
        let r = c.reply(l, stale);
        assert!(
            matches!(r, None | Some(Err(RangeError::NotLeader { .. }))),
            "a deposed leader answered {op:?} from its stale copy: {r:?}"
        );
        let asked = txn(&mut c, n, op);
        c.settle();
        assert!(matches!(c.reply(n, asked), Some(Ok(_))), "{:?}", c.reply(n, asked));
    }
}

#[test]
fn a_deposed_leader_does_not_refuse_a_write_from_its_stale_copy() {
    let mut c = Cluster::standard();
    let l = c.elect();
    let w = c.mutate(l, KEY, 1, MAJORITY);
    c.settle();
    assert!(matches!(c.reply(l, w), Some(Ok(Reply::Mutated { .. }))));
    // Cut off, its lease runs out and the others elect a leader that writes 2.
    let n = depose(&mut c, l);
    let w = c.mutate(n, KEY, 2, MAJORITY);
    c.settle();
    assert!(matches!(c.reply(n, w), Some(Ok(Reply::Mutated { .. }))));
    // The old leader, still thinking it leads, gets a compare against the new value: its copy
    // holds 1, but it must not say so.
    let stale = c.mutate_with(l, &[KEY], Box::new(Expect(2)), None);
    c.ticks(20);
    let r = c.reply(l, stale);
    assert!(
        !matches!(r, Some(Err(RangeError::Mutation(_)))),
        "a deposed leader answered from its stale copy: {r:?}"
    );
    // Through the new leader the same compare goes.
    let ok = c.mutate_with(n, &[KEY], Box::new(Expect(2)), None);
    c.settle();
    assert!(matches!(c.reply(n, ok), Some(Ok(Reply::Mutated { .. }))));
}
