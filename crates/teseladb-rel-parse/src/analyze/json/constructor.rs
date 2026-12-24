//! Translated from the part of parser/parse_expr.c about the constructors of JSON of the reference (see NOTICE).

use teseladb_rel_catalog::coercion::type_category;
use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::functions::{
    F_JSON_AGG, F_JSON_AGG_STRICT, F_JSON_OBJECT_AGG, F_JSON_OBJECT_AGG_STRICT,
    F_JSON_OBJECT_AGG_UNIQUE, F_JSON_OBJECT_AGG_UNIQUE_STRICT, F_JSONB_AGG, F_JSONB_AGG_STRICT,
    F_JSONB_OBJECT_AGG, F_JSONB_OBJECT_AGG_STRICT, F_JSONB_OBJECT_AGG_UNIQUE,
    F_JSONB_OBJECT_AGG_UNIQUE_STRICT,
};
use teseladb_rel_core::ids::pg_aggregate::AGGKIND_NORMAL;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::ids::pg_type::TYPCATEGORY_STRING;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    Aggref, Alias, CaseTestExpr, CoalesceExpr, ColumnRef, Const, JsonAggConstructor, JsonArrayAgg,
    JsonArrayConstructor, JsonArrayQueryConstructor, JsonConstructorExpr, JsonConstructorType,
    JsonFormatType, JsonObjectAgg, JsonObjectConstructor, JsonOutput, JsonParseExpr, JsonReturning,
    JsonScalarExpr, JsonSerializeExpr, JsonValueExpr, Node, RangeSubselect, ResTarget, SelectStmt,
    SubLink, SubLinkType, WindowFunc,
};

use super::{
    Wanted, coerce_result, is_json, missing_format, returned, transform_output, transform_parsed,
    transform_value, typed_const,
};
use crate::analyze::agg::{transform_aggregate_call, transform_window_call};
use crate::analyze::clause::transform_condition;
use crate::analyze::coerce::coerce_to_specific_type;
use crate::analyze::expr::{needed, recurse, shown_count};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::shown_columns;
use crate::analyze::state::ParseState;
use crate::analyze::statement::sub_analyze;

/// A value of a constructor, of any type.
fn free(construct: &str) -> Wanted<'_> {
    Wanted {
        construct,
        default_format: JsonFormatType::JsFormatDefault,
        target: None,
        is_argument: false,
    }
}

fn needed_value(value: Option<Box<JsonValueExpr>>) -> SqlResult<JsonValueExpr> {
    value.map(|v| *v).ok_or_else(|| SqlError::internal("a constructor of JSON lacks a value"))
}

/// What a constructor gives: `jsonb` if any of its arguments is one and nothing else is said.
fn constructor_output(
    s: &mut Session,
    p: &ParseState<'_>,
    output: Option<&JsonOutput>,
    args: &[&Node],
) -> SqlResult<JsonReturning> {
    let given = transform_output(s, p, output, true)?;
    if given.typid.is_valid() {
        return Ok(given);
    }
    for arg in args {
        if expr_type(s, arg)? == t::JSONBOID {
            return Ok(returned(t::JSONBOID, JsonFormatType::JsFormatJsonb));
        }
    }
    Ok(returned(t::JSONOID, JsonFormatType::JsFormatJson))
}

/// Ends a constructor with the conversion of what it gives.
fn finish(
    s: &mut Session,
    p: &mut ParseState<'_>,
    made: JsonConstructorExpr,
    returning: JsonReturning,
) -> SqlResult<Node> {
    let given = match &made.func {
        Some(function) => {
            let is = describe(s, function)?;
            CaseTestExpr { type_id: is.oid, type_mod: is.modifier, collation: is.collation }
        }
        None => {
            let format = returning.format.as_ref().ok_or_else(missing_format)?.format_type;
            let is_binary = format == JsonFormatType::JsFormatJsonb;
            let type_id = if is_binary { t::JSONBOID } else { t::JSONOID };
            CaseTestExpr { type_id, type_mod: -1, collation: Oid::INVALID }
        }
    };
    let coercion = coerce_result(s, p, given.into(), &returning)?;
    Ok(JsonConstructorExpr { coercion, returning: Some(Box::new(returning)), ..made }.into())
}

