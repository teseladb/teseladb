//! Translated from the functions of WINDOW of parser/parse_clause.c of the reference (see NOTICE).

use teseladb_rel_catalog::forms::{Form, PgAmproc};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_ordering_op_properties};
use teseladb_rel_core::ids::{pg_amproc, pg_type as t};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type, need};
use teseladb_rel_nodes::{
    CoercionContext, FRAMEOPTION_END_OFFSET, FRAMEOPTION_GROUPS, FRAMEOPTION_RANGE,
    FRAMEOPTION_ROWS, FRAMEOPTION_START_OFFSET, Node, TargetEntry, WindowClause, WindowDef,
    expr_location,
};

use super::check_no_columns;
use super::group::transform_group;
use super::sort::{column_of_ref, transform_sort};
use crate::analyze::coerce::{can_coerce_type, coerce_to_specific_type};
use crate::analyze::expr::transform_expr;
use crate::analyze::kind::ExprKind;
use crate::analyze::state::ParseState;
use crate::grammar::prelude::FRAMEOPTION_DEFAULTS;

/// The function of a class of the B-tree that says whether a value is within a distance of another.
const IN_RANGE: i16 = 3;

fn has_offset(options: i32) -> bool {
    options & (FRAMEOPTION_START_OFFSET | FRAMEOPTION_END_OFFSET) != 0
}

/// The analysis of the windows of a query. Their columns go to its row.
pub fn transform_windows(
    s: &mut Session,
    p: &mut ParseState<'_>,
    windows: Vec<WindowDef>,
    list: &mut Vec<TargetEntry>,
) -> SqlResult<Vec<WindowClause>> {
    let mut result: Vec<WindowClause> = Vec::with_capacity(windows.len());
    for (window, winref) in windows.into_iter().zip(1..) {
        let made = transform_window(s, p, window, list, &result)?;
        result.push(WindowClause { winref, ..made });
    }
    Ok(result)
}

fn transform_window(
    s: &mut Session,
    p: &mut ParseState<'_>,
    window: WindowDef,
    list: &mut Vec<TargetEntry>,
    known: &[WindowClause],
) -> SqlResult<WindowClause> {
    let location = window.location;
    let wrong =
        |p: &ParseState<'_>, message: String| p.error(states::WINDOWING_ERROR, message, location);
    let named = |name: &str| known.iter().find(|w| w.name.as_deref() == Some(name));
    if let Some(name) = &window.name
        && named(name).is_some()
    {
        return Err(wrong(p, format!("window \"{name}\" is already defined")));
    }
    let copied = window.refname.as_deref().unwrap_or_default();
    let from = match window.refname.as_deref().map(named) {
        Some(None) => {
            let message = format!("window \"{copied}\" does not exist");
            return Err(p.error(states::UNDEFINED_OBJECT, message, location));
        }
        from => from.flatten(),
    };
    let order = transform_sort(s, p, window.order_clause, list, ExprKind::WindowOrder, true)?;
    let partition = window.partition_clause;
    let kind = ExprKind::WindowPartition;
    let (partition, _) = transform_group(s, p, partition, list, &order, kind, true)?;
    let options = window.frame_options;
    let mut made = WindowClause {
        partition_clause: partition.into_iter().map(Node::from).collect(),
        order_clause: order.into_iter().map(Node::from).collect(),
        frame_options: options,
        ..WindowClause::default()
    };
    if let Some(from) = from {
        if !made.partition_clause.is_empty() {
            let message = format!("cannot override PARTITION BY clause of window \"{copied}\"");
            return Err(wrong(p, message));
        }
        made.partition_clause.clone_from(&from.partition_clause);
        if !made.order_clause.is_empty() && !from.order_clause.is_empty() {
            let message = format!("cannot override ORDER BY clause of window \"{copied}\"");
            return Err(wrong(p, message));
        }
        let has_order = !made.order_clause.is_empty();
        if !has_order {
            made.order_clause.clone_from(&from.order_clause);
            made.copied_order = true;
        }
        if from.frame_options != FRAMEOPTION_DEFAULTS {
            let message = format!("cannot copy window \"{copied}\" because it has a frame clause");
            let error = wrong(p, message);
            // An `OVER` with only the name of the window can be written without parentheses.
            let is_alone = window.name.is_none() && !has_order && options == FRAMEOPTION_DEFAULTS;
            return Err(match is_alone {
                true => error.hint("Omit the parentheses in this OVER clause."),
                false => error,
            });
        }
    }
    let mut order = (Oid::INVALID, Oid::INVALID);
    if options & FRAMEOPTION_RANGE != 0 && has_offset(options) {
        let [Node::SortGroupClause(by)] = made.order_clause.as_slice() else {
            let message =
                "RANGE with offset PRECEDING/FOLLOWING requires exactly one ORDER BY column";
            return Err(wrong(p, message.to_owned()));
        };
        let key = need(column_of_ref(list, by.tle_sort_group_ref)?.expr.as_ref())?;
        let (family, of, _) = get_ordering_op_properties(s, by.sortop)?.ok_or_else(|| {
            let message = format!("operator {} is not a valid ordering operator", by.sortop);
            SqlError::internal(message)
        })?;
        order = (family, of);
        made.in_range_coll = describe(s, key)?.collation;
        made.in_range_asc = !by.reverse_sort;
        made.in_range_nulls_first = by.nulls_first;
    }
    if options & FRAMEOPTION_GROUPS != 0 && made.order_clause.is_empty() {
        return Err(wrong(p, "GROUPS mode requires an ORDER BY clause".to_owned()));
    }
    (made.start_offset, made.start_in_range_func) =
        transform_offset(s, p, options, order, window.start_offset)?;
    (made.end_offset, made.end_in_range_func) =
        transform_offset(s, p, options, order, window.end_offset)?;
    made.name = window.name;
    made.refname = window.refname;
    Ok(made)
}

