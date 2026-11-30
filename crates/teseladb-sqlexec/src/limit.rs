//! The limit (025 FR-053): skips the first rows of its input and keeps some of the rest; once it kept them it asks
//! its input for nothing more.

use teseladb_columns::datatypes::SchemaRef;

use crate::budget::Budget;
use crate::operator::{InputId, Inputs, Operator, StatementEnv, Step};

const INPUT: InputId = InputId(0);

/// Skips `skip` rows of its input and gives the next `fetch`, or all of them.
#[derive(Debug)]
pub struct Limit {
    schema: SchemaRef,
    skip: usize,
    fetch: Option<usize>,
}

impl Limit {
    /// The limit of an input with `schema`.
    pub fn new(schema: SchemaRef, skip: usize, fetch: Option<usize>) -> Self {
        Self { schema, skip, fetch }
    }
}

impl Operator for Limit {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        loop {
            if self.fetch == Some(0) {
                return Step::Done;
            }
            let Some(batch) = input.take(INPUT) else {
                return if input.is_finished(INPUT) { Step::Done } else { Step::NeedInput(INPUT) };
            };
            if budget.is_exhausted() {
                input.put_back(INPUT, batch);
                return Step::Yield;
            }
            // A slice shares the buffers of its batch: it costs one unit, not its rows.
            budget.charge_units(1);
            let rows = batch.num_rows();
            if self.skip >= rows {
                self.skip -= rows;
                continue;
            }
            let from = std::mem::take(&mut self.skip);
            let take = self.fetch.map_or(rows - from, |fetch| fetch.min(rows - from));
            if let Some(fetch) = self.fetch.as_mut() {
                *fetch -= take;
            }
            if take == 0 {
                continue;
            }
            return Step::Output(if from == 0 && take == rows {
                batch
            } else {
                batch.slice(from, take)
            });
        }
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Limit"
    }
}
