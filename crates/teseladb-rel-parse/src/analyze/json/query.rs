//! Translated from transformJsonFuncExpr and transformJsonBehavior of parser/parse_expr.c of the reference (see
//! NOTICE): `JSON_EXISTS`, `JSON_QUERY`, `JSON_VALUE` and what `JSON_TABLE` reads.

use teseladb_rel_catalog::coercion::type_category;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_base_type, get_collation_name, get_typcollation, get_typtype,
};
use teseladb_rel_catalog::typcache::domain_constraints;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::ids::pg_type::{TYPCATEGORY_BITSTRING, TYPCATEGORY_STRING, TYPTYPE_DOMAIN};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    CoercionContext, CoercionForm, Const, JsonBehavior, JsonBehaviorType, JsonEncoding, JsonExpr,
    JsonExprOp, JsonFormatType, JsonFuncExpr, JsonQuotes, JsonReturning, JsonWrapper, Node,
    expr_location,
};

use super::{Wanted, missing_format, transform_output, transform_value, typed_const};
use crate::analyze::build::{bool_const, null_const, returns_set};
use crate::analyze::coerce::{Coercion, coerce_to_target_type};
use crate::analyze::expr::{needed, recurse};
use crate::analyze::state::ParseState;
use crate::analyze::walk::contain_vars_of_level;

use JsonBehaviorType::{
    JsonBehaviorDefault, JsonBehaviorEmpty, JsonBehaviorEmptyArray, JsonBehaviorEmptyObject,
    JsonBehaviorError, JsonBehaviorFalse, JsonBehaviorNull, JsonBehaviorTrue, JsonBehaviorUnknown,
};

/// What `ON EMPTY` and `ON ERROR` can say in a function.
struct Allowed {
    kinds: &'static [JsonBehaviorType],
    words: &'static str,
    function: &'static str,
    /// The columns of `JSON_TABLE` it is behind.
    columns: &'static str,
}

const OF_QUERY: Allowed = Allowed {
    kinds: &[
        JsonBehaviorError,
        JsonBehaviorNull,
        JsonBehaviorEmpty,
        JsonBehaviorEmptyArray,
        JsonBehaviorEmptyObject,
        JsonBehaviorDefault,
    ],
    words: "ERROR, NULL, EMPTY ARRAY, EMPTY OBJECT, or DEFAULT expression",
    function: "JSON_QUERY()",
    columns: "formatted",
};

const OF_EXISTS: Allowed = Allowed {
    kinds: &[JsonBehaviorError, JsonBehaviorTrue, JsonBehaviorFalse, JsonBehaviorUnknown],
    words: "ERROR, TRUE, FALSE, or UNKNOWN",
    function: "JSON_EXISTS()",
    columns: "EXISTS",
};

const OF_VALUE: Allowed = Allowed {
    kinds: &[JsonBehaviorError, JsonBehaviorNull, JsonBehaviorDefault],
    words: "ERROR, NULL, or DEFAULT expression",
    function: "JSON_VALUE()",
    columns: "scalar",
};

impl Allowed {
    fn check(
        &self,
        p: &ParseState<'_>,
        behavior: Option<&JsonBehavior>,
        clause: &str,
        column: Option<&str>,
    ) -> SqlResult<()> {
        let Some(behavior) = behavior.filter(|b| !self.kinds.contains(&b.btype)) else {
            return Ok(());
        };
        let words = self.words;
        let (message, detail) = match column {
            None => (
                format!("invalid {clause} behavior"),
                format!("Only {words} is allowed in {clause} for {}.", self.function),
            ),
            Some(column) => (
                format!("invalid {clause} behavior for column \"{column}\""),
                format!("Only {words} is allowed in {clause} for {} columns.", self.columns),
            ),
        };
        Err(p.error(states::SYNTAX_ERROR, message, behavior.location).detail(detail))
    }
}

