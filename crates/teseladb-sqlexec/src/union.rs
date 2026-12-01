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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};

    use super::*;

    fn ints(name: &str, from: i64, to: i64) -> RecordBatch {
        let schema = Rc::new(Schema::new(vec![Field::new(name, DataType::Int64, true)]));
        let values: ArrayRef = Rc::new(Int64Array::from_iter_values(from..to));
        RecordBatch::try_new(schema, vec![values]).expect("a batch")
    }

    fn union_schema() -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new("u", DataType::Int64, true)]))
    }

    fn env() -> StatementEnv {
        StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX))
    }

    fn rows(step: Step) -> usize {
        match step {
            Step::Output(batch) => batch.num_rows(),
            other => panic!("no batch: {other:?}"),
        }
    }

    #[test]
    fn the_inputs_are_given_in_turn_under_the_union_s_names() {
        let mut union = Union::new(union_schema(), 2);
        let mut input = Inputs::new(2);
        input.push(InputId(1), ints("b", 10, 12));
        input.push(InputId(0), ints("a", 0, 3));
        input.finish(InputId(0));
        input.finish(InputId(1));
        let first = union.step(&mut Budget::unlimited(), &mut input, &env());
        match first {
            Step::Output(batch) => {
                assert_eq!(batch.num_rows(), 3);
                assert_eq!(batch.schema().field(0).name(), "u", "the union's name");
            }
            other => panic!("no batch: {other:?}"),
        }
        assert_eq!(rows(union.step(&mut Budget::unlimited(), &mut input, &env())), 2);
        assert!(matches!(union.step(&mut Budget::unlimited(), &mut input, &env()), Step::Done));
    }

    #[test]
    fn an_input_still_open_is_waited_for_before_the_next_one() {
        let mut union = Union::new(union_schema(), 2);
        let mut input = Inputs::new(2);
        input.push(InputId(1), ints("b", 0, 1));
        let step = union.step(&mut Budget::unlimited(), &mut input, &env());
        assert!(matches!(step, Step::NeedInput(InputId(0))));
    }

    #[test]
    fn empty_batches_are_passed_over() {
        let mut union = Union::new(union_schema(), 1);
        let mut input = Inputs::new(1);
        input.push(InputId(0), ints("a", 0, 0));
        input.push(InputId(0), ints("a", 0, 2));
        input.finish(InputId(0));
        assert_eq!(rows(union.step(&mut Budget::unlimited(), &mut input, &env())), 2);
        assert!(matches!(union.step(&mut Budget::unlimited(), &mut input, &env()), Step::Done));
    }

    #[test]
    fn a_spent_budget_yields_and_keeps_the_batch() {
        let mut union = Union::new(union_schema(), 1);
        let mut input = Inputs::new(1);
        input.push(InputId(0), ints("a", 0, 2));
        assert!(matches!(union.step(&mut Budget::new(0), &mut input, &env()), Step::Yield));
        assert!(input.has(InputId(0)));
        assert_eq!(rows(union.step(&mut Budget::new(1), &mut input, &env())), 2);
    }

    #[test]
    fn a_batch_whose_columns_are_not_the_union_s_fails_the_statement() {
        let mut union = Union::new(union_schema(), 1);
        let mut input = Inputs::new(1);
        let text: ArrayRef = Rc::new(StringArray::from_iter_values(["x"]));
        let schema = Rc::new(Schema::new(vec![Field::new("s", DataType::Utf8, true)]));
        input.push(InputId(0), RecordBatch::try_new(schema, vec![text]).expect("a batch"));
        let step = union.step(&mut Budget::unlimited(), &mut input, &env());
        assert!(matches!(step, Step::Failed(_)), "{step:?}");
    }

    #[test]
    fn a_union_of_no_inputs_is_done_at_once() {
        let mut union = Union::new(union_schema(), 0);
        let mut input = Inputs::new(0);
        assert!(matches!(union.step(&mut Budget::unlimited(), &mut input, &env()), Step::Done));
        assert_eq!((union.inputs(), union.name()), (0, "Union"));
        assert_eq!(union.schema(), union_schema());
    }
}
