//! Translated from the part of parser/parse_expr.c about JSON of the reference (see NOTICE): the values, what a
//! constructor or a query gives, and the predicate `IS JSON`.

mod constructor;
mod query;
mod table;

use teseladb_rel_catalog::coercion::type_category;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_base_type, get_type, get_type_category_preferred, get_typtype,
};
use teseladb_rel_core::functions::{F_CONVERT_FROM, F_CONVERT_TO, F_TO_JSON, F_TO_JSONB};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::ids::pg_type::{TYPCATEGORY_STRING, TYPTYPE_PSEUDO};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    CoercionContext, CoercionForm, Const, JsonEncoding, JsonFormat, JsonFormatType,
    JsonIsPredicate, JsonOutput, JsonReturning, JsonValueExpr, Node, expr_location,
};

use super::build::func_expr;
use super::coerce::{Coercion, coerce_to_specific_type, coerce_to_target_type};
use super::expr::{cannot_cast, needed, recurse};
use super::state::ParseState;
use super::type_name::{string_type_datum, typename_type_id_and_mod};

pub(super) use table::transform_json_table;

/// The analysis of an expression of JSON.
pub(super) fn transform_json(
    s: &mut Session,
    p: &mut ParseState<'_>,
    expr: Node,
) -> SqlResult<Node> {
    match expr {
        Node::JsonObjectConstructor(c) => constructor::transform_object(s, p, *c),
        Node::JsonArrayConstructor(c) => constructor::transform_array(s, p, *c),
        Node::JsonArrayQueryConstructor(c) => constructor::transform_array_query(s, p, *c),
        Node::JsonObjectAgg(a) => constructor::transform_object_agg(s, p, *a),
        Node::JsonArrayAgg(a) => constructor::transform_array_agg(s, p, *a),
        Node::JsonIsPredicate(i) => transform_is_json(s, p, *i),
        Node::JsonParseExpr(e) => constructor::transform_parse(s, p, *e),
        Node::JsonScalarExpr(e) => constructor::transform_scalar(s, p, *e),
        Node::JsonSerializeExpr(e) => constructor::transform_serialize(s, p, *e),
        Node::JsonFuncExpr(f) => query::transform_query(s, p, *f),
        other => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
    }
}

/// The format of what does not say it.
fn json_format(format_type: JsonFormatType) -> JsonFormat {
    JsonFormat { format_type, encoding: JsonEncoding::JsEncDefault, location: -1 }
}

fn missing_format() -> SqlError {
    SqlError::internal("a value of JSON has no format")
}

/// The constant of a type that a text is.
fn typed_const(s: &mut Session, oid: Oid, typmod: i32, text: &str) -> SqlResult<Const> {
    let form = get_type(s, oid)?;
    let constvalue = string_type_datum(s, &form, Some(text), typmod)?;
    Ok(Const {
        consttype: oid,
        consttypmod: typmod,
        constcollid: Oid::INVALID,
        constlen: i32::from(form.typlen),
        constvalue,
        constbyval: form.typbyval,
        location: -1,
    })
}

/// The constant with the name of an encoding.
fn encoding_const(s: &mut Session, format: &JsonFormat) -> SqlResult<Const> {
    let written = match format.format_type {
        JsonFormatType::JsFormatDefault => JsonEncoding::JsEncDefault,
        _ => format.encoding,
    };
    let name = match written {
        JsonEncoding::JsEncDefault | JsonEncoding::JsEncUtf8 => "UTF8",
        JsonEncoding::JsEncUtf16 => "UTF16",
        JsonEncoding::JsEncUtf32 => "UTF32",
    };
    typed_const(s, t::NAMEOID, -1, name)
}

/// The text of the bytes of a value.
fn text_of_bytes(
    s: &mut Session,
    expr: Node,
    format: &JsonFormat,
    location: i32,
) -> SqlResult<Node> {
    let args = vec![expr, encoding_const(s, format)?.into()];
    let mut call = func_expr(F_CONVERT_FROM, t::TEXTOID, args, CoercionForm::CoerceExplicitCall);
    call.location = location;
    Ok(call.into())
}

/// What a value of JSON has to be.
#[derive(Clone, Copy)]
struct Wanted<'a> {
    construct: &'a str,
    /// The format of one that says none.
    default_format: JsonFormatType,
    /// Its type, if only one is right.
    target: Option<Oid>,
    /// Whether it is an argument of `PASSING`.
    is_argument: bool,
}

/// The types whose values go to a path as they are.
const PASSED: [Oid; 14] = [
    t::BOOLOID,
    t::NUMERICOID,
    t::INT2OID,
    t::INT4OID,
    t::INT8OID,
    t::FLOAT4OID,
    t::FLOAT8OID,
    t::TEXTOID,
    t::VARCHAROID,
    t::DATEOID,
    t::TIMEOID,
    t::TIMETZOID,
    t::TIMESTAMPOID,
    t::TIMESTAMPTZOID,
];

