//! Scans of a wrapper that counts.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlResult};
use teseladb_rel_nodes::{
    ForeignScan, INDEX_VAR, NestLoop, NestLoopParam, Node, Plan, RangeTblEntry, Scan, Var,
};
use teseladb_rel_testkit::Kit;

use super::tests::{FUNCTIONS, GT, PLUS, int, op, param, plan, rows, select, targets, var};
use crate::foreign::{ForeignAccess, ForeignAccesses, ForeignCall, ForeignRow, ForeignRows};

/// The text of the code of a function of the initial catalogs, which the test names as a handler.
const HANDLER: &str = "boolin";
const SERVER: Oid = Oid(70_002);

/// The numbers from 1 to its parameter, or to 3.
#[derive(Default)]
struct Count {
    opened: Cell<u32>,
}

struct Numbers {
    next: i32,
    last: i32,
}

fn last(parameters: &[Option<Datum>]) -> i32 {
    match parameters.first() {
        Some(Some(Datum::Int4(n))) => *n,
        _ => 3,
    }
}

impl ForeignAccess for Count {
    fn open(&self, _: &mut Session, call: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>> {
        self.opened.set(self.opened.get() + 1);
        assert_eq!(call.relation.is_some(), call.plan.scan.scanrelid > 0);
        Ok(Box::new(Numbers { next: 1, last: last(call.parameters) }))
    }
}

impl ForeignRows for Numbers {
    fn next(&mut self, _: &mut Session) -> SqlResult<Option<ForeignRow>> {
        if self.next > self.last {
            return Ok(None);
        }
        self.next += 1;
        let row = Row(vec![Some((self.next - 1).into())]);
        Ok(Some(ForeignRow { row, ctid: Some((0, self.next as u16 - 1)), changed: None }))
    }

    fn restart(&mut self, _: &mut Session, parameters: &[Option<Datum>], _: bool) -> SqlResult<()> {
        *self = Numbers { next: 1, last: last(parameters) };
        Ok(())
    }
}

/// A foreign table of one column over the wrapper.
fn foreign() -> (Kit, Oid, Rc<Count>) {
    let mut kit = Kit::new(FUNCTIONS);
    let table = kit.table("remote", &[("n", t::INT4OID)], &[]);
    kit.foreign(table, SERVER);
    let count = Rc::new(Count::default());
    kit.session.slot::<ForeignAccesses>().add(HANDLER, count.clone());
    (kit, table, count)
}

fn scan(list: Vec<Node>, qual: Vec<Node>, fdw_exprs: Vec<Node>) -> ForeignScan {
    let scan = Scan { plan: Plan { qual, ..plan(list) }, scanrelid: 1 };
    ForeignScan { scan, fs_server: SERVER, fdw_exprs, ..ForeignScan::default() }
}

fn over(table: Oid, tree: impl Into<Node>, params: usize) -> teseladb_rel_nodes::PlannedStmt {
    let entry = RangeTblEntry { relid: table, ..RangeTblEntry::default() };
    teseladb_rel_nodes::PlannedStmt { rtable: vec![entry.into()], ..select(tree, vec![], params) }
}

fn column(rows: SqlResult<Vec<Vec<Option<i32>>>>) -> Vec<i32> {
    rows.unwrap().into_iter().map(|row| row[0].unwrap()).collect()
}

#[test]
fn the_rows_of_another_place_meet_the_conditions_of_here() {
    let (mut kit, table, count) = foreign();
    let list = vec![op(PLUS, var(1, 1), int(10))];
    let tree = scan(list, vec![op(GT, var(1, 1), int(1))], vec![]);
    assert_eq!(column(rows(&mut kit, over(table, tree, 0))), [12, 13]);
    let tree = scan(vec![var(1, 1)], vec![], vec![op(PLUS, int(2), int(2))]);
    assert_eq!(column(rows(&mut kit, over(table, tree, 0))), [1, 2, 3, 4]);
    assert_eq!(count.opened.get(), 2);
}

#[test]
fn a_scan_that_starts_again_has_its_new_parameters() {
    let (mut kit, table, count) = foreign();
    let outer = scan(vec![var(1, 1)], vec![], vec![]);
    let mut inner = scan(vec![var(1, 1)], vec![], vec![param(0, t::INT4OID)]);
    inner.scan.plan.ext_param = [0].into_iter().collect();
    inner.scan.plan.all_param = [0].into_iter().collect();
    let mut join = NestLoop::default();
    join.join.plan = Plan {
        lefttree: Some(outer.into()),
        righttree: Some(inner.into()),
        ..plan(vec![var(teseladb_rel_nodes::INNER_VAR, 1)])
    };
    let given = var(teseladb_rel_nodes::OUTER_VAR, 1);
    let Node::Var(given) = given else { panic!("a column") };
    join.nest_params = vec![NestLoopParam { paramno: 0, paramval: Some(given) }.into()];
    assert_eq!(column(rows(&mut kit, over(table, join, 1))), [1, 1, 2, 1, 2, 3]);
    assert_eq!(count.opened.get(), 2);
}

#[test]
fn a_scan_of_several_tables_has_its_own_columns() {
    let (mut kit, table, _) = foreign();
    let mut tree = scan(vec![var(INDEX_VAR, 1)], vec![], vec![]);
    tree.scan.scanrelid = 0;
    let column_of = Var { varno: 1, varattno: 1, vartype: t::INT4OID, ..Var::default() };
    tree.fdw_scan_tlist = targets(vec![column_of.into()]);
    assert_eq!(column(rows(&mut kit, over(table, tree, 0))), [1, 2, 3]);
}

#[test]
fn a_wrapper_that_the_server_does_not_have_is_an_error() {
    let (mut kit, table, _) = foreign();
    *kit.session.slot::<ForeignAccesses>() = ForeignAccesses::default();
    let tree = scan(vec![var(1, 1)], vec![], vec![]);
    let error = rows(&mut kit, over(table, tree, 0)).unwrap_err();
    assert_eq!(
        error.message,
        "foreign-data wrapper handler function boolin did not return an FdwRoutine struct"
    );
}
