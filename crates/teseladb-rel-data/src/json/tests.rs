use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::subscript::{Subscript, SubscriptCall};

use teseladb_rel_core::{
    Datum, FnState, Oid, Session, SqlError, SqlResult, functions as f, states,
};
use teseladb_rel_nodes::{Node, pipeline::Pipeline};

use super::values;
use crate::array::take_apart;
use crate::support::Io;
use crate::support::call::IoKind;
use crate::testing::eval::check_cases;
use crate::testing::{Test, Value, describe};

/// The domains of the battery, with the type under each one.
const DOMAINS: [(&str, Oid); 8] = [
    ("js_int_not_null", t::INT4OID),
    ("jsb_int_not_null", t::INT4OID),
    ("jsb_i_not_null", t::INT4OID),
    ("jsb_i_gt_1", t::INT4OID),
    ("js_int_array_1d", t::INT4ARRAYOID),
    ("jsb_int_array_1d", t::INT4ARRAYOID),
    ("js_int_array_2d", t::INT4ARRAYOID),
    ("jsb_int_array_2d", t::INT4ARRAYOID),
];

/// Tests a value as the constraints of `DOMAINS` say. The evaluator of expressions is of another crate.
fn evaluate(s: &mut Session, node: &Node, _: &teseladb_rel_core::Row) -> SqlResult<Option<Datum>> {
    let Node::CoerceToDomain(n) = node else { panic!("{node:?}") };
    let Some(Node::Const(c)) = &n.arg else { panic!("{node:?}") };
    let name = s.type_info(n.resulttype)?.row.str(t::TYPNAME)?.to_owned();
    let holds = match &c.constvalue {
        None if name.ends_with("not_null") => {
            let message = format!("domain {name} does not allow null values");
            return Err(SqlError::new(states::NOT_NULL_VIOLATION, message));
        }
        None => true,
        Some(value) if name.ends_with("gt_1") => value.as_i32()? > 1,
        Some(value) if name.ends_with("1d") => {
            take_apart(s, value)?.0.lengths.first().is_none_or(|n| *n == 3)
        }
        Some(value) if name.ends_with("2d") => {
            take_apart(s, value)?.0.lengths.get(1).is_none_or(|n| *n == 3)
        }
        Some(_) => true,
    };
    if holds {
        return Ok(c.constvalue.clone());
    }
    let message = format!("value for domain {name} violates check constraint \"{name}_check\"");
    Err(SqlError::new(states::CHECK_VIOLATION, message))
}

fn domain(test: &mut Test, name: &str, base: Oid) -> Oid {
    test.add_type(
        base,
        &[
            (t::TYPNAME, name.into()),
            (t::TYPTYPE, t::TYPTYPE_DOMAIN.into()),
            (t::TYPBASETYPE, base.into()),
            (t::TYPINPUT, f::F_DOMAIN_IN.into()),
            (t::TYPRECEIVE, f::F_DOMAIN_RECV.into()),
        ],
    )
}

