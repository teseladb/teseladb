//! A write or a transaction of several keys reads them in one pass (FR-037, 008): a key whose version is in memory is
//! read at once and kept while the request waits for the block of a key in a file not read yet; the request then reads
//! only that key and goes on. One replica that leads on its own, with an LSM whose flushes leave their blocks out of
//! the cache.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_lsm::LsmConfig;
use teseladb_range::command::Put;
use teseladb_range::host::{Mutation, MutationError, Reply, WriteReq};
use teseladb_range::mutate::Outcome;
use txn_node::*;

/// A node whose key [`B`] is only in a file the cache lacks, and whose key [`A`] is in memory.
fn split_node() -> Node {
    let lcfg = LsmConfig { dir: "core-00/lsm".into(), keep_written: false, ..LsmConfig::default() };
    let mut n = Node::with_lsm(lcfg);
    n.write(B, b"b0");
    n.host.lsm().borrow_mut().flush();
    n.settle();
    n.write(A, b"a0");
    n
}

/// Swaps the values of its two keys.
struct Swap;

impl Mutation for Swap {
    fn eval(&self, current: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let value = |i: usize| current[i].map(|(_, v)| v.to_vec()).unwrap_or_default();
        let puts = vec![
            Put { key: A.to_vec(), value_type: DOC, value: value(1) },
            Put { key: B.to_vec(), value_type: DOC, value: value(0) },
        ];
        Ok(Outcome { puts, deletes: vec![], change: vec![], result: vec![] })
    }
}

#[test]
fn a_write_keeps_the_version_it_read_in_memory_while_it_waits_for_a_block() {
    let mut n = split_node();
    let (now, wall) = (n.now, n.wall());
    let keys = vec![A.to_vec(), B.to_vec()];
    let w = WriteReq { g: G, keys, m: Box::new(Swap), dedup: None, wc: MAJORITY };
    let id = n.host.mutate(&mut n.core, w, now, wall);
    assert!(matches!(n.answer(id), Ok(Reply::Mutated { .. })));
    assert_eq!((n.get(A), n.get(B)), (Some(b"b0".to_vec()), Some(b"a0".to_vec())));
}

#[test]
fn a_transaction_keeps_the_versions_it_read_in_memory_while_it_waits_for_a_block() {
    let mut n = split_node();
    let read_ts = n.write(b"\x01c", b"c0");
    let at = intents_mark(n.txn(intents(T1, read_ts, &[(A, put(b"a1")), (B, put(b"b1"))])));
    assert!(at > read_ts, "{at:?} above {read_ts:?}");
}
