// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Defines NTH_VALUE aggregate expression which may specify ordering requirement
//! that can evaluated at runtime during query execution

use std::collections::VecDeque;
use std::mem::{size_of, size_of_val};
use std::ops::Range;
use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, StructArray, new_empty_array};
use teseladb_columns::compute::{SortColumn, SortOptions, lexsort_to_indices};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Fields};

use crate::aggregate::common::merge_arrays::merge_ordered_arrays;
use crate::aggregate::common::utils::ordering_fields;
use crate::physical::expressions::Literal;
use teseladb_sqlplan::common::utils::{SingleRowListArrayBuilder, get_row_at_idx};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::DistinctHandling;
use teseladb_sqlplan::expr::function::{AccumulatorArgs, StateFieldsArgs};
use teseladb_sqlplan::expr::utils::format_state_name;
use teseladb_sqlplan::expr::{
    Accumulator, AggregateUDFImpl, Documentation, ExprFunctionExt, ReversedUDAF, Signature,
    SortExpr, Volatility, lit,
};
use teseladb_sqlplan::physical_common::sort_expr::{LexOrdering, PhysicalSortExpr};
use teseladb_sqlplan::{assert_or_internal_err, exec_err, not_impl_err};

create_func!(NthValueAgg, nth_value_udaf);

/// Returns the nth value in a group of values.
pub fn nth_value(
    expr: teseladb_sqlplan::expr::Expr,
    n: i64,
    order_by: Vec<SortExpr>,
) -> teseladb_sqlplan::expr::Expr {
    let args = vec![expr, lit(n)];
    if !order_by.is_empty() {
        nth_value_udaf().call(args).order_by(order_by).build().unwrap()
    } else {
        nth_value_udaf().call(args)
    }
}

/// Expression for a `NTH_VALUE(..., ... ORDER BY ...)` aggregation. In a multi
/// partition setting, partial aggregations are computed for every partition,
/// and then their results are merged.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct NthValueAgg {
    signature: Signature,
}

