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
