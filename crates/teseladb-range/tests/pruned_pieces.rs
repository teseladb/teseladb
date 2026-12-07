//! 025 FR-052, 010 FR-027: a pruned scan in the core for a reader that keeps some documents answers in pieces: the
//! documents it keeps as rows, the others as passed over. One replica that leads on its own.

mod txn_node;

use std::rc::Rc;

use teseladb_keys::zone::Zones;
use teseladb_range::host::{ReadSpec, Reply};
use teseladb_range::push::{BlockFilter, Piece, RowKeep, TxnView};
use teseladb_range::read::ReadConcern;
use txn_node::*;

#[test]
fn a_pruned_scan_for_a_reader_that_keeps_some_documents_answers_in_pieces() {
    let mut n = Node::new();
    n.write(A, b"keep");
    n.write(B, b"drop");
    let spec = ReadSpec {
        g: G,
        key: A.to_vec(),
        scan: Some((END.to_vec(), 10)),
        backward: false,
        at: None,
        concern: ReadConcern::Local,
        view: TxnView::default(),
        uncertain_to: None,
    };
    let all: BlockFilter = Rc::new(|_: &dyn Zones| true);
    let keep: RowKeep = Rc::new(|stored: &[u8]| stored.ends_with(b"keep"));
    let (now, wall) = (n.now, n.wall());
    let id = n.host.scan_pruned_at(&mut n.core, (spec, (all, Some(keep))), now, wall);
    let Ok(Reply::Pieces(p)) = n.answer(id) else { panic!("an answer in pieces") };
    let rows: Vec<&[u8]> = p
        .iter()
        .filter_map(|piece| match piece {
            Piece::Row((k, _)) => Some(k.as_slice()),
            _ => None,
        })
        .collect();
    assert_eq!(rows, vec![A], "{p:?}");
    assert_eq!(p.len(), 2, "the other passed over: {p:?}");
}
