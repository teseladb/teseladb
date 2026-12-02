//! The orders the aggregates of one aggregation need: one ordering of its input has to serve every aggregate whose
//! result depends on its order, read forwards or backwards, or the statement is refused as the original refuses it
//! (its `get_finer_aggregate_exprs_requirement`, the pass over hard requirements).
//!
//! The node's aggregates order their own rows, so it could run conflicting orders; it refuses them so that a
//! statement gives what the original gives. The input of an aggregation has no known order in the node, so no
//! ordering is ever satisfied beforehand and the requirement kept is the first one met, as in the original over an
//! unordered input.

use std::rc::Rc;

use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::ReversedUDAF;
use teseladb_sqlplan::not_impl_err;

use crate::physical_expr::aggregate::AggregateFunctionExpr;
use crate::physical_expr::{LexOrdering, PhysicalExpr, physical_exprs_contains};

/// Refuses `aggregates` when the orders of those that need theirs have no common ordering. `group_by` holds the
/// keys of a plain grouping (an order by a key is no order inside a group), `None` for grouping sets.
pub(super) fn refuse_conflicting_orders(
    aggregates: &[Rc<AggregateFunctionExpr>],
    group_by: Option<&[Rc<dyn PhysicalExpr>]>,
) -> Result<()> {
    let mut requirement: Option<LexOrdering> = None;
    for aggregate in aggregates {
        if !aggregate.fun().order_sensitivity().hard_requires() {
            continue;
        }
        let Some(forward) = needed_order(aggregate, group_by, false) else {
            continue;
        };
        let forward_finer = finer(requirement.as_ref(), &forward);
        if forward_finer == Some(false) {
            continue;
        }
        let reverse = match aggregate.fun().reverse_udf() {
            ReversedUDAF::NotSupported => continue,
            ReversedUDAF::Identical => Some(forward.clone()),
            ReversedUDAF::Reversed(_) => needed_order(aggregate, group_by, true),
        };
        let Some(reverse) = reverse else {
            continue;
        };
        match finer(requirement.as_ref(), &reverse) {
            Some(false) => {}
            Some(true) => requirement = Some(forward),
            None if forward_finer.is_some() => requirement = Some(forward),
            None => {
                return not_impl_err!(
                    "Conflicting ordering requirements in aggregate functions is not supported"
                );
            }
        }
    }
    Ok(())
}

/// The order `aggregate` needs, read backwards when `reversed`, without the group keys; `None` when nothing is left.
fn needed_order(
    aggregate: &AggregateFunctionExpr,
    group_by: Option<&[Rc<dyn PhysicalExpr>]>,
    reversed: bool,
) -> Option<LexOrdering> {
    LexOrdering::new(
        aggregate
            .order_bys()
            .iter()
            .filter(|sort| group_by.is_none_or(|keys| !physical_exprs_contains(keys, &sort.expr)))
            .map(|sort| if reversed { sort.reverse() } else { sort.clone() }),
    )
}

/// Whether `candidate` is finer than `current` (`Some(true)` also without a current one), coarser or equal
/// (`Some(false)`), or neither (`None`).
fn finer(current: Option<&LexOrdering>, candidate: &LexOrdering) -> Option<bool> {
    match current {
        Some(ordering) => candidate.partial_cmp(ordering).map(|order| order.is_gt()),
        None => Some(true),
    }
}