/// The analysis of the distance to an end of the frame, with the function that says whether a value is within it.
fn transform_offset(
    s: &mut Session,
    p: &mut ParseState<'_>,
    options: i32,
    order: (Oid, Oid),
    clause: Option<Node>,
) -> SqlResult<(Option<Node>, Oid)> {
    let Some(clause) = clause else { return Ok((None, Oid::INVALID)) };
    let (kind, construct) = if options & FRAMEOPTION_ROWS != 0 {
        (ExprKind::WindowFrameRows, "ROWS")
    } else if options & FRAMEOPTION_RANGE != 0 {
        (ExprKind::WindowFrameRange, "RANGE")
    } else {
        (ExprKind::WindowFrameGroups, "GROUPS")
    };
    let node = transform_expr(s, p, clause, kind)?;
    let (to, function) = match kind {
        ExprKind::WindowFrameRange => in_range_function(s, p, order, &node)?,
        _ => (t::INT8OID, Oid::INVALID),
    };
    let node = coerce_to_specific_type(s, p, node, to, construct)?;
    check_no_columns(p, &node, construct)?;
    Ok((Some(node), function))
}

/// The function that says whether a value of the order is within a distance, with the type it takes the distance in.
fn in_range_function(
    s: &mut Session,
    p: &ParseState<'_>,
    (family, of): (Oid, Oid),
    node: &Node,
) -> SqlResult<(Oid, Oid)> {
    let given = expr_type(s, node)?;
    let preferred = if given == t::UNKNOWNOID { of } else { given };
    let filter = [
        (pg_amproc::AMPROCFAMILY, family.into()),
        (pg_amproc::AMPROCLEFTTYPE, of.into()),
        (pg_amproc::AMPROCNUM, IN_RANGE.into()),
    ];
    let rows = s.catalog().known(s, pg_amproc::ACCESS_METHOD_PROCEDURE_RELATION_ID, &filter)?;
    let (mut matches, mut selected) = (0, (Oid::INVALID, Oid::INVALID));
    for row in rows.iter() {
        let form = PgAmproc::of(row)?;
        if !can_coerce_type(s, given, form.amprocrighttype, CoercionContext::CoercionImplicit)? {
            continue;
        }
        matches += 1;
        // The type it has is better than those it can be converted to.
        if selected.0 != preferred {
            selected = (form.amprocrighttype, form.amproc);
        }
    }
    if matches == 1 || (matches > 1 && selected.0 == preferred) {
        return Ok(selected);
    }
    let column = format_type_be(s, of)?;
    let offset = format_type_be(s, given)?;
    let start = "RANGE with offset PRECEDING/FOLLOWING";
    let refused =
        |message: String| p.error(states::FEATURE_NOT_SUPPORTED, message, expr_location(node));
    Err(if rows.is_empty() {
        refused(format!("{start} is not supported for column type {column}"))
    } else if matches == 0 {
        let message =
            format!("{start} is not supported for column type {column} and offset type {offset}");
        refused(message).hint("Cast the offset value to an appropriate type.")
    } else {
        let message = format!(
            "{start} has multiple interpretations for column type {column} and offset type {offset}"
        );
        refused(message).hint("Cast the offset value to the exact intended type.")
    })
}
