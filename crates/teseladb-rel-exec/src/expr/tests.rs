use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_constraint, pg_type as t};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{
    Datum, FnCall, Oid, PgFn, Row, Session, SqlError, SqlResult, functions as f, states,
};
use teseladb_rel_nodes::{
    ArrayCoerceExpr, ArrayExpr, BoolExpr, BoolExprType, BoolTestType, BooleanTest, CaseExpr,
    CaseTestExpr, CaseWhen, CoalesceExpr, CoerceToDomain, CoerceToDomainValue, CoerceViaIO,
    CompareType, Const, DistinctExpr, FieldSelect, FuncExpr, MinMaxExpr, MinMaxOp, Node,
    NullIfExpr, NullTest, NullTestType, OpExpr, RelabelType, RowCompareExpr, RowExpr,
    ScalarArrayOpExpr, SubscriptingRef, Var, to_text,
};
use teseladb_rel_testkit::Kit;

use super::evaluate;

type Result = SqlResult<Option<Datum>>;

fn int4pl(_: &mut Session, call: &mut FnCall<'_>) -> Result {
    let sum = call.arg_i32(0)?.checked_add(call.arg_i32(1)?);
    let error = || SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range");
    sum.map(|n| Some(n.into())).ok_or_else(error)
}

fn int4div(_: &mut Session, call: &mut FnCall<'_>) -> Result {
    let quotient = call.arg_i32(0)?.checked_div(call.arg_i32(1)?);
    let error = || SqlError::new(states::DIVISION_BY_ZERO, "division by zero");
    quotient.map(|n| Some(n.into())).ok_or_else(error)
}

fn int4in(_: &mut Session, call: &mut FnCall<'_>) -> Result {
    let text = call.arg_str(0)?.to_owned();
    match text.trim().parse::<i32>() {
        Ok(n) => Ok(Some(n.into())),
        Err(_) => call.soft_fail(SqlError::new(
            states::INVALID_TEXT_REPRESENTATION,
            format!("invalid input syntax for type integer: \"{text}\""),
        )),
    }
}

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("int4pl", int4pl),
    ("int4div", int4div),
    ("int4in", int4in),
    ("textout", |_, call| Ok(call.arg_opt(0).cloned())),
    ("int4eq", |_, call| Ok(Some((call.arg_i32(0)? == call.arg_i32(1)?).into()))),
    ("int4gt", |_, call| Ok(Some((call.arg_i32(0)? > call.arg_i32(1)?).into()))),
    ("hashint4", |_, call| Ok(Some((call.arg_i32(0)? % 7).into()))),
    ("btint4cmp", |_, call| Ok(Some((call.arg_i32(0)?.cmp(&call.arg_i32(1)?) as i32).into()))),
];

const INT4_ARRAY: Oid = Oid(1007);
/// `=`, `<` and `>` of two integers.
const EQ: Oid = Oid(96);
const LT: Oid = Oid(97);
/// The family of the integers in a B-tree.
const INTEGER_OPS: Oid = Oid(1976);

fn kit() -> Kit {
    Kit::new(FUNCTIONS)
}

fn constant(oid: Oid, value: Option<Datum>) -> Node {
    Const { consttype: oid, consttypmod: -1, constvalue: value, ..Const::default() }.into()
}

fn int(value: i32) -> Node {
    constant(t::INT4OID, Some(value.into()))
}

fn null() -> Node {
    constant(t::INT4OID, None)
}

fn boolean(value: Option<bool>) -> Node {
    constant(t::BOOLOID, value.map(Datum::Bool))
}

fn var(attnum: i16) -> Node {
    Var { varno: 1, varattno: attnum, vartype: t::INT4OID, vartypmod: -1, ..Var::default() }.into()
}

fn call(function: Oid, args: Vec<Node>, result: Oid) -> Node {
    FuncExpr { funcid: function, funcresulttype: result, args, ..FuncExpr::default() }.into()
}

fn ints(values: &[Option<i32>]) -> Datum {
    let values = values.iter().map(|v| v.map(Datum::from)).collect();
    Array::vector(t::INT4OID, values).to_datum(layout()).unwrap()
}

fn layout() -> ElementLayout {
    ElementLayout::builtin(t::INT4OID).unwrap()
}

fn eval(kit: &mut Kit, node: impl Into<Node>) -> Result {
    let row = Row(vec![Some(7.into()), None]);
    evaluate(&mut kit.session, &node.into(), &row)
}

