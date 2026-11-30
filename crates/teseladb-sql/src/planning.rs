//! What a thread that plans SQL is given once, when its shard starts (025 FR-009).
//!
//! The rules of the plan fold constants and test whether a predicate lets nulls through by evaluating
//! expressions. The plan's crate is below the execution's, so the thread gives it the execution's
//! `create_physical_expr`.

use teseladb_sqlplan::optimizer::evaluator::set_physical_expr_creator;

/// Gives the rules of this thread the physical expressions of the execution.
pub fn prepare_thread() {
    set_physical_expr_creator(Some(teseladb_sqlexec::physical_expr::create_physical_expr));
}
