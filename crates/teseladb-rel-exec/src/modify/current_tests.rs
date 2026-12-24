//! `WHERE CURRENT OF`, with the messages of the script `portals` of the reference.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::functions::F_BTTIDCMP;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::kept::CursorRow;
use teseladb_rel_nodes::pipeline::{Collect, Execution, Params};
use teseladb_rel_nodes::{
    Append, CmdType, CurrentOfExpr, LockRows, ModifyTable, Node, OUTER_VAR, Plan, PlanRowMark,
    PlannedStmt, RangeTblEntry, RowMarkType, Scan, SeqScan, Sort, TidScan, Var,
};
use teseladb_rel_testkit::Kit;

use super::merge_tests::partitions;
use super::race_tests::for_update;
use super::tests::{contents, functions, kit, places, remove, row, statement, update};
use crate::execute;
use crate::lookup::Site;
use crate::node::tests::{GT, int, op, plan, var};

/// The cursor `c` of the session, and whether it is on a row.
#[derive(Clone, Default)]
struct Cursor(Option<Rc<RefCell<Box<dyn Execution>>>>, bool);

fn open(kit: &mut Kit, stmt: PlannedStmt) {
    let s = &mut kit.session;
    let running = execute(s, Rc::new(stmt), Rc::new([])).unwrap();
    *s.slot::<Cursor>() = Cursor(Some(Rc::new(RefCell::new(running))), false);
    *s.slot::<CursorRow>() = CursorRow(|s, name, table| {
        assert_eq!(name, "c");
        let Cursor(running, on_row) = s.slot::<Cursor>().clone();
        let running = running.unwrap();
        running.borrow().current_row(s, name, table, on_row)
    });
}

fn fetch(kit: &mut Kit) {
    let s = &mut kit.session;
    let running = s.slot::<Cursor>().0.clone().unwrap();
    let given = running.borrow_mut().run(s, true, 1, &mut Collect::default()).unwrap();
    s.slot::<Cursor>().1 = given == 1;
}

fn current(name: Option<&str>) -> Node {
    let cursor_param = i32::from(name.is_none());
    CurrentOfExpr { cvarno: 1, cursor_name: name.map(str::to_owned), cursor_param }.into()
}

/// `update m set n = … where current of c`.
fn update_current(name: Option<&str>, n: i32) -> ModifyTable {
    let mut node = update(2, int(n), None, vec![]);
    let Some(Node::SeqScan(scan)) = node.plan.lefttree.take() else { unreachable!() };
    let scan = TidScan { scan: scan.scan, tidquals: vec![current(name)] };
    node.plan.lefttree = Some(scan.into());
    node
}

fn change_with(kit: &mut Kit, m: Oid, name: Option<&str>, params: Params) -> SqlResult<u64> {
    let s = &mut kit.session;
    let stmt = statement(m, CmdType::CmdUpdate, update_current(name, 70));
    let mut running = execute(s, Rc::new(stmt), params)?;
    let done = running.run(s, true, 0, &mut Collect::default())?;
    running.finish(s)?;
    Ok(done)
}

fn change(kit: &mut Kit, m: Oid) -> SqlResult<u64> {
    change_with(kit, m, Some("c"), Rc::new([]))
}

fn state(message: &str) -> (teseladb_rel_core::SqlState, String) {
    (states::INVALID_CURSOR_STATE, message.to_owned())
}

fn said(error: SqlError) -> (teseladb_rel_core::SqlState, String) {
    (error.code, error.message)
}

fn scan() -> Node {
    let mut below = plan(vec![var(1, 1)]);
    below.qual = vec![op(GT, var(1, 2), int(15))];
    SeqScan { scan: Scan { plan: below, scanrelid: 1 } }.into()
}

#[test]
fn the_row_of_a_cursor_is_changed() {
    let (mut kit, m) = kit();
    open(&mut kit, statement(m, CmdType::CmdSelect, scan()));
    let not_on_row = state("cursor \"c\" is not positioned on a row");
    assert_eq!(said(change(&mut kit, m).unwrap_err()), not_on_row);
    fetch(&mut kit);
    assert_eq!(change(&mut kit, m), Ok(1));
    assert_eq!(contents(&mut kit, m), [row([1, 10, 11]), row([2, 70, 71])]);
    fetch(&mut kit);
    assert_eq!(said(change(&mut kit, m).unwrap_err()), not_on_row);
}