/// The checks before the analysis of any of its parts.
fn check(p: &ParseState<'_>, f: &JsonFuncExpr, name: &str) -> SqlResult<()> {
    let format = f.output.as_ref().and_then(|o| o.returning.as_ref()?.format.as_ref());
    if let Some(format) = format.filter(|_| f.op != JsonExprOp::JsonQueryOp)
        && (format.format_type != JsonFormatType::JsFormatDefault
            || format.encoding != JsonEncoding::JsEncDefault)
    {
        let message = format!("cannot specify FORMAT JSON in RETURNING clause of {name}()");
        return Err(p.error(states::SYNTAX_ERROR, message, format.location));
    }
    let (on_empty, on_error) = (f.on_empty.as_deref(), f.on_error.as_deref());
    let column = f.column_name.as_deref();
    let allowed = match f.op {
        JsonExprOp::JsonTableOp => return Ok(()),
        JsonExprOp::JsonExistsOp => return OF_EXISTS.check(p, on_error, "ON ERROR", column),
        JsonExprOp::JsonValueOp => OF_VALUE,
        JsonExprOp::JsonQueryOp => OF_QUERY,
    };
    let wrapped = matches!(f.wrapper, JsonWrapper::JswConditional | JsonWrapper::JswUnconditional);
    if f.op == JsonExprOp::JsonQueryOp && f.quotes == JsonQuotes::JsQuotesOmit && wrapped {
        let message = "SQL/JSON QUOTES behavior must not be specified when WITH WRAPPER is used";
        return Err(p.error(states::SYNTAX_ERROR, message, f.location));
    }
    allowed.check(p, on_empty, "ON EMPTY", column)?;
    allowed.check(p, on_error, "ON ERROR", column)
}

fn transform_path(s: &mut Session, p: &mut ParseState<'_>, path: Option<Node>) -> SqlResult<Node> {
    let path = recurse(s, p, needed(path)?)?;
    let (from, location) = (expr_type(s, &path)?, expr_location(&path));
    let context = CoercionContext::CoercionExplicit;
    let how = Coercion { location, ..Coercion::unwritten(context, -1) };
    if let Some(path) = coerce_to_target_type(s, p, path, from, t::JSONPATHOID, how)? {
        return Ok(path);
    }
    let from = format_type_be(s, from)?;
    let message = format!("JSON path expression must be of type jsonpath, not of type {from}");
    Err(p.error(states::DATATYPE_MISMATCH, message, location))
}

