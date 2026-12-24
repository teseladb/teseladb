use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, FnState, Oid};
use teseladb_rel_nodes::JsonWrapper;

use super::path_is_mutable;
use crate::testing::{Test, Value, describe};

const NOTHING: &str = "nothing";
const LEFT_OUT: &str = "an error left out";

/// What a function of the evaluator gives for a document and a path.
struct Ask<'a> {
    name: &'a str,
    wrapper: JsonWrapper,
    column: Option<&'a str>,
    passing: &'a [(&'a str, Oid, Option<&'a str>)],
    keep_errors: bool,
}

fn ask(name: &str) -> Ask<'_> {
    let wrapper = JsonWrapper::JswUnspec;
    Ask { name, wrapper, column: None, passing: &[], keep_errors: false }
}

impl Ask<'_> {
    fn of(&self, test: &mut Test, document: &str, path: &str) -> String {
        let binary = self.name == "JsonPathQuery";
        let mut args: Vec<(Oid, Value)> = vec![
            (t::JSONBOID, test.val(t::JSONBOID, document)),
            (t::JSONPATHOID, test.val(t::JSONPATHOID, path)),
            (t::INT4OID, Some((self.wrapper as i32).into())),
            (t::TEXTOID, self.column.map(Datum::from)),
            (t::INT4OID, Some(0.into())),
        ];
        for (name, oid, value) in self.passing {
            args.push((t::TEXTOID, Some((*name).into())));
            args.push((t::INT4OID, Some((-1).into())));
            args.push((*oid, value.and_then(|v| test.val(*oid, v))));
        }
        let (types, values): (Vec<Oid>, Vec<Value>) = args.into_iter().unzip();
        let result = match self.name {
            "JsonPathExists" => t::BOOLOID,
            _ if binary => t::JSONBOID,
            _ => t::TEXTOID,
        };
        let soft_error = self.keep_errors.then_some(None);
        let mut state = FnState { soft_error, ..FnState::default() };
        let done = test.named(self.name, &types, &values, result, &mut state);
        if state.soft_error.flatten().is_some() {
            return LEFT_OUT.into();
        }
        match done {
            Err(e) => describe(e),
            Ok(_) if state.set.done => NOTHING.into(),
            Ok(value) => test.show(result, &value),
        }
    }
}

