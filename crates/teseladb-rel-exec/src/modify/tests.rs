//! The values and the errors are those the reference gives for the same statements over the same table.

use std::rc::Rc;

use teseladb_rel_core::functions::F_TIDEQ;
use teseladb_rel_core::ids::{pg_attrdef, pg_attribute, pg_class, pg_constraint, pg_type as t};
use teseladb_rel_core::table_use::ViewMaintenance;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{
    Bitmapset, CmdType, Const, LockClauseStrength, ModifyTable, Node, OnConflictAction, OpExpr,
    Plan, PlannedStmt, RTEKind, RTEPermissionInfo, RangeTblEntry, Scan, SeqScan, TargetEntry,
    ValuesScan, Var, VarReturningType, WCOKind, WithCheckOption, to_text,
};
use teseladb_rel_testkit::Kit;

use crate::execute;
use crate::instrument::tests::{COUNTS, counts, measured};
use crate::node::tests::{FUNCTIONS, GT, LT, PLUS, int, op, plan, targets, var};

pub(super) const INNER: i32 = -1;

pub(super) type Values = Vec<Option<i32>>;

pub(super) fn functions() -> Vec<(&'static str, teseladb_rel_core::PgFn)> {
    let mut all = FUNCTIONS.to_vec();
    all.push(("int4out", |_, call| Ok(Some(Datum::text(call.arg_i32(0)?.to_string())))));
    all
}

pub(super) fn change(
    s: &mut Session,
    table: Oid,
    wanted: impl Fn(&Row) -> bool,
    to: &[(i16, Datum)],
) {
    let catalog = s.catalog();
    let rows = catalog.scan(s, table, &[]).unwrap();
    let row = rows.iter().find(|r| wanted(r)).expect("a row of the catalog");
    let row = to.iter().fold((**row).clone(), |r, (at, v)| r.with(*at, Some(v.clone())));
    catalog.update(s, table, row).unwrap();
}

pub(super) fn add(s: &mut Session, table: Oid, columns: i32, values: &[(i16, Datum)]) {
    let row = Row(vec![None; columns as usize]);
    let row = values.iter().fold(row, |r, (at, v)| r.with(*at, Some(v.clone())));
    s.catalog().insert(s, table, row).unwrap();
}

/// `create table m (id int primary key, n int not null, d int generated always as (n + 1) stored,
/// constraint positive check (n > 0))`, with (1, 10) and (2, 20).
pub(super) fn prepared(mut kit: Kit) -> (Kit, Oid) {
    let int4 = t::INT4OID;
    let m = kit.table("m", &[("id", int4), ("n", int4), ("d", int4)], &["id"]);
    let s = &mut kit.session;
    for (column, at, value) in [
        (2i16, pg_attribute::ATTNOTNULL, Datum::Bool(true)),
        (3, pg_attribute::ATTGENERATED, b's'.into()),
        (3, pg_attribute::ATTHASDEF, true.into()),
    ] {
        let wanted = |r: &Row| {
            r.oid(pg_attribute::ATTRELID) == Ok(m)
                && r.get(pg_attribute::ATTNUM) == Some(&column.into())
        };
        change(s, pg_attribute::ATTRIBUTE_RELATION_ID, wanted, &[(at, value)]);
    }
    let is_m = |r: &Row| r.oid(pg_class::OID) == Ok(m);
    change(s, pg_class::RELATION_RELATION_ID, is_m, &[(pg_class::RELCHECKS, 1i16.into())]);
    let expression = to_text(&op(PLUS, var(1, 2), int(1)));
    add(
        s,
        pg_attrdef::ATTR_DEFAULT_RELATION_ID,
        pg_attrdef::ADBIN.into(),
        &[
            (pg_attrdef::OID, Oid(90001).into()),
            (pg_attrdef::ADRELID, m.into()),
            (pg_attrdef::ADNUM, 3i16.into()),
            (pg_attrdef::ADBIN, Datum::text(expression)),
        ],
    );
    add(
        s,
        pg_constraint::CONSTRAINT_RELATION_ID,
        pg_constraint::NATTS_PG_CONSTRAINT,
        &[
            (pg_constraint::OID, Oid(90002).into()),
            (pg_constraint::CONNAME, "positive".into()),
            (pg_constraint::CONTYPE, pg_constraint::CONSTRAINT_CHECK.into()),
            (pg_constraint::CONENFORCED, true.into()),
            (pg_constraint::CONRELID, m.into()),
            (pg_constraint::CONBIN, Datum::text(to_text(&op(GT, var(1, 2), int(0))))),
        ],
    );
    let row = |id: i32, n: i32| vec![Some(id.into()), Some(n.into()), Some((n + 1).into())];
    kit.rows(m, vec![row(1, 10), row(2, 20)]);
    (kit, m)
}