pub(super) fn transform_query(
    s: &mut Session,
    p: &mut ParseState<'_>,
    f: JsonFuncExpr,
) -> SqlResult<Node> {
    let (name, default_format) = match f.op {
        JsonExprOp::JsonExistsOp => ("JSON_EXISTS", JsonFormatType::JsFormatDefault),
        JsonExprOp::JsonQueryOp => ("JSON_QUERY", JsonFormatType::JsFormatJsonb),
        JsonExprOp::JsonValueOp => ("JSON_VALUE", JsonFormatType::JsFormatDefault),
        JsonExprOp::JsonTableOp => ("JSON_TABLE", JsonFormatType::JsFormatJsonb),
    };
    check(p, &f, name)?;
    let item =
        f.context_item.ok_or_else(|| SqlError::internal("a query of JSON lacks its value"))?;
    let format = item.format.clone();
    let want =
        Wanted { construct: name, default_format, target: Some(t::JSONBOID), is_argument: false };
    let formatted = transform_value(s, p, *item, want)?;
    let mut made = JsonExpr {
        op: f.op,
        column_name: f.column_name,
        format,
        path_spec: Some(transform_path(s, p, f.pathspec)?),
        location: f.location,
        ..JsonExpr::default()
    };
    for arg in f.passing {
        let Node::JsonArgument(arg) = arg else { return needed(None) };
        let value = arg.val.ok_or_else(|| SqlError::internal("PASSING lacks a value"))?;
        let want = Wanted {
            construct: name,
            default_format: JsonFormatType::JsFormatJsonb,
            target: None,
            is_argument: true,
        };
        made.passing_values.push(transform_value(s, p, *value, want)?);
        made.passing_names.push(Node::String(arg.name.unwrap_or_default()));
    }
    let mut returning = transform_output(s, p, f.output.as_deref(), false)?;
    let given = returning.typid.is_valid();
    let default = |oid| if given { returning.typid } else { oid };
    let on_empty = f.on_empty.map(|b| *b);
    let on_error = f.on_error.map(|b| *b);
    returning.typid = match f.op {
        JsonExprOp::JsonExistsOp => default(t::BOOLOID),
        JsonExprOp::JsonQueryOp => default(t::JSONBOID),
        JsonExprOp::JsonValueOp => default(t::TEXTOID),
        JsonExprOp::JsonTableOp => default(expr_type(s, &formatted)?),
    };
    made.formatted_expr = Some(formatted);
    let to = returning.typid;
    if f.op != JsonExprOp::JsonExistsOp {
        made.collation = get_typcollation(s, to)?;
    }
    let (otherwise, has_empty) = match f.op {
        JsonExprOp::JsonExistsOp => {
            made.use_json_coercion = to != t::BOOLOID;
            (JsonBehaviorFalse, false)
        }
        JsonExprOp::JsonQueryOp => {
            made.omit_quotes = f.quotes == JsonQuotes::JsQuotesOmit;
            made.wrapper = f.wrapper;
            made.use_json_coercion = to != t::JSONBOID || made.omit_quotes;
            (JsonBehaviorNull, true)
        }
        JsonExprOp::JsonValueOp => {
            let format = returning.format.as_mut().ok_or_else(missing_format)?;
            // The value is a scalar, which has no format.
            format.format_type = JsonFormatType::JsFormatDefault;
            format.encoding = JsonEncoding::JsEncDefault;
            made.omit_quotes = true;
            if to != t::TEXTOID {
                let checked =
                    get_typtype(s, to)? == TYPTYPE_DOMAIN && !domain_constraints(s, to)?.is_empty();
                made.use_json_coercion = checked;
                made.use_io_coercion = !checked;
            }
            (JsonBehaviorNull, true)
        }
        JsonExprOp::JsonTableOp => (JsonBehaviorEmptyArray, false),
    };
    if has_empty {
        let on_empty = transform_behavior(s, p, made.collation, on_empty, otherwise, &returning)?;
        made.on_empty = Some(Box::new(on_empty));
    }
    let on_error = transform_behavior(s, p, made.collation, on_error, otherwise, &returning)?;
    made.on_error = Some(Box::new(on_error));
    made.returning = Some(Box::new(returning));
    Ok(made.into())
}

/// Whether an expression can be the one of `DEFAULT`.
fn is_valid_default(expr: Option<&Node>) -> bool {
    match expr {
        Some(Node::Const(_) | Node::FuncExpr(_) | Node::OpExpr(_)) => true,
        Some(Node::CoerceViaIO(c)) => is_valid_default(c.arg.as_ref()),
        Some(Node::CoerceToDomain(c)) => is_valid_default(c.arg.as_ref()),
        Some(Node::ArrayCoerceExpr(c)) => {
            is_valid_default(c.arg.as_ref()) || is_valid_default(c.elemexpr.as_ref())
        }
        Some(Node::ConvertRowtypeExpr(c)) => is_valid_default(c.arg.as_ref()),
        Some(Node::RelabelType(r)) => is_valid_default(r.arg.as_ref()),
        Some(Node::CollateExpr(c)) => is_valid_default(c.arg.as_ref()),
        _ => false,
    }
}

fn transform_default(
    s: &mut Session,
    p: &mut ParseState<'_>,
    expr: Node,
    target: Oid,
) -> SqlResult<Node> {
    let expr = recurse(s, p, expr)?;
    let location = expr_location(&expr);
    let wrong = |message: &str| Err(p.error(states::DATATYPE_MISMATCH, message, location));
    if !is_valid_default(Some(&expr)) {
        return wrong(
            "can only specify a constant, non-aggregate function, or operator expression for DEFAULT",
        );
    }
    if contain_vars_of_level(&expr, 0) {
        return wrong("DEFAULT expression must not contain column references");
    }
    if returns_set(&expr) {
        return wrong("DEFAULT expression must not return a set");
    }
    let mut given = describe(s, &expr)?.collation;
    if !given.is_valid() {
        let of = expr_type(s, &expr)?;
        given = get_typcollation(s, of)?;
    }
    if target.is_valid() && given.is_valid() && target != given {
        let mut name = |oid| get_collation_name(s, oid).map(Option::unwrap_or_default);
        let detail = format!("\"{}\" versus \"{}\"", name(given)?, name(target)?);
        let message = "collation of DEFAULT expression conflicts with RETURNING clause";
        return Err(p.error(states::COLLATION_MISMATCH, message, location).detail(detail));
    }
    Ok(expr)
}

