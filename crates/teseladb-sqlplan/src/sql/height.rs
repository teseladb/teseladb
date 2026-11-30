//! The height of a plan (025 FR-009, research R25).
//!
//! The walks of a plan and of its expressions are recursive, and the node does not grow the stack: what bounds
//! them is the height of what they walk. The analyser bounds the tree of a statement to
//! [`MAX_HEIGHT`] levels, but a plan can be taller than the text it comes from: a `FROM` with thousands of joins,
//! or thousands of CTEs that name one another, nest nothing in the text and stack an operator over another in
//! the plan. The planner measures the plan where it grows that way and refuses one taller than
//! [`MAX_HEIGHT`] with the analyser's error of depth.
//!
//! The height counts the operators of the longest path from the root and, at each one, the tallest of its
//! expressions: that is the stack a walk that goes down the plan and into the expressions of an operator takes.
//! A subquery inside an expression counts with the height of its plan. The measure itself walks with a list of
//! its own instead of the stack, and stops as soon as it passes the limit.

use crate::common::tree_node::{TreeNode, TreeNodeRecursion};
use crate::common::{Result, SqlError};
use crate::expr::{Expr, LogicalPlan};
use teseladb_sqlparse::depth::MAX_HEIGHT;
use teseladb_sqlparse::parser::ParserError;

/// The error of a plan taller than [`MAX_HEIGHT`]: the analyser's error of depth, as a statement too deep to
/// read gets it.
pub fn too_tall() -> SqlError {
    SqlError::SQL(Box::new(ParserError::RecursionLimitExceeded), None)
}

/// Refuses a plan taller than [`MAX_HEIGHT`] levels with the error of depth.
pub fn check_plan_height(plan: &LogicalPlan) -> Result<()> {
    plan_height(plan).map(|_| ())
}

/// The height of a plan: the operators of its longest path and the tallest expression of each. A plan taller than
/// [`MAX_HEIGHT`] is the error of depth, given as soon as the walk passes the limit.
pub fn plan_height(plan: &LogicalPlan) -> Result<usize> {
    let mut tallest = 0;
    let mut pending = vec![(plan, 0_usize)];
    while let Some((node, above)) = pending.pop() {
        let own = 1 + expressions_height(node)?;
        tallest = tallest.max(above + own);
        if tallest > MAX_HEIGHT {
            return Err(too_tall());
        }
        pending.extend(node.inputs().into_iter().map(|input| (input, above + 1)));
    }
    Ok(tallest)
}

/// The tallest of the expressions an operator holds itself, without those of its inputs.
fn expressions_height(node: &LogicalPlan) -> Result<usize> {
    let mut tallest = 0;
    node.apply_expressions(|expr| {
        tallest = tallest.max(expr_height(expr)?);
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(tallest)
}

/// The height of an expression, with the plan of each subquery in it.
pub fn expr_height(expr: &Expr) -> Result<usize> {
    let mut tallest = 0;
    let mut pending = vec![(expr, 1_usize)];
    while let Some((node, level)) = pending.pop() {
        let subquery = match node {
            Expr::ScalarSubquery(subquery) => Some(subquery),
            Expr::Exists(exists) => Some(&exists.subquery),
            Expr::InSubquery(in_subquery) => Some(&in_subquery.subquery),
            Expr::SetComparison(comparison) => Some(&comparison.subquery),
            _ => None,
        };
        let below = match subquery {
            Some(subquery) => plan_height(&subquery.subquery)?,
            None => 0,
        };
        tallest = tallest.max(level + below);
        if tallest > MAX_HEIGHT {
            return Err(too_tall());
        }
        node.apply_children(|child| {
            pending.push((child, level + 1));
            Ok(TreeNodeRecursion::Continue)
        })?;
    }
    Ok(tallest)
}

/// The height of an operator put over a plan whose height is already known, `first_height`, as a join puts the
/// joined so far under one more join: only its own expressions and its other inputs are walked, so a chain of
/// operators is measured once in all and not once for each link.
pub fn stacked_height(first_height: usize, stacked: &LogicalPlan) -> Result<usize> {
    let mut below = first_height;
    for input in stacked.inputs().into_iter().skip(1) {
        below = below.max(plan_height(input)?);
    }
    let height = (1 + below).max(1 + expressions_height(stacked)?);
    if height > MAX_HEIGHT {
        return Err(too_tall());
    }
    Ok(height)
}
