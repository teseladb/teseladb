//! Plans made by hand.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, PgFn, Row, SqlResult, functions as f};
use teseladb_rel_nodes::pipeline::Collect;
use teseladb_rel_nodes::{
    BoolExpr, BoolExprType, CmdType, Const, FuncExpr, Node, OpExpr, Param, ParamKind, Plan,
    PlannedStmt, ResultPlan, SubLinkType, SubPlan, TargetEntry, Var,
};
use teseladb_rel_testkit::Kit;

use crate::execute;

/// The functions the plans call.
pub(crate) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("int4pl", |_, call| Ok(Some((call.arg_i32(0)? + call.arg_i32(1)?).into()))),
    ("int4eq", |_, call| Ok(Some((call.arg_i32(0)? == call.arg_i32(1)?).into()))),
    ("hashint4", |_, call| Ok(Some((call.arg_i32(0)? % 7).into()))),
    ("int4lt", |_, call| Ok(Some((call.arg_i32(0)? < call.arg_i32(1)?).into()))),
    ("int4gt", |_, call| Ok(Some((call.arg_i32(0)? > call.arg_i32(1)?).into()))),
    ("btint4cmp", |_, call| Ok(Some((call.arg_i32(0)?.cmp(&call.arg_i32(1)?) as i32).into()))),
    ("int48", |_, call| Ok(Some(i64::from(call.arg_i32(0)?).into()))),
    ("drandom", |_, _| Ok(Some(0.5f64.into()))),
    ("array_cardinality", |s, call| {
        let layout = s.type_info(t::INT4OID)?.layout;
        let array = teseladb_rel_core::array::Array::from_datum(call.arg(0)?, layout)?;
        Ok(Some((array.values.len() as i32).into()))
    }),
    ("generate_series_int4", |_, call| {
        let next = match call.state.extra.take().and_then(|e| e.downcast::<i32>().ok()) {
            Some(last) => *last + 1,
            None => call.arg_i32(0)?,
        };
        call.state.set.done = next > call.arg_i32(1)?;
        if call.state.set.done {
            return Ok(None);
        }
        call.state.extra = Some(Box::new(next));
        Ok(Some(next.into()))
    }),
];

/// The column of a table or of a child.
pub(crate) fn var(varno: i32, varattno: i16) -> Node {
    let (vartype, vartypmod) = (t::INT4OID, -1);
    Var { varno, varattno, vartype, vartypmod, ..Var::default() }.into()
}

/// `generate_series(from, to)`.
pub(crate) fn series(from: Node, to: Node) -> Node {
    FuncExpr {
        funcid: f::F_GENERATE_SERIES_INT4_INT4,
        funcresulttype: t::INT4OID,
        funcretset: true,
        args: vec![from, to],
        ..FuncExpr::default()
    }
    .into()
}

pub(crate) fn int(value: impl Into<Option<i32>>) -> Node {
    let constvalue = value.into().map(Datum::from);
    Const { consttype: t::INT4OID, consttypmod: -1, constvalue, ..Const::default() }.into()
}

pub(crate) fn boolean(value: bool) -> Node {
    let constvalue = Some(value.into());
    Const { consttype: t::BOOLOID, consttypmod: -1, constvalue, ..Const::default() }.into()
}

/// A parameter a part of the plan gives to another.
pub(crate) fn param(id: i32, oid: Oid) -> Node {
    let (paramkind, paramtypmod) = (ParamKind::ParamExec, -1);
    Param { paramkind, paramid: id, paramtype: oid, paramtypmod, ..Param::default() }.into()
}

/// `a + b` or `a = b`.
pub(crate) fn op(opno: u32, a: Node, b: Node) -> Node {
    let (opfuncid, opresulttype) = match opno {
        EQ => (f::F_INT4EQ, t::BOOLOID),
        LT => (f::F_INT4LT, t::BOOLOID),
        GT => (f::F_INT4GT, t::BOOLOID),
        _ => (f::F_INT4PL, t::INT4OID),
    };
    let opno = Oid(opno);
    OpExpr { opno, opfuncid, opresulttype, args: vec![a, b], ..OpExpr::default() }.into()
}

pub(crate) const EQ: u32 = 96;
pub(crate) const LT: u32 = 97;
pub(crate) const GT: u32 = 521;
pub(crate) const PLUS: u32 = 551;

pub(crate) fn targets(list: Vec<Node>) -> Vec<Node> {
    let entry = |(i, expr)| {
        let (resno, resname) = (i as i16 + 1, Some(format!("c{}", i + 1)));
        TargetEntry { expr: Some(expr), resno, resname, ..TargetEntry::default() }.into()
    };
    list.into_iter().enumerate().map(entry).collect()
}

