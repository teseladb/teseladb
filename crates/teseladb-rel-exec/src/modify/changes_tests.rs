//! The rows an `UPDATE` changes and a `DELETE` takes away together, and those that go one by one.

use teseladb_rel_core::ids::pg_trigger as tg;
use teseladb_rel_core::states;
use teseladb_rel_nodes::ModifyTable;
use teseladb_rel_testkit::Kit;

use super::tests::{contents, equal, insert, kit, remove, row, update, write};
use super::together_tests::batches;
use super::trigger_tests as triggers;
use crate::node::tests::{int, var};

/// The statement when it gives nothing back.
fn plain(n: ModifyTable) -> ModifyTable {
    ModifyTable { returning_lists: Vec::new(), ..n }
}

/// A table with the rows 1, 2 and those of a range, all of them with an `n`.
fn filled(rows: std::ops::Range<i32>) -> (Kit, teseladb_rel_core::Oid) {
    let (mut kit, m) = kit();
    let all: Vec<_> = rows.map(|id| (id, Some(1))).collect();
    write(&mut kit, m, plain(insert(&all, vec![]))).unwrap();
    batches(&mut kit);
    (kit, m)
}

#[test]
fn the_changes_of_a_statement_are_made_together() {
    let (mut kit, m) = filled(3..41);
    let (_, count) = write(&mut kit, m, plain(update(2, int(7), None, vec![]))).unwrap();
    assert_eq!(count, 40);
    assert_eq!(batches(&mut kit), [32, 8]);
    assert!(contents(&mut kit, m).iter().all(|row| row[1] == Some(7)));
    let (_, count) = write(&mut kit, m, plain(remove(None, vec![]))).unwrap();
    assert_eq!(count, 40);
    assert_eq!(batches(&mut kit), [32, 8]);
    assert!(contents(&mut kit, m).is_empty());
}

#[test]
fn rows_that_are_given_back_change_one_by_one() {
    let (mut kit, m) = filled(3..5);
    let (rows, _) = write(&mut kit, m, update(2, int(7), None, vec![var(1, 1)])).unwrap();
    assert_eq!(rows, [row([1]), row([2]), row([3]), row([4])]);
    write(&mut kit, m, remove(Some(equal(var(1, 1), int(1))), vec![var(1, 1)])).unwrap();
    assert_eq!(batches(&mut kit), []);
}

#[test]
fn a_repeated_key_leaves_each_change_by_itself_and_fails_with_its_error() {
    let (mut kit, m) = filled(3..5);
    let error = write(&mut kit, m, plain(update(1, int(9), None, vec![]))).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    assert_eq!(batches(&mut kit), []);
}

#[test]
fn triggers_before_each_change_make_them_go_one_by_one_and_those_after_do_not() {
    for (when, made) in [(tg::TRIGGER_TYPE_BEFORE, vec![]), (0, vec![2])] {
        let (mut kit, m) = triggers::kit();
        let kind = tg::TRIGGER_TYPE_ROW | when | tg::TRIGGER_TYPE_UPDATE;
        triggers::given(&mut kit, m, "t", kind, triggers::plain);
        batches(&mut kit);
        write(&mut kit, m, plain(update(2, int(7), None, vec![]))).unwrap();
        assert_eq!(batches(&mut kit), made);
        assert_eq!(triggers::seen(&mut kit).len(), 2);
    }
}
