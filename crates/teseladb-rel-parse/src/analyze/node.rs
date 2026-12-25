//! Translated from make_const and transformContainerSubscripts of parser/parse_node.c, and from the `transform` functions
//! of utils/adt/arraysubs.c and utils/adt/jsonbsubs.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_base_type_and_typmod, get_type, get_typsubscript,
};
use teseladb_rel_core::functions::{
    F_ARRAY_SUBSCRIPT_HANDLER, F_BIT_IN, F_JSONB_SUBSCRIPT_HANDLER, F_NUMERIC_IN,
    F_RAW_ARRAY_SUBSCRIPT_HANDLER,
};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    A_Const, A_Indices, CoercionContext, Const, Node, SubscriptingRef, expr_location,
};
use teseladb_rel_types::numutils::parse_i64;

use super::build::int4_const;
use super::coerce::{Coercion, can_coerce_type, coerce_to_target_type, coerce_type};
use super::expr::transform_expr;
use super::state::ParseState;

/// The most subscripts of an array.
const MAX_DIMENSIONS: usize = 6;

/// The constant of a literal. A text has no type yet.
pub fn make_const(s: &mut Session, p: &ParseState<'_>, literal: A_Const) -> SqlResult<Const> {
    let location = literal.location;
    let of = |consttype, constlen, constbyval, value| Const {
        consttype,
        consttypmod: -1,
        constcollid: Oid::INVALID,
        constlen,
        constvalue: value,
        constbyval,
        location,
    };
    if literal.isnull {
        return Ok(of(t::UNKNOWNOID, -2, false, None));
    }
    Ok(match literal.val {
        Node::Integer(value) => of(t::INT4OID, 4, true, Some(value.into())),
        // Also an integer that does not fit in four bytes.
        Node::Float(text) => match parse_i64(&text) {
            Ok(value) => match i32::try_from(value) {
                Ok(value) => of(t::INT4OID, 4, true, Some(value.into())),
                Err(_) => of(t::INT8OID, 8, true, Some(value.into())),
            },
            Err(_) => of(t::NUMERICOID, -1, false, read(s, p, F_NUMERIC_IN, &text, location)?),
        },
        Node::Boolean(value) => of(t::BOOLOID, 1, true, Some(value.into())),
        Node::String(text) => of(t::UNKNOWNOID, -2, false, Some(Datum::from(text.as_str()))),
        Node::BitString(text) => of(t::BITOID, -1, false, read(s, p, F_BIT_IN, &text, location)?),
        _ => return Err(SqlError::internal("unrecognized node type in a constant")),
    })
}

fn read(
    s: &mut Session,
    p: &ParseState<'_>,
    function: Oid,
    text: &str,
    location: i32,
) -> SqlResult<Option<Datum>> {
    let args = [Some(Datum::from(text)), Some(Oid::INVALID.into()), Some((-1).into())];
    s.call(function, Oid::INVALID, &args).map_err(|e| p.called_at(e, location))
}

/// The type whose subscripts are those of a type: that under a domain, and the array of the two vectors of the catalogs.
pub fn container_type(s: &mut Session, oid: Oid, typmod: i32) -> SqlResult<(Oid, i32)> {
    let (oid, typmod) = get_base_type_and_typmod(s, oid, typmod)?;
    Ok(match oid {
        t::INT2VECTOROID => (t::INT2ARRAYOID, typmod),
        t::OIDVECTOROID => (t::OIDARRAYOID, typmod),
        _ => (oid, typmod),
    })
}

/// The expression of a container with subscripts. In an assignment `base` can be missing, the type is already that of the
/// container and the new value comes later.
pub fn container_subscripts(
    s: &mut Session,
    p: &mut ParseState<'_>,
    base: Option<Node>,
    (oid, typmod): (Oid, i32),
    indirection: Vec<A_Indices>,
    assignment: bool,
) -> SqlResult<SubscriptingRef> {
    let (oid, typmod) = if assignment { (oid, typmod) } else { container_type(s, oid, typmod)? };
    let (handler, element) = get_typsubscript(s, oid)?;
    if !handler.is_valid() {
        let message = format!(
            "cannot subscript type {} because it does not support subscripting",
            format_type_be(s, oid)?
        );
        let location = base.as_ref().map_or(-1, expr_location);
        return Err(p.error(states::DATATYPE_MISMATCH, message, location));
    }
    let slice = indirection.iter().any(|i| i.is_slice);
    let mut reference = SubscriptingRef {
        refcontainertype: oid,
        refelemtype: element,
        reftypmod: typmod,
        refexpr: base,
        ..SubscriptingRef::default()
    };
    match handler {
        F_ARRAY_SUBSCRIPT_HANDLER | F_RAW_ARRAY_SUBSCRIPT_HANDLER => {
            array_subscripts(s, p, &mut reference, indirection, slice)?;
        }
        F_JSONB_SUBSCRIPT_HANDLER => json_subscripts(s, p, &mut reference, indirection, slice)?,
        _ => text_subscript(s, p, &mut reference, indirection, slice)?,
    }
    Ok(reference)
}

