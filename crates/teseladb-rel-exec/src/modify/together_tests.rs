//! The new rows that are written together, and those that go one by one because something looks at each.

use teseladb_rel_core::ids::{pg_trigger as tg, pg_type};
use teseladb_rel_core::{Datum, Row, states};
use teseladb_rel_nodes::ModifyTable;
use teseladb_rel_nodes::pipeline::MOST_WAITING;
use teseladb_rel_testkit::{Kit, WrittenTogether};

use super::tests::{contents, insert, kit, row, write};
use super::trigger_tests as triggers;
use crate::node::tests::var;

pub(super) fn batches(kit: &mut Kit) -> Vec<usize> {
    std::mem::take(&mut kit.session.slot::<WrittenTogether>().0)
}

/// `insert into m values …`, which gives nothing back.
fn plain(rows: &[(i32, Option<i32>)]) -> ModifyTable {
    ModifyTable { returning_lists: Vec::new(), ..insert(rows, vec![]) }
}

fn numbered(rows: std::ops::Range<i32>) -> Vec<(i32, Option<i32>)> {
    rows.map(|id| (id, Some(1))).collect()
}

#[test]
fn the_rows_of_a_statement_are_written_together() {
    let (mut kit, m) = kit();
    let most = i32::try_from(MOST_WAITING).unwrap();
    let (_, count) = write(&mut kit, m, plain(&numbered(10..13 + most))).unwrap();
    assert_eq!(count, MOST_WAITING as u64 + 3);
    assert_eq!(batches(&mut kit), [MOST_WAITING, 3]);
    assert_eq!(contents(&mut kit, m).len(), MOST_WAITING + 5);
}

#[test]
fn rows_that_are_given_back_go_one_by_one() {
    let (mut kit, m) = kit();
    let (rows, _) = write(&mut kit, m, insert(&numbered(3..5), vec![var(1, 1)])).unwrap();
    assert_eq!(rows, [row([3]), row([4])]);
    assert_eq!(batches(&mut kit), []);
}

#[test]
fn a_trigger_before_each_row_makes_them_go_one_by_one() {
    let (mut kit, m) = triggers::kit();
    let kind = tg::TRIGGER_TYPE_ROW | tg::TRIGGER_TYPE_BEFORE | tg::TRIGGER_TYPE_INSERT;
    triggers::given(&mut kit, m, "b", kind, triggers::plain);
    write(&mut kit, m, plain(&numbered(3..5))).unwrap();
    assert_eq!(batches(&mut kit), []);
    assert_eq!(triggers::seen(&mut kit).len(), 2);
}

#[test]
fn a_trigger_after_each_row_runs_for_those_written_together() {
    let (mut kit, m) = triggers::kit();
    let kind = tg::TRIGGER_TYPE_ROW | tg::TRIGGER_TYPE_INSERT;
    triggers::given(&mut kit, m, "a", kind, triggers::plain);
    write(&mut kit, m, plain(&numbered(3..5))).unwrap();
    assert_eq!(batches(&mut kit), [2]);
    assert_eq!(triggers::seen(&mut kit), ["a After Insert (3,1,2)", "a After Insert (4,1,2)"]);
}

#[test]
fn the_error_of_the_first_row_that_is_wrong_is_the_one_given() {
    // The second row repeats a key and the third one has a null: each alone fails with its own error.
    let (mut kit, m) = kit();
    let rows = [(3, Some(1)), (1, Some(1)), (4, None)];
    let error = write(&mut kit, m, plain(&rows)).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    let (mut kit, m) = self::kit();
    let rows = [(3, Some(1)), (4, None), (1, Some(1))];
    let error = write(&mut kit, m, plain(&rows)).unwrap_err();
    assert_eq!(error.code, states::NOT_NULL_VIOLATION);
}

#[test]
fn rows_from_outside_say_how_far_the_wrong_one_is() {
    let (mut kit, m) = kit();
    let s = &mut kit.session;
    let rel = s.relation(m).unwrap();
    let mut sink = crate::insert(s, &rel).unwrap();
    for id in [3, 1, 4, 5] {
        let row = Row(vec![Some(id.into()), Some(1.into()), None]);
        assert_eq!(sink.row(s, &row), Ok(true));
    }
    assert_eq!(sink.behind(), None);
    let error = sink.write_waiting(s).unwrap_err();
    assert_eq!((error.code, sink.behind()), (states::UNIQUE_VIOLATION, Some(2)));
}

#[test]
fn rows_from_outside_can_be_asked_to_go_one_by_one() {
    let (mut kit, m) = kit();
    let s = &mut kit.session;
    let rel = s.relation(m).unwrap();
    let mut sink = crate::insert(s, &rel).unwrap();
    sink.write_each();
    let repeated = Row(vec![Some(1.into()), Some(1.into()), None]);
    let error = sink.row(s, &repeated).unwrap_err();
    assert_eq!((error.code, sink.behind()), (states::UNIQUE_VIOLATION, None));
    assert_eq!(batches(&mut kit), []);
}

#[test]
fn large_rows_are_written_before_there_are_many() {
    let mut kit = Kit::new(&super::tests::functions());
    let table = kit.table("w", &[("b", pg_type::BYTEAOID)], &[]);
    let s = &mut kit.session;
    let rel = s.relation(table).unwrap();
    let mut sink = crate::insert(s, &rel).unwrap();
    for _ in 0..5 {
        let row = Row(vec![Some(Datum::bytes(vec![7; 400 << 10]))]);
        assert_eq!(sink.row(s, &row), Ok(true));
    }
    sink.finish(s).unwrap();
    assert_eq!(batches(&mut kit), [3, 2]);
}
