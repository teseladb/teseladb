//! The core confirms its leadership once for all the keys of a request (032 FR-008). Alone in its file: the counters are of
//! the process.

mod txn_node;

use teseladb_range::host::{ReadSpec, Reply, RowsScan};
use teseladb_range::push::TxnView;
use teseladb_range::read::ReadConcern;
use teseladb_stages::{Stage, count};
use txn_node::*;

#[test]
fn a_request_is_confirmed_once_and_not_for_each_key() {
    let mut n = Node::new();
    let keys: Vec<_> = (0..100).map(|i| vec![1, i]).collect();
    let at = n.write(&keys[7], b"v");
    let spec = ReadSpec {
        g: G,
        key: keys[0].clone(),
        scan: Some((vec![2], keys.len())),
        backward: false,
        at: Some(at),
        concern: ReadConcern::Majority,
        view: TxnView::default(),
        uncertain_to: None,
    };
    let before = count(Stage::ReadConfirm);
    let (now, wall) = (n.now, n.wall());
    let id = n.host.scan_rows(&mut n.core, (spec, RowsScan::Keys(keys.into())), now, wall);
    let read = n.answer(id);
    assert!(matches!(read, Ok(Reply::Pieces(rows)) if rows.len() == 1));
    assert_eq!(count(Stage::ReadConfirm) - before, 1);
}