pub(super) fn transform_object(
    s: &mut Session,
    p: &mut ParseState<'_>,
    c: JsonObjectConstructor,
) -> SqlResult<Node> {
    let mut args = Vec::with_capacity(c.exprs.len() * 2);
    for pair in c.exprs {
        let Node::JsonKeyValue(pair) = pair else { return needed(None) };
        args.push(recurse(s, p, needed(pair.key)?)?);
        args.push(transform_value(s, p, needed_value(pair.value)?, free("JSON_OBJECT()"))?);
    }
    let all: Vec<&Node> = args.iter().collect();
    let returning = constructor_output(s, p, c.output.as_deref(), &all)?;
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonObject,
        args,
        unique: c.unique,
        absent_on_null: c.absent_on_null,
        location: c.location,
        ..JsonConstructorExpr::default()
    };
    finish(s, p, made, returning)
}

pub(super) fn transform_array(
    s: &mut Session,
    p: &mut ParseState<'_>,
    c: JsonArrayConstructor,
) -> SqlResult<Node> {
    let mut args = Vec::with_capacity(c.exprs.len());
    for value in c.exprs {
        let Node::JsonValueExpr(value) = value else { return needed(None) };
        args.push(transform_value(s, p, *value, free("JSON_ARRAY()"))?);
    }
    let all: Vec<&Node> = args.iter().collect();
    let returning = constructor_output(s, p, c.output.as_deref(), &all)?;
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonArray,
        args,
        absent_on_null: c.absent_on_null,
        location: c.location,
        ..JsonConstructorExpr::default()
    };
    finish(s, p, made, returning)
}

/// `(SELECT JSON_ARRAYAGG(a …) FROM (query) q(a))`.
fn array_query(c: &JsonArrayQueryConstructor) -> SubLink {
    let location = c.location;
    let column: Node =
        ColumnRef { fields: vec![Node::string("q"), Node::string("a")], location }.into();
    let arg = JsonValueExpr {
        raw_expr: Some(column.clone()),
        formatted_expr: Some(column),
        format: c.format.clone(),
    };
    let constructor =
        JsonAggConstructor { output: c.output.clone(), location, ..JsonAggConstructor::default() };
    let agg = JsonArrayAgg {
        constructor: Some(Box::new(constructor)),
        arg: Some(Box::new(arg)),
        absent_on_null: c.absent_on_null,
    };
    let target = ResTarget { val: Some(agg.into()), location, ..ResTarget::default() };
    let alias = Alias { aliasname: Some("q".to_owned()), colnames: vec![Node::string("a")] };
    let range = RangeSubselect {
        subquery: c.query.clone(),
        alias: Some(Box::new(alias)),
        ..RangeSubselect::default()
    };
    let select = SelectStmt {
        target_list: vec![target.into()],
        from_clause: vec![range.into()],
        ..SelectStmt::default()
    };
    SubLink {
        sub_link_type: SubLinkType::ExprSublink,
        subselect: Some(select.into()),
        location,
        ..SubLink::default()
    }
}

/// `JSON_ARRAY(query)`: an aggregate over the query, which is `[]` when it has no rows.
pub(super) fn transform_array_query(
    s: &mut Session,
    p: &mut ParseState<'_>,
    c: JsonArrayQueryConstructor,
) -> SqlResult<Node> {
    let location = c.location;
    let query = sub_analyze(s, p, needed(c.query.clone())?, None, false, true)?;
    if shown_count(&query.target_list) != 1 {
        let message = "subquery must return only one column";
        return Err(p.error(states::SYNTAX_ERROR, message, location));
    }
    let value = recurse(s, p, array_query(&c).into())?;
    let is = describe(s, &value)?;
    let empty = typed_const(s, is.oid, is.modifier, "[]")?;
    let empty = Const { constcollid: is.collation, ..empty };
    let value = CoalesceExpr {
        coalescetype: is.oid,
        coalescecollid: is.collation,
        args: vec![value, empty.into()],
        location,
    };
    let column = shown_columns(&query.target_list).next().and_then(|c| c.expr.as_ref());
    let column: Vec<&Node> = column.into_iter().collect();
    let returning = constructor_output(s, p, c.output.as_deref(), &column)?;
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonArrayQuery,
        func: Some(value.into()),
        orig_query: Some(query.into()),
        format: c.format,
        absent_on_null: c.absent_on_null,
        location,
        ..JsonConstructorExpr::default()
    };
    finish(s, p, made, returning)
}