/// The value of a behavior that has one of its own.
fn behavior_const(s: &mut Session, kind: JsonBehaviorType, location: i32) -> SqlResult<Const> {
    let value = match kind {
        JsonBehaviorEmptyArray => typed_const(s, t::JSONBOID, -1, "[]")?,
        JsonBehaviorEmptyObject => typed_const(s, t::JSONBOID, -1, "{}")?,
        JsonBehaviorTrue => bool_const(true),
        JsonBehaviorFalse => bool_const(false),
        JsonBehaviorNull | JsonBehaviorUnknown | JsonBehaviorEmpty => {
            null_const(s, t::INT4OID, -1, Oid::INVALID)?
        }
        JsonBehaviorDefault | JsonBehaviorError => {
            return Err(SqlError::internal("a behavior of JSON has no value"));
        }
    };
    Ok(Const { location, ..value })
}

/// The analysis of `ON EMPTY` or `ON ERROR`, with the value it gives converted to the type of the result.
fn transform_behavior(
    s: &mut Session,
    p: &mut ParseState<'_>,
    collation: Oid,
    behavior: Option<JsonBehavior>,
    otherwise: JsonBehaviorType,
    returning: &JsonReturning,
) -> SqlResult<JsonBehavior> {
    let (btype, written, location) = match behavior {
        Some(behavior) => (behavior.btype, behavior.expr, behavior.location),
        None => (otherwise, None, -1),
    };
    let written_at = written.as_ref().map_or(-1, expr_location);
    let expr = match btype {
        JsonBehaviorDefault => transform_default(s, p, needed(written)?, collation)?,
        JsonBehaviorError => {
            return Ok(JsonBehavior { btype, expr: None, coerce: false, location });
        }
        _ => behavior_const(s, btype, location)?.into(),
    };
    let to = returning.typid;
    let from = expr_type(s, &expr)?;
    let is_null = matches!(&expr, Node::Const(c) if c.constvalue.is_none());
    if from == to && (returning.typmod < 0 || is_null) {
        return Ok(JsonBehavior { btype, expr: Some(expr), coerce: false, location });
    }
    // Some are converted when the query runs, with the rules of the values of JSON.
    let is_bool = from == t::BOOLOID;
    if is_null || from == t::JSONBOID || (is_bool && get_base_type(s, to)? != t::INT4OID) {
        let expr = if is_bool {
            let text = if btype == JsonBehaviorTrue { "true" } else { "false" };
            typed_const(s, t::JSONBOID, -1, text)?.into()
        } else {
            expr
        };
        return Ok(JsonBehavior { btype, expr: Some(expr), coerce: true, location });
    }
    let context = match type_category(s, to)? {
        TYPCATEGORY_STRING | TYPCATEGORY_BITSTRING => CoercionContext::CoercionAssignment,
        _ => CoercionContext::CoercionExplicit,
    };
    let form = CoercionForm::CoerceExplicitCast;
    let how = Coercion { typmod: returning.typmod, context, form, location: written_at };
    let at = expr_location(&expr);
    if let Some(expr) = coerce_to_target_type(s, p, expr, from, to, how)? {
        return Ok(JsonBehavior { btype, expr: Some(expr), coerce: false, location });
    }
    let (from, to) = (format_type_be(s, from)?, format_type_be(s, to)?);
    let message = format!("cannot cast behavior expression of type {from} to {to}");
    let error = p.error(states::CANNOT_COERCE, message, at);
    if btype != JsonBehaviorDefault {
        return Err(error);
    }
    Err(error.hint(format!("You will need to explicitly cast the expression to type {to}.")))
}