/// A session with the types of the battery whose columns the tests can read.
fn with_types() -> Test {
    let mut test = Test::new();
    test.s().slot::<Pipeline>().evaluate = evaluate;
    let domains = DOMAINS.map(|(name, base)| (name, domain(&mut test, name, base)));
    let of = |name: &str| domains.iter().find(|d| d.0 == name).expect("a domain").1;
    for (prefix, documents) in [("js", t::JSONARRAYOID), ("jsb", t::JSONBARRAYOID)] {
        let pop = if prefix == "js" { "jpop" } else { "jbpop" };
        let columns = [("a", t::TEXTOID, -1), ("b", t::INT4OID, -1), ("c", t::TIMESTAMPOID, -1)];
        let (pop, _) = test.composite(pop, &columns);
        let pops = test.s().type_info(pop).unwrap().array;
        let ints = t::INT4ARRAYOID;
        test.composite(
            &format!("{prefix}rec"),
            &[
                ("i", t::INT4OID, -1),
                ("ia", ints, -1),
                ("ia1", ints, -1),
                ("ia2", ints, -1),
                ("ia3", ints, -1),
                ("ia1d", of(&format!("{prefix}_int_array_1d")), -1),
                ("ia2d", of(&format!("{prefix}_int_array_2d")), -1),
                ("t", t::TEXTOID, -1),
                ("ta", t::TEXTARRAYOID, -1),
                ("c", t::BPCHAROID, 14),
                ("ca", t::BPCHARARRAYOID, 14),
                ("ts", t::TIMESTAMPOID, -1),
                ("js", t::JSONOID, -1),
                ("jsb", t::JSONBOID, -1),
                ("jsa", documents, -1),
                ("rec", pop, -1),
                ("reca", pops, -1),
            ],
        );
    }
    let columns = [("a", 23), ("b", 114), ("c", 23), ("d", 23)];
    test.composite("jsrec_i_not_null", &[("i", of("js_int_not_null"), -1)]);
    test.composite("jsbrec_i_not_null", &[("i", of("jsb_int_not_null"), -1)]);
    test.composite("jsb_i_not_null_rec", &[("a", of("jsb_i_not_null"), -1)]);
    test.composite("jsb_i_gt_1_rec", &[("a", of("jsb_i_gt_1"), -1)]);
    test.composite("jsb_char2", &[("a", t::BPCHAROID, 6)]);
    test.composite("jsb_ia", &[("a", t::INT4ARRAYOID, -1)]);
    test.composite("jsb_ia2", &[("a", t::INT4ARRAYOID, -1)]);
    test.composite("jpop2", &columns.map(|(n, oid)| (n, Oid(oid), -1)));
    test
}

#[test]
fn the_results_of_the_battery_are_given() {
    let cases = [include_str!("cases/json.txt"), include_str!("cases/jsonb.txt")].join("%%\n");
    check_cases(&mut with_types(), &cases);
}

#[test]
fn the_answers_of_the_reference_are_given() {
    check_cases(&mut with_types(), include_str!("cases/answers.txt"));
}

#[test]
fn the_paths_of_the_battery_are_run() {
    check_cases(&mut Test::new(), include_str!("cases/path.txt"));
    check_cases(&mut Test::new(), include_str!("cases/path_answers.txt"));
}

/// The rows `(a, 1, {1,2})`, `(b, null, null)` and `(a, 3, {3})`.
fn rows(test: &mut Test, columns: &[usize]) -> Vec<Vec<Value>> {
    let mut row = |cells: [Option<&str>; 3]| {
        let types = [t::TEXTOID, t::INT4OID, t::INT4ARRAYOID];
        columns.iter().map(|c| cells[*c].and_then(|v| test.val(types[*c], v))).collect()
    };
    vec![
        row([Some("a"), Some("1"), Some("{1,2}")]),
        row([Some("b"), None, None]),
        row([Some("a"), Some("3"), Some("{3}")]),
    ]
}

