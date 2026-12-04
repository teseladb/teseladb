// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Implementation of `rank`, `dense_rank`, and `percent_rank` window functions,
//! which can be evaluated at runtime during query execution.

use field::WindowUDFFieldArgs;
use std::fmt::Debug;
use std::hash::Hash;
use std::iter;
use std::ops::Range;
use std::rc::Rc;
use teseladb_columns::array::ArrayRef;
use teseladb_columns::array::{Float64Array, UInt64Array};
use teseladb_columns::compute::SortColumn;
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::DataType;
use teseladb_columns::datatypes::Field;
use teseladb_columns::datatypes::FieldRef;
use teseladb_sqlplan::common::utils::{evaluate_partition_ranges, get_row_at_idx};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::doc::window_doc_sections::DOC_SECTION_RANKING;
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    Documentation, LimitEffect, PartitionEvaluator, Signature, Volatility, WindowUDFImpl,
};
use teseladb_sqlplan::function_args::window::field;
use teseladb_sqlplan::function_args::window::partition::PartitionEvaluatorArgs;
use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;

define_udwf_and_expr!(
    Rank,
    rank,
    rank_udwf,
    "Returns rank of the current row with gaps. Same as `row_number` of its first peer",
    Rank::basic
);

define_udwf_and_expr!(
    DenseRank,
    dense_rank,
    dense_rank_udwf,
    "Returns rank of the current row without gaps. This function counts peer groups",
    Rank::dense_rank
);

define_udwf_and_expr!(
    PercentRank,
    percent_rank,
    percent_rank_udwf,
    "Returns the relative rank of the current row: (rank - 1) / (total rows - 1)",
    Rank::percent_rank
);

/// Rank calculates the rank in the window function with order by
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Rank {
    name: String,
    signature: Signature,
    rank_type: RankType,
}

impl Rank {
    /// Create a new `rank` function with the specified name and rank type
    pub fn new(name: String, rank_type: RankType) -> Self {
        Self { name, signature: Signature::nullary(Volatility::Immutable), rank_type }
    }

    /// Create a `rank` window function
    pub fn basic() -> Self {
        Rank::new("rank".to_string(), RankType::Basic)
    }

    /// Create a `dense_rank` window function
    pub fn dense_rank() -> Self {
        Rank::new("dense_rank".to_string(), RankType::Dense)
    }

    /// Create a `percent_rank` window function
    pub fn percent_rank() -> Self {
        Rank::new("percent_rank".to_string(), RankType::Percent)
    }
}

/// Rank type.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum RankType {
    /// Basic.
    Basic,
    /// Dense.
    Dense,
    /// Percent.
    Percent,
}

thread_local! {
    static RANK_DOCUMENTATION: &'static Documentation = Box::leak(Box::new({
    Documentation::builder(
        DOC_SECTION_RANKING,
            "Returns the rank of the current row within its partition, allowing \
            gaps between ranks. This function provides a ranking similar to `row_number`, but \
            skips ranks for identical values.",

        "rank()")
        .with_sql_example(r#"
```sql
-- Example usage of the rank window function:
SELECT department,
    salary,
    rank() OVER (PARTITION BY department ORDER BY salary DESC) AS rank
FROM employees;

+-------------+--------+------+
| department  | salary | rank |
+-------------+--------+------+
| Sales       | 70000  | 1    |
| Sales       | 50000  | 2    |
| Sales       | 50000  | 2    |
| Sales       | 30000  | 4    |
| Engineering | 90000  | 1    |
| Engineering | 80000  | 2    |
+-------------+--------+------+
```
"#)
        .build()
}));
}

fn get_rank_doc() -> &'static Documentation {
    RANK_DOCUMENTATION.with(|value| *value)
}

thread_local! {
    static DENSE_RANK_DOCUMENTATION: &'static Documentation = Box::leak(Box::new({
    Documentation::builder(DOC_SECTION_RANKING, "Returns the rank of the current row without gaps. This function ranks \
            rows in a dense manner, meaning consecutive ranks are assigned even for identical \
            values.", "dense_rank()")
        .with_sql_example(r#"
```sql
-- Example usage of the dense_rank window function:
SELECT department,
    salary,
    dense_rank() OVER (PARTITION BY department ORDER BY salary DESC) AS dense_rank
FROM employees;

+-------------+--------+------------+
| department  | salary | dense_rank |
+-------------+--------+------------+
| Sales       | 70000  | 1          |
| Sales       | 50000  | 2          |
| Sales       | 50000  | 2          |
| Sales       | 30000  | 3          |
| Engineering | 90000  | 1          |
| Engineering | 80000  | 2          |
+-------------+--------+------------+
```"#)
        .build()
}));
}

