//! How the rules evaluate an expression whose value they need while they plan (025 FR-009): a constant they fold,
//! or a predicate they evaluate with some columns made null to know whether it lets a null through.
//!
//! The original makes a physical expression and runs it on a batch of one row. The physical expressions live in
//! the crate of the execution, which is above this one, so the node gives the function that makes them, once in
//! each thread that plans, with [`set_physical_expr_creator`]. A thread that has none folds nothing: the rules
//! keep the expression as it is, which is what they do with any expression they cannot evaluate.

use std::cell::Cell;
use std::rc::Rc;

#[cfg(not(test))]
use crate::common::error::_not_impl_err as not_impl_err;
use crate::common::{DFSchema, Result};
use crate::expr::Expr;
use crate::expr::execution_props::ExecutionProps;
use crate::expr::physical_planning_context::PhysicalPlanningContext;
use crate::physical_common::physical_expr::PhysicalExpr;

/// Makes the physical expression of a logical one against a schema: the `create_physical_expr` of the execution.
pub type CreatePhysicalExpr =
    fn(&Expr, &DFSchema, &ExecutionProps, &PhysicalPlanningContext) -> Result<Rc<dyn PhysicalExpr>>;

thread_local! {
    static CREATOR: Cell<Option<CreatePhysicalExpr>> = const { Cell::new(None) };
}

/// Gives the rules of this thread the function that makes physical expressions, and returns the one it had.
pub fn set_physical_expr_creator(
    creator: Option<CreatePhysicalExpr>,
) -> Option<CreatePhysicalExpr> {
    CREATOR.with(|cell| cell.replace(creator))
}

/// Whether this thread can evaluate expressions: it was given the function that makes physical expressions. The
/// tests of this crate always can, with scalar values.
pub fn can_evaluate() -> bool {
    cfg!(test) || CREATOR.with(|cell| cell.get().is_some())
}

/// The physical expression of `expr`, made with the function this thread was given.
pub fn create_physical_expr(
    expr: &Expr,
    schema: &DFSchema,
    props: &ExecutionProps,
    context: &PhysicalPlanningContext,
) -> Result<Rc<dyn PhysicalExpr>> {
    match CREATOR.with(Cell::get) {
        Some(create) => create(expr, schema, props, context),
        // The tests of this crate evaluate with scalar values, as the execution is above it.
        #[cfg(test)]
        None => crate::optimizer::test::evaluator::create(expr, schema, props, context),
        #[cfg(not(test))]
        None => not_impl_err!("this thread has no physical expressions to evaluate {expr}"),
    }
}
