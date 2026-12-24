//! The results of the polymorphic functions, with the answers of the reference, and the trees of the conversions, taken from those it prints.

use teseladb_rel_catalog::forms::{Form, PgType};
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_nodes::RowExpr;
use teseladb_rel_nodes::pipeline::ParamTypes;

use super::*;
use crate::analyze::testing::kit;
use crate::analyze::type_name::parse_type_string;

const POLYMORPHIC: &str = include_str!("data/polymorphic.txt");
const POS028: Oid = Oid(90_002);

#[test]
fn the_polymorphic_functions_give_the_types_of_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    let oid = |s: &mut Session, name: &str| parse_type_string(s, name, false).unwrap().0;
    for line in POLYMORPHIC.lines().filter(|l| !l.starts_with('#')) {
        let (kind, line) = line.split_once(' ').unwrap();
        let mut parts = line.splitn(if kind == "S" { 3 } else { 4 }, '|');
        let mut declared: Vec<Oid> =
            parts.next().unwrap().split(',').map(|name| oid(s, name)).collect();
        let result = oid(s, parts.next().unwrap());
        if kind == "S" {
            let why = check_valid_polymorphic_signature(s, result, &declared).unwrap();
            assert_eq!(why.unwrap_or_default(), parts.next().unwrap(), "{line}");
            continue;
        }
        let actual: Vec<Oid> = parts.next().unwrap().split(',').map(|name| oid(s, name)).collect();
        let expected = parts.next().unwrap();
        if !can_coerce_types(s, &actual, &declared, CoercionContext::CoercionImplicit).unwrap() {
            assert_eq!(expected, "-", "{line}");
            continue;
        }
        let found = enforce_generic_type_consistency(s, &actual, &mut declared, result, false);
        let found = match found {
            Ok(oid) => format!("={}", format_type_be(s, oid).unwrap()),
            Err(e) => format!("!{} {}", e.code.as_str(), e.message),
        };
        assert_eq!(found, expected, "{line}");
    }
}

/// An expression in short: what each node is, its form after `/` and its place after `@`.
fn shape(node: &Node) -> String {
    let inner = |n: &Option<Node>| n.as_ref().map(shape).unwrap_or_default();
    let list = |l: &[Node]| l.iter().map(shape).collect::<Vec<_>>().join(", ");
    match node {
        Node::Const(c) => {
            let null = if c.constvalue.is_none() { "null " } else { "" };
            format!("{null}{},{}@{}", c.consttype, c.consttypmod, c.location)
        }
        Node::FuncExpr(f) => {
            format!("f{}/{}@{}({})", f.funcid, f.funcformat as i32, f.location, list(&f.args))
        }
        Node::RelabelType(r) => {
            let (oid, form) = (r.resulttype, r.relabelformat as i32);
            format!("r{oid},{}/{form}@{}({})", r.resulttypmod, r.location, inner(&r.arg))
        }
        Node::CoerceToDomain(d) => {
            let form = d.coercionformat as i32;
            format!("d{}/{form}@{}({})", d.resulttype, d.location, inner(&d.arg))
        }
        Node::CollateExpr(c) => format!("c{}@{}({})", c.coll_oid, c.location, inner(&c.arg)),
        Node::CoerceViaIO(c) => {
            let form = c.coerceformat as i32;
            format!("io{}/{form}@{}({})", c.resulttype, c.location, inner(&c.arg))
        }
        Node::ArrayCoerceExpr(a) => {
            let (oid, form) = (a.resulttype, a.coerceformat as i32);
            let element = inner(&a.elemexpr);
            format!("a{oid},{}/{form}[{element}]({})", a.resulttypmod, inner(&a.arg))
        }
        Node::CaseTestExpr(c) => format!("each {},{}", c.type_id, c.type_mod),
        Node::RowExpr(r) => {
            let form = r.row_format as i32;
            format!("row{}/{form}@{}({})", r.row_typeid, r.location, list(&r.args))
        }
        other => other.tag().to_owned(),
    }
}

fn unknown(text: Option<&str>, location: i32) -> Node {
    let value = text.map(teseladb_rel_core::Datum::from);
    let constant = Const {
        consttype: t::UNKNOWNOID,
        constlen: -2,
        constvalue: value,
        constbyval: false,
        location,
        ..int4_const(0)
    };
    constant.into()
}

fn int4(location: i32) -> Node {
    Const { location, ..int4_const(1) }.into()
}

fn domain(s: &mut Session) {
    let numeric = get_type(s, t::NUMERICOID).unwrap();
    let row = PgType {
        oid: POS028,
        typname: "pos028".to_owned(),
        typnamespace: PG_PUBLIC_NAMESPACE,
        typtype: t::TYPTYPE_DOMAIN,
        typbasetype: t::NUMERICOID,
        typtypmod: 327_686,
        typarray: Oid::INVALID,
        ..numeric
    };
    s.catalog().insert(s, PgType::CATALOG, row.row()).unwrap();
}