fn message(result: Result) -> String {
    let error = result.unwrap_err();
    format!("{}: {}", error.code.as_str(), error.message)
}

#[test]
fn a_call_reads_columns_and_constants() {
    let mut kit = kit();
    let sum = call(f::F_INT4PL, vec![var(1), int(3)], t::INT4OID);
    let twice = call(f::F_INT4PL, vec![sum.clone(), sum], t::INT4OID);
    assert_eq!(eval(&mut kit, twice.clone()), Ok(Some(20.into())));
    // The arguments that do not change are still there in the next row.
    assert_eq!(eval(&mut kit, twice), Ok(Some(20.into())));
    let strict = call(f::F_INT4PL, vec![var(2), int(3)], t::INT4OID);
    assert_eq!(eval(&mut kit, strict), Ok(None));
    let zero = call(f::F_INT4DIV, vec![int(1), int(0)], t::INT4OID);
    assert_eq!(message(eval(&mut kit, zero)), "22012: division by zero");
}

#[test]
fn and_and_or_have_three_values_and_stop() {
    let mut kit = kit();
    let fails = || {
        let one = call(f::F_INT4DIV, vec![int(1), int(0)], t::INT4OID);
        call(f::F_INT4EQ, vec![one, int(1)], t::BOOLOID)
    };
    let mut check = |op, args: Vec<Node>, expected: Option<bool>| {
        let node = BoolExpr { boolop: op, args, location: -1 };
        assert_eq!(eval(&mut kit, node), Ok(expected.map(Datum::Bool)));
    };
    let (yes, no, unknown) = (|| boolean(Some(true)), || boolean(Some(false)), || boolean(None));
    let and = BoolExprType::AndExpr;
    check(and, vec![yes(), yes()], Some(true));
    check(and, vec![yes(), unknown()], None);
    check(and, vec![unknown(), yes()], None);
    check(and, vec![unknown(), no(), fails()], Some(false));
    let or = BoolExprType::OrExpr;
    check(or, vec![no(), no()], Some(false));
    check(or, vec![no(), unknown(), no()], None);
    check(or, vec![unknown(), yes(), fails()], Some(true));
    check(BoolExprType::NotExpr, vec![unknown()], None);
    check(BoolExprType::NotExpr, vec![no()], Some(true));
}

#[test]
fn tests_of_nulls_and_booleans() {
    let mut kit = kit();
    let of =
        |value, kind| BooleanTest { arg: Some(boolean(value)), booltesttype: kind, location: -1 };
    assert_eq!(eval(&mut kit, of(None, BoolTestType::IsNotTrue)), Ok(Some(true.into())));
    assert_eq!(eval(&mut kit, of(Some(false), BoolTestType::IsFalse)), Ok(Some(true.into())));
    assert_eq!(eval(&mut kit, of(None, BoolTestType::IsNotUnknown)), Ok(Some(false.into())));
    let is_null = NullTest { arg: Some(var(2)), ..NullTest::default() };
    assert_eq!(eval(&mut kit, is_null), Ok(Some(true.into())));
}

#[test]
fn a_row_is_null_when_all_its_columns_are() {
    let mut kit = kit();
    let mut check = |args: Vec<Node>, kind, expected: bool| {
        let row = RowExpr { args, row_typeid: t::RECORDOID, ..RowExpr::default() };
        let test =
            NullTest { arg: Some(row.into()), nulltesttype: kind, argisrow: true, location: -1 };
        assert_eq!(eval(&mut kit, test), Ok(Some(expected.into())));
    };
    check(vec![null(), null()], NullTestType::IsNull, true);
    check(vec![int(1), null()], NullTestType::IsNull, false);
    check(vec![int(1), null()], NullTestType::IsNotNull, false);
    check(vec![int(1), int(2)], NullTestType::IsNotNull, true);
}

#[test]
fn a_field_of_a_row() {
    let mut kit = kit();
    let args = vec![int(4), constant(t::TEXTOID, Some("b".into()))];
    let row = RowExpr { args, row_typeid: t::RECORDOID, ..RowExpr::default() };
    let field = |fieldnum, resulttype| FieldSelect {
        arg: Some(row.clone().into()),
        fieldnum,
        resulttype,
        ..FieldSelect::default()
    };
    assert_eq!(eval(&mut kit, field(2, t::TEXTOID)), Ok(Some("b".into())));
    let wrong = eval(&mut kit, field(2, t::INT4OID));
    assert_eq!(message(wrong), "42804: attribute 2 has wrong type");
}

