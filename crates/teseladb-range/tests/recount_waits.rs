//! The leader's recount of estimated counts (007 FR-039, H-004) waits for what it cannot count yet: an intent on a
//! document leaves the counts estimated and the recount comes again a period later, and a block not in memory holds
//! the scan where it is until its read is back. One replica that leads on its own.

mod txn_node;

use std::collections::BTreeMap;

use teseladb_hlc::Hlc;
use teseladb_lsm::LsmConfig;
use teseladb_range::host::TxnOp;
use teseladb_range::intents::TxnStatus;
use teseladb_range::sm::RangeSm;
use teseladb_types::Nanos;
use txn_node::*;

const COLL: (u32, u32) = (0x6100_0000, 4);

/// A document of [`COLL`] inside the test range.
fn doc(pk: &[u8]) -> Vec<u8> {
    teseladb_keys::space::KeyBuilder::document_of_pk(COLL.0, COLL.1, pk).as_bytes().to_vec()
}

fn counts(n: &Node) -> Option<BTreeMap<(u32, u32), u64>> {
    n.core.state_machine(G).and_then(RangeSm::doc_counts).cloned()
}

/// Lets more than a recount's period go by.
fn a_period_later(n: &mut Node) {
    n.now = n.now + Nanos::from_millis(1_100);
    n.settle();
}

#[test]
fn a_recount_that_meets_an_intent_counts_again_a_period_later() {
    let mut n = Node::new();
    let (a, b) = (doc(b"a"), doc(b"b"));
    // Written before every node read the counted format: estimated.
    n.write(&a, b"v");
    let read_ts = n.write(&b, b"v");
    let at = intents_mark(n.txn(intents(T1, read_ts, &[(&b, put(b"w"))])));
    n.host.set_counted_writes(true);
    n.settle();
    assert_eq!(counts(&n), None, "the recount met the intent");
    a_period_later(&mut n);
    assert_eq!(counts(&n), None, "again, the intent is still there");
    let commit_ts = Hlc { physical: at.physical, logical: at.logical + 1 };
    let resolve =
        TxnOp::ResolveIntents { txn: T1, status: TxnStatus::Committed, commit_ts, keys: vec![b] };
    intents_mark(n.txn(resolve));
    a_period_later(&mut n);
    assert_eq!(
        counts(&n),
        Some(BTreeMap::from([(COLL, 2)])),
        "counted once the intent is resolved"
    );
}

#[test]
fn a_recount_waits_for_a_block_not_in_memory_and_goes_on_where_it_was() {
    let lcfg = LsmConfig { dir: "core-00/lsm".into(), keep_written: false, ..LsmConfig::default() };
    let mut n = Node::with_lsm(lcfg);
    for pk in [b"a", b"b", b"c"] {
        n.write(&doc(pk), b"v");
    }
    n.host.lsm().borrow_mut().flush();
    n.settle();
    n.host.set_counted_writes(true);
    n.settle();
    assert_eq!(counts(&n), None, "the scan waits for its block");
    // The block came back with the I/O the node ran: the next turn counts from where it was.
    n.settle();
    assert_eq!(counts(&n), Some(BTreeMap::from([(COLL, 3)])));
}