fn cast(s: &mut Session, node: Node, to: (Oid, i32), location: i32) -> SqlResult<Option<Node>> {
    let from = describe(s, &node).unwrap().oid;
    let how = Coercion {
        typmod: to.1,
        context: CoercionContext::CoercionExplicit,
        form: CoercionForm::CoerceExplicitCast,
        location,
    };
    coerce_to_target_type(s, &mut ParseState::default(), node, from, to.0, how)
}

#[test]
fn a_conversion_has_the_nodes_of_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    domain(s);
    let collate =
        CollateExpr { arg: Some(unknown(Some("a"), 72)), coll_oid: Oid(950), location: 82 };
    let relabelled = cast(s, int4(38), (t::OIDOID, -1), 47).unwrap().unwrap();
    for (node, to, location, expected) in [
        (
            unknown(Some("1.234"), 7),
            (POS028, -1),
            14,
            "d90002/1@14(f1703/2@14(1700,-1@7, 23,-1@-1))",
        ),
        (int4(24), (POS028, -1), 25, "d90002/1@25(f1703/2@25(f1740/2@25(23,-1@24), 23,-1@-1))"),
        (int4(35), (t::INT8OID, -1), 36, "f481/1@36(23,-1@35)"),
        (int4(50), (t::NUMERICOID, 327_686), 51, "f1703/1@51(f1740/2@51(23,-1@50), 23,-1@-1)"),
        (unknown(None, 24), (POS028, -1), 28, "d90002/1@28(f1703/2@28(null 1700,-1@24, 23,-1@-1))"),
        (relabelled, (t::INT8OID, -1), 52, "f1288/1@52(r26,-1/1@47(23,-1@38))"),
        (int4(3), (t::TEXTOID, -1), 5, "io25/1@5(23,-1@3)"),
        (collate.into(), (t::INT4OID, -1), 3, "io23/1@3(25,-1@72)"),
    ] {
        // The constant under `COLLATE` was made a text before.
        let node = match node {
            Node::CollateExpr(mut c) => {
                c.arg = Some(Const { location: 72, ..text_const() }.into());
                Node::CollateExpr(c)
            }
            node => node,
        };
        let found = cast(s, node, to, location).unwrap().unwrap();
        assert_eq!(shape(&found), expected);
    }
    assert!(cast(s, int4(0), (t::POINTOID, -1), 1).unwrap().is_none());
}

fn text_const() -> Const {
    Const {
        consttype: t::TEXTOID,
        constcollid: Oid(100),
        constlen: -1,
        constvalue: Some("a".into()),
        constbyval: false,
        ..int4_const(0)
    }
}

#[test]
fn a_length_goes_under_the_collation() {
    let mut kit = kit();
    let s = &mut kit.session;
    let arg = Some(Const { location: 72, ..text_const() }.into());
    let node = CollateExpr { arg, coll_oid: Oid(950), location: 82 }.into();
    let found = cast(s, node, (t::VARCHAROID, 7), 93).unwrap().unwrap();
    let expected = "c950@82(f669/1@93(r1043,-1/2@93(25,-1@72), 23,-1@-1, 16,-1@-1))";
    assert_eq!(shape(&found), expected);
    // Each element of an array gets its length too.
    let array = Const { consttype: t::INT4ARRAYOID, ..text_const() };
    let found = cast(s, array.into(), (t::NUMERICARRAYOID, 327_686), 9).unwrap().unwrap();
    let each = "f1703/1@9(f1740/2@9(each 23,-1), 23,-1@-1)";
    assert_eq!(shape(&found), format!("a1231,327686/1[{each}](1007,-1@-1)"));
}

#[test]
fn a_row_takes_the_types_of_the_columns() {
    let mut kit = kit();
    let s = &mut kit.session;
    let to = parse_type_string(s, "pg_inherits", false).unwrap().0;
    let point = Const { consttype: t::POINTOID, constvalue: None, location: 13, ..int4_const(0) };
    let boolean = || Node::from(Const { location: 22, ..bool_const(true) });
    let text = "select row(1,point '(1,2)',3,true)::pg_inherits";
    let mut convert = |args: Vec<Node>| {
        let row = RowExpr { args, row_typeid: t::RECORDOID, location: 7, ..RowExpr::default() };
        let mut p = ParseState { text: Some(text), ..ParseState::default() };
        let how = Coercion {
            typmod: -1,
            context: CoercionContext::CoercionExplicit,
            form: CoercionForm::CoerceExplicitCast,
            location: 34,
        };
        coerce_to_target_type(s, &mut p, row.into(), t::RECORDOID, to, how).map_err(|e| {
            (e.message.to_string(), e.fields.detail.clone().unwrap_or_default(), e.fields.position)
        })
    };
    let made = convert(vec![unknown(Some("1"), 11), int4(15), int4(17), boolean()]);
    let expected = format!("row{to}/1@34(26,-1@11, r26,-1/2@-1(23,-1@15), 23,-1@17, 16,-1@22)");
    assert_eq!(shape(&made.unwrap().unwrap()), expected);
    let message = "cannot cast type record to pg_inherits";
    for (args, detail) in [
        (vec![int4(11)], "Input has too few columns."),
        (vec![int4(11), int4(13), int4(15), boolean(), int4(22)], "Input has too many columns."),
        (
            vec![int4(11), point.into(), int4(15), boolean()],
            "Cannot cast type point to oid in column 2.",
        ),
    ] {
        let expected = (message.to_owned(), detail.to_owned(), Some(35));
        assert_eq!(convert(args).unwrap_err(), expected);
    }
}