fn is_json(oid: Oid) -> bool {
    oid == t::JSONOID || oid == t::JSONBOID
}

/// The analysis of a value with its format: the value itself, or a `JsonValueExpr` with its conversion.
fn transform_value(
    s: &mut Session,
    p: &mut ParseState<'_>,
    value: JsonValueExpr,
    want: Wanted<'_>,
) -> SqlResult<Node> {
    let written = value.format.ok_or_else(missing_format)?;
    let mut raw = recurse(s, p, needed(value.raw_expr)?)?;
    if expr_type(s, &raw)? == t::UNKNOWNOID {
        raw = coerce_to_specific_type(s, p, raw, t::TEXTOID, want.construct)?;
    }
    let oid = expr_type(s, &raw)?;
    let location = expr_location(&raw);
    let is_string = get_type_category_preferred(s, oid)?.0 == TYPCATEGORY_STRING;
    let is_default = written.format_type == JsonFormatType::JsFormatDefault;
    let format = if !is_default {
        if written.encoding != JsonEncoding::JsEncDefault && oid != t::BYTEAOID {
            let message = "JSON ENCODING clause is only allowed for bytea input type";
            return Err(p.error(states::DATATYPE_MISMATCH, message, written.location));
        }
        if is_json(oid) { JsonFormatType::JsFormatDefault } else { written.format_type }
    } else if want.is_argument {
        if PASSED.contains(&oid) || is_string {
            return Ok(raw);
        }
        want.default_format
    } else if is_json(oid) {
        JsonFormatType::JsFormatDefault
    } else {
        want.default_format
    };
    let is_formatted = format != JsonFormatType::JsFormatDefault;
    if !is_formatted && want.target.is_none_or(|target| target == oid) {
        return Ok(raw);
    }
    if !want.is_argument && want.target.is_none() && oid != t::BYTEAOID && !is_string {
        let how = if is_default { "implicit" } else { "explicit" };
        let message = format!("cannot use non-string types with {how} FORMAT JSON clause");
        let at = if written.location >= 0 { written.location } else { location };
        return Err(p.error(states::DATATYPE_MISMATCH, message, at));
    }
    let (mut expr, mut from) = (raw.clone(), oid);
    if format == JsonFormatType::JsFormatJson && oid == t::BYTEAOID {
        expr = text_of_bytes(s, expr, &written, location)?;
        from = t::TEXTOID;
    }
    let target = want.target.unwrap_or(match format {
        JsonFormatType::JsFormatJsonb => t::JSONBOID,
        _ => t::JSONOID,
    });
    if from == target {
        return Ok(raw);
    }
    let form = CoercionForm::CoerceExplicitCast;
    let how = Coercion { typmod: -1, context: CoercionContext::CoercionExplicit, form, location };
    let formatted = match coerce_to_target_type(s, p, expr.clone(), from, target, how)? {
        Some(formatted) => formatted,
        None if want.target.is_some() => return Err(cannot_cast(s, p, from, target, location)?),
        None => {
            let function = if target == t::JSONOID { F_TO_JSON } else { F_TO_JSONB };
            let form = CoercionForm::CoerceExplicitCall;
            let mut call = func_expr(function, target, vec![expr], form);
            call.location = location;
            call.into()
        }
    };
    let value = JsonValueExpr {
        raw_expr: Some(raw),
        formatted_expr: Some(formatted),
        format: Some(written),
    };
    Ok(value.into())
}

fn check_output_format(
    s: &mut Session,
    p: &ParseState<'_>,
    format: &JsonFormat,
    target: Oid,
    for_any_type: bool,
) -> SqlResult<()> {
    let wrong = |message: &str| p.error(states::FEATURE_NOT_SUPPORTED, message, format.location);
    if !for_any_type
        && format.format_type != JsonFormatType::JsFormatDefault
        && target != t::BYTEAOID
        && !is_json(target)
        && get_type_category_preferred(s, target)?.0 != TYPCATEGORY_STRING
    {
        return Err(wrong("cannot use JSON format with non-string output types"));
    }
    if format.format_type == JsonFormatType::JsFormatJson {
        if target != t::BYTEAOID && format.encoding != JsonEncoding::JsEncDefault {
            return Err(wrong("cannot set JSON encoding for non-bytea output types"));
        }
        if !matches!(format.encoding, JsonEncoding::JsEncDefault | JsonEncoding::JsEncUtf8) {
            let hint = "Only UTF8 JSON encoding is supported.";
            return Err(wrong("unsupported JSON encoding").hint(hint));
        }
    }
    Ok(())
}

