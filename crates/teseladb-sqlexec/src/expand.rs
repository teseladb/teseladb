//! The expansion of the rows for `GROUPING SETS`, `ROLLUP` and `CUBE` (025 FR-054).
//!
//! The original's aggregation evaluates every grouping set over each batch. The node gives the aggregation rows that
//! already carry their set: each input row goes out once per set, with its columns, then the keys of the grouping
//! (a null where the set leaves the key out) and the number of the set, the bits of the keys left out with the first
//! key as the highest bit, as the original numbers them. The aggregation then groups by those columns, so its partial
//! and final halves and its spill are those of any aggregation.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, new_null_array};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;

const INPUT: InputId = InputId(0);

/// The number of the set whose keys `left_out` leaves out: a bit per key, the first key the highest.
pub fn grouping_id(left_out: &[bool]) -> u64 {
    left_out.iter().fold(0, |id, &out| (id << 1) | u64::from(out))
}

/// Each input row once per grouping set, with the keys of the set and its number after the input columns.
#[derive(Debug)]
pub struct Expand {
    keys: Vec<(Rc<dyn PhysicalExpr>, String)>,
    sets: Vec<Vec<bool>>,
    id_type: DataType,
    schema: SchemaRef,
    /// The batch being expanded, the set it is at and the first row of that set not given yet.
    pending: Option<(Batch, usize, usize)>,
    ready: VecDeque<Batch>,
}

impl Expand {
    /// The expansion of an input with `input_schema` by the grouping `keys`, for `sets` (for each set, whether each
    /// key is left out), with the number of the set as an `id_type` column named `id_name`.
    pub fn try_new(
        keys: Vec<(Rc<dyn PhysicalExpr>, String)>,
        sets: Vec<Vec<bool>>,
        id_type: DataType,
        id_name: &str,
        input_schema: &Schema,
    ) -> Result<Self> {
        if sets.iter().any(|set| set.len() != keys.len()) {
            return Err(SqlError::Plan(
                "a grouping set names a key the grouping does not have".into(),
            ));
        }
        let mut fields: Vec<FieldRef> = input_schema.fields().iter().cloned().collect();
        for (expr, name) in &keys {
            fields.push(Rc::new(Field::new(name, expr.data_type(input_schema)?, true)));
        }
        fields.push(Rc::new(Field::new(id_name, id_type.clone(), false)));
        Ok(Self {
            keys,
            sets,
            id_type,
            schema: Rc::new(Schema::new(fields)),
            pending: None,
            ready: VecDeque::new(),
        })
    }

    /// The rows `[from, from + rows)` of `batch` in set `set`.
    fn expand(&self, batch: &Batch, set: usize, from: usize, rows: usize) -> Result<Batch> {
        let slice = batch.slice(from, rows);
        let mut columns: Vec<ArrayRef> = slice.columns().to_vec();
        for ((expr, _), &out) in self.keys.iter().zip(&self.sets[set]) {
            let field_type = expr.data_type(&batch.schema())?;
            columns.push(if out {
                new_null_array(&field_type, rows)
            } else {
                expr.evaluate(&slice)?.into_array(rows)?
            });
        }
        let id = ScalarValue::UInt64(Some(grouping_id(&self.sets[set]))).cast_to(&self.id_type)?;
        columns.push(id.to_array_of_size(rows)?);
        let options = RecordBatchOptions::new().with_row_count(Some(rows));
        Ok(RecordBatch::try_new_with_options(Rc::clone(&self.schema), columns, &options)?)
    }

    fn step_inner(&mut self, budget: &mut Budget, input: &mut Inputs) -> Result<Step> {
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            if self.pending.is_none() {
                match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => self.pending = Some((batch, 0, 0)),
                    None if input.is_finished(INPUT) => return Ok(Step::Done),
                    None => return Ok(Step::NeedInput(INPUT)),
                }
            }
            if budget.is_exhausted() {
                return Ok(Step::Yield);
            }
            let Some((batch, set, from)) = self.pending.take() else { continue };
            let rows = rows_within(&batch, from, budget);
            if rows == 0 {
                self.pending = Some((batch, set, from));
                return Ok(Step::Yield);
            }
            budget.charge(rows, rows_bytes(&batch, from, from + rows));
            let out = self.expand(&batch, set, from, rows)?;
            self.ready.push_back(out);
            if from + rows < batch.num_rows() {
                self.pending = Some((batch, set, from + rows));
            } else if set + 1 < self.sets.len() {
                self.pending = Some((batch, set + 1, 0));
            }
        }
    }
}

impl Operator for Expand {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        self.step_inner(budget, input).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Expand"
    }
}

#[cfg(test)]
mod tests {
    use super::grouping_id;

    #[test]
    fn the_number_of_a_set_has_the_first_key_as_its_highest_bit() {
        assert_eq!(grouping_id(&[false, false]), 0);
        assert_eq!(grouping_id(&[true, false]), 2);
        assert_eq!(grouping_id(&[false, true]), 1);
        assert_eq!(grouping_id(&[true, true, true]), 7);
    }
}