#[test]
fn a_parameter_takes_the_first_type_asked_for() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut params = ParamTypes { types: vec![t::UNKNOWNOID], fixed: false };
    let mut p = ParseState {
        text: Some("select $1 + 1, length($1)"),
        params: Some(&mut params),
        ..ParseState::default()
    };
    let param = |paramid, location| {
        let paramtype = t::UNKNOWNOID;
        Node::from(Param { paramid, paramtype, paramtypmod: -1, location, ..Param::default() })
    };
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
    let made =
        coerce_to_target_type(s, &mut p, param(1, 7), t::UNKNOWNOID, t::INT4OID, how).unwrap();
    let Some(Node::Param(made)) = made else { panic!("a parameter") };
    assert_eq!((made.paramtype, made.location), (t::INT4OID, 7));
    let error =
        coerce_to_target_type(s, &mut p, param(1, 22), t::UNKNOWNOID, t::TEXTOID, how).unwrap_err();
    assert_eq!(error.message, "inconsistent types deduced for parameter $1");
    assert_eq!(error.fields.detail.as_deref(), Some("integer versus text"));
    assert_eq!((error.code, error.fields.position), (states::AMBIGUOUS_PARAMETER, Some(23)));
    let error =
        coerce_to_target_type(s, &mut p, param(2, 22), t::UNKNOWNOID, t::TEXTOID, how).unwrap_err();
    assert_eq!(error.message, "there is no parameter $2");
    drop(p);
    assert_eq!(params.types, [t::INT4OID]);
}

#[test]
fn the_expressions_of_a_construct_have_one_type() {
    let mut kit = kit();
    let s = &mut kit.session;
    let text = "select case when true then 1 else now() end";
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    let of = |consttype, location| Node::from(Const { consttype, location, ..int4_const(1) });
    let exprs = [int4(0), unknown(Some("2"), 1), of(t::NUMERICOID, 2)];
    assert_eq!(select_common_type(s, &p, &exprs, "CASE").unwrap(), (t::NUMERICOID, 2));
    assert!(verify_common_type(s, t::NUMERICOID, &exprs).unwrap());
    let unknowns = [unknown(Some("a"), 0), unknown(None, 1)];
    assert_eq!(select_common_type(s, &p, &unknowns, "CASE").unwrap(), (t::TEXTOID, 0));
    let exprs = [of(t::TIMESTAMPTZOID, 34), int4(27)];
    let error = select_common_type(s, &p, &exprs, "CASE").unwrap_err();
    let message = "CASE types timestamp with time zone and integer cannot be matched";
    assert_eq!((&*error.message, error.fields.position), (message, Some(28)));
    assert_eq!(find_common_type(s, &exprs).unwrap(), None);
    let error = coerce_to_common_type(s, &mut p, int4(27), t::POINTOID, "CASE").unwrap_err();
    assert_eq!(error.message, "CASE could not convert type integer to point");
    let same = [of(t::NUMERICOID, 0), of(t::NUMERICOID, 1)];
    assert_eq!(select_common_typmod(s, &same, t::NUMERICOID).unwrap(), -1);
}

#[test]
fn the_argument_of_a_construct_is_checked() {
    let mut kit = kit();
    let s = &mut kit.session;
    let text = "select 1 where 2";
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    let error = coerce_to_boolean(s, &mut p, int4(15), "WHERE").unwrap_err();
    let message = "argument of WHERE must be type boolean, not type integer";
    assert_eq!((&*error.message, error.fields.position), (message, Some(16)));
    let text = Const { location: 15, ..text_const() };
    let error = coerce_to_specific_type(s, &mut p, text.into(), t::INT8OID, "LIMIT").unwrap_err();
    assert_eq!(error.message, "argument of LIMIT must be type bigint, not type text");
    let mut rows = func_expr(Oid(1067), t::INT4OID, vec![], CoercionForm::CoerceExplicitCall);
    rows.funcretset = true;
    let error = coerce_to_specific_type(s, &mut p, rows.into(), t::INT8OID, "LIMIT").unwrap_err();
    assert_eq!(error.message, "argument of LIMIT must not return a set");
    domain(s);
    let null = coerce_null_to_domain(s, POS028, -1, Oid::INVALID).unwrap();
    assert_eq!(shape(&null), "d90002/2@-1(null 1700,327686@-1)");
}