#[test]
fn case_and_coalesce_stop_at_the_first() {
    let mut kit = kit();
    let when = |value, result| {
        let test: Node = CaseTestExpr { type_id: t::INT4OID, ..CaseTestExpr::default() }.into();
        let expr = Some(call(f::F_INT4EQ, vec![test, int(value)], t::BOOLOID));
        CaseWhen { expr, result: Some(result), location: -1 }.into()
    };
    let fails = call(f::F_INT4DIV, vec![int(1), int(0)], t::INT4OID);
    let case = |last: Option<Node>, args| CaseExpr {
        casetype: t::INT4OID,
        arg: Some(var(1)),
        args,
        defresult: last,
        ..CaseExpr::default()
    };
    let args = vec![when(6, fails.clone()), when(7, int(70)), when(7, fails.clone())];
    assert_eq!(eval(&mut kit, case(None, args)), Ok(Some(70.into())));
    let args = vec![when(1, fails.clone())];
    assert_eq!(eval(&mut kit, case(None, args.clone())), Ok(None));
    assert_eq!(eval(&mut kit, case(Some(int(9)), args)), Ok(Some(9.into())));
    let args = vec![null(), var(1), fails];
    let coalesce = CoalesceExpr { coalescetype: t::INT4OID, args, ..CoalesceExpr::default() };
    assert_eq!(eval(&mut kit, coalesce), Ok(Some(7.into())));
}

#[test]
fn distinct_and_nullif() {
    let mut kit = kit();
    let mut distinct = |a, b| {
        let node = DistinctExpr {
            opno: EQ,
            opfuncid: f::F_INT4EQ,
            opresulttype: t::BOOLOID,
            args: vec![a, b],
            ..DistinctExpr::default()
        };
        eval(&mut kit, node).unwrap() == Some(true.into())
    };
    assert!(!distinct(null(), null()));
    assert!(distinct(int(1), null()));
    assert!(distinct(int(1), int(2)));
    assert!(!distinct(int(1), int(1)));
    let nullif = |a, b| NullIfExpr {
        opfuncid: f::F_INT4EQ,
        opresulttype: t::INT4OID,
        args: vec![a, b],
        ..NullIfExpr::default()
    };
    assert_eq!(eval(&mut kit, nullif(int(1), int(1))), Ok(None));
    assert_eq!(eval(&mut kit, nullif(int(1), null())), Ok(Some(1.into())));
}

#[test]
fn a_value_against_an_array() {
    let mut kit = kit();
    let mut check = |use_or, scalar: Node, values: Option<&[Option<i32>]>, expected| {
        for hashed in [false, true] {
            // `NOT IN` with a hash keeps the function of `=` aside.
            let (hash, negated) = match (hashed, use_or) {
                (false, _) => (Oid::INVALID, Oid::INVALID),
                (true, true) => (f::F_HASHINT4, Oid::INVALID),
                (true, false) => (f::F_HASHINT4, f::F_INT4EQ),
            };
            let node = ScalarArrayOpExpr {
                opfuncid: if use_or { f::F_INT4EQ } else { f::F_INT4NE },
                hashfuncid: hash,
                negfuncid: negated,
                use_or,
                args: vec![scalar.clone(), constant(INT4_ARRAY, values.map(ints))],
                ..ScalarArrayOpExpr::default()
            };
            if !use_or && !hashed {
                continue;
            }
            let expected: Option<bool> = expected;
            assert_eq!(eval(&mut kit, node), Ok(expected.map(Datum::Bool)), "hashed: {hashed}");
        }
    };
    let list: &[Option<i32>] = &[Some(1), Some(8), Some(15)];
    check(true, int(8), Some(list), Some(true));
    check(true, int(22), Some(list), Some(false));
    check(true, int(8), Some(&[Some(1), None]), None);
    check(true, int(1), Some(&[None, Some(1)]), Some(true));
    check(true, null(), Some(list), None);
    check(true, null(), Some(&[]), Some(false));
    check(true, int(1), None, None);
    check(false, int(8), Some(list), Some(false));
    check(false, int(22), Some(list), Some(true));
    check(false, int(22), Some(&[Some(1), None]), None);
    check(false, int(1), Some(&[]), Some(true));
}