fn array_subscripts(
    s: &mut Session,
    p: &mut ParseState<'_>,
    reference: &mut SubscriptingRef,
    indirection: Vec<A_Indices>,
    slice: bool,
) -> SqlResult<()> {
    let (mut upper, mut lower) = (Vec::new(), Vec::new());
    for indices in indirection {
        if slice {
            lower.push(match indices.lidx {
                Some(bound) => integer_subscript(s, p, bound)?,
                // `[n]` in a slice is `[1:n]`.
                None if !indices.is_slice => int4_const(1).into(),
                None => Node::Null,
            });
        }
        upper.push(match indices.uidx {
            Some(bound) => integer_subscript(s, p, bound)?,
            None => Node::Null,
        });
    }
    if upper.len() > MAX_DIMENSIONS {
        let message = format!(
            "number of array dimensions ({}) exceeds the maximum allowed ({MAX_DIMENSIONS})",
            upper.len()
        );
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
    }
    reference.refupperindexpr = upper;
    reference.reflowerindexpr = lower;
    reference.refrestype = if slice { reference.refcontainertype } else { reference.refelemtype };
    Ok(())
}

fn integer_subscript(s: &mut Session, p: &mut ParseState<'_>, bound: Node) -> SqlResult<Node> {
    let written = expr_location(&bound);
    let kind = p.top.expr_kind;
    let bound = transform_expr(s, p, bound, kind)?;
    let from = expr_type(s, &bound)?;
    let how = Coercion::unwritten(CoercionContext::CoercionAssignment, -1);
    coerce_to_target_type(s, p, bound, from, t::INT4OID, how)?.ok_or_else(|| {
        p.error(states::DATATYPE_MISMATCH, "array subscript must have type integer", written)
    })
}

fn json_subscripts(
    s: &mut Session,
    p: &mut ParseState<'_>,
    reference: &mut SubscriptingRef,
    indirection: Vec<A_Indices>,
    slice: bool,
) -> SqlResult<()> {
    let mut upper = Vec::new();
    for indices in indirection {
        let bound = match indices.uidx {
            Some(bound) if !slice => bound,
            other => {
                let location = other.or(indices.lidx).as_ref().map_or(-1, expr_location);
                let message = "jsonb subscript does not support slices";
                return Err(p.error(states::DATATYPE_MISMATCH, message, location));
            }
        };
        let kind = p.top.expr_kind;
        let bound = transform_expr(s, p, bound, kind)?;
        let from = expr_type(s, &bound)?;
        let to = json_subscript_type(s, p, from, expr_location(&bound))?;
        let how = Coercion::unwritten(CoercionContext::CoercionImplicit, -1);
        upper.push(coerce_type(s, p, bound, from, to, how)?);
    }
    reference.refupperindexpr = upper;
    reference.refrestype = t::JSONBOID;
    reference.reftypmod = -1;
    Ok(())
}

/// A number is a place of an array and a text the name of a field: what can be both is an error.
fn json_subscript_type(
    s: &mut Session,
    p: &ParseState<'_>,
    from: Oid,
    location: i32,
) -> SqlResult<Oid> {
    if from == t::UNKNOWNOID {
        return Ok(t::TEXTOID);
    }
    let context = CoercionContext::CoercionImplicit;
    let number = can_coerce_type(s, from, t::INT4OID, context)?;
    let text = can_coerce_type(s, from, t::TEXTOID, context)?;
    let hint = match (number, text) {
        (true, false) => return Ok(t::INT4OID),
        (false, true) => return Ok(t::TEXTOID),
        (true, true) => "jsonb subscript must be coercible to only one type, integer or text.",
        (false, false) => "jsonb subscript must be coercible to either integer or text.",
    };
    let message = format!("subscript type {} is not supported", format_type_be(s, from)?);
    Err(p.error(states::DATATYPE_MISMATCH, message, location).hint(hint))
}

/// A type of an extension that is read by the name of a field gives and takes texts.
fn text_subscript(
    s: &mut Session,
    p: &mut ParseState<'_>,
    reference: &mut SubscriptingRef,
    indirection: Vec<A_Indices>,
    slice: bool,
) -> SqlResult<()> {
    let name = get_type(s, reference.refcontainertype)?.typname;
    let written = |i: &A_Indices| i.uidx.as_ref().or(i.lidx.as_ref()).map_or(-1, expr_location);
    let location = indirection.iter().map(written).find(|l| *l >= 0).unwrap_or(-1);
    let mut all = indirection.into_iter();
    let (Some(A_Indices { uidx: Some(bound), .. }), None, false) = (all.next(), all.next(), slice)
    else {
        // The reference finds no position in a list of subscripts.
        let message = format!("{name} allows only one subscript");
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
    };
    let kind = p.top.expr_kind;
    let bound = transform_expr(s, p, bound, kind)?;
    let from = expr_type(s, &bound)?;
    let how = Coercion::unwritten(CoercionContext::CoercionAssignment, -1);
    let bound = coerce_to_target_type(s, p, bound, from, t::TEXTOID, how)?.ok_or_else(|| {
        let message = format!("{name} subscript must have type text");
        p.error(states::DATATYPE_MISMATCH, message, location)
    })?;
    reference.refupperindexpr = vec![bound];
    reference.refrestype = t::TEXTOID;
    reference.reftypmod = -1;
    Ok(())
}