pub(crate) fn plan(list: Vec<Node>) -> Plan {
    Plan { targetlist: targets(list), ..Plan::default() }
}

/// A row, or none when the condition is false.
pub(crate) fn result(list: Vec<Node>, condition: Option<Node>) -> ResultPlan {
    let resconstantqual = condition.map(|c| Node::List(vec![c]));
    ResultPlan { plan: plan(list), resconstantqual, ..ResultPlan::default() }
}

pub(crate) fn select(tree: impl Into<Node>, subplans: Vec<Node>, params: usize) -> PlannedStmt {
    PlannedStmt {
        command_type: CmdType::CmdSelect,
        plan_tree: Some(tree.into()),
        subplans,
        param_exec_types: vec![Node::OidItem(t::INT4OID); params],
        ..PlannedStmt::default()
    }
}

pub(crate) fn rows(kit: &mut Kit, stmt: PlannedStmt) -> SqlResult<Vec<Vec<Option<i32>>>> {
    let s = &mut kit.session;
    let mut running = execute(s, Rc::new(stmt), Rc::new([]))?;
    let mut dest = Collect::default();
    let count = running.run(s, true, 0, &mut dest)?;
    running.finish(s)?;
    assert_eq!(count as usize, dest.rows.len());
    Ok(numbers(&dest))
}

fn numbers(dest: &Collect) -> Vec<Vec<Option<i32>>> {
    let number = |v: &Option<Datum>| match v {
        Some(Datum::Bool(b)) => Some(i32::from(*b)),
        Some(Datum::Int8(n)) => Some(*n as i32),
        Some(v) => Some(v.as_i32().expect("a number")),
        None => None,
    };
    dest.rows.iter().map(|Row(row)| row.iter().map(number).collect()).collect()
}

/// The first column of what each step of a cursor gives: how many rows and whether forward.
pub(crate) fn fetches(
    kit: &mut Kit,
    stmt: PlannedStmt,
    steps: &[(u64, bool)],
) -> SqlResult<Vec<Vec<Option<i32>>>> {
    let s = &mut kit.session;
    let mut running = execute(s, Rc::new(stmt), Rc::new([]))?;
    let mut all = Vec::new();
    for (count, forward) in steps {
        let mut dest = Collect::default();
        running.run(s, *forward, *count, &mut dest)?;
        all.push(numbers(&dest).into_iter().map(|row| row[0]).collect());
    }
    Ok(all)
}

pub(crate) fn sublink(kind: SubLinkType) -> SubPlan {
    let (sub_link_type, plan_id) = (kind, 1);
    SubPlan { sub_link_type, plan_id, first_col_type: t::INT4OID, ..SubPlan::default() }
}

#[test]
fn a_result_is_a_row_or_nothing() {
    let mut kit = Kit::new(FUNCTIONS);
    let sum = op(PLUS, int(1), int(2));
    let all = rows(&mut kit, select(result(vec![sum.clone()], None), vec![], 0));
    assert_eq!(all, Ok(vec![vec![Some(3)]]));
    let none = rows(&mut kit, select(result(vec![sum], Some(boolean(false))), vec![], 0));
    assert_eq!(none, Ok(vec![]));
}

#[test]
fn a_subquery_as_an_expression() {
    let mut kit = Kit::new(FUNCTIONS);
    let mut run = |kind, inner: ResultPlan| {
        let outer = result(vec![sublink(kind).into()], None);
        rows(&mut kit, select(outer, vec![inner.into()], 0)).unwrap()[0][0]
    };
    let empty = || result(vec![int(5)], Some(boolean(false)));
    assert_eq!(run(SubLinkType::ExprSublink, result(vec![int(5)], None)), Some(5));
    assert_eq!(run(SubLinkType::ExprSublink, empty()), None);
    assert_eq!(run(SubLinkType::ExistsSublink, result(vec![int(5)], None)), Some(1));
    assert_eq!(run(SubLinkType::ExistsSublink, empty()), Some(0));
}

#[test]
fn a_subquery_reads_what_it_is_given() {
    let mut kit = Kit::new(FUNCTIONS);
    let correlated = |n| {
        let (par_param, args) = (vec![Node::IntItem(0)], vec![int(n)]);
        SubPlan { par_param, args, ..sublink(SubLinkType::ExprSublink) }.into()
    };
    // The same subquery runs twice, with another value each time.
    let mut inner = result(vec![op(PLUS, param(0, t::INT4OID), int(1))], None);
    inner.plan.all_param = [0].into_iter().collect();
    let outer = result(vec![correlated(1), correlated(10)], None);
    let all = rows(&mut kit, select(outer, vec![inner.into()], 1));
    assert_eq!(all, Ok(vec![vec![Some(2), Some(11)]]));
}