#[test]
fn the_aggregates_make_a_document() {
    let test = &mut Test::new();
    let all = [t::TEXTOID, t::INT4OID, t::INT4ARRAYOID];
    let mut check = |step: Oid, columns: &[usize], wanted: &str| {
        let types: Vec<Oid> =
            std::iter::once(t::INTERNALOID).chain(columns.iter().map(|c| all[*c])).collect();
        let rows = rows(test, columns);
        let binary = test.s().function(step).unwrap().name.starts_with("jsonb");
        let (end, of) = match (binary, columns.len()) {
            (false, 1) => (f::F_JSON_AGG_FINALFN, t::JSONOID),
            (false, _) => (f::F_JSON_OBJECT_AGG_FINALFN, t::JSONOID),
            (true, 1) => (f::F_JSONB_AGG_FINALFN, t::JSONBOID),
            (true, _) => (f::F_JSONB_OBJECT_AGG_FINALFN, t::JSONBOID),
        };
        let done = test.aggregate(step, &types, &rows).and_then(|(mut state, value)| {
            // A window asks for the result more than once.
            let first = test.over_state(end, &mut state, std::slice::from_ref(&value))?;
            assert_eq!(test.over_state(end, &mut state, &[value])?, first);
            Ok(first)
        });
        let given = done.map_or_else(describe, |value| test.show(of, &value));
        assert_eq!(given, wanted);
    };
    check(f::F_JSON_AGG_TRANSFN, &[1], "[1, null, 3]");
    check(f::F_JSON_AGG_TRANSFN, &[2], "[[1,2], null, \n [3]]");
    check(f::F_JSON_AGG_STRICT_TRANSFN, &[1], "[1, 3]");
    check(f::F_JSONB_AGG_TRANSFN, &[2], "[[1, 2], null, [3]]");
    check(f::F_JSONB_AGG_STRICT_TRANSFN, &[1], "[1, 3]");
    check(f::F_JSON_OBJECT_AGG_TRANSFN, &[0, 1], r#"{ "a" : 1, "b" : null, "a" : 3 }"#);
    check(f::F_JSON_OBJECT_AGG_STRICT_TRANSFN, &[0, 1], r#"{ "a" : 1, "a" : 3 }"#);
    let repeated = r#"duplicate JSON object key value: "a""#;
    check(f::F_JSON_OBJECT_AGG_UNIQUE_TRANSFN, &[0, 1], repeated);
    check(f::F_JSON_OBJECT_AGG_UNIQUE_STRICT_TRANSFN, &[0, 1], repeated);
    check(f::F_JSONB_OBJECT_AGG_TRANSFN, &[0, 1], r#"{"a": 3, "b": null}"#);
    check(f::F_JSONB_OBJECT_AGG_STRICT_TRANSFN, &[0, 1], r#"{"a": 3}"#);
    let repeated = "duplicate JSON object key value";
    check(f::F_JSONB_OBJECT_AGG_UNIQUE_TRANSFN, &[0, 1], repeated);
    check(f::F_JSONB_OBJECT_AGG_UNIQUE_STRICT_TRANSFN, &[0, 1], repeated);
    check(f::F_JSON_OBJECT_AGG_TRANSFN, &[1, 0], "null value not allowed for object key");
    check(f::F_JSONB_OBJECT_AGG_TRANSFN, &[1, 0], "field name must not be null");
    let key = "key value must be scalar, not array, composite, or json";
    check(f::F_JSON_OBJECT_AGG_TRANSFN, &[2, 1], key);
    check(f::F_JSONB_OBJECT_AGG_TRANSFN, &[2, 1], key);
}

#[test]
fn the_constructors_the_evaluator_asks_for_by_name() {
    let test = &mut Test::new();
    // Whether the nulls are left out, whether the keys are unique, and the values with their types.
    let mut check = |name: &str, flags: [i32; 2], args: &[(Oid, Option<&str>)], wanted: &str| {
        let result = if name.contains("jsonb") { t::JSONBOID } else { t::JSONOID };
        let types: Vec<Oid> = [t::INT4OID; 2].into_iter().chain(args.iter().map(|a| a.0)).collect();
        let values = args.iter().map(|(oid, v)| v.and_then(|v| test.val(*oid, v)));
        let values: Vec<Value> = flags.map(|n| Some(n.into())).into_iter().chain(values).collect();
        let done = test.named(name, &types, &values, result, &mut FnState::default());
        assert_eq!(done.map_or_else(describe, |v| test.show(result, &v)), wanted, "{name}");
    };
    let (key, number) = (|k| (t::TEXTOID, Some(k)), |n| (t::INT4OID, Some(n)));
    let null = (t::INT4OID, None);
    let two = [key("a"), number("1"), key("b"), null];
    let same = [key("a"), number("1"), key("a"), null];
    check("json_build_object_worker", [1, 0], &two, r#"{"a" : 1}"#);
    check("jsonb_build_object_worker", [0, 0], &two, r#"{"a": 1, "b": null}"#);
    check("jsonb_build_object_worker", [1, 0], &two, r#"{"a": 1}"#);
    let repeated = "duplicate JSON object key value";
    check("json_build_object_worker", [1, 1], &same, &format!("{repeated}: \"a\""));
    check("jsonb_build_object_worker", [1, 1], &same, repeated);
    let items = [number("1"), null, key("x")];
    check("json_build_array_worker", [1, 0], &items, r#"[1, "x"]"#);
    check("jsonb_build_array_worker", [0, 0], &items, r#"[1, null, "x"]"#);
    check("datum_to_json", [0, 0], &[key("q")], r#""q""#);
    check("datum_to_jsonb", [0, 0], &[number("7")], "7");
    for name in ["datum_to_json", "datum_to_jsonb", "json_parse_unique", "jsonb_from_text"] {
        check(name, [0, 0], &[(t::TEXTOID, None)], "NULL");
    }
    let twice = (t::TEXTOID, Some(r#"{"a":1,"a":2}"#));
    check("json_parse_unique", [0, 1], &[twice], repeated);
    check("json_parse_unique", [0, 0], &[twice], r#"{"a":1,"a":2}"#);
    check("jsonb_from_text", [0, 1], &[twice], repeated);
    check("jsonb_from_text", [0, 0], &[twice], r#"{"a": 2}"#);
}

#[test]
fn a_value_is_told_to_be_a_document_of_a_kind() {
    let test = &mut Test::new();
    let types = [t::TEXTOID, t::INT4OID, t::INT4OID, t::INT4OID];
    let args: [Value; 4] =
        [None, Some(0.into()), Some(0.into()), Some((t::TEXTOID.0 as i32).into())];
    let state = &mut FnState::default();
    assert_eq!(test.named("json_is_predicate", &types, &args, t::BOOLOID, state).unwrap(), None);
    let [any, object, array, scalar] = [0, 1, 2, 3];
    let mut is = |of: Oid, text: Option<&str>, kind: i32, unique: bool| {
        let value = text.and_then(|text| test.val(of, text));
        let types = [of, t::INT4OID, t::INT4OID, t::INT4OID];
        let flags = [kind, i32::from(unique), of.0 as i32].map(|n| Some(n.into()));
        let args: Vec<Value> = std::iter::once(value).chain(flags).collect();
        let state = &mut FnState::default();
        let given = test.named("json_is_predicate", &types, &args, t::BOOLOID, state).unwrap();
        given.unwrap().as_bool().unwrap()
    };
    let twice = Some(r#"{"a":1,"a":2}"#);
    assert!(!is(t::TEXTOID, twice, any, true) && is(t::TEXTOID, twice, any, false));
    assert!(!is(t::JSONOID, twice, any, true) && is(t::JSONOID, twice, object, false));
    assert!(is(t::TEXTOID, Some(r#"{"a":[{"a":1}]}"#), object, true));
    assert!(
        !is(t::TEXTOID, Some("[1]"), scalar, false) && is(t::TEXTOID, Some("1"), scalar, false)
    );
    assert!(!is(t::TEXTOID, Some("{"), any, false));
    assert!(is(t::JSONBOID, Some("[]"), array, false) && !is(t::JSONBOID, Some("1"), array, false));
    assert!(
        is(t::JSONBOID, Some("1"), scalar, false) && !is(t::JSONOID, Some("[]"), object, false)
    );
}

#[test]
fn a_document_gives_a_value_of_a_type_and_its_parts() {
    let test = &mut Test::new();
    let mut check = |json: Option<&str>, omit: bool, of: Oid, wanted: &str| {
        let value = json.and_then(|json| test.val(t::JSONBOID, json));
        let args = [value, Some(omit.into()), Some((-1).into())];
        let types = [t::JSONBOID, t::BOOLOID, t::INT4OID];
        let mut state = FnState { soft_error: Some(None), ..FnState::default() };
        let given = test.named("json_populate_type", &types, &args, of, &mut state).unwrap();
        let text = match state.soft_error.flatten() {
            Some(e) => describe(e),
            None => test.show(of, &given),
        };
        assert_eq!(text, wanted);
    };
    check(Some(r#"[1,"2",null]"#), false, t::INT4ARRAYOID, "{1,2,NULL}");
    check(Some(r#""a""#), true, t::TEXTOID, "a");
    check(Some(r#""a""#), false, t::TEXTOID, r#""a""#);
    check(Some(r#""{1,2}""#), true, t::INT4ARRAYOID, "{1,2}");
    check(None, false, t::INT4OID, "NULL");
    check(Some("7"), false, t::INT4ARRAYOID, "expected JSON array");
    check(Some("true"), false, t::INT4OID, "invalid input syntax for type integer: \"true\"");

    let document = test.val(t::JSONBOID, r#"{"a":[1,{"b":2}]}"#);
    let path = [Some("a".into()), Some(1.into()), Some("b".into())];
    let types = [t::JSONBOID, t::TEXTOID, t::INT4OID, t::TEXTOID];
    let args: Vec<Value> = std::iter::once(document.clone()).chain(path.clone()).collect();
    let state = &mut FnState::default();
    let given = test.named("jsonb_get_element", &types, &args, t::JSONBOID, state).unwrap();
    assert_eq!(test.show(t::JSONBOID, &given), "2");
    let args: Vec<Value> = [document, None].into_iter().chain(path).collect();
    let types = [t::JSONBOID, t::JSONBOID, t::TEXTOID, t::INT4OID, t::TEXTOID];
    let given = test.named("jsonb_set_element", &types, &args, t::JSONBOID, state).unwrap();
    assert_eq!(test.show(t::JSONBOID, &given), r#"{"a": [1, {"b": null}]}"#);

    let mut by_name = |name: &'static str, args: &[Value]| {
        let types = vec![t::JSONBOID; args.len()];
        let done = test.named(name, &types, args, t::JSONBOID, &mut FnState::default());
        done.map_or_else(describe, |value| test.show(t::JSONBOID, &value))
    };
    let document = by_name("jsonb_set_element", &[None, None, Some("a".into())]);
    assert_eq!(document, r#"{"a": null}"#);
    assert_eq!(by_name("jsonb_set_element", &[None, None, Some(1.into())]), "[null, null]");
    let wrong = "jsonb subscript in assignment must not be null";
    assert_eq!(by_name("jsonb_set_element", &[None, None, None]), wrong);
    assert_eq!(by_name("jsonb_get_element", &[None, Some("a".into())]), "NULL");
    assert_eq!(by_name("jsonb_get_element", &[None, None]), "NULL");
}

#[test]
fn an_assignment_by_subscripts_makes_what_is_missing() {
    let test = &mut Test::new();
    let mut set = |document: Option<&str>, path: &[Option<Datum>], new: Option<&str>| {
        let types = path.iter().map(|p| match p {
            Some(Datum::Int4(_)) => t::INT4OID,
            _ => t::TEXTOID,
        });
        let request = SubscriptCall {
            assign: true,
            slice: false,
            types: types.collect(),
            subscripts: path
                .iter()
                .map(|p| Subscript { lower: None, upper: Some(p.clone()) })
                .collect(),
            container: t::JSONBOID,
            element: t::JSONBOID,
        };
        let mut state = FnState { context: Some(Rc::new(request)), ..FnState::default() };
        let args = [document, new].map(|text| text.and_then(|text| test.val(t::JSONBOID, text)));
        let types = [t::JSONBOID; 2];
        let name = "jsonb_subscript_handler";
        let done = test.named(name, &types, &args, t::JSONBOID, &mut state);
        done.map_or_else(describe, |value| test.show(t::JSONBOID, &value))
    };
    let key = |k: &str| Some(k.into());
    assert_eq!(set(None, &[key("a")], Some("1")), r#"{"a": 1}"#);
    assert_eq!(set(None, &[Some(2.into())], Some("1")), "[null, null, 1]");
    assert_eq!(set(Some("{}"), &[key("a"), Some(1.into())], None), r#"{"a": [null, null]}"#);
    assert_eq!(
        set(Some("[1]"), &[Some((-2).into())], Some("1")),
        "path element at position 1 is out of range: -2"
    );
    assert_eq!(
        set(Some("[1]"), &[Some(0.into()), key("a")], Some("1")),
        "cannot replace existing key DETAIL: The path assumes key is a composite object, but it is \
         a scalar value."
    );
    assert_eq!(
        set(Some("{}"), &[None], Some("1")),
        "jsonb subscript in assignment must not be null"
    );
}

#[test]
fn a_document_goes_in_binary_and_deep() {
    let test = &mut Test::new();
    for text in ["1", r#"{"a": [1, null, true, "x"]}"#] {
        assert_eq!(test.through_binary(t::JSONBOID, text), text);
        assert_eq!(test.through_binary(t::JSONOID, text), text);
    }
    let mut receive = Io::new(test.s(), t::JSONBOID, IoKind::Receive).unwrap();
    let e = receive.read(test.s(), Some(&[2, b'1']), -1).map_err(SqlError::from).unwrap_err();
    assert_eq!(e.message, "unsupported jsonb version number 2");
    let deep = format!("{}{}", "[".repeat(500), "]".repeat(500));
    assert_eq!(test.f(f::F_JSONB_IN, &[(t::TEXTOID, &deep)], t::JSONBOID), deep);
    let mixed = format!("{}7{}", r#"{"a": [1, "#.repeat(150), "]}".repeat(150));
    assert_eq!(test.f(f::F_JSONB_IN, &[(t::TEXTOID, &mixed)], t::JSONBOID), mixed);
}

#[test]
fn the_values_of_a_document_are_gone_over() {
    let test = &mut Test::new();
    let text = r#"{"k":["s",1.50,true,null,{"z":"t"}]}"#;
    let all = test.val(t::JSONBOID, r#"["key","string","Numeric","boolean"]"#).unwrap();
    let kinds = values::Kinds::parse(&all).unwrap();
    let value = test.val(t::JSONBOID, text).unwrap();
    let mut seen: [Vec<String>; 2] = Default::default();
    let note = |seen: &mut Vec<String>, v: &[u8]| {
        seen.push(String::from_utf8_lossy(v).into_owned());
        Ok(())
    };
    values::of_jsonb(test.s(), &value, kinds, &mut |_, v| note(&mut seen[0], v)).unwrap();
    values::of_json(test.s(), text.as_bytes(), kinds, &mut |_, v| note(&mut seen[1], v)).unwrap();
    assert_eq!(seen[0], ["k", "s", "1.50", "true", "z", "t"]);
    assert_eq!(seen[0], seen[1]);
    let twice = &mut |_: &mut Session, v: &[u8]| Ok([v, v].concat());
    let changed = values::change_jsonb(test.s(), &value, twice).unwrap();
    let wanted = r#"{"k": ["ss", 1.50, true, null, {"z": "tt"}]}"#;
    assert_eq!(test.show(t::JSONBOID, &Some(changed)), wanted);
    let changed = values::change_json(test.s(), text.as_bytes(), twice).unwrap();
    assert_eq!(changed.as_str().unwrap(), wanted.replace(' ', ""));
    for (wrong, message) in [
        (r#"{"a":1}"#, "wrong flag type, only arrays and scalars are allowed"),
        ("[1]", "flag array element is not a string"),
        (r#"["x"]"#, "wrong flag in flag array: \"x\""),
    ] {
        let value = test.val(t::JSONBOID, wrong).unwrap();
        assert_eq!(values::Kinds::parse(&value).unwrap_err().message, message);
    }
}