pub(super) fn kit() -> (Kit, Oid) {
    prepared(Kit::new(&functions()))
}

fn returning(list: Vec<Node>) -> (Vec<Node>, Vec<Node>) {
    let list = targets(list);
    (list.clone(), vec![Node::List(list)])
}

fn version(varattno: i16, varreturningtype: VarReturningType) -> Node {
    let (vartype, vartypmod) = (t::INT4OID, -1);
    Var { varno: 1, varattno, vartype, vartypmod, varreturningtype, ..Var::default() }.into()
}

pub(super) fn old(at: i16) -> Node {
    version(at, VarReturningType::VarReturningOld)
}

pub(super) fn new(at: i16) -> Node {
    version(at, VarReturningType::VarReturningNew)
}

pub(super) fn whole() -> Vec<Node> {
    vec![var(1, 1), var(1, 2), var(1, 3)]
}

/// A set of columns as the statements write it.
pub(super) fn given(columns: &[usize]) -> Bitmapset {
    columns.iter().map(|c| c + 7).collect()
}

/// Says that a table has triggers.
pub(super) fn with_triggers(kit: &mut Kit, m: Oid) {
    let is_m = |r: &Row| r.oid(pg_class::OID) == Ok(m);
    let set = [(pg_class::RELHASTRIGGERS, true.into())];
    change(&mut kit.session, pg_class::RELATION_RELATION_ID, is_m, &set);
}

pub(super) fn statement(m: Oid, command_type: CmdType, tree: impl Into<Node>) -> PlannedStmt {
    let table =
        |rtekind, relid| RangeTblEntry { rtekind, relid, relkind: b'r', ..Default::default() };
    let target = RangeTblEntry { perminfoindex: 1, ..table(RTEKind::RteRelation, m) };
    // An `INSERT` changes `n` too when its key is there already.
    let inserted_cols = match command_type {
        CmdType::CmdInsert => given(&[1, 2]),
        _ => given(&[]),
    };
    let updated_cols = given(&[2]);
    let info = RTEPermissionInfo { inserted_cols, updated_cols, ..RTEPermissionInfo::default() };
    PlannedStmt {
        command_type,
        has_returning: true,
        plan_tree: Some(tree.into()),
        rtable: vec![target.into(), table(RTEKind::RteValues, Oid::INVALID).into()],
        perm_infos: vec![info.into()],
        ..PlannedStmt::default()
    }
}

/// `insert into m values … returning …`.
pub(super) fn insert(rows: &[(i32, Option<i32>)], list: Vec<Node>) -> ModifyTable {
    let values = rows.iter().map(|(id, n)| Node::List(vec![int(*id), int(*n)])).collect();
    let columns = plan(vec![var(2, 1), var(2, 2), int(None)]);
    let scan = Scan { plan: columns, scanrelid: 2 };
    let below = ValuesScan { scan, values_lists: values };
    let (targetlist, returning_lists) = returning(list);
    ModifyTable {
        plan: Plan { targetlist, lefttree: Some(below.into()), ..Plan::default() },
        operation: CmdType::CmdInsert,
        can_set_tag: true,
        nominal_relation: 1,
        result_relations: vec![Node::IntItem(1)],
        returning_lists,
        ..ModifyTable::default()
    }
}

