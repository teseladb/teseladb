//! What the folding gives. The expected results are those of `EXPLAIN (VERBOSE)` in the reference server.

use super::super::simplify::place_arguments;
use super::*;
use teseladb_rel_core::fmgr::{FnCall, PgFn};
use teseladb_rel_core::ids::pg_type::{BOOLOID, INT4OID, TEXTOID};
use teseladb_rel_core::{Datum, SqlError, functions};
use teseladb_rel_nodes::hooks::SqlBody;
use teseladb_rel_nodes::{
    CaseTestExpr, CmdType, FuncExpr, NamedArgExpr, NullIfExpr, Query, TargetEntry,
};
use teseladb_rel_testkit::Kit;

const PLUS: Oid = Oid(551);
const TIMES: Oid = Oid(514);
const GREATER: Oid = Oid(521);
const EQUAL: Oid = Oid(96);

/// The first column of the table is never null, as `n` in the reference; the second one, `m`, can be.
struct Root(Vec<Oid>);

impl NotNull for Root {
    fn not_null(&mut self, _: &mut Session, _: i32, attnum: i16) -> SqlResult<bool> {
        Ok(attnum == 1)
    }
}

impl FoldRoot for Root {
    fn uses_function(&mut self, function: Oid) {
        self.0.push(function);
    }
    fn uses_type(&mut self, type_oid: Oid) {
        self.0.push(type_oid);
    }
}

/// Calls of functions, which is what these tests need of the executor.
fn value(s: &mut Session, node: &Node) -> SqlResult<Option<Datum>> {
    let (function, collation, args) = match node {
        Node::Const(c) => return Ok(c.constvalue.clone()),
        Node::FuncExpr(e) => (e.funcid, e.inputcollid, &e.args),
        Node::OpExpr(e) => (e.opfuncid, e.inputcollid, &e.args),
        Node::NullIfExpr(e) => {
            let first = value(s, &e.args[0])?;
            let second = value(s, &e.args[1])?;
            let equal = s.call(e.opfuncid, e.inputcollid, &[first.clone(), second])?;
            return Ok(if equal == Some(true.into()) { None } else { first });
        }
        _ => return Err(SqlError::internal("the tests do not evaluate this")),
    };
    let args = args.iter().map(|a| value(s, a)).collect::<SqlResult<Vec<_>>>()?;
    s.call(function, collation, &args)
}

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("int4pl", |_, c: &mut FnCall<'_>| Ok(Some((c.arg_i32(0)? + c.arg_i32(1)?).into()))),
    ("int4mul", |_, c| Ok(Some((c.arg_i32(0)? * c.arg_i32(1)?).into()))),
    ("int4gt", |_, c| Ok(Some((c.arg_i32(0)? > c.arg_i32(1)?).into()))),
    ("int4eq", |_, c| Ok(Some((c.arg_i32(0)? == c.arg_i32(1)?).into()))),
    ("now", |_, _| Ok(Some(7i64.into()))),
];

fn kit() -> Kit {
    let mut kit = Kit::new(FUNCTIONS);
    kit.session.slot::<Pipeline>().evaluate = |s, node, _| value(s, node);
    kit
}

fn int(value: impl Into<Option<i32>>) -> Node {
    typed(INT4OID, value.into().map(Datum::from))
}

fn typed(type_oid: Oid, value: Option<Datum>) -> Node {
    constant(&mut kit().session, type_oid, -1, Oid::INVALID, value).unwrap().into()
}

fn column(varattno: i16) -> Node {
    Var { varno: 1, varattno, vartype: INT4OID, vartypmod: -1, ..Var::default() }.into()
}

fn n() -> Node {
    column(1)
}

fn m() -> Node {
    column(2)
}

