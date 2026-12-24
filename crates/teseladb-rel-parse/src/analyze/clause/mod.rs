//! Translated from parser/parse_clause.c of the reference (see NOTICE): the clauses of a query.

mod conflict;
mod from;
mod group;
mod join;
mod sample;
mod sort;
mod table;
mod window;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Session, SqlResult, states};
use teseladb_rel_nodes::{LimitOption, Node};

use super::coerce::{coerce_to_boolean, coerce_to_specific_type};
use super::expr::transform_expr;
use super::kind::ExprKind;
use super::state::ParseState;
use super::walk::{contain_vars_of_level, locate_var_of_level};

pub use conflict::{Arbiter, transform_arbiter};
pub use from::{set_target_table, transform_from};
pub use group::transform_group;
pub use sort::{
    SortKey, add_to_group_list, add_to_sort_list, assign_ref, column_of_ref, transform_distinct,
    transform_distinct_on, transform_sort,
};
pub use window::transform_windows;

/// The analysis of a condition, which has to be a boolean.
pub fn transform_condition(
    s: &mut Session,
    p: &mut ParseState<'_>,
    clause: Option<Node>,
    kind: ExprKind,
    construct: &str,
) -> SqlResult<Option<Node>> {
    let Some(clause) = clause else { return Ok(None) };
    let qual = transform_expr(s, p, clause, kind)?;
    coerce_to_boolean(s, p, qual, construct).map(Some)
}

/// The analysis of `LIMIT` or `OFFSET`.
pub fn transform_limit(
    s: &mut Session,
    p: &mut ParseState<'_>,
    clause: Option<Node>,
    kind: ExprKind,
    construct: &str,
    option: LimitOption,
) -> SqlResult<Option<Node>> {
    let Some(clause) = clause else { return Ok(None) };
    let is_null = matches!(&clause, Node::A_Const(c) if c.isnull);
    let count = transform_expr(s, p, clause, kind)?;
    let count = coerce_to_specific_type(s, p, count, t::INT8OID, construct)?;
    check_no_columns(p, &count, construct)?;
    if kind == ExprKind::Limit && option == LimitOption::LimitOptionWithTies && is_null {
        let message = "row count cannot be null in FETCH FIRST ... WITH TIES clause";
        return Err(teseladb_rel_core::SqlError::new(
            states::INVALID_ROW_COUNT_IN_LIMIT_CLAUSE,
            message,
        ));
    }
    Ok(Some(count))
}

/// Fails for an expression with columns of the query.
fn check_no_columns(p: &ParseState<'_>, node: &Node, construct: &str) -> SqlResult<()> {
    if !contain_vars_of_level(node, 0) {
        return Ok(());
    }
    let message = format!("argument of {construct} must not contain variables");
    Err(p.error(states::INVALID_COLUMN_REFERENCE, message, locate_var_of_level(node, 0)))
}