#[test]
fn a_cursor_whose_rows_do_not_come_as_they_are_read_has_none() {
    let (mut kit, m) = kit();
    let below = scan();
    let targetlist = below.plan().unwrap().targetlist.clone();
    let plan = Plan { targetlist, lefttree: Some(below), ..Plan::default() };
    open(&mut kit, statement(m, CmdType::CmdSelect, Sort { plan, ..Sort::default() }));
    fetch(&mut kit);
    let message = "cursor \"c\" is not a simply updatable scan of table \"m\"";
    assert_eq!(said(change(&mut kit, m).unwrap_err()), state(message));
}

#[test]
fn the_rows_a_cursor_locks_are_known() {
    let locks = |rti: u32| {
        let mark_type = RowMarkType::RowMarkExclusive;
        PlanRowMark { rti, prti: rti, mark_type, ..PlanRowMark::default() }.into()
    };
    let (mut kit, m) = kit();
    let stmt = statement(m, CmdType::CmdSelect, for_update());
    open(&mut kit, PlannedStmt { row_marks: vec![locks(1)], ..stmt.clone() });
    fetch(&mut kit);
    assert_eq!(change(&mut kit, m), Ok(1));
    assert_eq!(contents(&mut kit, m)[0], row([1, 70, 71]));

    let (mut kit, m) = super::tests::kit();
    let mut twice = stmt.clone();
    twice.rtable.push(twice.rtable[0].clone());
    twice.row_marks = vec![locks(1), locks(3)];
    open(&mut kit, twice);
    let message = "cursor \"c\" has multiple FOR UPDATE/SHARE references to table \"m\"";
    assert_eq!(said(change(&mut kit, m).unwrap_err()), state(message));

    let other = PlannedStmt { row_marks: vec![locks(2)], ..stmt };
    open(&mut kit, other);
    let message = "cursor \"c\" does not have a FOR UPDATE/SHARE reference to table \"m\"";
    assert_eq!(said(change(&mut kit, m).unwrap_err()), state(message));
}

#[test]
fn a_cursor_over_several_tables_is_on_one_of_them() {
    let mut kit = Kit::new(&functions());
    let [_, first, second] = partitions(&mut kit);
    kit.rows(first, vec![vec![Some(1.into()), Some(5.into())]]);
    kit.rows(second, vec![vec![Some(6.into()), Some(12.into())]]);
    let part = |at| SeqScan { scan: Scan { plan: plan(vec![var(at as i32, 1)]), scanrelid: at } };
    let stmt = |tables: [Oid; 2]| {
        let mut stmt = statement(first, CmdType::CmdSelect, Node::Null);
        let Node::RangeTblEntry(rte) = &stmt.rtable[0] else { unreachable!() };
        stmt.rtable =
            tables.map(|relid| RangeTblEntry { relid, ..(**rte).clone() }.into()).to_vec();
        let appendplans = vec![part(1).into(), part(2).into()];
        let plan = plan(vec![var(1, 1)]);
        let part_prune_index = -1;
        stmt.plan_tree =
            Some(Append { plan, appendplans, part_prune_index, ..Append::default() }.into());
        stmt
    };
    open(&mut kit, stmt([first, second]));
    fetch(&mut kit);
    let on = |s: &mut Session, table| {
        let CursorRow(row) = *s.slot::<CursorRow>();
        row(s, "c", table).map(|id| id.is_some())
    };
    assert_eq!((on(&mut kit.session, first), on(&mut kit.session, second)), (Ok(true), Ok(false)));
    fetch(&mut kit);
    assert_eq!((on(&mut kit.session, first), on(&mut kit.session, second)), (Ok(false), Ok(true)));

    open(&mut kit, stmt([first, first]));
    fetch(&mut kit);
    let message = "cursor \"c\" is not a simply updatable scan of table \"p1\"";
    assert_eq!(said(on(&mut kit.session, first).unwrap_err()), state(message));
}

#[test]
fn the_name_of_a_cursor_can_be_a_parameter() {
    let (mut kit, m) = kit();
    let read = places(vec![var(1, 1)], None, "ctid");
    open(&mut kit, statement(m, CmdType::CmdSelect, read));
    fetch(&mut kit);
    let name = |kind, value: Option<Datum>| -> Params { Rc::new([(kind, value)]) };
    let given = name(t::REFCURSOROID, Some("c".into()));
    assert_eq!(change_with(&mut kit, m, None, given), Ok(1));
    let error = change_with(&mut kit, m, None, name(t::REFCURSOROID, None)).unwrap_err();
    let message = "no value found for parameter 1".to_owned();
    assert_eq!(said(error), (states::UNDEFINED_OBJECT, message));
    let error = change_with(&mut kit, m, None, name(t::INT4OID, Some(1.into()))).unwrap_err();
    let message =
        "type of parameter 1 (integer) does not match that when preparing the plan (refcursor)";
    assert_eq!(said(error), (states::DATATYPE_MISMATCH, message.to_owned()));
}