/// An operator as the planner leaves it, with its function.
fn op(opno: Oid, a: Node, b: Node) -> Node {
    let (opfuncid, opresulttype) = match opno {
        PLUS => (functions::F_INT4PL, INT4OID),
        TIMES => (functions::F_INT4MUL, INT4OID),
        GREATER => (functions::F_INT4GT, BOOLOID),
        _ => (functions::F_INT4EQ, BOOLOID),
    };
    OpExpr { opno, opfuncid, opresulttype, args: vec![a, b], ..OpExpr::default() }.into()
}

fn call(funcid: Oid, funcresulttype: Oid, args: Vec<Node>) -> Node {
    FuncExpr { funcid, funcresulttype, args, ..FuncExpr::default() }.into()
}

fn fold(node: Node) -> Node {
    let mut kit = kit();
    eval_const_expressions(&mut kit.session, Some(&mut Root(Vec::new())), None, node).unwrap()
}

fn distinct(a: Node, b: Node) -> Node {
    let Node::OpExpr(e) = op(EQUAL, a, b) else { unreachable!() };
    DistinctExpr {
        opno: e.opno,
        opfuncid: e.opfuncid,
        opresulttype: e.opresulttype,
        args: e.args,
        ..DistinctExpr::default()
    }
    .into()
}

fn is_null_test(arg: Node, nulltesttype: NullTestType) -> Node {
    NullTest { arg: Some(arg), nulltesttype, argisrow: false, location: 0 }.into()
}

fn when(condition: Node, result: Node) -> Node {
    CaseWhen { expr: Some(condition), result: Some(result), location: 0 }.into()
}

fn case(arg: Option<Node>, args: Vec<Node>, default: Node) -> Node {
    CaseExpr { casetype: INT4OID, arg, args, defresult: Some(default), ..CaseExpr::default() }
        .into()
}

#[test]
fn a_call_with_constants_is_its_result() {
    assert_eq!(fold(op(PLUS, int(1), int(2))), int(3));
    assert_eq!(fold(op(PLUS, op(PLUS, int(1), int(2)), m())), op(PLUS, int(3), m()));
    // The sum is not put in another order.
    let sum = op(PLUS, int(1), op(PLUS, int(2), m()));
    assert_eq!(fold(sum.clone()), sum);
    // A strict function of a null is null, whatever the rest is.
    assert_eq!(fold(op(PLUS, m(), int(None))), int(None));
}

#[test]
fn a_stable_function_waits_unless_its_value_is_a_guess() {
    let now = call(functions::F_NOW, pg_type::TIMESTAMPTZOID, vec![]);
    assert_eq!(fold(now.clone()), now);
    let guess = estimate_expression_value(&mut kit().session, None, now).unwrap();
    assert_eq!(guess, typed(pg_type::TIMESTAMPTZOID, Some(7i64.into())));
}

#[test]
fn a_known_parameter_is_a_constant() {
    let param = |paramid| {
        let paramkind = ParamKind::ParamExtern;
        Node::from(Param {
            paramkind,
            paramid,
            paramtype: INT4OID,
            paramtypmod: -1,
            ..Param::default()
        })
    };
    let params: Params = [(INT4OID, Some(4.into()))].into();
    let sum = op(PLUS, param(1), int(1));
    let s = &mut kit().session;
    assert_eq!(eval_const_expressions(s, None, Some(&params), sum.clone()).unwrap(), int(5));
    assert_eq!(eval_const_expressions(s, None, None, sum.clone()).unwrap(), sum);
    assert_eq!(eval_const_expressions(s, None, Some(&params), param(2)).unwrap(), param(2));
}

