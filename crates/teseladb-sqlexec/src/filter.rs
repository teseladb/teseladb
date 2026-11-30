//! The filter (025 FR-031): the rows of its input for which a predicate is true.
//!
//! The predicate is evaluated with the physical expressions brought from the original. The wrapper is the node's: a
//! step evaluates as many rows as its budget pays for, cutting a batch where it must, and the rows that pass go to a
//! coalescer that gives batches of `batch_rows` rows, so the batches do not depend on where a step cut.

use std::rc::Rc;

use teseladb_columns::array::{Array, BooleanArray};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlplan::common::{Result, SqlError};

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;

const INPUT: InputId = InputId(0);

/// Gives the rows of its input for which `predicate` is true; a null is not true.
#[derive(Debug)]
pub struct Filter {
    predicate: Rc<dyn PhysicalExpr>,
    schema: SchemaRef,
    coalescer: Option<BatchCoalescer>,
    pending: Option<(Batch, usize)>,
    flushed: bool,
}

impl Filter {
    /// A filter of an input with `schema` by `predicate`.
    pub fn new(predicate: Rc<dyn PhysicalExpr>, schema: SchemaRef) -> Self {
        Self { predicate, schema, coalescer: None, pending: None, flushed: false }
    }

    /// Filters the rows the budget pays for; false when it pays for none and the step must yield.
    fn filter_rows(&mut self, budget: &mut Budget) -> Result<bool> {
        let Some((batch, from)) = self.pending.take() else { return Ok(true) };
        let rows = rows_within(&batch, from, budget);
        if rows == 0 {
            self.pending = Some((batch, from));
            return Ok(false);
        }
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        let slice = batch.slice(from, rows);
        let mask = self.predicate.evaluate(&slice)?.into_array(rows)?;
        let mask = mask.as_any().downcast_ref::<BooleanArray>().ok_or_else(|| {
            SqlError::Internal(format!("a filter predicate gave {}", mask.data_type()))
        })?;
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        let coalescer =
            self.coalescer.as_mut().ok_or_else(|| SqlError::Internal("no coalescer".into()))?;
        coalescer.push_batch_with_filter(slice, mask)?;
        Ok(true)
    }
}

impl Operator for Filter {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        if self.coalescer.is_none() {
            self.coalescer = Some(BatchCoalescer::new(self.schema.clone(), env.batch_rows));
        }
        loop {
            if let Some(batch) =
                self.coalescer.as_mut().and_then(BatchCoalescer::next_completed_batch)
            {
                return Step::Output(batch);
            }
            if self.pending.is_none() {
                match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => self.pending = Some((batch, 0)),
                    None if input.is_finished(INPUT) => {
                        if self.flushed {
                            return Step::Done;
                        }
                        self.flushed = true;
                        if let Some(coalescer) = self.coalescer.as_mut()
                            && let Err(error) = coalescer.finish_buffered_batch()
                        {
                            return Step::Failed(error.into());
                        }
                        continue;
                    }
                    None => return Step::NeedInput(INPUT),
                }
            }
            if budget.is_exhausted() {
                return Step::Yield;
            }
            match self.filter_rows(budget) {
                Ok(true) => {}
                Ok(false) => return Step::Yield,
                Err(error) => return Step::Failed(error),
            }
        }
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Filter"
    }
}