#[test]
fn the_rows_of_a_sequence_cannot_be_marked() {
    let (mut kit, m) = kit();
    let sequence = kit.table("counter", &[("last_value", t::INT8OID)], &[]);
    let s = &mut kit.session;
    let class = teseladb_rel_core::ids::pg_class::RELATION_RELATION_ID;
    let oid = teseladb_rel_core::ids::pg_class::OID;
    let row = s.catalog().scan(s, class, &[(oid, sequence.into())]).unwrap().remove(0);
    let kind = Some(Datum::Char(teseladb_rel_core::ids::pg_class::RELKIND_SEQUENCE));
    let row = row.with(teseladb_rel_core::ids::pg_class::RELKIND, kind);
    s.catalog().update(s, class, row).unwrap();
    let mut stmt = statement(m, CmdType::CmdUpdate, update(2, int(1), None, vec![]));
    stmt.rtable.push(RangeTblEntry { relid: sequence, ..Default::default() }.into());
    let (rti, mark_type) = (stmt.rtable.len() as u32, RowMarkType::RowMarkReference);
    let mark = PlanRowMark { rti, prti: rti, mark_type, ..PlanRowMark::default() };
    stmt.row_marks = vec![mark.into()];
    let error = execute(&mut kit.session, Rc::new(stmt), Rc::new([])).err().unwrap();
    let message = "cannot lock rows in sequence \"counter\"".to_owned();
    assert_eq!(said(error), (states::WRONG_OBJECT_TYPE, message));
}

fn tid(varno: i32, varattno: i16) -> Node {
    let (vartype, vartypmod) = (t::TIDOID, -1);
    Var { varno, varattno, vartype, vartypmod, ..Var::default() }.into()
}

/// The bytes of each `ctid` a statement gives.
fn tids(kit: &mut Kit, stmt: PlannedStmt) -> Vec<usize> {
    let s = &mut kit.session;
    let mut running = execute(s, Rc::new(stmt), Rc::new([])).unwrap();
    let mut dest = Collect::default();
    running.run(s, true, 0, &mut dest).unwrap();
    running.finish(s).unwrap();
    dest.rows.iter().map(|r| r.0[0].as_ref().unwrap().as_bytes().unwrap().len()).collect()
}

#[test]
fn the_place_of_a_row_does_not_leave_the_plan() {
    let (mut kit, m) = kit();
    let below = places(vec![tid(1, -1)], None, "ctid1");
    let targetlist = below.plan().unwrap().targetlist.clone();
    let plan = Plan { targetlist, lefttree: Some(below), ..Plan::default() };
    let mark = PlanRowMark { rti: 1, prti: 1, rowmark_id: 1, ..PlanRowMark::default() };
    let row_marks = vec![mark.into()];
    let locks = LockRows { plan, row_marks: row_marks.clone(), ..LockRows::default() };
    let stmt = PlannedStmt { row_marks, ..statement(m, CmdType::CmdSelect, locks) };
    assert_eq!(tids(&mut kit, stmt), [6, 6]);

    let mut delete = remove(None, vec![tid(OUTER_VAR, 1)]);
    delete.plan.lefttree = Some(places(vec![tid(1, -1)], None, "ctid"));
    assert_eq!(tids(&mut kit, statement(m, CmdType::CmdDelete, delete)), [6, 6]);
}

#[test]
fn a_function_reads_a_ctid_without_the_place_of_its_row() {
    let length: PgFn = |_, call| {
        let bytes = call.arg(0)?.as_bytes()?.len() + call.arg(1)?.as_bytes()?.len();
        Ok(Some((bytes as i32).into()))
    };
    let mut kit = Kit::new(&[("bttidcmp", length)]);
    let s = &mut kit.session;
    let mut site = Site::new(s, F_BTTIDCMP, Oid::INVALID).unwrap();
    let args = [Some(Datum::bytes(vec![0; 14])), Some(Datum::bytes(vec![0; 6]))];
    assert_eq!(site.call(s, &args), Ok(Some(12.into())));
}