#[test]
fn and_and_or_lose_what_does_not_decide() {
    let more = || op(GREATER, m(), int(1));
    let (yes, no, null) =
        (|| bool_const(Some(true)), || bool_const(Some(false)), || bool_const(None));
    assert_eq!(fold(or_clause(vec![yes(), more()])), yes());
    assert_eq!(fold(or_clause(vec![null(), more()])), or_clause(vec![more(), null()]));
    assert_eq!(fold(or_clause(vec![no(), more()])), more());
    assert_eq!(fold(and_clause(vec![null(), more()])), and_clause(vec![more(), null()]));
    assert_eq!(fold(and_clause(vec![null(), no()])), no());
    let inner = or_clause(vec![op(GREATER, n(), int(2)), yes()]);
    assert_eq!(fold(or_clause(vec![more(), inner])), yes());
    match fold(not_clause(not_clause(more()))) {
        // The function of a negated operator is found when it is needed.
        Node::OpExpr(e) => assert_eq!((e.opno, e.args), (GREATER, vec![m(), int(1)])),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_case_keeps_the_branches_that_can_be_taken() {
    let test =
        || Node::from(CaseTestExpr { type_id: INT4OID, type_mod: -1, collation: Oid::INVALID });
    let is = |value| op(EQUAL, test(), value);
    // CASE 1 WHEN 1 THEN n ELSE m END
    assert_eq!(fold(case(Some(int(1)), vec![when(is(int(1)), n())], m())), n());
    // CASE 5 WHEN m THEN 1 WHEN 5 THEN 2 ELSE 3 END
    let searched =
        case(Some(int(5)), vec![when(is(m()), int(1)), when(is(int(5)), int(2))], int(3));
    let expected = case(None, vec![when(op(EQUAL, int(5), m()), int(1))], int(2));
    assert_eq!(fold(searched), expected);
    // With a column to compare the CASE is as it was.
    let simple = case(Some(m()), vec![when(is(int(1)), int(2))], int(None));
    assert_eq!(fold(simple.clone()), simple);
    let never = case(None, vec![when(bool_const(Some(false)), int(1))], int(None));
    assert_eq!(fold(never), int(None));
}

#[test]
fn coalesce_ends_in_what_is_never_null() {
    let coalesce =
        |args| Node::from(CoalesceExpr { coalescetype: INT4OID, args, ..CoalesceExpr::default() });
    assert_eq!(fold(coalesce(vec![m(), int(3), n()])), coalesce(vec![m(), int(3)]));
    assert_eq!(fold(coalesce(vec![n(), m()])), n());
    assert_eq!(fold(coalesce(vec![int(None), m()])), m());
    assert_eq!(fold(coalesce(vec![int(None)])), int(None));
}

#[test]
fn nullif_is_worked_out_only_with_constants() {
    let nullif = |a: Node, b: Node| {
        Node::from(NullIfExpr {
            opno: EQUAL,
            opfuncid: functions::F_INT4EQ,
            opresulttype: INT4OID,
            args: vec![a, b],
            ..NullIfExpr::default()
        })
    };
    assert_eq!(fold(nullif(int(3), int(4))), int(3));
    assert_eq!(fold(nullif(int(1), int(1))), int(None));
    assert_eq!(fold(nullif(m(), int(None))), m());
    assert_eq!(fold(nullif(m(), int(4))), nullif(m(), int(4)));
}

#[test]
fn is_distinct_from_is_simpler_without_nulls() {
    let answer = |value| bool_const(Some(value));
    assert_eq!(fold(distinct(int(3), int(None))), answer(true));
    assert_eq!(fold(distinct(int(None), int(None))), answer(false));
    assert_eq!(fold(distinct(int(1), int(2))), answer(true));
    assert_eq!(fold(distinct(n(), int(None))), answer(true));
    assert_eq!(fold(distinct(m(), int(5))), distinct(m(), int(5)));
    assert_eq!(fold(distinct(m(), int(None))), is_null_test(m(), NullTestType::IsNotNull));
    // n IS DISTINCT FROM 5 is n <> 5
    match fold(distinct(n(), int(5))) {
        Node::OpExpr(e) => assert_eq!((e.opno, e.args), (Oid(518), vec![n(), int(5)])),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_test_of_null_is_known_for_a_column_without_nulls() {
    assert_eq!(fold(is_null_test(n(), NullTestType::IsNotNull)), bool_const(Some(true)));
    assert_eq!(fold(is_null_test(n(), NullTestType::IsNull)), bool_const(Some(false)));
    let nullable = is_null_test(m(), NullTestType::IsNull);
    assert_eq!(fold(nullable.clone()), nullable);
}

#[test]
fn a_test_of_a_boolean_goes_when_it_is_never_null() {
    let test =
        |arg, booltesttype| Node::from(BooleanTest { arg: Some(arg), booltesttype, location: 0 });
    let n_is_null = || is_null_test(m(), NullTestType::IsNull);
    assert_eq!(fold(test(n_is_null(), BoolTestType::IsTrue)), n_is_null());
    assert_eq!(fold(test(n_is_null(), BoolTestType::IsNotTrue)), not_clause(n_is_null()));
    assert_eq!(fold(test(n_is_null(), BoolTestType::IsUnknown)), bool_const(Some(false)));
    let kept = test(op(GREATER, m(), int(1)), BoolTestType::IsTrue);
    assert_eq!(fold(kept.clone()), kept);
    assert_eq!(fold(test(bool_const(None), BoolTestType::IsNotFalse)), bool_const(Some(true)));
}

#[test]
fn a_call_gets_its_defaults_in_their_places() {
    let named =
        |argnumber, arg| NamedArgExpr { arg: Some(arg), argnumber, ..NamedArgExpr::default() };
    let place = |args| place_arguments(3, args, vec![int(7), int(8)]);
    // f(a, b default 7, c default 8)
    assert_eq!(place(vec![m()]), Ok(vec![m(), int(7), int(8)]));
    assert_eq!(place(vec![m(), n()]), Ok(vec![m(), n(), int(8)]));
    assert_eq!(place(vec![m(), named(2, n()).into()]), Ok(vec![m(), int(7), n()]));
    let all = vec![named(2, int(3)).into(), named(0, int(1)).into(), named(1, int(2)).into()];
    assert_eq!(place(all), Ok(vec![int(1), int(2), int(3)]));
    let error = place(vec![named(2, n()).into()]).unwrap_err();
    assert_eq!(error.message, "not enough default arguments");
}

/// `octet_length($1) * 8`, the body of `bit_length`.
fn bit_length_body(_: &mut Session, call: &FuncExpr) -> SqlResult<Option<Query>> {
    assert_eq!(call.funcid, functions::F_BIT_LENGTH_TEXT);
    let param = Param {
        paramkind: ParamKind::ParamExtern,
        paramid: 1,
        paramtype: TEXTOID,
        paramtypmod: -1,
        ..Param::default()
    };
    let octets = self::call(functions::F_OCTET_LENGTH_TEXT, INT4OID, vec![param.into()]);
    let entry = TargetEntry { expr: Some(op(TIMES, octets, int(8))), ..TargetEntry::default() };
    Ok(Some(Query {
        command_type: CmdType::CmdSelect,
        target_list: vec![entry.into()],
        ..Query::default()
    }))
}

#[test]
fn the_body_of_a_function_takes_the_place_of_the_call() {
    let text = Node::from(Var { vartype: TEXTOID, ..Var::default() });
    let bits = |arg| call(functions::F_BIT_LENGTH_TEXT, INT4OID, vec![arg]);
    let mut kit = kit();
    let s = &mut kit.session;
    // Whoever reads the bodies is not there.
    assert_eq!(
        eval_const_expressions(s, None, None, bits(text.clone())).unwrap(),
        bits(text.clone())
    );
    *s.slot::<SqlBody>() = SqlBody(Some(bit_length_body));
    let mut root = Root(Vec::new());
    let folded = eval_const_expressions(s, Some(&mut root), None, bits(text.clone())).unwrap();
    // FuncExpr made by the body keeps its own form.
    let octets = call(functions::F_OCTET_LENGTH_TEXT, INT4OID, vec![text]);
    assert_eq!(folded, op(TIMES, octets, int(8)));
    assert_eq!(root.0, [functions::F_BIT_LENGTH_TEXT]);
    // A strict function of a null does not need its body.
    assert_eq!(
        eval_const_expressions(s, None, None, bits(typed(TEXTOID, None))).unwrap(),
        int(None)
    );
}