/// The places of the rows of `m` that meet a condition, after some values.
pub(super) fn places(list: Vec<Node>, condition: Option<Node>, name: &str) -> Node {
    let mut targetlist = targets(list);
    let (varno, varattno, vartype, vartypmod) = (1, -1, t::TIDOID, -1);
    let ctid = Var { varno, varattno, vartype, vartypmod, ..Var::default() };
    let resno = targetlist.len() as i16 + 1;
    let (expr, resname) = (Some(ctid.into()), Some(name.to_owned()));
    targetlist
        .push(TargetEntry { expr, resno, resname, resjunk: true, ..Default::default() }.into());
    let plan = Plan { targetlist, qual: condition.into_iter().collect(), ..Plan::default() };
    SeqScan { scan: Scan { plan, scanrelid: 1 } }.into()
}

pub(super) fn update(
    column: i32,
    value: Node,
    condition: Option<Node>,
    list: Vec<Node>,
) -> ModifyTable {
    let (targetlist, returning_lists) = returning(list);
    ModifyTable {
        plan: Plan {
            targetlist,
            lefttree: Some(places(vec![value], condition, "ctid")),
            ..Plan::default()
        },
        operation: CmdType::CmdUpdate,
        can_set_tag: true,
        result_relations: vec![Node::IntItem(1)],
        update_colnos_lists: vec![Node::List(vec![Node::IntItem(column)])],
        returning_lists,
        ..ModifyTable::default()
    }
}

pub(super) fn remove(condition: Option<Node>, list: Vec<Node>) -> ModifyTable {
    let (targetlist, returning_lists) = returning(list);
    ModifyTable {
        plan: Plan {
            targetlist,
            lefttree: Some(places(Vec::new(), condition, "ctid")),
            ..Plan::default()
        },
        operation: CmdType::CmdDelete,
        can_set_tag: true,
        result_relations: vec![Node::IntItem(1)],
        returning_lists,
        ..ModifyTable::default()
    }
}

pub(super) fn equal(a: Node, b: Node) -> Node {
    op(crate::node::tests::EQ, a, b)
}

/// The rows a statement gives and how many it changed.
pub(super) fn run(kit: &mut Kit, stmt: PlannedStmt) -> SqlResult<(Vec<Values>, u64)> {
    let s = &mut kit.session;
    let mut running = execute(s, Rc::new(stmt), Rc::new([]))?;
    let mut dest = Collect::default();
    let count = running.run(s, true, 0, &mut dest)?;
    running.finish(s)?;
    let number = |v: &Option<Datum>| v.as_ref().map(|v| v.as_i32().unwrap());
    Ok((dest.rows.iter().map(|r| r.0.iter().map(number).collect()).collect(), count))
}

pub(super) fn write(kit: &mut Kit, m: Oid, node: ModifyTable) -> SqlResult<(Vec<Values>, u64)> {
    let operation = node.operation;
    run(kit, statement(m, operation, node))
}

pub(super) fn all_rows() -> SeqScan {
    SeqScan { scan: Scan { plan: plan(whole()), scanrelid: 1 } }
}

pub(super) fn contents(kit: &mut Kit, m: Oid) -> Vec<Values> {
    run(kit, statement(m, CmdType::CmdSelect, all_rows())).unwrap().0
}

pub(super) fn row<const N: usize>(values: [i32; N]) -> Values {
    values.into_iter().map(Some).collect()
}

pub(super) fn says(error: &SqlError) -> (&str, Option<&str>) {
    (&error.message, error.fields.detail.as_deref())
}

#[test]
fn rows_are_added_with_their_generated_columns() {
    let (mut kit, m) = kit();
    let done = write(&mut kit, m, insert(&[(3, Some(30)), (4, Some(40))], whole()));
    assert_eq!(done, Ok((vec![row([3, 30, 31]), row([4, 40, 41])], 2)));
    assert_eq!(contents(&mut kit, m).len(), 4);
}