#[test]
fn a_path_says_whether_there_is_something() {
    let test = &mut Test::new();
    let exists = ask("JsonPathExists");
    assert_eq!(exists.of(test, r#"{"a": 1}"#, "$.a"), "t");
    assert_eq!(exists.of(test, "[1]", "$.b"), "f");
    assert_eq!(exists.of(test, "1", "strict $.a"), {
        "jsonpath member accessor can only be applied to an object"
    });
    let kept = Ask { keep_errors: true, ..ask("JsonPathExists") };
    assert_eq!(kept.of(test, "1", "strict $.a"), LEFT_OUT);
}

#[test]
fn a_path_gives_a_value_alone() {
    let test = &mut Test::new();
    let value = ask("JsonPathValue");
    for (document, wanted) in [
        ("null", "NULL"),
        ("true", "t"),
        ("1.50", "1.50"),
        ("\"a\\nb\"", "a\nb"),
        ("[]", "JSON path expression in JSON_VALUE must return single scalar item"),
        ("[1,2]", "JSON path expression in JSON_VALUE must return single scalar item"),
    ] {
        assert_eq!(value.of(test, document, "$"), wanted);
    }
    assert_eq!(value.of(test, "[1]", "$[*]"), "1");
    assert_eq!(value.of(test, "[]", "$[*]"), NOTHING);
    let column = Ask { column: Some("c"), ..ask("JsonPathValue") };
    assert_eq!(
        column.of(test, "[1,2]", "$[*]"),
        "JSON path expression for column \"c\" must return single scalar item"
    );
    let kept = Ask { keep_errors: true, ..ask("JsonPathValue") };
    assert_eq!(kept.of(test, "[1,2]", "$[*]"), LEFT_OUT);
}

#[test]
fn a_path_gives_a_document_with_or_without_a_wrapper() {
    let test = &mut Test::new();
    let mut query = |wrapper, document: &str, path: &str| {
        Ask { wrapper, ..ask("JsonPathQuery") }.of(test, document, path)
    };
    let (none, some, all) =
        (JsonWrapper::JswNone, JsonWrapper::JswConditional, JsonWrapper::JswUnconditional);
    assert_eq!(query(none, "[1]", "$"), "[1]");
    assert_eq!(query(some, "[1]", "$"), "[1]");
    assert_eq!(query(all, "[1]", "$"), "[[1]]");
    assert_eq!(query(some, "[1]", "$[*]"), "1");
    assert_eq!(query(some, r#"[1,"2",null,[3]]"#, "$[*]"), r#"[1, "2", null, [3]]"#);
    assert_eq!(query(all, "[]", "$[*]"), NOTHING);
    assert_eq!(
        query(none, "[1,2]", "$[*]"),
        "JSON path expression in JSON_QUERY must return single item when no wrapper is requested \
         HINT: Use the WITH WRAPPER clause to wrap SQL/JSON items into an array."
    );
}

#[test]
fn the_values_of_passing_are_of_their_types() {
    let test = &mut Test::new();
    let mut pass = |oid: Oid, value: Option<&str>, path: &str| {
        let passing = &[("other", t::INT4OID, Some("0")), ("x", oid, value)];
        Ask { passing, ..ask("JsonPathValue") }.of(test, "1", path)
    };
    assert_eq!(pass(t::INT4OID, Some("7"), "$x + 1"), "8");
    assert_eq!(pass(t::INT2OID, Some("7"), "$x"), "7");
    assert_eq!(pass(t::INT8OID, Some("-7"), "$x.type()"), "number");
    assert_eq!(pass(t::FLOAT4OID, Some("0.1"), "$x"), "0.1");
    assert_eq!(pass(t::FLOAT8OID, Some("1e3"), "$x"), "1000");
    assert_eq!(pass(t::NUMERICOID, Some("1.10"), "$x"), "1.10");
    assert_eq!(pass(t::BOOLOID, Some("t"), "$x"), "t");
    assert_eq!(pass(t::TEXTOID, Some("a"), "$x"), "a");
    assert_eq!(pass(t::NAMEOID, Some("a"), "$x"), "a");
    assert_eq!(pass(t::JSONBOID, Some(r#"{"a":5}"#), "$x.a"), "5");
    assert_eq!(pass(t::JSONOID, Some(r#"{"a":5}"#), "$x.a"), "5");
    assert_eq!(pass(t::INT4OID, None, "$x.type()"), "null");
    assert_eq!(pass(t::DATEOID, Some("2020-02-03"), "$x"), "2020-02-03");
    assert_eq!(pass(t::DATEOID, Some("2020-02-03"), "$x.type()"), "date");
    assert_eq!(pass(t::DATEOID, Some("2020-02-03"), "$x == $x"), "t");
    assert_eq!(
        pass(t::INT4ARRAYOID, Some("{1}"), "$x"),
        "could not convert value of type integer[] to jsonpath"
    );
    assert_eq!(pass(t::INT4OID, Some("1"), "$y"), "could not find jsonpath variable \"y\"");
    // The identifiers count the documents of the variables.
    assert_eq!(pass(t::JSONBOID, Some(r#"{"a":5}"#), "$x.keyvalue().id"), "20000000000");
}

#[test]
fn a_path_with_dates_may_change_with_the_session() {
    let test = &mut Test::new();
    let mut mutable = |path: &str, variables: &[(&str, Oid)]| {
        let path = test.val(t::JSONPATHOID, path).unwrap();
        path_is_mutable(test.s(), &path, variables).unwrap()
    };
    assert!(!mutable("$.a ? (@ > 1).b[$x to last]", &[]));
    assert!(mutable("$.date()", &[]));
    assert!(mutable("$ ? (@.a[*].timestamp_tz() == 1)", &[]));
    assert!(!mutable("$.datetime()", &[]));
    assert!(mutable("$.datetime() < $.datetime()", &[]));
    assert!(!mutable("$x < $x", &[("x", t::DATEOID)]));
    let two = [("d", t::DATEOID), ("z", t::TIMESTAMPTZOID)];
    assert!(mutable("$ ? ($d < $z)", &two) && !mutable("$ ? ($d < $q)", &two));
    assert!(mutable("$d ? (@ < $z)", &two) && !mutable("$z ? (@ < $z)", &two));
}

#[test]
fn a_path_goes_in_binary_and_deep() {
    let test = &mut Test::new();
    for text in ["$", r#"strict $."a"[*]?(@ > 1.5)"#] {
        assert_eq!(test.through_binary(t::JSONPATHOID, text), text);
    }
    let deep = format!("{}$ == 1{}", "!(".repeat(300), ")".repeat(300));
    let value = test.val(t::JSONPATHOID, &deep);
    assert_eq!(test.show(t::JSONPATHOID, &value), deep);
    let long = "$".to_owned() + &".\"a\"".repeat(50_000);
    let value = test.val(t::JSONPATHOID, &long);
    assert_eq!(test.show(t::JSONPATHOID, &value), long);
}

/// The codes the reference gives, some of them for the same message.
#[test]
fn a_wrong_path_has_the_code_of_its_error() {
    let mut test = Test::new();
    for line in include_str!("error_codes.tsv").lines() {
        let (path, code) = line.split_once('\t').unwrap();
        let found = test.read(t::JSONPATHOID, path);
        let found = found.map_or_else(|e| e.code.as_str().to_owned(), |_| "ok".into());
        assert_eq!(found, code, "{path}");
    }
}
