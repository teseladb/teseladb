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
use crate::error::Invariant;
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

    /// Filters the rows of `batch` from `from` the budget pays for; false when it pays for none and the step
    /// must yield.
    fn filter_rows(&mut self, budget: &mut Budget, batch: Batch, from: usize) -> Result<bool> {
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
        let coalescer = self.coalescer.as_mut().invariant("no coalescer")?;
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
            let (batch, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0),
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
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, from));
                return Step::Yield;
            }
            match self.filter_rows(budget, batch, from) {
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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{ArrayRef, Int64Array};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_columns::record_batch::RecordBatch;
    use teseladb_sqlplan::common::ScalarValue;

    use super::*;
    use crate::physical_expr::expressions::{Column, Literal};

    fn schema() -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]))
    }

    fn batch(rows: i64) -> RecordBatch {
        let values: ArrayRef = Rc::new(Int64Array::from_iter_values(0..rows));
        RecordBatch::try_new(schema(), vec![values]).expect("a batch")
    }

    fn literal(value: Option<bool>) -> Rc<dyn PhysicalExpr> {
        Rc::new(Literal::new(ScalarValue::Boolean(value)))
    }

    /// Steps `filter` over `batches` with steps of `units`, yields included, and gives the rows of each batch out.
    fn run(
        filter: &mut Filter,
        batches: Vec<RecordBatch>,
        units: u64,
        env: &StatementEnv,
    ) -> Vec<usize> {
        let mut input = Inputs::new(1);
        for b in batches {
            input.push(INPUT, b);
        }
        input.finish(INPUT);
        let mut out = Vec::new();
        loop {
            match filter.step(&mut Budget::new(units), &mut input, env) {
                Step::Output(b) => out.push(b.num_rows()),
                Step::Yield => {}
                Step::Done => return out,
                other => panic!("unexpected step {other:?}"),
            }
        }
    }

    #[test]
    fn the_rows_that_pass_come_in_batches_of_the_statement_s_rows() {
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX)).with_batch_rows(4);
        let mut filter = Filter::new(literal(Some(true)), schema());
        assert_eq!(
            run(&mut filter, vec![batch(6), batch(0), batch(4)], u64::MAX, &env),
            vec![4, 4, 2]
        );
    }

    #[test]
    fn a_step_of_one_unit_still_moves_and_gives_every_row() {
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX)).with_batch_rows(3);
        let mut filter = Filter::new(literal(Some(true)), schema());
        let out = run(&mut filter, vec![batch(7)], 1, &env);
        assert_eq!(out.iter().sum::<usize>(), 7);
    }

    #[test]
    fn a_null_predicate_is_not_true_and_keeps_no_row() {
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX));
        let mut filter = Filter::new(literal(None), schema());
        assert_eq!(run(&mut filter, vec![batch(5)], u64::MAX, &env), Vec::<usize>::new());
        let mut filter = Filter::new(literal(Some(false)), schema());
        assert_eq!(run(&mut filter, vec![batch(5)], u64::MAX, &env), Vec::<usize>::new());
    }

    #[test]
    fn a_predicate_that_gives_no_booleans_fails_the_statement() {
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX));
        let mut filter = Filter::new(Rc::new(Column::new("n", 0)), schema());
        let mut input = Inputs::new(1);
        input.push(INPUT, batch(3));
        match filter.step(&mut Budget::unlimited(), &mut input, &env) {
            Step::Failed(SqlError::Internal(message)) => {
                assert!(message.contains("Int64"), "{message}")
            }
            other => panic!("not failed: {other:?}"),
        }
    }

    #[test]
    fn an_open_input_is_asked_for_a_batch_and_a_spent_budget_yields() {
        let env = StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX));
        let mut filter = Filter::new(literal(Some(true)), schema());
        let mut input = Inputs::new(1);
        assert!(matches!(
            filter.step(&mut Budget::unlimited(), &mut input, &env),
            Step::NeedInput(_)
        ));
        input.push(INPUT, batch(2));
        assert!(matches!(filter.step(&mut Budget::new(0), &mut input, &env), Step::Yield));
        assert_eq!((filter.inputs(), filter.name()), (1, "Filter"));
        assert_eq!(filter.schema(), schema());
    }
}