#[test]
fn a_row_that_breaks_a_constraint_is_refused() {
    let (mut kit, m) = kit();
    let error = write(&mut kit, m, insert(&[(3, None)], whole())).unwrap_err();
    let text = "null value in column \"n\" of relation \"m\" violates not-null constraint";
    assert_eq!(error.code, states::NOT_NULL_VIOLATION);
    assert_eq!(says(&error), (text, Some("Failing row contains (3, null, null).")));
    assert_eq!(error.fields.table.as_deref(), Some("m"));
    assert_eq!(error.fields.column.as_deref(), Some("n"));

    let error = write(&mut kit, m, insert(&[(3, Some(-1))], whole())).unwrap_err();
    let text = "new row for relation \"m\" violates check constraint \"positive\"";
    assert_eq!(error.code, states::CHECK_VIOLATION);
    assert_eq!(says(&error), (text, Some("Failing row contains (3, -1, 0).")));
    assert_eq!(error.fields.constraint.as_deref(), Some("positive"));

    let error = write(&mut kit, m, insert(&[(1, Some(5))], whole())).unwrap_err();
    let text = "duplicate key value violates unique constraint \"m_pkey\"";
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    assert_eq!(says(&error), (text, Some("Key (id)=(1) already exists.")));
    assert_eq!(error.fields.constraint.as_deref(), Some("m_pkey"));
    assert_eq!(contents(&mut kit, m).len(), 2);
}

#[test]
fn an_update_gives_the_rows_before_and_after() {
    let (mut kit, m) = kit();
    let next = op(PLUS, var(1, 2), int(1));
    let done = write(&mut kit, m, update(2, next, None, vec![old(2), new(2), var(1, 3)]));
    assert_eq!(done, Ok((vec![row([10, 11, 12]), row([20, 21, 22])], 2)));

    let second = || Some(equal(var(1, 1), int(2)));
    let error = write(&mut kit, m, update(1, int(1), second(), whole())).unwrap_err();
    assert_eq!(error.code, states::UNIQUE_VIOLATION);
    assert_eq!(error.fields.detail.as_deref(), Some("Key (id)=(1) already exists."));
    let error = write(&mut kit, m, update(2, int(-5), second(), whole())).unwrap_err();
    assert_eq!(error.fields.detail.as_deref(), Some("Failing row contains (2, -5, -4)."));
}

#[test]
fn a_new_row_was_nowhere_before() {
    let (mut kit, m) = kit();
    let place = Var { vartype: t::TIDOID, ..Var::default() };
    let list = [VarReturningType::VarReturningOld, VarReturningType::VarReturningNew];
    let list = list.map(|varreturningtype| {
        let (varno, varattno, vartypmod) = (1, -1, -1);
        Var { varno, varattno, vartypmod, varreturningtype, ..place.clone() }.into()
    });
    let stmt = statement(m, CmdType::CmdInsert, insert(&[(3, Some(30))], list.to_vec()));
    let s = &mut kit.session;
    let mut running = execute(s, Rc::new(stmt), Rc::new([])).unwrap();
    let mut dest = Collect::default();
    running.run(s, true, 0, &mut dest).unwrap();
    assert_eq!(dest.rows[0].0.iter().map(Option::is_some).collect::<Vec<_>>(), [false, true]);
}

#[test]
fn a_deleted_row_has_no_new_values() {
    let (mut kit, m) = kit();
    let first = Some(equal(var(1, 1), int(1)));
    let done = write(&mut kit, m, remove(first, vec![var(1, 2), old(2), new(2)]));
    assert_eq!(done, Ok((vec![vec![Some(10), Some(10), None]], 1)));
    assert_eq!(contents(&mut kit, m), [row([2, 20, 21])]);
}

pub(super) fn on_conflict(
    kit: &mut Kit,
    m: Oid,
    action: OnConflictAction,
    node: ModifyTable,
) -> ModifyTable {
    let index = kit.session.relation(m).unwrap().indexes[0];
    let on_conflict_action = action;
    ModifyTable { on_conflict_action, arbiter_indexes: vec![Node::OidItem(index)], ..node }
}

#[test]
fn a_repeated_key_can_do_nothing() {
    let (mut kit, m) = kit();
    let action = OnConflictAction::OnconflictNothing;
    let node = insert(&[(1, Some(5)), (3, Some(5)), (3, Some(6))], whole());
    let node = ModifyTable { on_conflict_action: action, ..node };
    assert_eq!(write(&mut kit, m, node), Ok((vec![row([3, 5, 6])], 1)));
}

