//! Translated from parser/parse_agg.c of the reference (see NOTICE): the aggregates, `GROUPING` and the window functions.

mod check;
mod level;
mod sets;
mod substitute;
mod support;

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::ids::pg_aggregate as agg;
use teseladb_rel_core::{Session, SqlResult, states};
use teseladb_rel_nodes::typing::{expr_type, need};
use teseladb_rel_nodes::{
    Aggref, GroupingFunc, Node, SortGroupClause, TargetEntry, WindowDef, WindowFunc, expr_location,
};

use super::clause::{SortKey, add_to_sort_list, column_of_ref, transform_distinct, transform_sort};
use super::expr::{needed, transform_expr};
use super::kind::ExprKind;
use super::state::ParseState;
use super::walk::{contain_window_functions, locate_window_function};

pub use check::check_aggregates;
pub use sets::expand_grouping_sets;
pub use support::{
    agg_args_support_sendreceive, build_aggregate_deserialfn_expr, build_aggregate_finalfn_expr,
    build_aggregate_serialfn_expr, build_aggregate_transfn_expr, get_aggregate_argtypes,
    resolve_aggregate_transtype,
};

/// The most arguments of `GROUPING`: they are the bits of an `int4`.
const MAX_GROUPING_ARGUMENTS: usize = 31;

/// Whether an aggregate has direct arguments and an order of its own.
fn is_ordered_set(kind: u8) -> bool {
    matches!(kind, agg::AGGKIND_ORDERED_SET | agg::AGGKIND_HYPOTHETICAL)
}

fn argument(expr: Node, n: usize) -> TargetEntry {
    let resno = i16::try_from(n + 1).unwrap_or(i16::MAX);
    TargetEntry { expr: Some(expr), resno, ..TargetEntry::default() }
}

fn nodes<T: Into<Node>>(list: Vec<T>) -> Vec<Node> {
    list.into_iter().map(Into::into).collect()
}

/// Ends the analysis of an aggregate: its arguments, their order and the query it is of.
pub(super) fn transform_aggregate_call(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut made: Aggref,
    mut args: Vec<Node>,
    order: Vec<Node>,
    distinct: bool,
) -> SqlResult<Aggref> {
    let mut sort: Vec<SortGroupClause> = Vec::new();
    let mut unique = Vec::new();
    let mut list: Vec<TargetEntry> = Vec::new();
    if is_ordered_set(made.aggkind) {
        let aggregated = args.split_off(args.len() - order.len());
        made.aggdirectargs = args;
        for ((n, arg), by) in aggregated.into_iter().enumerate().zip(&order) {
            let Node::SortBy(by) = by else { return needed(None).map(|_| made) };
            list.push(argument(arg, n));
            add_to_sort_list(s, p, &mut list, n, &mut sort, &SortKey::of(by))?;
        }
    } else {
        list = args.into_iter().enumerate().map(|(n, arg)| argument(arg, n)).collect();
        // What it is ordered by goes after its arguments.
        let next = std::mem::replace(&mut p.top.next_resno, list.len() as i32 + 1);
        sort = transform_sort(s, p, order, &mut list, ExprKind::OrderBy, true)?;
        if distinct {
            unique = transform_distinct(s, p, &mut list, &sort, true)?;
            if let Some(clause) = unique.iter().find(|c| !c.sortop.is_valid()) {
                let expr = need(column_of_ref(&list, clause.tle_sort_group_ref)?.expr.as_ref())?;
                let of = expr_type(s, expr)?;
                let message = format!(
                    "could not identify an ordering operator for type {}",
                    format_type_be(s, of)?
                );
                let error = p.error(states::UNDEFINED_FUNCTION, message, expr_location(expr));
                return Err(
                    error.detail("Aggregates with DISTINCT must be able to sort their inputs.")
                );
            }
        }
        p.top.next_resno = next;
    }
    for arg in &made.aggdirectargs {
        made.aggargtypes.push(Node::OidItem(expr_type(s, arg)?));
    }
    for column in list.iter().filter(|c| !c.resjunk) {
        made.aggargtypes.push(Node::OidItem(expr_type(s, need(column.expr.as_ref())?)?));
    }
    made.args = nodes(list);
    made.aggorder = nodes(sort);
    made.aggdistinct = nodes(unique);
    made.agglevelsup = level::check_levels(
        p,
        level::Parts {
            direct: &made.aggdirectargs,
            args: &made.args,
            filter: made.aggfilter.as_ref(),
            location: made.location,
            aggregate: true,
        },
    )?;
    Ok(made)
}

/// The analysis of `GROUPING`.
pub(super) fn transform_grouping_func(
    s: &mut Session,
    p: &mut ParseState<'_>,
    call: GroupingFunc,
) -> SqlResult<Node> {
    let location = call.location;
    if call.args.len() > MAX_GROUPING_ARGUMENTS {
        let message = "GROUPING must have fewer than 32 arguments";
        return Err(p.error(states::TOO_MANY_ARGUMENTS, message, location));
    }
    let kind = p.top.expr_kind;
    let mut args = Vec::with_capacity(call.args.len());
    for arg in call.args {
        args.push(transform_expr(s, p, arg, kind)?);
    }
    let parts = level::Parts { direct: &[], args: &args, filter: None, location, aggregate: false };
    let agglevelsup = level::check_levels(p, parts)?;
    Ok(GroupingFunc { args, agglevelsup, location, ..GroupingFunc::default() }.into())
}

/// Whether a window function can be in a place, and how the messages call it.
fn window_place(kind: ExprKind) -> Option<&'static str> {
    match kind {
        ExprKind::None
        | ExprKind::Other
        | ExprKind::SelectTarget
        | ExprKind::OrderBy
        | ExprKind::DistinctOn => None,
        ExprKind::WindowPartition
        | ExprKind::WindowOrder
        | ExprKind::WindowFrameRange
        | ExprKind::WindowFrameRows
        | ExprKind::WindowFrameGroups => Some("window definitions"),
        kind => Some(kind.place()),
    }
}

/// Ends the analysis of a window function: the window it is over.
pub(super) fn transform_window_call(
    p: &mut ParseState<'_>,
    mut made: WindowFunc,
    over: WindowDef,
) -> SqlResult<WindowFunc> {
    if p.top.has_windows && contain_window_functions(&made.args) {
        let message = "window function calls cannot be nested";
        let location = locate_window_function(&made.args);
        return Err(p.error(states::WINDOWING_ERROR, message, location));
    }
    if let Some(place) = window_place(p.top.expr_kind) {
        let message = format!("window functions are not allowed in {place}");
        return Err(p.error(states::WINDOWING_ERROR, message, made.location));
    }
    let windows = &mut p.top.windows;
    let place = if let Some(name) = &over.name {
        let found = windows.iter().position(|w| w.name.as_deref() == Some(name));
        found.ok_or_else(|| {
            let message = format!("window \"{name}\" does not exist");
            p.error(states::UNDEFINED_OBJECT, message, over.location)
        })?
    } else {
        // One written twice is one.
        let same = |w: &WindowDef| {
            w.refname == over.refname
                && w.partition_clause == over.partition_clause
                && w.order_clause == over.order_clause
                && w.frame_options == over.frame_options
                && w.start_offset == over.start_offset
                && w.end_offset == over.end_offset
        };
        windows.iter().position(same).unwrap_or_else(|| {
            windows.push(over);
            windows.len() - 1
        })
    };
    made.winref = place as u32 + 1;
    p.top.has_windows = true;
    Ok(made)
}
