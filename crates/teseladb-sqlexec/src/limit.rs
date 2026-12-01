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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{ArrayRef, Int64Array};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_columns::record_batch::RecordBatch;

    use super::*;

    fn schema() -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]))
    }

    fn batch(from: i64, to: i64) -> RecordBatch {
        let values: ArrayRef = Rc::new(Int64Array::from_iter_values(from..to));
        RecordBatch::try_new(schema(), vec![values]).expect("a batch")
    }

    fn env() -> StatementEnv {
        StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX))
    }

    fn values(step: Step) -> Vec<i64> {
        match step {
            Step::Output(batch) => batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .expect("ints")
                .values()
                .to_vec(),
            other => panic!("no batch: {other:?}"),
        }
    }

    /// Steps `limit` over `batches` until it is done and gives every value it kept.
    fn run(limit: &mut Limit, batches: Vec<RecordBatch>) -> Vec<i64> {
        let mut input = Inputs::new(1);
        for b in batches {
            input.push(INPUT, b);
        }
        input.finish(INPUT);
        let mut out = Vec::new();
        loop {
            match limit.step(&mut Budget::unlimited(), &mut input, &env()) {
                Step::Done => return out,
                step @ Step::Output(_) => out.extend(values(step)),
                other => panic!("unexpected step {other:?}"),
            }
        }
    }

    #[test]
    fn the_skipped_rows_may_span_whole_batches() {
        let mut limit = Limit::new(schema(), 7, Some(4));
        assert_eq!(
            run(&mut limit, vec![batch(0, 3), batch(3, 6), batch(6, 20)]),
            vec![7, 8, 9, 10]
        );
    }

    #[test]
    fn a_fetch_across_batches_takes_the_rest_from_the_next_ones() {
        let mut limit = Limit::new(schema(), 1, Some(5));
        assert_eq!(
            run(&mut limit, vec![batch(0, 3), batch(3, 6), batch(6, 9)]),
            vec![1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn without_a_fetch_every_row_after_the_skip_is_given() {
        let mut limit = Limit::new(schema(), 2, None);
        assert_eq!(run(&mut limit, vec![batch(0, 3), batch(3, 5)]), vec![2, 3, 4]);
    }

    #[test]
    fn a_skip_past_every_row_gives_nothing() {
        let mut limit = Limit::new(schema(), 100, Some(3));
        assert_eq!(run(&mut limit, vec![batch(0, 10)]), Vec::<i64>::new());
    }

    #[test]
    fn a_fetch_of_zero_is_done_before_reading_its_input() {
        let mut limit = Limit::new(schema(), 0, Some(0));
        let mut input = Inputs::new(1);
        input.push(INPUT, batch(0, 3));
        assert!(matches!(limit.step(&mut Budget::unlimited(), &mut input, &env()), Step::Done));
        assert!(input.has(INPUT), "its input was never read");
    }

    #[test]
    fn once_it_kept_its_rows_it_asks_for_nothing_more() {
        let mut limit = Limit::new(schema(), 0, Some(2));
        let mut input = Inputs::new(1);
        input.push(INPUT, batch(0, 5));
        assert_eq!(values(limit.step(&mut Budget::unlimited(), &mut input, &env())), vec![0, 1]);
        // The input is still open: a limit that kept its rows does not wait for it.
        assert!(matches!(limit.step(&mut Budget::unlimited(), &mut input, &env()), Step::Done));
    }

    #[test]
    fn an_open_input_without_a_batch_is_asked_for_one() {
        let mut limit = Limit::new(schema(), 0, Some(2));
        let mut input = Inputs::new(1);
        let step = limit.step(&mut Budget::unlimited(), &mut input, &env());
        assert!(matches!(step, Step::NeedInput(InputId(0))));
    }

    #[test]
    fn a_spent_budget_yields_and_keeps_its_batch_for_the_next_step() {
        let mut limit = Limit::new(schema(), 0, None);
        let mut input = Inputs::new(1);
        input.push(INPUT, batch(0, 4));
        let mut spent = Budget::new(0);
        assert!(matches!(limit.step(&mut spent, &mut input, &env()), Step::Yield));
        assert!(input.has(INPUT), "the batch went back");
        assert_eq!(values(limit.step(&mut Budget::new(1), &mut input, &env())), vec![0, 1, 2, 3]);
    }

    #[test]
    fn a_batch_that_passes_whole_costs_one_unit_whatever_its_rows() {
        let mut limit = Limit::new(schema(), 0, None);
        let mut input = Inputs::new(1);
        input.push(INPUT, batch(0, 1_000));
        let mut budget = Budget::new(10);
        let given = values(limit.step(&mut budget, &mut input, &env()));
        assert_eq!(given.len(), 1_000);
        assert_eq!(budget.spent(), 1);
        assert_eq!(limit.inputs(), 1);
        assert_eq!(limit.name(), "Limit");
        assert_eq!(limit.schema(), schema());
    }
}
