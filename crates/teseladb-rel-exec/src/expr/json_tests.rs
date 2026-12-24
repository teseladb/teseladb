//! What `JSON_VALUE` does with an error and with nothing. The functions of the path are of another crate: here a
//! document that is `none` has nothing, and one that is `error` fails.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, FnCall, PgFn, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    Const, JsonBehavior, JsonBehaviorType as Behavior, JsonExpr, JsonExprOp, JsonReturning, Node,
};
use teseladb_rel_testkit::Kit;

use super::evaluate;

fn path_value(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    match call.arg_str(0)?.to_owned().as_str() {
        "none" => {
            call.state.set.done = true;
            Ok(None)
        }
        "null" => Ok(None),
        "error" => call.soft_fail(SqlError::new(states::DATA_EXCEPTION, "bad path")),
        other => Ok(Some(other.into())),
    }
}

fn int4in(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    match call.arg_str(0)?.parse::<i32>() {
        Ok(n) => Ok(Some(n.into())),
        Err(_) => call.soft_fail(SqlError::new(
            states::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type integer",
        )),
    }
}

/// Any document becomes 1, and `bad` fails.
fn populate(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    match call.arg_opt(0).map(|v| v.as_str().map(str::to_owned)).transpose()?.as_deref() {
        None => Ok(None),
        Some("bad") => call.soft_fail(SqlError::new(states::DATA_EXCEPTION, "not a number")),
        Some(_) => Ok(Some(1.into())),
    }
}

const FUNCTIONS: &[(&str, PgFn)] =
    &[("JsonPathValue", path_value), ("int4in", int4in), ("json_populate_type", populate)];

fn constant(oid: teseladb_rel_core::Oid, value: Option<Datum>) -> Node {
    Const { consttype: oid, consttypmod: -1, constvalue: value, ..Const::default() }.into()
}

fn behavior(btype: Behavior, value: Option<Datum>, coerce: bool) -> Box<JsonBehavior> {
    let expr = Some(constant(t::INT4OID, value));
    Box::new(JsonBehavior { btype, expr, coerce, location: -1 })
}

/// `JSON_VALUE(document, path RETURNING integer … ON EMPTY … ON ERROR)`.
fn value(document: &str, empty: Box<JsonBehavior>, error: Box<JsonBehavior>) -> JsonExpr {
    JsonExpr {
        op: JsonExprOp::JsonValueOp,
        formatted_expr: Some(constant(t::JSONBOID, Some(document.into()))),
        path_spec: Some(constant(t::JSONPATHOID, Some("$".into()))),
        returning: Some(Box::new(JsonReturning { format: None, typid: t::INT4OID, typmod: -1 })),
        on_empty: Some(empty),
        on_error: Some(error),
        use_io_coercion: true,
        ..JsonExpr::default()
    }
}

fn eval(expr: JsonExpr) -> Result<Option<i32>, String> {
    let mut kit = Kit::new(FUNCTIONS);
    match evaluate(&mut kit.session, &expr.into(), &Row::default()) {
        Ok(value) => Ok(value.map(|v| v.as_i32().unwrap())),
        Err(e) => Err(format!("{}: {} ({:?})", e.code.as_str(), e.message, e.fields.detail)),
    }
}

#[test]
fn the_value_of_each_case() {
    let null = || behavior(Behavior::JsonBehaviorNull, None, false);
    let default = |n: i32| behavior(Behavior::JsonBehaviorDefault, Some(n.into()), false);
    assert_eq!(eval(value("12", null(), null())), Ok(Some(12)));
    assert_eq!(eval(value("null", default(7), default(8))), Ok(None));
    assert_eq!(eval(value("none", null(), default(8))), Ok(None));
    assert_eq!(eval(value("none", default(7), default(8))), Ok(Some(7)));
    assert_eq!(eval(value("error", default(7), default(8))), Ok(Some(8)));
    // The value is not of the type: that is an error too.
    assert_eq!(eval(value("x", default(7), default(8))), Ok(Some(8)));
    let nothing = JsonExpr { on_empty: None, ..value("none", null(), default(8)) };
    assert_eq!(eval(nothing), Ok(Some(8)));
}

#[test]
fn error_on_error_fails() {
    let null = || behavior(Behavior::JsonBehaviorNull, None, false);
    let error = || behavior(Behavior::JsonBehaviorError, None, false);
    assert_eq!(eval(value("error", null(), error())), Err("22000: bad path (None)".into()));
    let none = "22035: no SQL/JSON item found for specified path";
    assert_eq!(eval(value("none", error(), null())), Err(format!("{none} (None)")));
    let column = JsonExpr { column_name: Some("c".into()), ..value("none", error(), null()) };
    assert_eq!(eval(column), Err(format!("{none} of column \"c\" (None)")));
}

#[test]
fn a_document_without_a_value_gives_null() {
    let default = |n: i32| behavior(Behavior::JsonBehaviorDefault, Some(n.into()), false);
    let missing = JsonExpr {
        formatted_expr: Some(constant(t::JSONBOID, None)),
        ..value("", default(7), default(8))
    };
    assert_eq!(eval(missing), Ok(None));
}

#[test]
fn a_default_that_is_not_of_the_type_says_which() {
    let bad = |btype| behavior(btype, Some("bad".into()), true);
    let null = || behavior(Behavior::JsonBehaviorNull, None, false);
    let by_json = |document, empty, error| JsonExpr {
        use_io_coercion: false,
        use_json_coercion: true,
        ..value(document, empty, error)
    };
    assert_eq!(eval(by_json("x", null(), null())), Ok(Some(1)));
    assert_eq!(eval(by_json("bad", null(), null())), Ok(None));
    let text = |clause| {
        format!(
            "42804: could not coerce {clause} expression (DEFAULT) to the RETURNING type (Some(\"not a number\"))"
        )
    };
    let default = Behavior::JsonBehaviorDefault;
    assert_eq!(eval(by_json("error", null(), bad(default))), Err(text("ON ERROR")));
    assert_eq!(eval(by_json("none", bad(default), null())), Err(text("ON EMPTY")));
}
