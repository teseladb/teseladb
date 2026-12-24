//! Translated from the functions of `CASE`, `ARRAY`, `ROW`, `COALESCE`, `GREATEST` and `LEAST` of parser/parse_expr.c of
//! the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{format_type_be, get_array_type, get_element_type};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    A_ArrayExpr, A_Const, A_Expr, ArrayExpr, CaseExpr, CaseTestExpr, CaseWhen, CoalesceExpr,
    CoercionContext, CoercionForm, MinMaxExpr, MinMaxOp, Node, RowExpr, expr_location,
};

use super::{cannot_cast, needed, part, parts, recurse, refuse_sets};
use crate::analyze::coerce::{
    Coercion, coerce_to_boolean, coerce_to_common_type, coerce_to_target_type, select_common_type,
};
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::state::{MAX_TARGETS, ParseState};
use crate::analyze::target_list::transform_expression_list;

pub(super) fn transform_case(
    s: &mut Session,
    p: &mut ParseState<'_>,
    c: CaseExpr,
) -> SqlResult<Node> {
    let before = p.top.last_set;
    let mut arg = c.arg.map(|arg| recurse(s, p, arg)).transpose()?;
    // The value compared is evaluated once: the comparisons have something in its place.
    let mut placeholder = None;
    if let Some(value) = arg.take() {
        let mut value = match expr_type(s, &value)? {
            t::UNKNOWNOID => coerce_to_common_type(s, p, value, t::TEXTOID, "CASE")?,
            _ => value,
        };
        // The collation is needed now.
        assign_expr_collations(s, p, &mut value)?;
        let is = describe(s, &value)?;
        let test = CaseTestExpr { type_id: is.oid, type_mod: is.modifier, collation: is.collation };
        placeholder = Some(test);
        arg = Some(value);
    }
    let mut whens = Vec::with_capacity(c.args.len());
    // The value of `ELSE` goes first, for the errors and the choice of the type.
    let mut results = vec![Node::Null];
    for when in c.args {
        let Node::CaseWhen(when) = when else { return needed(None) };
        let condition = match &placeholder {
            None => needed(when.expr)?,
            Some(test) => A_Expr {
                name: vec![Node::string("=")],
                lexpr: Some(test.clone().into()),
                rexpr: when.expr,
                location: when.location,
                ..A_Expr::default()
            }
            .into(),
        };
        let condition = recurse(s, p, condition)?;
        let condition = coerce_to_boolean(s, p, condition, "CASE/WHEN")?;
        results.push(part(s, p, when.result)?);
        whens.push((condition, when.location));
    }
    let null = || A_Const { isnull: true, location: -1, ..A_Const::default() }.into();
    results[0] = recurse(s, p, c.defresult.unwrap_or_else(null))?;
    let (casetype, _) = select_common_type(s, p, &results, "CASE")?;
    let mut results = results.into_iter();
    let otherwise = needed(results.next())?;
    let defresult = Some(coerce_to_common_type(s, p, otherwise, casetype, "CASE/ELSE")?);
    let mut args = Vec::with_capacity(whens.len());
    for ((condition, location), result) in whens.into_iter().zip(results) {
        let result = Some(coerce_to_common_type(s, p, result, casetype, "CASE/WHEN")?);
        args.push(CaseWhen { expr: Some(condition), result, location }.into());
    }
    refuse_sets(p, before, "CASE")?;
    let casecollid = Oid::INVALID;
    Ok(CaseExpr { casetype, casecollid, arg, args, defresult, location: c.location }.into())
}

/// Converts some values to the type they have in common.
fn unify(
    s: &mut Session,
    p: &mut ParseState<'_>,
    list: Vec<Node>,
    construct: &str,
) -> SqlResult<(Oid, Vec<Node>)> {
    let values = parts(s, p, list)?;
    let (common, _) = select_common_type(s, p, &values, construct)?;
    let mut converted = Vec::with_capacity(values.len());
    for value in values {
        converted.push(coerce_to_common_type(s, p, value, common, construct)?);
    }
    Ok((common, converted))
}

pub(super) fn transform_coalesce(
    s: &mut Session,
    p: &mut ParseState<'_>,
    c: CoalesceExpr,
) -> SqlResult<Node> {
    let before = p.top.last_set;
    let (coalescetype, args) = unify(s, p, c.args, "COALESCE")?;
    refuse_sets(p, before, "COALESCE")?;
    Ok(CoalesceExpr { coalescetype, args, ..CoalesceExpr { args: Vec::new(), ..c } }.into())
}

