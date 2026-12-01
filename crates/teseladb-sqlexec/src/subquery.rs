//! The uncorrelated scalar subqueries of a plan (025 FR-054): each runs once, before the plan that reads it, and its
//! value goes to the slot its expressions read, as the original does.

use teseladb_columns::array::new_null_array;
use teseladb_columns::datatypes::{DataType, SchemaRef};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::physical_planning_context::{ScalarSubqueryResults, SubqueryIndex};

use crate::budget::Budget;
use crate::operator::{InputId, Inputs, Operator, StatementEnv, Step};

/// Reads its first inputs, one per subquery, into `results`, then gives the batches of its last input.
#[derive(Debug)]
pub struct ScalarSubqueries {
    schema: SchemaRef,
    results: ScalarSubqueryResults,
    types: Vec<DataType>,
    subqueries: usize,
    current: usize,
    value: Option<ScalarValue>,
}

impl ScalarSubqueries {
    /// The run of the subqueries whose values have `types` into `results`, before the plan with `schema`, its last
    /// input. The slots are emptied, so a plan built again runs its subqueries again.
    pub fn new(schema: SchemaRef, results: ScalarSubqueryResults, types: Vec<DataType>) -> Self {
        results.clear();
        let subqueries = types.len();
        Self { schema, results, types, subqueries, current: 0, value: None }
    }

    /// Takes the batches of subquery `current` waiting in `input`: the step to give while it has not ended, `None`
    /// once its value is set.
    fn read_subquery(&mut self, input: &mut Inputs, budget: &mut Budget) -> Result<Option<Step>> {
        let id = InputId(self.current);
        while let Some(batch) = input.take(id) {
            budget.charge_units(1);
            if batch.num_rows() == 0 {
                continue;
            }
            if batch.num_columns() != 1 {
                return Err(SqlError::Plan(format!(
                    "a scalar subquery gives one column, not {}",
                    batch.num_columns()
                )));
            }
            if self.value.is_some() || batch.num_rows() > 1 {
                return Err(SqlError::Execution(
                    "Scalar subquery returned more than one row".to_owned(),
                ));
            }
            self.value = Some(ScalarValue::try_from_array(batch.column(0).as_ref(), 0)?);
        }
        if !input.is_finished(id) {
            return Ok(Some(Step::NeedInput(id)));
        }
        // No row is a null of the subquery's type.
        let value = match self.value.take() {
            Some(value) => value,
            None => ScalarValue::try_from_array(
                new_null_array(&self.types[self.current], 1).as_ref(),
                0,
            )?,
        };
        self.results.set(SubqueryIndex::new(self.current), value)?;
        self.current += 1;
        Ok(None)
    }
}

impl Operator for ScalarSubqueries {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        while self.current < self.subqueries {
            if budget.is_exhausted() {
                return Step::Yield;
            }
            match self.read_subquery(input, budget) {
                Ok(Some(step)) => return step,
                Ok(None) => {}
                Err(error) => return Step::Failed(error),
            }
        }
        let main = InputId(self.subqueries);
        match input.take(main) {
            Some(batch) => {
                budget.charge_units(1);
                Step::Output(batch)
            }
            None if input.is_finished(main) => Step::Done,
            None => Step::NeedInput(main),
        }
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        self.subqueries + 1
    }

    fn name(&self) -> &'static str {
        "ScalarSubqueries"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{ArrayRef, Int64Array};
    use teseladb_columns::datatypes::{Field, Schema};
    use teseladb_columns::record_batch::RecordBatch;

    use super::*;

    fn env() -> StatementEnv {
        StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX))
    }

    fn schema(columns: usize) -> SchemaRef {
        Rc::new(Schema::new(
            (0..columns)
                .map(|column| Field::new(format!("c{column}"), DataType::Int64, true))
                .collect::<Vec<_>>(),
        ))
    }

    /// A batch of `columns` columns, each with `values`.
    fn batch(columns: usize, values: &[i64]) -> RecordBatch {
        let arrays =
            (0..columns).map(|_| Rc::new(Int64Array::from(values.to_vec())) as ArrayRef).collect();
        RecordBatch::try_new(schema(columns), arrays).expect("a batch")
    }

    fn one_subquery() -> (ScalarSubqueries, ScalarSubqueryResults) {
        let results = ScalarSubqueryResults::new(1);
        let op = ScalarSubqueries::new(schema(1), results.clone(), vec![DataType::Int64]);
        (op, results)
    }

    #[test]
    fn the_value_of_a_subquery_skips_empty_batches_and_the_plan_follows() {
        let (mut op, results) = one_subquery();
        assert_eq!((op.inputs(), op.name(), op.schema()), (2, "ScalarSubqueries", schema(1)));
        let mut input = Inputs::new(2);
        assert!(matches!(
            op.step(&mut Budget::unlimited(), &mut input, &env()),
            Step::NeedInput(InputId(0))
        ));
        assert!(matches!(op.step(&mut Budget::new(0), &mut input, &env()), Step::Yield));

        input.push(InputId(0), batch(1, &[]));
        input.push(InputId(0), batch(1, &[42]));
        input.finish(InputId(0));
        input.push(InputId(1), batch(1, &[1, 2]));
        input.finish(InputId(1));
        assert!(matches!(
            op.step(&mut Budget::unlimited(), &mut input, &env()),
            Step::Output(ref batch) if batch.num_rows() == 2
        ));
        assert_eq!(results.get(SubqueryIndex::new(0)), Some(ScalarValue::Int64(Some(42))));
        assert!(matches!(op.step(&mut Budget::unlimited(), &mut input, &env()), Step::Done));
    }

    #[test]
    fn a_subquery_of_two_columns_or_two_rows_fails() {
        let (mut op, _) = one_subquery();
        let mut input = Inputs::new(2);
        input.push(InputId(0), batch(2, &[1]));
        assert!(matches!(
            op.step(&mut Budget::unlimited(), &mut input, &env()),
            Step::Failed(SqlError::Plan(ref m)) if m == "a scalar subquery gives one column, not 2"
        ));

        for batches in [vec![batch(1, &[1, 2])], vec![batch(1, &[1]), batch(1, &[2])]] {
            let (mut op, _) = one_subquery();
            let mut input = Inputs::new(2);
            for batch in batches {
                input.push(InputId(0), batch);
            }
            assert!(matches!(
                op.step(&mut Budget::unlimited(), &mut input, &env()),
                Step::Failed(SqlError::Execution(ref m))
                    if m == "Scalar subquery returned more than one row"
            ));
        }
    }

    #[test]
    fn a_subquery_without_rows_is_a_null_of_its_type() {
        let (mut op, results) = one_subquery();
        let mut input = Inputs::new(2);
        input.finish(InputId(0));
        input.finish(InputId(1));
        assert!(matches!(op.step(&mut Budget::unlimited(), &mut input, &env()), Step::Done));
        assert_eq!(results.get(SubqueryIndex::new(0)), Some(ScalarValue::Int64(None)));
    }
}
