//! The hold (026 FR-056, FR-078): the input of an operator whose expressions call a function with a limit of rows a
//! statement, such as `embed()` with a provider's model over a column. It keeps the rows of its input until it has
//! them all and then gives them as they came; past the limit it fails the statement before the operator above it
//! evaluates any row, so no text of a refused statement leaves the cluster.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::expr::RowsPerStatement;

use crate::budget::Budget;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::expressions::Literal;
use crate::physical_expr::{PhysicalExpr, ScalarFunctionExpr};

const INPUT: InputId = InputId(0);

/// The smallest limit of rows a statement of the functions `exprs` call, `None` without any.
///
/// # Errors
///
/// What a function fails with when asked for its limit (a model the node does not have).
pub fn rows_per_statement<'a>(
    exprs: impl IntoIterator<Item = &'a Rc<dyn PhysicalExpr>>,
) -> Result<Option<RowsPerStatement>> {
    let mut found: Option<RowsPerStatement> = None;
    let mut stack: Vec<&Rc<dyn PhysicalExpr>> = exprs.into_iter().collect();
    while let Some(expr) = stack.pop() {
        if let Some(call) = expr.downcast_ref::<ScalarFunctionExpr>() {
            let literals: Vec<_> = call
                .args()
                .iter()
                .map(|arg| arg.downcast_ref::<Literal>().map(Literal::value))
                .collect();
            if let Some(limit) = call.fun().rows_per_statement(&literals)?
                && found.as_ref().is_none_or(|f| limit.rows < f.rows)
            {
                found = Some(limit);
            }
        }
        stack.extend(expr.children());
    }
    Ok(found)
}

/// Keeps the rows of its input until it has them all, failing past `limit.rows`.
#[derive(Debug)]
pub struct HoldRows {
    schema: SchemaRef,
    limit: RowsPerStatement,
    held: VecDeque<Batch>,
    rows: u64,
    complete: bool,
}

impl HoldRows {
    /// The hold of an input with `schema`.
    pub fn new(schema: SchemaRef, limit: RowsPerStatement) -> Self {
        Self { schema, limit, held: VecDeque::new(), rows: 0, complete: false }
    }
}

impl Operator for HoldRows {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        while !self.complete {
            let Some(batch) = input.take(INPUT) else {
                if input.is_finished(INPUT) {
                    self.complete = true;
                    break;
                }
                return Step::NeedInput(INPUT);
            };
            if budget.is_exhausted() {
                input.put_back(INPUT, batch);
                return Step::Yield;
            }
            budget.charge_units(1);
            self.rows += batch.num_rows() as u64;
            if self.rows > self.limit.rows {
                self.held.clear();
                return Step::Failed(SqlError::Plan(self.limit.refusal.clone()));
            }
            if batch.num_rows() > 0 {
                self.held.push_back(batch);
            }
        }
        match self.held.pop_front() {
            Some(batch) => Step::Output(batch),
            None => Step::Done,
        }
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "HoldRows"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
