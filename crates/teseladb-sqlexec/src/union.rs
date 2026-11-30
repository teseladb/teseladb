//! `UNION ALL` (025 FR-054): the batches of each input in turn, under the schema of the union.

use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};

use crate::budget::Budget;
use crate::operator::{InputId, Inputs, Operator, StatementEnv, Step};

/// Gives every batch of its first input, then of the second, and so on.
#[derive(Debug)]
pub struct Union {
    schema: SchemaRef,
    inputs: usize,
    current: usize,
}

impl Union {
    /// The union of `inputs` inputs whose columns have the types of `schema`.
    pub fn new(schema: SchemaRef, inputs: usize) -> Self {
        Self { schema, inputs, current: 0 }
    }
}

impl Operator for Union {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        while self.current < self.inputs {
            let id = InputId(self.current);
            let Some(batch) = input.take(id) else {
                if input.is_finished(id) {
                    self.current += 1;
                    continue;
                }
                return Step::NeedInput(id);
            };
            if budget.is_exhausted() {
                input.put_back(id, batch);
                return Step::Yield;
            }
            budget.charge_units(1);
            if batch.num_rows() == 0 {
                continue;
            }
            // The inputs may name or admit nulls differently; the columns are the same.
            let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
            return match RecordBatch::try_new_with_options(
                self.schema.clone(),
                batch.columns().to_vec(),
                &options,
            ) {
                Ok(batch) => Step::Output(batch),
                Err(error) => Step::Failed(error.into()),
            };
        }
        Step::Done
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        self.inputs
    }

    fn name(&self) -> &'static str {
        "Union"
    }
}