#[test]
fn greatest_and_least_leave_nulls_out() {
    let mut kit = kit();
    let of = |op, args| MinMaxExpr { minmaxtype: t::INT4OID, op, args, ..MinMaxExpr::default() };
    let args = vec![int(2), null(), int(5), int(3)];
    assert_eq!(eval(&mut kit, of(MinMaxOp::IsGreatest, args.clone())), Ok(Some(5.into())));
    assert_eq!(eval(&mut kit, of(MinMaxOp::IsLeast, args)), Ok(Some(2.into())));
    assert_eq!(eval(&mut kit, of(MinMaxOp::IsLeast, vec![null()])), Ok(None));
}

#[test]
fn rows_compare_by_their_first_different_column() {
    let mut kit = kit();
    let mut less = |largs: Vec<Node>, rargs: Vec<Node>| {
        let node = RowCompareExpr {
            cmptype: CompareType::CompareLt,
            opnos: vec![Node::OidItem(LT); 2],
            opfamilies: vec![Node::OidItem(INTEGER_OPS); 2],
            inputcollids: vec![Node::OidItem(Oid::INVALID); 2],
            largs,
            rargs,
        };
        eval(&mut kit, node).unwrap()
    };
    assert_eq!(less(vec![int(1), int(2)], vec![int(1), int(3)]), Some(true.into()));
    assert_eq!(less(vec![int(1), int(3)], vec![int(1), int(3)]), Some(false.into()));
    assert_eq!(less(vec![int(1), null()], vec![int(2), int(3)]), Some(true.into()));
    assert_eq!(less(vec![int(1), null()], vec![int(1), int(3)]), None);
}

fn subscript(array: Node, upper: Vec<Node>, lower: Vec<Node>) -> SubscriptingRef {
    SubscriptingRef {
        refcontainertype: INT4_ARRAY,
        refelemtype: t::INT4OID,
        refrestype: if lower.is_empty() { t::INT4OID } else { INT4_ARRAY },
        refupperindexpr: upper,
        reflowerindexpr: lower,
        refexpr: Some(array),
        ..SubscriptingRef::default()
    }
}

#[test]
fn parts_of_an_array() {
    let mut kit = kit();
    let array = || constant(INT4_ARRAY, Some(ints(&[Some(1), Some(2), None, Some(4)])));
    let get = |i| subscript(array(), vec![i], vec![]);
    assert_eq!(eval(&mut kit, get(int(2))), Ok(Some(2.into())));
    assert_eq!(eval(&mut kit, get(int(9))), Ok(None));
    assert_eq!(eval(&mut kit, get(null())), Ok(None));
    let slice = subscript(array(), vec![int(9)], vec![int(2)]);
    assert_eq!(eval(&mut kit, slice), Ok(Some(ints(&[Some(2), None, Some(4)]))));
    let open = subscript(array(), vec![int(2)], vec![Node::Null]);
    assert_eq!(eval(&mut kit, open), Ok(Some(ints(&[Some(1), Some(2)]))));
}

#[test]
fn an_assignment_to_a_part_of_an_array() {
    let mut kit = kit();
    let set = |array, i: Node, value| SubscriptingRef {
        refassgnexpr: Some(value),
        refrestype: INT4_ARRAY,
        ..subscript(array, vec![i], vec![])
    };
    let array = || constant(INT4_ARRAY, Some(ints(&[Some(1), Some(2)])));
    let changed = eval(&mut kit, set(array(), int(4), int(9)));
    assert_eq!(changed, Ok(Some(ints(&[Some(1), Some(2), None, Some(9)]))));
    let none = constant(INT4_ARRAY, None);
    let made = eval(&mut kit, set(none, int(3), int(9))).unwrap().unwrap();
    let made = Array::from_datum(&made, layout()).unwrap();
    assert_eq!((made.lower, made.values), (vec![3], vec![Some(9.into())]));
    let error = message(eval(&mut kit, set(array(), null(), int(1))));
    assert_eq!(error, "22004: array subscript in assignment must not be null");
    let small = SubscriptingRef {
        refassgnexpr: Some(constant(INT4_ARRAY, Some(ints(&[Some(5)])))),
        ..subscript(array(), vec![int(2)], vec![int(1)])
    };
    assert_eq!(message(eval(&mut kit, small)), "2202E: source array too small");
}