fn get_dense_rank_doc() -> &'static Documentation {
    DENSE_RANK_DOCUMENTATION.with(|value| *value)
}

thread_local! {
    static PERCENT_RANK_DOCUMENTATION: &'static Documentation = Box::leak(Box::new({
    Documentation::builder(DOC_SECTION_RANKING, "Returns the percentage rank of the current row within its partition. \
            The value ranges from 0 to 1 and is computed as `(rank - 1) / (total_rows - 1)`.", "percent_rank()")
        .with_sql_example(r#"```sql
    -- Example usage of the percent_rank window function:
SELECT employee_id,
    salary,
    percent_rank() OVER (ORDER BY salary) AS percent_rank
FROM employees;

+-------------+--------+---------------+
| employee_id | salary | percent_rank  |
+-------------+--------+---------------+
| 1           | 30000  | 0.00          |
| 2           | 50000  | 0.50          |
| 3           | 70000  | 1.00          |
+-------------+--------+---------------+
```"#)
        .build()
}));
}

fn get_percent_rank_doc() -> &'static Documentation {
    PERCENT_RANK_DOCUMENTATION.with(|value| *value)
}

impl WindowUDFImpl for Rank {
    fn name(&self) -> &str {
        &self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn partition_evaluator(
        &self,
        _partition_evaluator_args: PartitionEvaluatorArgs,
    ) -> Result<Box<dyn PartitionEvaluator>> {
        Ok(Box::new(RankEvaluator { state: RankState::default(), rank_type: self.rank_type }))
    }

    fn field(&self, field_args: WindowUDFFieldArgs) -> Result<FieldRef> {
        let return_type = match self.rank_type {
            RankType::Basic | RankType::Dense => DataType::UInt64,
            RankType::Percent => DataType::Float64,
        };

        let nullable = false;
        Ok(Field::new(field_args.name(), return_type, nullable).into())
    }

    fn sort_options(&self) -> Option<SortOptions> {
        Some(SortOptions { descending: false, nulls_first: false })
    }

    fn documentation(&self) -> Option<&Documentation> {
        match self.rank_type {
            RankType::Basic => Some(get_rank_doc()),
            RankType::Dense => Some(get_dense_rank_doc()),
            RankType::Percent => Some(get_percent_rank_doc()),
        }
    }

    fn limit_effect(&self, _args: &[Rc<dyn PhysicalExpr>]) -> LimitEffect {
        match self.rank_type {
            RankType::Basic => LimitEffect::None,
            RankType::Dense => LimitEffect::None,
            RankType::Percent => LimitEffect::Unknown,
        }
    }
}

/// State for the RANK(rank) built-in window function.
#[derive(Debug, Clone, Default)]
pub struct RankState {
    /// The last values for rank as these values change, we increase n_rank
    pub last_rank_data: Option<Vec<ScalarValue>>,
    /// The index where last_rank_boundary is started
    pub last_rank_boundary: usize,
    /// Keep the number of entries in current rank
    pub current_group_count: usize,
    /// Rank number kept from the start
    pub n_rank: usize,
}

/// State for the `rank` built-in window function.
#[derive(Debug)]
struct RankEvaluator {
    state: RankState,
    rank_type: RankType,
}

impl PartitionEvaluator for RankEvaluator {
    fn is_causal(&self) -> bool {
        matches!(self.rank_type, RankType::Basic | RankType::Dense)
    }

    fn evaluate(&mut self, values: &[ArrayRef], range: &Range<usize>) -> Result<ScalarValue> {
        let row_idx = range.start;
        // There is no argument, values are order by column values (where rank is calculated)
        let range_columns = values;
        let last_rank_data = get_row_at_idx(range_columns, row_idx)?;
        let new_rank_encountered = if let Some(state_last_rank_data) = &self.state.last_rank_data {
            // if rank data changes, new rank is encountered
            state_last_rank_data != &last_rank_data
        } else {
            // First rank seen
            true
        };
        if new_rank_encountered {
            self.state.last_rank_data = Some(last_rank_data);
            self.state.last_rank_boundary += self.state.current_group_count;
            self.state.current_group_count = 1;
            self.state.n_rank += 1;
        } else {
            // data is still in the same rank
            self.state.current_group_count += 1;
        }

        match self.rank_type {
            RankType::Basic => {
                Ok(ScalarValue::UInt64(Some(self.state.last_rank_boundary as u64 + 1)))
            }
            RankType::Dense => Ok(ScalarValue::UInt64(Some(self.state.n_rank as u64))),
            RankType::Percent => {
                exec_err!("Can not execute PERCENT_RANK in a streaming fashion")
            }
        }
    }

    /// The ranks of the rows `rows` at once: the runs of rows with the same values among them are found over
    /// their columns, and each run takes its rank, the first one that of the rows before it when its values are
    /// theirs. Row by row, each rank was a list of scalars read from the columns, compared with the list before
    /// and boxed: 14 % of the CPU of a window of ten million rows (025 campaign, profiled pass `t1-all`).
    fn evaluate_rows(
        &mut self,
        values: &[ArrayRef],
        rows: Range<usize>,
    ) -> Result<Option<ArrayRef>> {
        if matches!(self.rank_type, RankType::Percent) {
            return Ok(None);
        }
        if rows.is_empty() {
            return Ok(Some(Rc::new(UInt64Array::from(Vec::<u64>::new()))));
        }
        let new: Vec<SortColumn> = values
            .iter()
            .map(|column| SortColumn {
                values: column.slice(rows.start, rows.len()),
                options: None,
            })
            .collect();
        let peers = evaluate_partition_ranges(rows.len(), &new)?;
        let first = get_row_at_idx(values, rows.start)?;
        let mut ranks = Vec::with_capacity(rows.len());
        for (at, run) in peers.iter().enumerate() {
            let rows_of_run = run.end - run.start;
            if at == 0 && self.state.last_rank_data.as_ref() == Some(&first) {
                // The rows before had these values: the run goes on with their rank.
                self.state.current_group_count += rows_of_run;
            } else {
                self.state.last_rank_boundary += self.state.current_group_count;
                self.state.current_group_count = rows_of_run;
                self.state.n_rank += 1;
            }
            let rank = match self.rank_type {
                RankType::Dense => self.state.n_rank,
                RankType::Basic | RankType::Percent => self.state.last_rank_boundary + 1,
            };
            ranks.extend(iter::repeat_n(rank as u64, rows_of_run));
        }
        self.state.last_rank_data = Some(get_row_at_idx(values, rows.end - 1)?);
        Ok(Some(Rc::new(UInt64Array::from(ranks))))
    }

    fn evaluate_all_with_rank(
        &self,
        num_rows: usize,
        ranks_in_partition: &[Range<usize>],
    ) -> Result<ArrayRef> {
        let result: ArrayRef = match self.rank_type {
            RankType::Basic => Rc::new(UInt64Array::from_iter_values(
                ranks_in_partition
                    .iter()
                    .scan(1_u64, |acc, range| {
                        let len = range.end - range.start;
                        let result = iter::repeat_n(*acc, len);
                        *acc += len as u64;
                        Some(result)
                    })
                    .flatten(),
            )),

            RankType::Dense => Rc::new(UInt64Array::from_iter_values(
                ranks_in_partition.iter().zip(1u64..).flat_map(|(range, rank)| {
                    let len = range.end - range.start;
                    iter::repeat_n(rank, len)
                }),
            )),

            RankType::Percent => {
                let denominator = num_rows as f64;

                Rc::new(Float64Array::from_iter_values(
                    ranks_in_partition
                        .iter()
                        .scan(0_u64, |acc, range| {
                            let len = range.end - range.start;
                            let value = (*acc as f64) / (denominator - 1.0).max(1.0);
                            let result = iter::repeat_n(value, len);
                            *acc += len as u64;
                            Some(result)
                        })
                        .flatten(),
                ))
            }
        };

        Ok(result)
    }

    fn supports_bounded_execution(&self) -> bool {
        matches!(self.rank_type, RankType::Basic | RankType::Dense)
    }

    fn include_rank(&self) -> bool {
        true
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_sqlplan::common::cast::{as_float64_array, as_uint64_array};

    fn test_with_rank(expr: &Rank, expected: Vec<u64>) -> Result<()> {
        test_i32_result(expr, vec![0..2, 2..3, 3..6, 6..7, 7..8], expected)
    }

    #[expect(clippy::single_range_in_vec_init)]
    fn test_without_rank(expr: &Rank, expected: Vec<u64>) -> Result<()> {
        test_i32_result(expr, vec![0..8], expected)
    }

    fn test_i32_result(expr: &Rank, ranks: Vec<Range<usize>>, expected: Vec<u64>) -> Result<()> {
        let args = PartitionEvaluatorArgs::default();
        let result = expr.partition_evaluator(args)?.evaluate_all_with_rank(8, &ranks)?;
        let result = as_uint64_array(&result)?;
        let result = result.values();
        assert_eq!(expected, *result);
        Ok(())
    }

    fn test_f64_result(
        expr: &Rank,
        num_rows: usize,
        ranks: Vec<Range<usize>>,
        expected: Vec<f64>,
    ) -> Result<()> {
        let args = PartitionEvaluatorArgs::default();
        let result = expr.partition_evaluator(args)?.evaluate_all_with_rank(num_rows, &ranks)?;
        let result = as_float64_array(&result)?;
        let result = result.values();
        assert_eq!(expected, *result);
        Ok(())
    }

    /// The ranks of ten rows by two columns, a number and a text with nulls, given row by row and given at once
    /// in calls cut at every place: the same ranks, with peers on both sides of a cut.
    fn at_once_as_row_by_row(expr: &Rank) -> Result<()> {
        use teseladb_columns::array::{Int64Array, StringArray};

        let numbers: ArrayRef = Rc::new(Int64Array::from(vec![1, 1, 1, 2, 2, 3, 3, 3, 3, 4]));
        let texts: ArrayRef = Rc::new(StringArray::from(vec![
            Some("a"),
            Some("a"),
            None,
            None,
            None,
            Some("b"),
            Some("b"),
            Some("c"),
            Some("c"),
            Some("c"),
        ]));
        let values = [numbers, texts];
        let rows = values[0].len();
        let mut by_row = expr.partition_evaluator(PartitionEvaluatorArgs::default())?;
        let expected: Vec<ScalarValue> = (0..rows)
            .map(|row| by_row.evaluate(&values, &(row..row + 1)))
            .collect::<Result<_>>()?;
        let expected = ScalarValue::iter_to_array(expected)?;
        let expected = as_uint64_array(&expected)?.values().to_vec();
        for first in 0..=rows {
            for second in first..=rows {
                let mut at_once = expr.partition_evaluator(PartitionEvaluatorArgs::default())?;
                let mut given = Vec::new();
                for call in [0..first, first..second, second..rows] {
                    if call.is_empty() {
                        continue;
                    }
                    let ranks =
                        at_once.evaluate_rows(&values, call)?.expect("rank gives rows at once");
                    given.extend_from_slice(as_uint64_array(&ranks)?.values());
                }
                assert_eq!(given, expected, "calls cut at {first} and {second}");
            }
        }
        Ok(())
    }

    #[test]
    fn rank_and_dense_rank_give_the_rows_of_a_call_at_once_as_they_give_them_row_by_row()
    -> Result<()> {
        at_once_as_row_by_row(&Rank::basic())?;
        at_once_as_row_by_row(&Rank::dense_rank())?;
        // A rank without an order has every row as a peer of the others.
        let mut alone = Rank::basic().partition_evaluator(PartitionEvaluatorArgs::default())?;
        let first = alone.evaluate_rows(&[], 0..3)?.expect("rank gives rows at once");
        let next = alone.evaluate_rows(&[], 3..5)?.expect("rank gives rows at once");
        assert_eq!(as_uint64_array(&first)?.values(), &[1, 1, 1]);
        assert_eq!(as_uint64_array(&next)?.values(), &[1, 1]);
        // The share of the rows before a row needs the rows of the whole partition.
        let mut percent =
            Rank::percent_rank().partition_evaluator(PartitionEvaluatorArgs::default())?;
        assert!(percent.evaluate_rows(&[], 0..3)?.is_none());
        Ok(())
    }

    #[test]
    fn test_rank() -> Result<()> {
        let r = Rank::basic();
        test_without_rank(&r, vec![1; 8])?;
        test_with_rank(&r, vec![1, 1, 3, 4, 4, 4, 7, 8])?;
        Ok(())
    }

    #[test]
    fn test_dense_rank() -> Result<()> {
        let r = Rank::dense_rank();
        test_without_rank(&r, vec![1; 8])?;
        test_with_rank(&r, vec![1, 1, 2, 3, 3, 3, 4, 5])?;
        Ok(())
    }

    #[test]
    #[expect(clippy::single_range_in_vec_init)]
    fn test_percent_rank() -> Result<()> {
        let r = Rank::percent_rank();

        // empty case
        let expected = vec![0.0; 0];
        test_f64_result(&r, 0, vec![0..0; 0], expected)?;

        // singleton case
        let expected = vec![0.0];
        test_f64_result(&r, 1, vec![0..1], expected)?;

        // uniform case
        let expected = vec![0.0; 7];
        test_f64_result(&r, 7, vec![0..7], expected)?;

        // non-trivial case
        let expected = vec![0.0, 0.0, 0.0, 0.5, 0.5, 0.5, 0.5];
        test_f64_result(&r, 7, vec![0..3, 3..7], expected)?;

        Ok(())
    }
}
