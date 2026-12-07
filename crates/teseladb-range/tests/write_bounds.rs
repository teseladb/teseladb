//! A mutation writes only keys of its range (005 FR-007): a key its evaluation adds below the range's start, as one
//! past its end, needs a transaction across ranges, and nothing of it is written. One replica that leads on its own.

mod txn_node;

use teseladb_hlc::Hlc;
use teseladb_range::command::Put;
use teseladb_range::host::{CROSSES_RANGES, Mutation, MutationError, RangeError, WriteReq};
use teseladb_range::mutate::Outcome;
use txn_node::*;

/// Writes its key and an index entry at `.0`, outside the range.
struct WithEntry(Vec<u8>);

impl Mutation for WithEntry {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let puts = vec![
            Put { key: A.to_vec(), value_type: DOC, value: b"v".to_vec() },
            Put { key: self.0.clone(), value_type: 2, value: vec![] },
        ];
        Ok(Outcome { puts, deletes: vec![], change: vec![], result: vec![] })
    }
}

#[test]
fn a_write_of_a_key_below_its_range_needs_a_transaction_across_ranges() {
    let mut n = Node::new();
    for outside in [b"\x00below".as_slice(), b"\x05past"] {
        let (now, wall) = (n.now, n.wall());
        let m = Box::new(WithEntry(outside.to_vec()));
        let w = WriteReq { g: G, keys: vec![A.to_vec()], m, dedup: None, wc: MAJORITY };
        let id = n.host.mutate(&mut n.core, w, now, wall);
        match n.answer(id) {
            Err(RangeError::Mutation(e)) => assert!(e.0.starts_with(CROSSES_RANGES), "{e:?}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(n.get(A), None, "nothing written");
}