#[test]
fn arrays_of_arrays_have_the_same_dimensions() {
    let mut kit = kit();
    let of = |parts: &[&[Option<i32>]]| ArrayExpr {
        array_typeid: INT4_ARRAY,
        element_typeid: t::INT4OID,
        elements: parts.iter().map(|p| constant(INT4_ARRAY, Some(ints(p)))).collect(),
        multidims: true,
        ..ArrayExpr::default()
    };
    let made = eval(&mut kit, of(&[&[Some(1), Some(2)], &[Some(3), None]])).unwrap().unwrap();
    let made = Array::from_datum(&made, layout()).unwrap();
    assert_eq!((made.lengths, made.values.len()), (vec![2, 2], 4));
    let error = message(eval(&mut kit, of(&[&[Some(1), Some(2)], &[Some(3)]])));
    let text = "multidimensional arrays must have array expressions with matching dimensions";
    assert_eq!(error, format!("2202E: {text}"));
    assert_eq!(eval(&mut kit, of(&[&[], &[]])), Ok(Some(ints(&[]))));
}

#[test]
fn a_conversion_through_text() {
    let mut kit = kit();
    let of = |value: Option<&str>| CoerceViaIO {
        arg: Some(constant(t::TEXTOID, value.map(Datum::text))),
        resulttype: t::INT4OID,
        ..CoerceViaIO::default()
    };
    assert_eq!(eval(&mut kit, of(Some("12"))), Ok(Some(12.into())));
    assert_eq!(eval(&mut kit, of(None)), Ok(None));
    let error = message(eval(&mut kit, of(Some("x"))));
    assert_eq!(error, "22P02: invalid input syntax for type integer: \"x\"");
}

#[test]
fn each_element_of_an_array_is_converted() {
    let mut kit = kit();
    let test: Node = CaseTestExpr { type_id: t::INT4OID, ..CaseTestExpr::default() }.into();
    let node = ArrayCoerceExpr {
        arg: Some(constant(INT4_ARRAY, Some(ints(&[Some(1), None])))),
        elemexpr: Some(call(f::F_INT4PL, vec![test, int(1)], t::INT4OID)),
        resulttype: INT4_ARRAY,
        ..ArrayCoerceExpr::default()
    };
    assert_eq!(eval(&mut kit, node), Ok(Some(ints(&[Some(2), None]))));
}

/// Makes a domain over another type with a check, and gives its identifier.
fn domain(kit: &mut Kit, name: &str, base: Oid, not_null: bool, check: Option<Node>) -> Oid {
    let catalog = kit.session.catalog();
    let of = kit.session.type_info(base).unwrap();
    let oid = catalog.new_oid(&mut kit.session, t::TYPE_RELATION_ID).unwrap();
    let row = [
        (t::OID, oid.into()),
        (t::TYPNAME, name.into()),
        (t::TYPTYPE, t::TYPTYPE_DOMAIN.into()),
        (t::TYPBASETYPE, base.into()),
        (t::TYPNOTNULL, not_null.into()),
    ]
    .into_iter()
    .fold((*of.row).clone(), |row, (at, value)| row.with(at, Some(value)));
    catalog.insert(&mut kit.session, t::TYPE_RELATION_ID, row).unwrap();
    if let Some(check) = check {
        let columns = pg_constraint::NATTS_PG_CONSTRAINT as usize;
        let constraint = catalog.new_oid(&mut kit.session, t::TYPE_RELATION_ID).unwrap();
        let row = [
            (pg_constraint::OID, constraint.into()),
            (pg_constraint::CONNAME, Datum::text(format!("{name}_check"))),
            (pg_constraint::CONTYPE, pg_constraint::CONSTRAINT_CHECK.into()),
            (pg_constraint::CONTYPID, oid.into()),
            (pg_constraint::CONBIN, Datum::text(to_text(&check))),
        ]
        .into_iter()
        .fold(Row(vec![None; columns]), |row, (at, value)| row.with(at, Some(value)));
        let table = pg_constraint::CONSTRAINT_RELATION_ID;
        catalog.insert(&mut kit.session, table, row).unwrap();
    }
    oid
}