impl NthValueAgg {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Statistical Functions"), "Returns the nth value in a group of values.".to_string(), "nth_value(expression, n ORDER BY expression)".to_string())
                .with_sql_example(r#"```sql
> SELECT dept_id, salary, NTH_VALUE(salary, 2) OVER (PARTITION BY dept_id ORDER BY salary ASC) AS second_salary_by_dept
  FROM employee;
+---------+--------+-------------------------+
| dept_id | salary | second_salary_by_dept   |
+---------+--------+-------------------------+
| 1       | 30000  | NULL                    |
| 1       | 40000  | 40000                   |
| 1       | 50000  | 40000                   |
| 2       | 35000  | NULL                    |
| 2       | 45000  | 45000                   |
+---------+--------+-------------------------+
```"#)
                .with_argument("expression", "The column or expression to retrieve the nth value from.")
                .with_argument("n", "The position of the value to retrieve. Positive values count from the first \
            value, starting at 1; negative values count backward from the last value, where -1 \
            returns the last value.")
                .build()
        })
    }
}

impl NthValueAgg {
    /// Create a new `NthValueAgg` aggregate function
    pub fn new() -> Self {
        Self { signature: Signature::any(2, Volatility::Immutable) }
    }
}

impl Default for NthValueAgg {
    fn default() -> Self {
        Self::new()
    }
}

impl AggregateUDFImpl for NthValueAgg {
    fn name(&self) -> &str {
        "nth_value"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn accumulator(&self, acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        let n = match acc_args.exprs[1].downcast_ref::<Literal>().map(|lit| lit.value()) {
            Some(ScalarValue::Int64(Some(value))) => {
                if acc_args.is_reversed {
                    -*value
                } else {
                    *value
                }
            }
            _ => {
                return not_impl_err!(
                    "{} not supported for n: {}",
                    self.name(),
                    &acc_args.exprs[1]
                );
            }
        };

        let Some(ordering) = LexOrdering::new(acc_args.order_bys.to_vec()) else {
            return TrivialNthValueAccumulator::try_new(n, acc_args.return_field.data_type())
                .map(|acc| Box::new(acc) as _);
        };
        let ordering_dtypes = ordering
            .iter()
            .map(|e| e.expr.data_type(acc_args.schema))
            .collect::<Result<Vec<_>>>()?;

        let data_type = acc_args.expr_fields[0].data_type();
        NthValueAccumulator::try_new(n, data_type, &ordering_dtypes, ordering)
            .map(|acc| Box::new(acc) as _)
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let mut fields = vec![Field::new_list(
            format_state_name(self.name(), "nth_value"),
            // See COMMENTS.md to understand why nullable is set to true
            Field::new_list_field(args.input_fields[0].data_type().clone(), true),
            false,
        )];
        let orderings = args.ordering_fields.to_vec();
        if !orderings.is_empty() {
            fields.push(Field::new_list(
                format_state_name(self.name(), "nth_value_orderings"),
                Field::new_list_field(DataType::Struct(Fields::from(orderings)), true),
                false,
            ));
        }
        Ok(fields.into_iter().map(Rc::new).collect())
    }

    fn reverse_expr(&self) -> ReversedUDAF {
        ReversedUDAF::Reversed(nth_value_udaf())
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }

    fn distinct_handling(&self) -> DistinctHandling {
        // Duplicate-sensitive, but the accumulator does not read
        // `is_distinct` and today silently returns the non-distinct answer.
        // The tag records the intent; enforcement is a follow-up change.
        DistinctHandling::Unsupported
    }
}

/// Trivial nth value accumulator.
#[derive(Debug)]
pub struct TrivialNthValueAccumulator {
    /// The `N` value.
    n: i64,
    /// Stores entries in the `NTH_VALUE` result.
    values: VecDeque<ScalarValue>,
    /// Data types of the value.
    datatype: DataType,
}

impl TrivialNthValueAccumulator {
    /// Create a new order-insensitive NTH_VALUE accumulator based on the given
    /// item data type.
    pub fn try_new(n: i64, datatype: &DataType) -> Result<Self> {
        // n cannot be 0
        assert_or_internal_err!(n != 0, "Nth value indices are 1 based. 0 is invalid index");
        Ok(Self { n, values: VecDeque::new(), datatype: datatype.clone() })
    }

    /// Updates state with rows in `range` from `values`.
    fn append_new_data(&mut self, values: &[ArrayRef], range: Range<usize>) -> Result<()> {
        for index in range {
            let mut row = get_row_at_idx(values, index)?;
            // A nested value is a slice of `values`, which keeps (and `size` would weigh) the whole array it was cut
            // from: the accumulator keeps a copy of the value alone.
            self.values.push_back(row.swap_remove(0).compacted());
            // At index 1, we have n index argument, which is constant.
        }
        Ok(())
    }
}

impl Accumulator for TrivialNthValueAccumulator {
    /// Updates its state with the `values`. Assumes data in the `values` satisfies the required
    /// ordering for the accumulator (across consecutive batches, not just batch-wise).
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        if !values.is_empty() {
            let n_required = self.n.unsigned_abs() as usize;
            let from_start = self.n > 0;
            if from_start {
                // direction is from start
                let n_remaining = n_required.saturating_sub(self.values.len());
                let batch_len = values[0].len();
                self.append_new_data(values, 0..n_remaining.min(batch_len))?;
            } else {
                // direction is from end
                let batch_len = values[0].len();
                let new_count = n_required.min(batch_len);
                let retain_count = n_required - new_count;
                let start_offset = self.values.len().saturating_sub(retain_count);
                if start_offset > 0 {
                    self.values.drain(0..start_offset);
                }
                self.append_new_data(values, batch_len - new_count..batch_len)?;
            }
        }
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        if !states.is_empty() {
            // First entry in the state is the aggregation result.
            let n_required = self.n.unsigned_abs() as usize;
            let from_start = self.n > 0;
            let array_agg_res = ScalarValue::convert_array_to_scalar_vec(&states[0])?;
            for v in array_agg_res.into_iter().flatten() {
                self.values.extend(v.into_iter().map(ScalarValue::compacted));
                if from_start && self.values.len() >= n_required {
                    // The first `n` values are in: later states cannot change the answer.
                    break;
                }
                if !from_start && self.values.len() > n_required {
                    // Counting from the end, only the last `n` values can be the answer.
                    let surplus = self.values.len() - n_required;
                    self.values.drain(0..surplus);
                }
            }
        }
        Ok(())
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        let mut values_cloned = self.values.clone();
        let values_slice = values_cloned.make_contiguous();
        Ok(vec![ScalarValue::List(ScalarValue::new_list_nullable(values_slice, &self.datatype))])
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let n_required = self.n.unsigned_abs() as usize;
        let from_start = self.n > 0;
        let nth_value_idx = if from_start {
            // index is from start
            let forward_idx = n_required - 1;
            (forward_idx < self.values.len()).then_some(forward_idx)
        } else {
            // index is from end
            self.values.len().checked_sub(n_required)
        };
        if let Some(idx) = nth_value_idx {
            Ok(self.values[idx].clone())
        } else {
            ScalarValue::try_from(self.datatype.clone())
        }
    }

    fn size(&self) -> usize {
        size_of_val(self) + ScalarValue::size_of_vec_deque(&self.values) - size_of_val(&self.values)
            + size_of::<DataType>()
    }
}

/// Nth value accumulator.
#[derive(Debug)]
pub struct NthValueAccumulator {
    /// The `N` value.
    n: i64,
    /// Stores entries in the `NTH_VALUE` result.
    values: VecDeque<ScalarValue>,
    /// Stores values of ordering requirement expressions corresponding to each
    /// entry in `values`. This information is used when merging results from
    /// different partitions. For detailed information how merging is done, see
    /// [`merge_ordered_arrays`].
    ordering_values: VecDeque<Vec<ScalarValue>>,
    /// Stores datatypes of expressions inside values and ordering requirement
    /// expressions.
    datatypes: Vec<DataType>,
    /// Stores the ordering requirement of the `Accumulator`.
    ordering_req: LexOrdering,
}

impl NthValueAccumulator {
    /// Create a new order-sensitive NTH_VALUE accumulator based on the given
    /// item data type.
    pub fn try_new(
        n: i64,
        datatype: &DataType,
        ordering_dtypes: &[DataType],
        ordering_req: LexOrdering,
    ) -> Result<Self> {
        // n cannot be 0
        assert_or_internal_err!(n != 0, "Nth value indices are 1 based. 0 is invalid index");
        let mut datatypes = vec![datatype.clone()];
        datatypes.extend(ordering_dtypes.iter().cloned());
        Ok(Self {
            n,
            values: VecDeque::new(),
            ordering_values: VecDeque::new(),
            datatypes,
            ordering_req,
        })
    }

    fn evaluate_orderings(&self) -> Result<ScalarValue> {
        let fields = ordering_fields(&self.ordering_req, &self.datatypes[1..]);

        let num_columns = fields.len();
        let mut column_wise_ordering_values = Vec::with_capacity(num_columns);
        for i in 0..num_columns {
            let column_values =
                self.ordering_values.iter().map(|x| x[i].clone()).collect::<Vec<_>>();
            let array = if column_values.is_empty() {
                new_empty_array(fields[i].data_type())
            } else {
                ScalarValue::iter_to_array(column_values)?
            };
            column_wise_ordering_values.push(array);
        }

        let struct_field = Fields::from(fields);
        let ordering_array = StructArray::try_new(struct_field, column_wise_ordering_values, None)?;

        Ok(SingleRowListArrayBuilder::new(Rc::new(ordering_array)).build_list_scalar())
    }

    fn evaluate_values(&self) -> ScalarValue {
        let mut values_cloned = self.values.clone();
        let values_slice = values_cloned.make_contiguous();
        ScalarValue::List(ScalarValue::new_list_nullable(values_slice, &self.datatypes[0]))
    }

    /// Updates state with rows in `range` from `values`.
    fn append_new_data(&mut self, values: &[ArrayRef], range: Range<usize>) -> Result<()> {
        for index in range {
            let row = get_row_at_idx(values, index)?;
            // Nested values are slices of `values`: kept as copies of themselves alone, as in the trivial version.
            self.values.push_back(row[0].clone().compacted());
            // At index 1, we have n index argument.
            // Ordering values cover starting from 2nd index to end
            self.ordering_values
                .push_back(row[2..].iter().cloned().map(ScalarValue::compacted).collect());
        }
        Ok(())
    }
}

impl Accumulator for NthValueAccumulator {
    /// Updates its state with the `values`, in any order: the rows of the batch are sorted by the ordering columns
    /// and merged with the ones kept, of which it keeps the `n` first (or last, for a negative `n`). The node does
    /// not sort the input of an aggregate by its `ORDER BY`, so the accumulator does it.
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        let batch_len = values.first().map_or(0, |column| column.len());
        if batch_len == 0 {
            return Ok(());
        }
        let n_required = self.n.unsigned_abs() as usize;
        let from_start = self.n > 0;
        let options: Vec<SortOptions> =
            self.ordering_req.iter().map(|sort_expr| sort_expr.options).collect();
        let columns: Vec<SortColumn> = values[2..]
            .iter()
            .zip(&options)
            .map(|(column, options)| SortColumn {
                values: Rc::clone(column),
                options: Some(*options),
            })
            .collect();
        // From the start only the first `n` rows of the batch can be kept; from the end, the last `n`.
        let limit = from_start.then_some(n_required.min(batch_len));
        let sorted = lexsort_to_indices(&columns, limit)?;
        let kept = if from_start {
            sorted.values().to_vec()
        } else {
            sorted.values()[batch_len - n_required.min(batch_len)..].to_vec()
        };

        let kept_values = std::mem::take(&mut self.values);
        let kept_orderings = std::mem::take(&mut self.ordering_values);
        for index in kept {
            self.append_new_data(values, index as usize..index as usize + 1)?;
        }
        let batch_values = std::mem::take(&mut self.values);
        let batch_orderings = std::mem::take(&mut self.ordering_values);
        let (merged, merged_orderings) = merge_ordered_arrays(
            &mut [kept_values, batch_values],
            &mut [kept_orderings, batch_orderings],
            &options,
        )?;
        let (mut merged, mut merged_orderings): (VecDeque<_>, VecDeque<_>) =
            (merged.into(), merged_orderings.into());
        if from_start {
            merged.truncate(n_required);
            merged_orderings.truncate(n_required);
        } else {
            let extra = merged.len().saturating_sub(n_required);
            merged.drain(..extra);
            merged_orderings.drain(..extra);
        }
        self.values = merged;
        self.ordering_values = merged_orderings;
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        if states.is_empty() {
            return Ok(());
        }
        // Second entry stores values received for ordering requirement columns
        // for each aggregation value inside NTH_VALUE list. For each `StructArray`
        // inside this list, we will receive an `Array` that stores values received
        // from its ordering requirement expression. This information is necessary
        // during merging.
        let Some(agg_orderings) = states[1].as_list_opt::<i32>() else {
            return exec_err!("Expects to receive a list array");
        };

        // Stores NTH_VALUE results coming from each partition
        let mut partition_values = vec![self.values.clone()];
        // First entry in the state is the aggregation result.
        let array_agg_res = ScalarValue::convert_array_to_scalar_vec(&states[0])?;
        for v in array_agg_res.into_iter().flatten() {
            // The values of a state are slices of its whole child array: kept as copies of themselves alone.
            partition_values.push(v.into_iter().map(ScalarValue::compacted).collect());
        }
        // Stores ordering requirement expression results coming from each partition:
        let mut partition_ordering_values = vec![self.ordering_values.clone()];
        let orderings = ScalarValue::convert_array_to_scalar_vec(agg_orderings)?;
        // Extract value from struct to ordering_rows for each group/partition:
        for partition_ordering_rows in orderings.into_iter().flatten() {
            let ordering_values = partition_ordering_rows
                .into_iter()
                .map(|ordering_row| {
                    let ScalarValue::Struct(s_array) = ordering_row else {
                        return exec_err!(
                            "Expects to receive ScalarValue::Struct(Some(..), _) but got: {:?}",
                            ordering_row.data_type()
                        );
                    };
                    s_array
                        .columns()
                        .iter()
                        .map(|column| {
                            ScalarValue::try_from_array(column, 0).map(ScalarValue::compacted)
                        })
                        .collect()
                })
                .collect::<Result<VecDeque<_>>>()?;
            partition_ordering_values.push(ordering_values);
        }

        let sort_options =
            self.ordering_req.iter().map(|sort_expr| sort_expr.options).collect::<Vec<_>>();
        let (new_values, new_orderings) = merge_ordered_arrays(
            &mut partition_values,
            &mut partition_ordering_values,
            &sort_options,
        )?;
        self.values = new_values.into();
        self.ordering_values = new_orderings.into();
        Ok(())
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        Ok(vec![self.evaluate_values(), self.evaluate_orderings()?])
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let n_required = self.n.unsigned_abs() as usize;
        let from_start = self.n > 0;
        let nth_value_idx = if from_start {
            // index is from start
            let forward_idx = n_required - 1;
            (forward_idx < self.values.len()).then_some(forward_idx)
        } else {
            // index is from end
            self.values.len().checked_sub(n_required)
        };
        if let Some(idx) = nth_value_idx {
            Ok(self.values[idx].clone())
        } else {
            ScalarValue::try_from(self.datatypes[0].clone())
        }
    }

    fn size(&self) -> usize {
        let mut total = size_of_val(self) + ScalarValue::size_of_vec_deque(&self.values)
            - size_of_val(&self.values);

        // Add size of the `self.ordering_values`
        total += size_of::<Vec<ScalarValue>>() * self.ordering_values.capacity();
        for row in &self.ordering_values {
            total += ScalarValue::size_of_vec(row) - size_of_val(row);
        }

        // Add size of the `self.datatypes`
        total += size_of::<DataType>() * self.datatypes.capacity();
        for dtype in &self.datatypes {
            total += dtype.size() - size_of_val(dtype);
        }

        // Add size of the `self.ordering_req`
        total += size_of::<PhysicalSortExpr>() * self.ordering_req.capacity();
        // TODO: Calculate size of each `PhysicalSortExpr` more accurately.
        total
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::{Array, ListArray};
    use teseladb_columns::datatypes::Int64Type;

    use super::*;

    #[test]
    fn an_nth_list_cut_from_a_batch_weighs_what_the_same_list_alone_weighs() -> Result<()> {
        let long: Vec<Option<i64>> = (0..1_000).map(Some).collect();
        let lists: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(long),
            Some(vec![Some(2), Some(3)]),
        ]));
        let alone: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(vec![Some(2), Some(3)]),
        ]));

        let mut cut = TrivialNthValueAccumulator::try_new(1, lists.data_type())?;
        cut.update_batch(&[lists.slice(1, 1)])?;
        let mut whole = TrivialNthValueAccumulator::try_new(1, lists.data_type())?;
        whole.update_batch(&[alone])?;

        assert_eq!(cut.size(), whole.size());
        assert_eq!(cut.evaluate()?, whole.evaluate()?);
        Ok(())
    }
}
