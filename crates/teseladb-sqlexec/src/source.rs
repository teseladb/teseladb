//! An operator that gives batches it already holds: the rows of a `VALUES`, a constant relation, or batches a test
//! or the exchange handed over.

use std::collections::VecDeque;

use teseladb_columns::datatypes::SchemaRef;

use crate::budget::Budget;
use crate::operator::{Batch, Inputs, Operator, StatementEnv, Step};

/// Gives its batches one per step, as they are: handing over a batch costs one unit, not its rows.
#[derive(Debug)]
pub struct BatchSource {
    schema: SchemaRef,
    batches: VecDeque<Batch>,
}

impl BatchSource {
    /// A source of `batches`, all with `schema`.
    pub fn new(schema: SchemaRef, batches: Vec<Batch>) -> Self {
        Self { schema, batches: batches.into() }
    }
}

impl Operator for BatchSource {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        match self.batches.pop_front() {
            Some(batch) => {
                budget.charge_units(1);
                Step::Output(batch)
            }
            None => Step::Done,
        }
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "BatchSource"
    }
}
