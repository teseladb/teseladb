//! The expansion of the rows for `GROUPING SETS`, `ROLLUP` and `CUBE` (025 FR-054).
//!
//! The original's aggregation evaluates every grouping set over each batch. The node gives the aggregation rows that
//! already carry their set: each input row goes out once per set, with its columns, then the keys of the grouping
//! (a null where the set leaves the key out) and the number of the set, the bits of the keys left out with the first
//! key as the highest bit and, above them, the copy of a set written more than once, as the original numbers them.
//! The aggregation then groups by those columns, so its partial
//! and final halves and its spill are those of any aggregation.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, new_null_array};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::not_impl_err;

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;

const INPUT: InputId = InputId(0);

/// The number of the set whose keys `left_out` leaves out: a bit per key, the first key the highest.
pub fn grouping_id(left_out: &[bool]) -> u64 {
    left_out.iter().fold(0, |id, &out| (id << 1) | u64::from(out))
}

/// The most keys a set's number holds: one bit each in a `u64`.
const MAX_KEY_BITS: usize = 64;

/// The number of each set, as the original numbers them: the bits of the keys left out in the low bits and, above
/// them, the ordinal of the set among the earlier sets equal to it (0 for the first copy), so that a set written
/// twice gives its groups twice. More than 64 keys, or keys and ordinal bits over 64, are refused with the
/// original's words.
pub fn set_numbers(sets: &[Vec<bool>]) -> Result<Vec<u64>> {
    let keys = sets.first().map_or(0, Vec::len);
    if keys > MAX_KEY_BITS {
        return not_impl_err!("Grouping sets with more than 64 columns are not supported");
    }
    let ordinals: Vec<usize> = sets
        .iter()
        .enumerate()
        .map(|(at, set)| sets[..at].iter().filter(|earlier| *earlier == set).count())
        .collect();
    let max_ordinal = ordinals.iter().copied().max().unwrap_or(0);
    let ordinal_bits = (usize::BITS - max_ordinal.leading_zeros()) as usize;
    let total_bits = keys + ordinal_bits;
    if total_bits > MAX_KEY_BITS {
        return not_impl_err!(
            "Grouping sets with {keys} columns and a maximum duplicate ordinal of \
             {max_ordinal} require {total_bits} bits, which exceeds 64"
        );
    }
    Ok(sets
        .iter()
        .zip(ordinals)
        .map(|(set, ordinal)| {
            // A zero ordinal adds no bits: never shift by 64 when the keys take every bit.
            let ordinal_part = if ordinal == 0 { 0 } else { (ordinal as u64) << keys };
            grouping_id(set) | ordinal_part
        })
        .collect())
}

/// Each input row once per grouping set, with the keys of the set and its number after the input columns.
#[derive(Debug)]
pub struct Expand {
    keys: Vec<(Rc<dyn PhysicalExpr>, String)>,
    sets: Vec<Vec<bool>>,
    /// The number of each set (`set_numbers`), in the type of its column.
    numbers: Vec<ScalarValue>,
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
        let numbers = set_numbers(&sets)?
            .into_iter()
            .map(|number| ScalarValue::UInt64(Some(number)).cast_to(&id_type))
            .collect::<Result<Vec<_>>>()?;
        fields.push(Rc::new(Field::new(id_name, id_type, false)));
        Ok(Self {
            keys,
            sets,
            numbers,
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
        columns.push(self.numbers[set].to_array_of_size(rows)?);
        let options = RecordBatchOptions::new().with_row_count(Some(rows));
        Ok(RecordBatch::try_new_with_options(Rc::clone(&self.schema), columns, &options)?)
    }

    fn step_inner(&mut self, budget: &mut Budget, input: &mut Inputs) -> Result<Step> {
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            let (batch, set, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0, 0),
                    None if input.is_finished(INPUT) => return Ok(Step::Done),
                    None => return Ok(Step::NeedInput(INPUT)),
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, set, from));
                return Ok(Step::Yield);
            }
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
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::datatypes::{DataType, Field, Schema};

    use super::{Expand, grouping_id, set_numbers};
    use crate::physical_expr::PhysicalExpr;
    use crate::physical_expr::expressions::Column;

    #[test]
    fn a_set_that_does_not_name_every_key_is_refused() {
        let schema = Schema::new(vec![Field::new("a", DataType::Int64, true)]);
        let keys = vec![(Rc::new(Column::new("a", 0)) as Rc<dyn PhysicalExpr>, "a".to_owned())];
        let Err(error) =
            Expand::try_new(keys, vec![vec![false, true]], DataType::UInt64, "id", &schema)
        else {
            panic!("refused");
        };
        assert_eq!(
            error.to_string(),
            "Error during planning: a grouping set names a key the grouping does not have"
        );
    }

    #[test]
    fn the_number_of_a_set_has_the_first_key_as_its_highest_bit() {
        assert_eq!(grouping_id(&[false, false]), 0);
        assert_eq!(grouping_id(&[true, false]), 2);
        assert_eq!(grouping_id(&[false, true]), 1);
        assert_eq!(grouping_id(&[true, true, true]), 7);
    }

    #[test]
    fn a_repeated_set_takes_its_ordinal_above_the_bits_of_the_keys() {
        let sets = vec![vec![false, true], vec![false, true], vec![true, true], vec![false, true]];
        // Two keys: the first copy keeps 0b01, the second adds 1 << 2, the third 2 << 2.
        assert_eq!(set_numbers(&sets).expect("numbers"), vec![0b01, 0b101, 0b11, 0b1001]);
    }

    #[test]
    fn sixty_four_keys_fit_when_no_set_is_repeated() {
        let sets = vec![vec![true; 64], vec![false; 64]];
        assert_eq!(set_numbers(&sets).expect("numbers"), vec![u64::MAX, 0]);
    }

    #[test]
    fn a_repeated_set_of_sixty_four_keys_needs_sixty_five_bits_and_is_refused() {
        let sets = vec![vec![false; 64], vec![true; 64], vec![false; 64]];
        let error = set_numbers(&sets).expect_err("65 bits");
        assert_eq!(
            error.to_string(),
            "This feature is not implemented: Grouping sets with 64 columns and a maximum duplicate \
             ordinal of 1 require 65 bits, which exceeds 64"
        );
    }

    #[test]
    fn three_copies_of_a_set_of_sixty_three_keys_need_two_ordinal_bits_and_are_refused() {
        let sets = vec![vec![false; 63], vec![true; 63], vec![false; 63], vec![false; 63]];
        let error = set_numbers(&sets).expect_err("65 bits");
        assert!(error.to_string().contains("require 65 bits, which exceeds 64"), "{error}");
    }

    #[test]
    fn more_than_sixty_four_keys_are_refused() {
        let error = set_numbers(&[vec![false; 65], vec![true; 65]]).expect_err("65 keys");
        assert_eq!(
            error.to_string(),
            "This feature is not implemented: Grouping sets with more than 64 columns are not supported"
        );
    }
}