/// The aggregate of a constructor, or the function of a window it is, in the constructor given.
fn finish_aggregate(
    s: &mut Session,
    p: &mut ParseState<'_>,
    c: JsonAggConstructor,
    args: Vec<Node>,
    (function, result): (Oid, Oid),
    (made, returning): (JsonConstructorExpr, JsonReturning),
) -> SqlResult<Node> {
    let location = c.location;
    let aggfilter = transform_condition(s, p, c.agg_filter, ExprKind::Filter, "FILTER")?;
    let func = if let Some(over) = c.over {
        let call = WindowFunc {
            winfnoid: function,
            wintype: result,
            args,
            aggfilter,
            winagg: true,
            location,
            ..WindowFunc::default()
        };
        if !c.agg_order.is_empty() {
            let message = "aggregate ORDER BY is not implemented for window functions";
            return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
        }
        transform_window_call(p, call, *over)?.into()
    } else {
        let call = Aggref {
            aggfnoid: function,
            aggtype: result,
            aggfilter,
            aggkind: AGGKIND_NORMAL,
            aggno: -1,
            aggtransno: -1,
            location,
            ..Aggref::default()
        };
        transform_aggregate_call(s, p, call, args, c.agg_order, false)?.into()
    };
    finish(s, p, JsonConstructorExpr { func: Some(func), location, ..made }, returning)
}

fn missing_constructor() -> SqlError {
    SqlError::internal("an aggregate of JSON lacks its constructor")
}

fn is_binary(returning: &JsonReturning) -> bool {
    returning.format.as_ref().is_some_and(|f| f.format_type == JsonFormatType::JsFormatJsonb)
}

pub(super) fn transform_object_agg(
    s: &mut Session,
    p: &mut ParseState<'_>,
    agg: JsonObjectAgg,
) -> SqlResult<Node> {
    let c = agg.constructor.ok_or_else(missing_constructor)?;
    let pair = agg.arg.ok_or_else(missing_constructor)?;
    let key = recurse(s, p, needed(pair.key)?)?;
    let value = transform_value(s, p, needed_value(pair.value)?, free("JSON_OBJECTAGG()"))?;
    let returning = constructor_output(s, p, c.output.as_deref(), &[&key, &value])?;
    let function = match (is_binary(&returning), agg.absent_on_null, agg.unique) {
        (true, true, true) => F_JSONB_OBJECT_AGG_UNIQUE_STRICT,
        (true, true, false) => F_JSONB_OBJECT_AGG_STRICT,
        (true, false, true) => F_JSONB_OBJECT_AGG_UNIQUE,
        (true, false, false) => F_JSONB_OBJECT_AGG,
        (false, true, true) => F_JSON_OBJECT_AGG_UNIQUE_STRICT,
        (false, true, false) => F_JSON_OBJECT_AGG_STRICT,
        (false, false, true) => F_JSON_OBJECT_AGG_UNIQUE,
        (false, false, false) => F_JSON_OBJECT_AGG,
    };
    let result = if is_binary(&returning) { t::JSONBOID } else { t::JSONOID };
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonObjectagg,
        unique: agg.unique,
        absent_on_null: agg.absent_on_null,
        ..JsonConstructorExpr::default()
    };
    finish_aggregate(s, p, *c, vec![key, value], (function, result), (made, returning))
}

pub(super) fn transform_array_agg(
    s: &mut Session,
    p: &mut ParseState<'_>,
    agg: JsonArrayAgg,
) -> SqlResult<Node> {
    let c = agg.constructor.ok_or_else(missing_constructor)?;
    let arg = transform_value(s, p, needed_value(agg.arg)?, free("JSON_ARRAYAGG()"))?;
    let returning = constructor_output(s, p, c.output.as_deref(), &[&arg])?;
    let function = match (is_binary(&returning), agg.absent_on_null) {
        (true, true) => (F_JSONB_AGG_STRICT, t::JSONBOID),
        (true, false) => (F_JSONB_AGG, t::JSONBOID),
        (false, true) => (F_JSON_AGG_STRICT, t::JSONOID),
        (false, false) => (F_JSON_AGG, t::JSONOID),
    };
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonArrayagg,
        absent_on_null: agg.absent_on_null,
        ..JsonConstructorExpr::default()
    };
    finish_aggregate(s, p, *c, vec![arg], function, (made, returning))
}