#[test]
fn a_repeated_key_can_change_the_row_there_is() {
    let (mut kit, m) = kit();
    let action = OnConflictAction::OnconflictUpdate;
    // `do update set n = excluded.n + m.n`
    let sum = |node| ModifyTable {
        on_conflict_set: targets(vec![op(PLUS, var(INNER, 2), var(1, 2))]),
        on_conflict_cols: vec![Node::IntItem(2)],
        ..node
    };
    let node = sum(insert(&[(1, Some(5))], vec![old(2), new(2), var(1, 2), var(1, 3)]));
    let node = on_conflict(&mut kit, m, action, node);
    assert_eq!(write(&mut kit, m, node), Ok((vec![row([10, 15, 15, 16])], 1)));

    let node = sum(insert(&[(4, Some(5)), (4, Some(6))], whole()));
    let node = on_conflict(&mut kit, m, action, node);
    let error = write(&mut kit, m, node).unwrap_err();
    assert_eq!(error.code, states::CARDINALITY_VIOLATION);
    let text = "ON CONFLICT DO UPDATE command cannot affect row a second time";
    assert_eq!(error.message, text);

    let node = sum(insert(&[(2, Some(5))], whole()));
    let on_conflict_where = Some(Node::List(vec![op(GT, var(1, 2), int(100))]));
    let node = on_conflict(&mut kit, m, action, ModifyTable { on_conflict_where, ..node });
    assert_eq!(write(&mut kit, m, node), Ok((vec![], 0)));
}

#[test]
fn a_repeated_key_can_give_the_row_there_is() {
    let (mut kit, m) = kit();
    let node = insert(&[(4, Some(5)), (4, Some(6))], vec![var(1, 1), var(1, 2)]);
    let node = on_conflict(&mut kit, m, OnConflictAction::OnconflictSelect, node);
    assert_eq!(write(&mut kit, m, node), Ok((vec![row([4, 5]), row([4, 5])], 2)));
    let node = insert(&[(1, Some(5))], whole());
    let node = on_conflict(&mut kit, m, OnConflictAction::OnconflictSelect, node);
    let on_conflict_lock_strength = LockClauseStrength::LcsForupdate;
    let node = ModifyTable { on_conflict_lock_strength, ..node };
    assert_eq!(write(&mut kit, m, node), Ok((vec![row([1, 10, 11])], 1)));
}

#[test]
fn a_view_and_a_policy_refuse_rows() {
    let option = |kind, polname: Option<&str>| {
        let (relname, polname) = (Some("v".to_owned()), polname.map(str::to_owned));
        let qual = Some(Node::List(vec![op(LT, var(1, 2), int(100))]));
        WithCheckOption { kind, relname, polname, qual, cascaded: false }.into()
    };
    let try_with = |option: Node| {
        let (mut kit, m) = kit();
        let node = insert(&[(3, Some(200))], whole());
        let with_check_option_lists = vec![Node::List(vec![option])];
        write(&mut kit, m, ModifyTable { with_check_option_lists, ..node }).unwrap_err()
    };
    let error = try_with(option(WCOKind::WcoViewCheck, None));
    assert_eq!(error.code, states::WITH_CHECK_OPTION_VIOLATION);
    let detail = Some("Failing row contains (3, 200, 201).");
    assert_eq!(says(&error), ("new row violates check option for view \"v\"", detail));
    let error = try_with(option(WCOKind::WcoRlsInsertCheck, None));
    assert_eq!(error.code, states::INSUFFICIENT_PRIVILEGE);
    assert_eq!(error.message, "new row violates row-level security policy for table \"v\"");
    let error = try_with(option(WCOKind::WcoRlsInsertCheck, Some("p")));
    assert_eq!(error.message, "new row violates row-level security policy \"p\" for table \"v\"");
}