pub(super) fn transform_min_max(
    s: &mut Session,
    p: &mut ParseState<'_>,
    m: MinMaxExpr,
) -> SqlResult<Node> {
    let name = if m.op == MinMaxOp::IsGreatest { "GREATEST" } else { "LEAST" };
    let (minmaxtype, args) = unify(s, p, m.args, name)?;
    let (op, location) = (m.op, m.location);
    Ok(MinMaxExpr { minmaxtype, op, args, location, ..MinMaxExpr::default() }.into())
}

/// An array of its elements. `wanted` is the type it is written as, that of its elements and the modifier.
pub(super) fn transform_array(
    s: &mut Session,
    p: &mut ParseState<'_>,
    a: A_ArrayExpr,
    wanted: Option<(Oid, Oid, i32)>,
) -> SqlResult<ArrayExpr> {
    s.check_stack()?;
    let mut multidims = false;
    let mut elements = Vec::with_capacity(a.elements.len());
    for element in a.elements {
        elements.push(match element {
            // One inside another is of the same type.
            Node::A_ArrayExpr(inner) => {
                multidims = true;
                transform_array(s, p, *inner, wanted)?.into()
            }
            element => {
                let element = recurse(s, p, element)?;
                if !multidims {
                    let of = expr_type(s, &element)?;
                    multidims = !matches!(of, t::INT2VECTOROID | t::OIDVECTOROID)
                        && get_element_type(s, of)?.is_valid();
                }
                element
            }
        });
    }
    let (array_typeid, element_typeid, to, typmod) = match wanted {
        Some((array, element, typmod)) => {
            (array, element, if multidims { array } else { element }, Some(typmod))
        }
        None => {
            if elements.is_empty() {
                let message = "cannot determine type of empty array";
                let error = p.error(states::INDETERMINATE_DATATYPE, message, a.location);
                return Err(error
                    .hint("Explicitly cast to the desired type, for example ARRAY[]::integer[]."));
            }
            let (common, _) = select_common_type(s, p, &elements, "ARRAY")?;
            let (other, what) = match multidims {
                true => (get_element_type(s, common)?, "element"),
                false => (get_array_type(s, common)?, "array"),
            };
            if !other.is_valid() {
                let of = format_type_be(s, common)?;
                let message = format!("could not find {what} type for data type {of}");
                return Err(p.error(states::UNDEFINED_OBJECT, message, a.location));
            }
            let (array, element) = if multidims { (common, other) } else { (other, common) };
            (array, element, common, None)
        }
    };
    let mut converted = Vec::with_capacity(elements.len());
    for element in elements {
        let Some(typmod) = typmod else {
            converted.push(coerce_to_common_type(s, p, element, to, "ARRAY")?);
            continue;
        };
        let from = expr_type(s, &element)?;
        let location = expr_location(&element);
        let how = Coercion {
            typmod,
            context: CoercionContext::CoercionExplicit,
            form: CoercionForm::CoerceExplicitCast,
            location: -1,
        };
        match coerce_to_target_type(s, p, element, from, to, how)? {
            Some(element) => converted.push(element),
            None => return Err(cannot_cast(s, p, from, to, location)?),
        }
    }
    Ok(ArrayExpr {
        array_typeid,
        element_typeid,
        elements: converted,
        multidims,
        list_start: a.list_start,
        list_end: a.list_end,
        location: a.location,
        ..ArrayExpr::default()
    })
}

/// A row. `allow_default` leaves `DEFAULT` as it is, for the assignment to several columns.
pub(super) fn transform_row(
    s: &mut Session,
    p: &mut ParseState<'_>,
    row: RowExpr,
    allow_default: bool,
) -> SqlResult<RowExpr> {
    let kind = p.top.expr_kind;
    let args = transform_expression_list(s, p, row.args, kind, allow_default)?;
    if args.len() > MAX_TARGETS {
        let message = format!("ROW expressions can have at most {MAX_TARGETS} entries");
        return Err(p.error(states::TOO_MANY_COLUMNS, message, row.location));
    }
    Ok(RowExpr {
        row_typeid: t::RECORDOID,
        row_format: CoercionForm::CoerceImplicitCast,
        colnames: (1..=args.len()).map(|n| Node::String(format!("f{n}"))).collect(),
        args,
        location: row.location,
    })
}