/// The analysis of `RETURNING`. Its type is 0 when nothing says it.
fn transform_output(
    s: &mut Session,
    p: &ParseState<'_>,
    output: Option<&JsonOutput>,
    for_any_type: bool,
) -> SqlResult<JsonReturning> {
    let Some(output) = output else {
        return Ok(returned(Oid::INVALID, JsonFormatType::JsFormatDefault));
    };
    let lacks = || SqlError::internal("RETURNING lacks a part");
    let name = output.type_name.as_ref().ok_or_else(lacks)?;
    let mut format = output.returning.as_ref().and_then(|r| r.format.clone()).ok_or_else(lacks)?;
    let (typid, typmod) = typename_type_id_and_mod(s, name, p.text)?;
    let no = |what: &str| {
        let message = format!("returning {what} is not supported in SQL/JSON functions");
        Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message))
    };
    if name.setof {
        return no("SETOF types");
    }
    if get_typtype(s, typid)? == TYPTYPE_PSEUDO {
        return no("pseudo-types");
    }
    if format.format_type == JsonFormatType::JsFormatDefault {
        format.format_type = natural_format(typid);
    } else {
        check_output_format(s, p, &format, typid, for_any_type)?;
    }
    Ok(JsonReturning { format: Some(format), typid, typmod })
}

fn natural_format(oid: Oid) -> JsonFormatType {
    if oid == t::JSONBOID { JsonFormatType::JsFormatJsonb } else { JsonFormatType::JsFormatJson }
}

fn returned(typid: Oid, format: JsonFormatType) -> JsonReturning {
    JsonReturning { format: Some(Box::new(json_format(format))), typid, typmod: -1 }
}

/// The conversion of what a function of JSON gives, or nothing if none is needed.
fn coerce_result(
    s: &mut Session,
    p: &mut ParseState<'_>,
    expr: Node,
    returning: &JsonReturning,
) -> SqlResult<Option<Node>> {
    let from = expr_type(s, &expr)?;
    if !returning.typid.is_valid() || returning.typid == from {
        return Ok(None);
    }
    let format = returning.format.as_ref().ok_or_else(missing_format)?;
    let location = match expr_location(&expr) {
        location if location < 0 => format.location,
        location => location,
    };
    if format.format_type == JsonFormatType::JsFormatJson && returning.typid == t::BYTEAOID {
        let text = coerce_to_specific_type(s, p, expr, t::TEXTOID, "JSON_FUNCTION")?;
        let args = vec![text, encoding_const(s, format)?.into()];
        let form = CoercionForm::CoerceExplicitCall;
        let mut call = func_expr(F_CONVERT_TO, t::BYTEAOID, args, form);
        call.location = location;
        return Ok(Some(call.into()));
    }
    let context = CoercionContext::CoercionAssignment;
    let how = Coercion { location, ..Coercion::unwritten(context, returning.typmod) };
    match coerce_to_target_type(s, p, expr, from, returning.typid, how)? {
        Some(made) => Ok(Some(made)),
        None => Err(cannot_cast(s, p, from, returning.typid, location)?),
    }
}

/// The analysis of a value that has to be a text of JSON, with the type it has under its domains.
fn transform_parsed(
    s: &mut Session,
    p: &mut ParseState<'_>,
    expr: Option<Node>,
    format: &JsonFormat,
) -> SqlResult<(Node, Oid)> {
    let expr = recurse(s, p, needed(expr)?)?;
    let of = expr_type(s, &expr)?;
    let of = get_base_type(s, of)?;
    let location = expr_location(&expr);
    if of == t::BYTEAOID {
        let formatted = text_of_bytes(s, expr.clone(), format, location)?;
        let value = JsonValueExpr {
            raw_expr: Some(expr),
            formatted_expr: Some(formatted),
            format: Some(Box::new(format.clone())),
        };
        return Ok((value.into(), t::TEXTOID));
    }
    let is_text = of == t::UNKNOWNOID || type_category(s, of)? == TYPCATEGORY_STRING;
    let result = if is_text {
        let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
        match coerce_to_target_type(s, p, expr, of, t::TEXTOID, how)? {
            Some(text) => (text, t::TEXTOID),
            None => return Err(cannot_cast(s, p, of, t::TEXTOID, location)?),
        }
    } else {
        (expr, of)
    };
    if format.encoding != JsonEncoding::JsEncDefault {
        let message = "cannot use JSON FORMAT ENCODING clause for non-bytea input types";
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, format.location));
    }
    Ok(result)
}

fn transform_is_json(
    s: &mut Session,
    p: &mut ParseState<'_>,
    test: JsonIsPredicate,
) -> SqlResult<Node> {
    let format = test.format.ok_or_else(missing_format)?;
    let (expr, expr_base_type) = transform_parsed(s, p, test.expr, &format)?;
    if expr_base_type != t::TEXTOID && !is_json(expr_base_type) {
        let of = expr_type(s, &expr)?;
        let message = format!("cannot use type {} in IS JSON predicate", format_type_be(s, of)?);
        return Err(p.error(states::DATATYPE_MISMATCH, message, expr_location(&expr)));
    }
    let made = JsonIsPredicate { expr: Some(expr), format: None, expr_base_type, ..test };
    Ok(made.into())
}