#[test]
fn a_domain_tests_what_the_domains_under_it_ask() {
    let mut kit = kit();
    let more_than = |n| {
        let value = CoerceToDomainValue { type_id: t::INT4OID, ..CoerceToDomainValue::default() };
        call(f::F_INT4GT, vec![value.into(), int(n)], t::BOOLOID)
    };
    let low = domain(&mut kit, "low", t::INT4OID, false, Some(more_than(0)));
    let high = domain(&mut kit, "high", low, true, Some(more_than(10)));
    let to = |oid, value| CoerceToDomain {
        arg: Some(value),
        resulttype: oid,
        ..CoerceToDomain::default()
    };
    assert_eq!(eval(&mut kit, to(high, int(11))), Ok(Some(11.into())));
    assert_eq!(eval(&mut kit, to(low, null())), Ok(None));
    let error = eval(&mut kit, to(high, int(0))).unwrap_err();
    let text = "value for domain high violates check constraint \"low_check\"";
    assert_eq!((error.code, &*error.message), (states::CHECK_VIOLATION, text));
    assert_eq!(error.fields.constraint.as_deref(), Some("low_check"));
    let error = message(eval(&mut kit, to(high, null())));
    assert_eq!(error, "23502: domain high does not allow null values");
}

#[test]
fn a_whole_row_is_a_value() {
    let mut kit = kit();
    let table = kit.table("pair", &[("a", t::INT4OID), ("b", t::INT4OID)], &[]);
    // Without a type of its own the rows of the table are of no type.
    let whole = Var { varno: 1, vartype: t::RECORDOID, ..Var::default() };
    let error = message(eval(&mut kit, whole));
    assert_eq!(error, "XX000: a whole row is asked of a node that does not say its columns");
    let rel = kit.session.relation(table).unwrap();
    let es = Rc::new(crate::state::EState::new(Rc::default(), Rc::new([])));
    let env = super::Env { scan: Some(rel.desc.clone()), ..super::Env::new(&es) };
    let whole = Var { varno: 1, vartype: t::RECORDOID, ..Var::default() }.into();
    let mut program = super::Program::new(&mut kit.session, &env, &whole).unwrap();
    let slot = crate::state::Slot::new(Row(vec![Some(1.into()), None]));
    let value = program.eval(&mut kit.session, &super::Context::new(&es).scan(&slot)).unwrap();
    let (desc, row) = teseladb_rel_core::record::deform(&mut kit.session, &value.unwrap()).unwrap();
    assert_eq!((&*desc.attributes[1].name, row), ("b", Row(vec![Some(1.into()), None])));
}

#[test]
fn an_operator_without_its_function_says_so() {
    let mut kit = Kit::new(&[]);
    let node = OpExpr {
        opno: EQ,
        opfuncid: f::F_INT4EQ,
        opresulttype: t::BOOLOID,
        args: vec![int(1), int(1)],
        ..OpExpr::default()
    };
    assert_eq!(
        message(eval(&mut kit, node)),
        "0A000: function int4eq is not available in this server"
    );
}

fn relabel(arg: Node, resulttype: Oid) -> Node {
    RelabelType { arg: Some(arg), resulttype, ..RelabelType::default() }.into()
}

#[test]
fn an_integer_becomes_an_identifier() {
    let mut kit = kit();
    let first = eval(&mut kit, relabel(var(1), t::OIDOID));
    assert_eq!(first, Ok(Some(Datum::Oid(Oid(7)))));
    assert_eq!(eval(&mut kit, relabel(var(2), t::OIDOID)), Ok(None));
    let back = relabel(relabel(int(-1), t::REGCLASSOID), t::INT4OID);
    assert_eq!(eval(&mut kit, back), Ok(Some(Datum::Int4(-1))));

    let test: Node = CaseTestExpr { type_id: t::INT4OID, ..CaseTestExpr::default() }.into();
    let node = ArrayCoerceExpr {
        arg: Some(constant(INT4_ARRAY, Some(ints(&[Some(3), None])))),
        elemexpr: Some(relabel(test, t::OIDOID)),
        resulttype: Oid(1028),
        ..ArrayCoerceExpr::default()
    };
    let found = eval(&mut kit, node).unwrap().unwrap();
    let layout = ElementLayout::builtin(t::OIDOID).unwrap();
    let wanted = Array::vector(t::OIDOID, vec![Some(Datum::Oid(Oid(3))), None]);
    assert_eq!(found, wanted.to_datum(layout).unwrap());
}