#[test]
fn a_new_row_has_no_place_when_the_policies_see_it() {
    // `with check (ctid = '(4294967295,0)')`
    let ctid = Var { varno: 1, varattno: -1, vartype: t::TIDOID, ..Var::default() };
    let nowhere = Const {
        consttype: t::TIDOID,
        constlen: 6,
        constvalue: Some(crate::expr::tid((u32::MAX, 0))),
        ..Const::default()
    };
    let args = vec![ctid.into(), nowhere.into()];
    let (opfuncid, opresulttype) = (F_TIDEQ, t::BOOLOID);
    let is_nowhere = OpExpr { opfuncid, opresulttype, args, ..OpExpr::default() }.into();
    let kind = WCOKind::WcoRlsInsertCheck;
    let qual = Some(Node::List(vec![is_nowhere]));
    let option =
        WithCheckOption { kind, relname: Some("m".to_owned()), qual, ..Default::default() };
    let mut all = functions();
    all.push(("tideq", |_, call| Ok(Some((call.arg(0)? == call.arg(1)?).into()))));
    let (mut kit, m) = prepared(Kit::new(&all));
    let node = insert(&[(3, Some(200))], whole());
    let with_check_option_lists = vec![Node::List(vec![option.into()])];
    let done = write(&mut kit, m, ModifyTable { with_check_option_lists, ..node });
    assert_eq!(done.unwrap().1, 1);
}

#[test]
fn a_materialized_view_is_written_to_while_it_is_refreshed() {
    let (mut kit, m) = kit();
    let kind = [(pg_class::RELKIND, pg_class::RELKIND_MATVIEW.into())];
    let is_m = |r: &Row| r.oid(pg_class::OID) == Ok(m);
    change(&mut kit.session, pg_class::RELATION_RELATION_ID, is_m, &kind);
    let error = write(&mut kit, m, remove(None, whole())).unwrap_err();
    let text = "cannot change materialized view \"m\"";
    assert_eq!((error.code, &*error.message), (states::WRONG_OBJECT_TYPE, text));
    kit.session.slot::<ViewMaintenance>().0 = 1;
    assert_eq!(write(&mut kit, m, remove(None, whole())).unwrap().1, 2);
}

#[test]
fn how_many_keys_were_there() {
    let (mut kit, m) = kit();
    let action = OnConflictAction::OnconflictNothing;
    let node = insert(&[(1, Some(5)), (4, Some(5))], vec![]);
    let node = ModifyTable { on_conflict_action: action, ..node };
    let facts = |kit: &mut Kit, node: ModifyTable| {
        let report = measured(kit, statement(m, CmdType::CmdInsert, node), COUNTS);
        let facts = &report.nodes[&0].facts;
        (counts(&report.nodes[&1]).0, facts.second, facts.filtered[0])
    };
    assert_eq!(facts(&mut kit, node), (2, 1, 0));
    let node = ModifyTable {
        on_conflict_set: targets(vec![op(PLUS, var(INNER, 2), var(1, 2))]),
        on_conflict_cols: vec![Node::IntItem(2)],
        on_conflict_where: Some(Node::List(vec![op(GT, var(1, 2), int(15))])),
        ..insert(&[(1, Some(5)), (2, Some(5)), (7, Some(7))], vec![])
    };
    let node = on_conflict(&mut kit, m, OnConflictAction::OnconflictUpdate, node);
    assert_eq!(facts(&mut kit, node), (3, 2, 1));
}

#[test]
fn a_materialized_view_without_rows_is_only_shown() {
    let (mut kit, m) = kit();
    let to = [
        (pg_class::RELKIND, pg_class::RELKIND_MATVIEW.into()),
        (pg_class::RELISPOPULATED, false.into()),
    ];
    let is_m = |r: &Row| r.oid(pg_class::OID) == Ok(m);
    change(&mut kit.session, pg_class::RELATION_RELATION_ID, is_m, &to);
    let error = run(&mut kit, statement(m, CmdType::CmdSelect, all_rows())).unwrap_err();
    let text = "materialized view \"m\" has not been populated";
    assert_eq!((error.code, &*error.message), (states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    let hint = "Use the REFRESH MATERIALIZED VIEW command.";
    assert_eq!(error.fields.hint.as_deref(), Some(hint));
    *kit.session.slot::<Purpose>() = Purpose::Show;
    let stmt = Rc::new(statement(m, CmdType::CmdSelect, all_rows()));
    assert!(execute(&mut kit.session, stmt, Rc::new([])).is_ok());
}
