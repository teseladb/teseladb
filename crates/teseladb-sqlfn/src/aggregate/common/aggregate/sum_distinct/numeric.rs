// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Defines the accumulator for `SUM DISTINCT` for primitive numeric types

use std::fmt::Debug;
use std::mem::size_of_val;

use teseladb_columns::array::ArrayRef;
use teseladb_columns::array::ArrowNativeTypeOp;
use teseladb_columns::array::ArrowPrimitiveType;
use teseladb_columns::datatypes::ArrowNativeType;
use teseladb_columns::datatypes::DataType;

use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr_common::accumulator::Accumulator;

use crate::aggregate::common::utils::GenericDistinctBuffer;

/// Accumulator for computing SUM(DISTINCT expr)
#[derive(Debug)]
pub struct DistinctSumAccumulator<T: ArrowPrimitiveType> {
    values: GenericDistinctBuffer<T>,
    data_type: DataType,
}

impl<T: ArrowPrimitiveType> DistinctSumAccumulator<T> {
    /// Makes it with its signature.
    pub fn new(data_type: DataType) -> Self {
        Self { values: GenericDistinctBuffer::new(data_type.clone()), data_type }
    }

    /// Distinct count.
    pub fn distinct_count(&self) -> usize {
        self.values.values.len()
    }

    /// Iterates the distinct values collected so far. `AVG(DISTINCT)` re-sums
    /// them in a wider type instead of using [`Self::evaluate`]'s input-typed
    /// sum.
    pub(crate) fn distinct_values(&self) -> impl Iterator<Item = T::Native> + '_ {
        self.values.values.iter().map(|v| v.0)
    }
}

impl<T: ArrowPrimitiveType + Debug> Accumulator for DistinctSumAccumulator<T> {
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        self.values.state()
    }

    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.values.update_batch(values)
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        self.values.merge_batch(states)
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        if self.distinct_count() == 0 {
            return ScalarValue::new_primitive::<T>(None, &self.data_type);
        }
        let zero = T::Native::usize_as(0);
        let acc = if self.data_type.is_floating() {
            // A sum of floating-point values depends on the order of its terms, and the order of the set depends
            // on the order its values came in, which is that of the partitions and of their arrival (025 FR-007):
            // the values are added in their total order, the same on every node and run.
            let mut values: Vec<T::Native> = self.distinct_values().collect();
            values.sort_unstable_by(|a, b| a.compare(*b));
            values.into_iter().fold(zero, |acc, value| acc.add_wrapping(value))
        } else {
            // A wrapping sum of integers is the same in any order.
            self.distinct_values().fold(zero, |acc, value| acc.add_wrapping(value))
        };
        ScalarValue::new_primitive::<T>(Some(acc), &self.data_type)
    }

    fn size(&self) -> usize {
        size_of_val(self) + self.values.size()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{ArrayRef, Float64Array};
    use teseladb_columns::datatypes::{DataType, Float64Type};
    use teseladb_sqlplan::common::{Result, ScalarValue};
    use teseladb_sqlplan::expr_common::accumulator::Accumulator;

    use super::DistinctSumAccumulator;

    /// Values of many magnitudes, whose sum changes with the order of its terms.
    fn values() -> Vec<f64> {
        (0..64_i32).map(|i| (f64::from((i * 37) % 64) - 31.5) * 10_f64.powi((i % 9) * 2)).collect()
    }

    /// The distinct values added in their total order.
    fn in_value_order(values: &[f64]) -> f64 {
        let mut sorted = values.to_vec();
        sorted.sort_unstable_by(f64::total_cmp);
        sorted.dedup_by(|a, b| a.to_bits() == b.to_bits());
        sorted.iter().fold(0.0, |sum, value| sum + value)
    }

    fn sum_of(accumulator: &mut DistinctSumAccumulator<Float64Type>) -> Result<f64> {
        match accumulator.evaluate()? {
            ScalarValue::Float64(Some(sum)) => Ok(sum),
            other => panic!("a sum of doubles, not {other:?}"),
        }
    }

    #[test]
    fn a_distinct_sum_of_doubles_is_the_same_whatever_the_order_and_the_partitions_of_its_values()
    -> Result<()> {
        let values = values();
        let mut whole = DistinctSumAccumulator::<Float64Type>::new(DataType::Float64);
        let batch: ArrayRef = Rc::new(Float64Array::from(values.clone()));
        whole.update_batch(&[batch])?;

        // The values turned around, in four partitions whose states meet in another order.
        let mut turned = values.clone();
        turned.reverse();
        let mut merged = DistinctSumAccumulator::<Float64Type>::new(DataType::Float64);
        for part in turned.chunks(16).rev() {
            let mut partial = DistinctSumAccumulator::<Float64Type>::new(DataType::Float64);
            let batch: ArrayRef = Rc::new(Float64Array::from(part.to_vec()));
            partial.update_batch(&[batch])?;
            let states =
                partial.state()?.iter().map(ScalarValue::to_array).collect::<Result<Vec<_>>>()?;
            merged.merge_batch(&states)?;
        }

        let expected = in_value_order(&values);
        assert_eq!(sum_of(&mut whole)?.to_bits(), expected.to_bits());
        assert_eq!(sum_of(&mut merged)?.to_bits(), expected.to_bits());
        Ok(())
    }
}