#[test]
fn a_subquery_gives_several_columns_before_they_are_read() {
    let mut kit = Kit::new(FUNCTIONS);
    // The columns come before the subquery in the list, as in `UPDATE … SET (a, b) = (SELECT …)`.
    let mut run = |condition: Option<Node>| {
        let several = SubPlan {
            par_param: vec![Node::IntItem(0)],
            args: vec![int(4)],
            set_param: vec![Node::IntItem(1), Node::IntItem(2)],
            ..sublink(SubLinkType::MultiexprSublink)
        };
        let next = op(PLUS, param(0, t::INT4OID), int(1));
        let mut inner = result(vec![param(0, t::INT4OID), next], condition);
        inner.plan.all_param = [0].into_iter().collect();
        let sum = op(PLUS, param(1, t::INT4OID), param(2, t::INT4OID));
        let outer = result(vec![param(1, t::INT4OID), sum, several.into()], None);
        rows(&mut kit, select(outer, vec![inner.into()], 3))
    };
    assert_eq!(run(None), Ok(vec![vec![Some(4), Some(9), None]]));
    assert_eq!(run(Some(boolean(false))), Ok(vec![vec![None, None, None]]));
}

#[test]
fn two_places_with_the_same_hashed_subquery() {
    let mut kit = Kit::new(FUNCTIONS);
    let is_in = |left| {
        let link = SubPlan {
            testexpr: Some(op(EQ, int(left), param(0, t::INT4OID))),
            param_ids: vec![Node::IntItem(0)],
            use_hash_table: true,
            ..sublink(SubLinkType::AnySublink)
        };
        Node::from(link)
    };
    // Each place sees that the parameter changed, though the other one read the rows again.
    let mut inner = result(vec![param(1, t::INT4OID)], None);
    inner.plan.all_param = [1].into_iter().collect();
    let either = BoolExpr {
        boolop: BoolExprType::OrExpr,
        args: vec![is_in(1), is_in(2)],
        ..BoolExpr::default()
    };
    let mut middle = result(vec![int(5)], Some(either.into()));
    middle.plan.all_param = [1].into_iter().collect();
    let given = |n| {
        let (par_param, args) = (vec![Node::IntItem(1)], vec![int(n)]);
        SubPlan { plan_id: 2, par_param, args, ..sublink(SubLinkType::ExprSublink) }.into()
    };
    let outer = result(vec![given(3), given(2), given(1), given(3)], None);
    let all = rows(&mut kit, select(outer, vec![inner.into(), middle.into()], 2));
    assert_eq!(all, Ok(vec![vec![None, Some(5), Some(5), None]]));
}

#[test]
fn any_and_all_with_and_without_a_hash() {
    let mut kit = Kit::new(FUNCTIONS);
    let mut run = |kind, hashed, left: Node, inner: ResultPlan| {
        let link = SubPlan {
            testexpr: Some(op(EQ, left, param(0, t::INT4OID))),
            param_ids: vec![Node::IntItem(0)],
            use_hash_table: hashed,
            ..sublink(kind)
        };
        let outer = result(vec![link.into()], None);
        rows(&mut kit, select(outer, vec![inner.into()], 1)).unwrap()[0][0]
    };
    let one = |n: Option<i32>| result(vec![int(n)], None);
    let empty = || result(vec![int(1)], Some(boolean(false)));
    for hashed in [false, true] {
        let any = SubLinkType::AnySublink;
        assert_eq!(run(any, hashed, int(1), one(Some(1))), Some(1));
        assert_eq!(run(any, hashed, int(1), one(Some(2))), Some(0));
        assert_eq!(run(any, hashed, int(1), one(None)), None);
        assert_eq!(run(any, hashed, int(None), one(Some(1))), None);
        assert_eq!(run(any, hashed, int(None), empty()), Some(0));
    }
    let all = SubLinkType::AllSublink;
    assert_eq!(run(all, false, int(1), one(Some(2))), Some(0));
    assert_eq!(run(all, false, int(1), empty()), Some(1));
}

#[test]
fn an_initial_plan_gives_its_parameter_once() {
    let mut kit = Kit::new(FUNCTIONS);
    let mut outer = result(vec![op(PLUS, param(0, t::INT4OID), param(0, t::INT4OID))], None);
    let init = SubPlan {
        is_init_plan: true,
        set_param: vec![Node::IntItem(0)],
        ..sublink(SubLinkType::ExprSublink)
    };
    outer.plan.init_plan = vec![init.into()];
    let all = rows(&mut kit, select(outer, vec![result(vec![int(21)], None).into()], 1));
    assert_eq!(all, Ok(vec![vec![Some(42)]]));
}