fn wrong_type(s: &mut Session, returning: &JsonReturning, function: &str) -> SqlResult<SqlError> {
    let of = format_type_be(s, returning.typid)?;
    let message = format!("cannot use type {of} in RETURNING clause of {function}");
    Ok(SqlError::new(states::DATATYPE_MISMATCH, message))
}

/// What `JSON()` and `JSON_SCALAR()` give: `json` or `jsonb`.
fn json_output(
    s: &mut Session,
    p: &ParseState<'_>,
    output: Option<&JsonOutput>,
    function: &str,
) -> SqlResult<JsonReturning> {
    let Some(output) = output else {
        return Ok(returned(t::JSONOID, JsonFormatType::JsFormatJson));
    };
    let returning = transform_output(s, p, Some(output), false)?;
    if !is_json(returning.typid) {
        let location = output.type_name.as_ref().map_or(-1, |name| name.location);
        let error = wrong_type(s, &returning, function)?.hint("Try returning json or jsonb.");
        return Err(p.called_at(error, location));
    }
    Ok(returning)
}

pub(super) fn transform_parse(
    s: &mut Session,
    p: &mut ParseState<'_>,
    e: JsonParseExpr,
) -> SqlResult<Node> {
    let returning = json_output(s, p, e.output.as_deref(), "JSON()")?;
    let value = needed_value(e.expr)?;
    let arg = if e.unique_keys {
        let format = value.format.ok_or_else(missing_format)?;
        let (arg, of) = transform_parsed(s, p, value.raw_expr, &format)?;
        if of != t::TEXTOID {
            let message = "cannot use non-string types with WITH UNIQUE KEYS clause";
            return Err(p.error(states::DATATYPE_MISMATCH, message, e.location));
        }
        arg
    } else {
        let want = Wanted {
            default_format: JsonFormatType::JsFormatJson,
            target: Some(returning.typid),
            ..free("JSON()")
        };
        transform_value(s, p, value, want)?
    };
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonParse,
        args: vec![arg],
        unique: e.unique_keys,
        location: e.location,
        ..JsonConstructorExpr::default()
    };
    finish(s, p, made, returning)
}

pub(super) fn transform_scalar(
    s: &mut Session,
    p: &mut ParseState<'_>,
    e: JsonScalarExpr,
) -> SqlResult<Node> {
    let mut arg = recurse(s, p, needed(e.expr)?)?;
    let returning = json_output(s, p, e.output.as_deref(), "JSON_SCALAR()")?;
    if expr_type(s, &arg)? == t::UNKNOWNOID {
        arg = coerce_to_specific_type(s, p, arg, t::TEXTOID, "JSON_SCALAR")?;
    }
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonScalar,
        args: vec![arg],
        location: e.location,
        ..JsonConstructorExpr::default()
    };
    finish(s, p, made, returning)
}

pub(super) fn transform_serialize(
    s: &mut Session,
    p: &mut ParseState<'_>,
    e: JsonSerializeExpr,
) -> SqlResult<Node> {
    let want = Wanted { default_format: JsonFormatType::JsFormatJson, ..free("JSON_SERIALIZE()") };
    let arg = transform_value(s, p, needed_value(e.expr)?, want)?;
    let returning = match e.output.as_deref() {
        None => returned(t::TEXTOID, JsonFormatType::JsFormatJson),
        Some(output) => transform_output(s, p, Some(output), true)?,
    };
    let to = returning.typid;
    if to != t::BYTEAOID && type_category(s, to)? != TYPCATEGORY_STRING {
        let error = wrong_type(s, &returning, "JSON_SERIALIZE()")?;
        return Err(error.hint("Try returning a string type or bytea."));
    }
    let made = JsonConstructorExpr {
        type_: JsonConstructorType::JsctorJsonSerialize,
        args: vec![arg],
        location: e.location,
        ..JsonConstructorExpr::default()
    };
    finish(s, p, made, returning)
}
