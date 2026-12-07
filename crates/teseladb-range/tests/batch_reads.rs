//! The point reads of one request (010 FR-027) are answered each on its own: a reader inside a transaction sees its
//! own intent and, under a key without one, the committed version; a key the range does not hold is `OutOfRange`.
//! One replica that leads on its own.

mod txn_node;

use teseladb_range::host::{RangeError, ReadSpec, Reply};
use teseladb_range::intents::TxnId;
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use txn_node::*;

fn spec(key: &[u8], own: Option<TxnId>) -> ReadSpec {
    ReadSpec {
        g: G,
        key: key.to_vec(),
        scan: None,
        backward: false,
        at: None,
        concern: ReadConcern::Majority,
        view: TxnView { own, ..TxnView::default() },
        uncertain_to: None,
    }
}

/// The value a read answered.
fn value(r: &Result<Reply, RangeError>) -> Option<Vec<u8>> {
    match r {
        Ok(Reply::Value { value, .. }) => value.as_ref().map(|(_, v)| v.clone()),
        other => panic!("not a value: {other:?}"),
    }
}

#[test]
fn the_reads_of_one_request_are_answered_each_on_its_own() {
    let mut n = Node::new();
    n.write(A, b"v1");
    intents_mark(n.txn(intents(T1, far(), &[(B, put(b"mine"))])));
    let (now, wall) = (n.now, n.wall());
    let specs = vec![spec(A, Some(T1)), spec(B, Some(T1)), spec(b"\x05", None)];
    let ids = n.host.read_batch(&mut n.core, specs, now, wall);
    let answers: Vec<Result<Reply, RangeError>> = ids.iter().map(|id| n.answer(*id)).collect();
    assert_eq!(value(&answers[0]), Some(b"v1".to_vec()), "the committed version");
    assert_eq!(value(&answers[1]), Some(b"mine".to_vec()), "its own intent");
    assert!(matches!(answers[2], Err(RangeError::OutOfRange)), "{:?}", answers[2]);
}
