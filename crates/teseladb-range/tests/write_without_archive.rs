//! A write in a process where no range ever had a release cut (025 FR-084, MQLR row 12): the leader
//! does not ask the mutation whether it purges a dropped collection, since asking makes a mutation
//! sent as bytes decode itself whole, and a prepared insert is applied without decoding it. This
//! file is its own process, and none of its tests sets a cut.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use common::*;

/// How many times the leader asked a mutation whether it purges.
static ASKED: AtomicUsize = AtomicUsize::new(0);

/// Writes byte 1 and answers 0, counting each question about a purge.
struct Write;

impl Mutation for Write {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        Ok(Outcome {
            puts: vec![Put { key: KEY.to_vec(), value_type: 1, value: vec![1] }],
            deletes: vec![],
            change: vec![b'+'],
            result: vec![0],
        })
    }

    fn purges(&self) -> bool {
        ASKED.fetch_add(1, Ordering::Relaxed);
        false
    }
}

#[test]
fn a_write_without_any_cut_in_the_process_never_asks_whether_it_purges() {
    let mut c = Cluster::standard();
    let l = c.elect();
    c.settle();
    assert!(!teseladb_range::archive::in_use(), "no range of this process had a cut");

    let id = c.mutate_with(l, &[KEY], Box::new(Write), None);
    c.ticks(2);

    assert!(matches!(c.reply(l, id), Some(Ok(Reply::Mutated { .. }))), "the write is answered");
    assert_eq!(ASKED.load(Ordering::Relaxed), 0, "the leader did not ask the mutation");
}
