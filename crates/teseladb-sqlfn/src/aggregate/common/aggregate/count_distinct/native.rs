// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Specialized implementation of `COUNT DISTINCT` for "Native" arrays such as
//! [`Int64Array`] and [`Float64Array`]
//!
//! [`Int64Array`]: teseladb_columns::array::Int64Array
//! [`Float64Array`]: teseladb_columns::array::Float64Array
use std::fmt::Debug;
use std::hash::Hash;
use std::mem::size_of_val;
use std::rc::Rc;
use teseladb_sqlplan::common::HashSet;

use teseladb_columns::array::Array;
use teseladb_columns::array::ArrayRef;
use teseladb_columns::array::BooleanArray;
use teseladb_columns::array::PrimitiveArray;
use teseladb_columns::array::types::ArrowPrimitiveType;
use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::hash_utils::RandomState;

use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::cast::{as_boolean_array, as_list_array, as_primitive_array};
use teseladb_sqlplan::common::utils::SingleRowListArrayBuilder;
use teseladb_sqlplan::common::utils::memory::estimate_memory_size;
use teseladb_sqlplan::expr_common::accumulator::Accumulator;

use crate::aggregate::common::utils::GenericDistinctBuffer;

/// Primitive distinct count accumulator.
#[derive(Debug)]
pub struct PrimitiveDistinctCountAccumulator<T>
where
    T: ArrowPrimitiveType,
    T::Native: Eq + Hash,
{
    values: HashSet<T::Native, RandomState>,
    data_type: DataType,
}

impl<T> PrimitiveDistinctCountAccumulator<T>
where
    T: ArrowPrimitiveType,
    T::Native: Eq + Hash,
{
    /// Makes it with its signature.
    pub fn new(data_type: &DataType) -> Self {
        Self { values: HashSet::default(), data_type: data_type.clone() }
    }
}

impl<T> Accumulator for PrimitiveDistinctCountAccumulator<T>
where
    T: ArrowPrimitiveType + Debug,
    T::Native: Eq + Hash,
{
    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        let arr = Rc::new(
            PrimitiveArray::<T>::from_iter_values(self.values.iter().copied())
                .with_data_type(self.data_type.clone()),
        );
        Ok(vec![SingleRowListArrayBuilder::new(arr).build_list_scalar()])
    }

    #[inline(never)]
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if values.is_empty() {
            return Ok(());
        }

        let arr = as_primitive_array::<T>(&values[0])?;
        if arr.null_count() == 0 {
            // Fast path: no nulls, so skip the per-element validity check and
            // insert directly from the values buffer (mirrors `merge_batch`).
            self.values.extend(arr.values().iter().copied());
        } else {
            arr.iter().flatten().for_each(|value| {
                self.values.insert(value);
            });
        }

        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if states.is_empty() {
            return Ok(());
        }
        assert_eq!(states.len(), 1, "count_distinct states must be single array");

        let arr = as_list_array(&states[0])?;
        arr.iter().try_for_each(|maybe_list| {
            if let Some(list) = maybe_list {
                let list = as_primitive_array::<T>(&list)?;
                self.values.extend(list.values())
            }
            Ok(())
        })
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        Ok(ScalarValue::Int64(Some(self.values.len() as i64)))
    }

    fn size(&self) -> usize {
        let num_elements = self.values.len();
        let fixed_size = size_of_val(self) + size_of_val(&self.values);

        estimate_memory_size::<T::Native>(num_elements, fixed_size).unwrap()
    }
}

/// Float distinct count accumulator.
#[derive(Debug)]
pub struct FloatDistinctCountAccumulator<T: ArrowPrimitiveType> {
    values: GenericDistinctBuffer<T>,
}

impl<T: ArrowPrimitiveType> FloatDistinctCountAccumulator<T> {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { values: GenericDistinctBuffer::new(T::DATA_TYPE) }
    }
}

impl<T: ArrowPrimitiveType> Default for FloatDistinctCountAccumulator<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ArrowPrimitiveType + Debug> Accumulator for FloatDistinctCountAccumulator<T> {
    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        self.values.state()
    }

    #[inline(never)]
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        self.values.update_batch(values)
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        self.values.merge_batch(states)
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        Ok(ScalarValue::Int64(Some(self.values.values.len() as i64)))
    }

    fn size(&self) -> usize {
        size_of_val(self) + self.values.size()
    }
}

/// Optimized COUNT DISTINCT accumulator for u8 using a bool array.
/// Uses 256 bytes to track all possible u8 values.
#[derive(Debug)]
pub struct BoolArray256DistinctCountAccumulator {
    seen: [bool; 256],
}

impl BoolArray256DistinctCountAccumulator {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { seen: [false; 256] }
    }

    #[inline]
    fn count(&self) -> i64 {
        self.seen.iter().filter(|&&b| b).count() as i64
    }
}

impl Default for BoolArray256DistinctCountAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl Accumulator for BoolArray256DistinctCountAccumulator {
    #[inline(never)]
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if values.is_empty() {
            return Ok(());
        }

        let arr = as_primitive_array::<teseladb_columns::datatypes::UInt8Type>(&values[0])?;
        for value in arr.iter().flatten() {
            self.seen[value as usize] = true;
        }
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if states.is_empty() {
            return Ok(());
        }

        let arr = as_list_array(&states[0])?;
        arr.iter().try_for_each(|maybe_list| {
            if let Some(list) = maybe_list {
                let list = as_primitive_array::<teseladb_columns::datatypes::UInt8Type>(&list)?;
                for value in list.values().iter() {
                    self.seen[*value as usize] = true;
                }
            }
            Ok(())
        })
    }

    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        let values: Vec<u8> = self
            .seen
            .iter()
            .enumerate()
            .filter_map(|(idx, &seen)| if seen { Some(idx as u8) } else { None })
            .collect();

        let arr = Rc::new(
            PrimitiveArray::<teseladb_columns::datatypes::UInt8Type>::from_iter_values(values),
        );
        Ok(vec![SingleRowListArrayBuilder::new(arr).build_list_scalar()])
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        Ok(ScalarValue::Int64(Some(self.count())))
    }

    fn size(&self) -> usize {
        size_of_val(self) + 256
    }
}

/// Optimized COUNT DISTINCT accumulator for i8 using a bool array.
/// Uses 256 bytes to track all possible i8 values (mapped to 0..255).
#[derive(Debug)]
pub struct BoolArray256DistinctCountAccumulatorI8 {
    seen: [bool; 256],
}

impl BoolArray256DistinctCountAccumulatorI8 {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { seen: [false; 256] }
    }

    #[inline]
    fn count(&self) -> i64 {
        self.seen.iter().filter(|&&b| b).count() as i64
    }
}

impl Default for BoolArray256DistinctCountAccumulatorI8 {
    fn default() -> Self {
        Self::new()
    }
}

impl Accumulator for BoolArray256DistinctCountAccumulatorI8 {
    #[inline(never)]
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if values.is_empty() {
            return Ok(());
        }

        let arr = as_primitive_array::<teseladb_columns::datatypes::Int8Type>(&values[0])?;
        for value in arr.iter().flatten() {
            self.seen[value as u8 as usize] = true;
        }
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if states.is_empty() {
            return Ok(());
        }

        let arr = as_list_array(&states[0])?;
        arr.iter().try_for_each(|maybe_list| {
            if let Some(list) = maybe_list {
                let list = as_primitive_array::<teseladb_columns::datatypes::Int8Type>(&list)?;
                for value in list.values().iter() {
                    self.seen[*value as u8 as usize] = true;
                }
            }
            Ok(())
        })
    }

    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        let values: Vec<i8> = self
            .seen
            .iter()
            .enumerate()
            .filter_map(|(idx, &seen)| if seen { Some(idx as u8 as i8) } else { None })
            .collect();

        let arr = Rc::new(
            PrimitiveArray::<teseladb_columns::datatypes::Int8Type>::from_iter_values(values),
        );
        Ok(vec![SingleRowListArrayBuilder::new(arr).build_list_scalar()])
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        Ok(ScalarValue::Int64(Some(self.count())))
    }

    fn size(&self) -> usize {
        size_of_val(self) + 256
    }
}

/// Optimized COUNT DISTINCT accumulator for u16 using a 65536-bit bitmap.
/// Uses 8KB (1024 x u64) to track all possible u16 values.
#[derive(Debug)]
pub struct Bitmap65536DistinctCountAccumulator {
    bitmap: Box<[u64; 1024]>,
}

impl Bitmap65536DistinctCountAccumulator {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { bitmap: Box::new([0; 1024]) }
    }

    #[inline]
    fn set_bit(&mut self, value: u16) {
        let word = (value / 64) as usize;
        let bit = value % 64;
        self.bitmap[word] |= 1u64 << bit;
    }

    #[inline]
    fn count(&self) -> i64 {
        self.bitmap.iter().map(|w| w.count_ones() as i64).sum()
    }
}

impl Default for Bitmap65536DistinctCountAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl Accumulator for Bitmap65536DistinctCountAccumulator {
    #[inline(never)]
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if values.is_empty() {
            return Ok(());
        }

        let arr = as_primitive_array::<teseladb_columns::datatypes::UInt16Type>(&values[0])?;
        for value in arr.iter().flatten() {
            self.set_bit(value);
        }
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if states.is_empty() {
            return Ok(());
        }

        let arr = as_list_array(&states[0])?;
        arr.iter().try_for_each(|maybe_list| {
            if let Some(list) = maybe_list {
                let list = as_primitive_array::<teseladb_columns::datatypes::UInt16Type>(&list)?;
                for value in list.values().iter() {
                    self.set_bit(*value);
                }
            }
            Ok(())
        })
    }

    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        let mut values = Vec::new();
        for (word_idx, &word) in self.bitmap.iter().enumerate() {
            if word != 0 {
                for bit in 0..64 {
                    if (word & (1u64 << bit)) != 0 {
                        values.push((word_idx as u16) * 64 + bit);
                    }
                }
            }
        }

        let arr = Rc::new(
            PrimitiveArray::<teseladb_columns::datatypes::UInt16Type>::from_iter_values(values),
        );
        Ok(vec![SingleRowListArrayBuilder::new(arr).build_list_scalar()])
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        Ok(ScalarValue::Int64(Some(self.count())))
    }

    fn size(&self) -> usize {
        size_of_val(self) + 8192
    }
}

/// Optimized COUNT DISTINCT accumulator for i16 using a 65536-bit bitmap.
/// Uses 8KB (1024 x u64) to track all possible i16 values (mapped to 0..65535).
#[derive(Debug)]
pub struct Bitmap65536DistinctCountAccumulatorI16 {
    bitmap: Box<[u64; 1024]>,
}

impl Bitmap65536DistinctCountAccumulatorI16 {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { bitmap: Box::new([0; 1024]) }
    }

    #[inline]
    fn set_bit(&mut self, value: i16) {
        let idx = value as u16;
        let word = (idx / 64) as usize;
        let bit = idx % 64;
        self.bitmap[word] |= 1u64 << bit;
    }

    #[inline]
    fn count(&self) -> i64 {
        self.bitmap.iter().map(|w| w.count_ones() as i64).sum()
    }
}

impl Default for Bitmap65536DistinctCountAccumulatorI16 {
    fn default() -> Self {
        Self::new()
    }
}

impl Accumulator for Bitmap65536DistinctCountAccumulatorI16 {
    #[inline(never)]
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if values.is_empty() {
            return Ok(());
        }

        let arr = as_primitive_array::<teseladb_columns::datatypes::Int16Type>(&values[0])?;
        for value in arr.iter().flatten() {
            self.set_bit(value);
        }
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if states.is_empty() {
            return Ok(());
        }

        let arr = as_list_array(&states[0])?;
        arr.iter().try_for_each(|maybe_list| {
            if let Some(list) = maybe_list {
                let list = as_primitive_array::<teseladb_columns::datatypes::Int16Type>(&list)?;
                for value in list.values().iter() {
                    self.set_bit(*value);
                }
            }
            Ok(())
        })
    }

    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        let mut values = Vec::new();
        for (word_idx, &word) in self.bitmap.iter().enumerate() {
            if word != 0 {
                for bit in 0..64 {
                    if (word & (1u64 << bit)) != 0 {
                        values.push(((word_idx as u16) * 64 + bit) as i16);
                    }
                }
            }
        }

        let arr = Rc::new(
            PrimitiveArray::<teseladb_columns::datatypes::Int16Type>::from_iter_values(values),
        );
        Ok(vec![SingleRowListArrayBuilder::new(arr).build_list_scalar()])
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        Ok(ScalarValue::Int64(Some(self.count())))
    }

    fn size(&self) -> usize {
        size_of_val(self) + 8192
    }
}

/// Optimized COUNT DISTINCT accumulator for `Boolean` using two flags.
///
/// Tracks whether `false` and `true` have been observed; nulls are skipped.
/// Result is always 0, 1, or 2.
#[derive(Debug)]
pub struct BooleanDistinctCountAccumulator {
    has_seen_false: bool,
    has_seen_true: bool,
}

impl BooleanDistinctCountAccumulator {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { has_seen_false: false, has_seen_true: false }
    }

    #[inline]
    fn seen_both(&self) -> bool {
        self.has_seen_false && self.has_seen_true
    }

    #[inline]
    fn count(&self) -> i64 {
        (self.has_seen_false as u8 + self.has_seen_true as u8) as i64
    }

    /// Update flags from a `BooleanArray`, short-circuiting per-flag once set.
    #[inline]
    fn observe(&mut self, arr: &BooleanArray) {
        if !self.has_seen_false && arr.has_false() {
            self.has_seen_false = true;
        }
        if !self.has_seen_true && arr.has_true() {
            self.has_seen_true = true;
        }
    }
}

impl Default for BooleanDistinctCountAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

impl Accumulator for BooleanDistinctCountAccumulator {
    fn update_batch(&mut self, values: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if values.is_empty() || self.seen_both() {
            return Ok(());
        }

        let arr = as_boolean_array(&values[0])?;
        self.observe(arr);
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> teseladb_sqlplan::common::Result<()> {
        if states.is_empty() || self.seen_both() {
            return Ok(());
        }

        let arr = as_list_array(&states[0])?;
        arr.iter().try_for_each(|maybe_list| {
            if self.seen_both() {
                return Ok(());
            }
            if let Some(list) = maybe_list {
                self.observe(as_boolean_array(&list)?);
            }
            Ok(())
        })
    }

    fn state(&mut self) -> teseladb_sqlplan::common::Result<Vec<ScalarValue>> {
        let mut values: Vec<bool> = Vec::with_capacity(2);
        if self.has_seen_false {
            values.push(false);
        }
        if self.has_seen_true {
            values.push(true);
        }

        let arr = Rc::new(BooleanArray::from(values));
        Ok(vec![SingleRowListArrayBuilder::new(arr).build_list_scalar()])
    }

    fn evaluate(&mut self) -> teseladb_sqlplan::common::Result<ScalarValue> {
        Ok(ScalarValue::Int64(Some(self.count())))
    }

    fn size(&self) -> usize {
        size_of_val(self)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_columns::array::Int64Array;
    use teseladb_columns::datatypes::Int64Type;

    #[test]
    fn update_batch_null_free_fast_path_agrees_with_general_path() {
        // The null-free fast path must produce the same distinct set as the
        // general (validity-checking) path.
        let dense: ArrayRef = Rc::new(Int64Array::from(vec![1, 2, 3, 2, 1]));
        let sparse: ArrayRef = Rc::new(Int64Array::from(vec![
            Some(1),
            None,
            Some(2),
            None,
            Some(3),
            Some(2),
            Some(1),
        ]));

        let mut dense_acc = PrimitiveDistinctCountAccumulator::<Int64Type>::new(&DataType::Int64);
        dense_acc.update_batch(std::slice::from_ref(&dense)).unwrap();

        let mut sparse_acc = PrimitiveDistinctCountAccumulator::<Int64Type>::new(&DataType::Int64);
        sparse_acc.update_batch(std::slice::from_ref(&sparse)).unwrap();

        // Both should count the 3 distinct non-null values {1, 2, 3}.
        assert_eq!(dense_acc.evaluate().unwrap(), ScalarValue::Int64(Some(3)));
        assert_eq!(sparse_acc.evaluate().unwrap(), ScalarValue::Int64(Some(3)));
    }

    use teseladb_columns::array::{
        Float64Array, Int8Array, Int16Array, ListArray, UInt8Array, UInt16Array,
    };
    use teseladb_columns::datatypes::{Field, Float64Type};
    use teseladb_sqlplan::common::Result;

    /// The partial state of `accumulator` as the arrays the exchange carries.
    fn state_arrays(accumulator: &mut dyn Accumulator) -> Result<Vec<ArrayRef>> {
        accumulator.state()?.iter().map(ScalarValue::to_array).collect()
    }

    /// A list column of one null row, as a state that carries nothing.
    fn null_state(item: DataType) -> ArrayRef {
        Rc::new(ListArray::new_null(Rc::new(Field::new_list_field(item, true)), 1))
    }

    /// Feeds `input` to an accumulator made by `make`, checks the count, then merges its state (and a null state
    /// and no state at all) into another one, which must count the same.
    fn counts_and_merges(
        make: impl Fn() -> Box<dyn Accumulator>,
        input: ArrayRef,
        expected: i64,
    ) -> Result<()> {
        let item = input.data_type().clone();
        let mut accumulator = make();
        accumulator.update_batch(&[])?;
        assert_eq!(accumulator.evaluate()?, ScalarValue::Int64(Some(0)));
        accumulator.update_batch(&[input])?;
        assert_eq!(accumulator.evaluate()?, ScalarValue::Int64(Some(expected)));
        assert!(accumulator.size() > 0, "an accumulator reports the memory it holds");

        let mut merged = make();
        merged.merge_batch(&[])?;
        merged.merge_batch(&[null_state(item)])?;
        assert_eq!(merged.evaluate()?, ScalarValue::Int64(Some(0)));
        merged.merge_batch(&state_arrays(accumulator.as_mut())?)?;
        assert_eq!(merged.evaluate()?, ScalarValue::Int64(Some(expected)));
        // A state that comes back merges to the same set.
        let mut again = make();
        again.merge_batch(&state_arrays(merged.as_mut())?)?;
        assert_eq!(again.evaluate()?, ScalarValue::Int64(Some(expected)));
        Ok(())
    }

    #[test]
    fn the_small_integer_accumulators_count_each_value_once_and_merge_their_sets() -> Result<()> {
        counts_and_merges(
            || Box::new(BoolArray256DistinctCountAccumulator::default()),
            Rc::new(UInt8Array::from(vec![Some(0), Some(255), None, Some(7), Some(255)])),
            3,
        )?;
        counts_and_merges(
            || Box::new(BoolArray256DistinctCountAccumulatorI8::default()),
            Rc::new(Int8Array::from(vec![
                Some(-128),
                Some(127),
                None,
                Some(-1),
                Some(0),
                Some(-1),
            ])),
            4,
        )?;
        counts_and_merges(
            || Box::new(Bitmap65536DistinctCountAccumulator::default()),
            Rc::new(UInt16Array::from(vec![Some(0), Some(65_535), Some(64), None, Some(64)])),
            3,
        )?;
        counts_and_merges(
            || Box::new(Bitmap65536DistinctCountAccumulatorI16::default()),
            Rc::new(Int16Array::from(vec![Some(-32_768), Some(32_767), Some(-1), None, Some(-1)])),
            3,
        )
    }

    #[test]
    fn the_float_and_primitive_accumulators_merge_their_sets() -> Result<()> {
        counts_and_merges(
            || Box::new(FloatDistinctCountAccumulator::<Float64Type>::default()),
            Rc::new(Float64Array::from(vec![Some(1.5), None, Some(1.5), Some(-0.0), Some(2.0)])),
            3,
        )?;
        counts_and_merges(
            || Box::new(PrimitiveDistinctCountAccumulator::<Int64Type>::new(&DataType::Int64)),
            Rc::new(Int64Array::from(vec![Some(9), None, Some(9), Some(-9)])),
            2,
        )
    }

    #[test]
    fn the_boolean_accumulator_counts_at_most_two_values() -> Result<()> {
        let make =
            || -> Box<dyn Accumulator> { Box::new(BooleanDistinctCountAccumulator::default()) };
        counts_and_merges(
            make,
            Rc::new(BooleanArray::from(vec![Some(true), None, Some(true)])),
            1,
        )?;
        counts_and_merges(make, Rc::new(BooleanArray::from(vec![Some(false), Some(false)])), 1)?;
        counts_and_merges(make, Rc::new(BooleanArray::from(vec![Some(false), Some(true)])), 2)?;

        // Once both values are seen, further batches and states change nothing.
        let mut both = make();
        both.update_batch(&[Rc::new(BooleanArray::from(vec![true, false]))])?;
        both.update_batch(&[Rc::new(BooleanArray::from(vec![true]))])?;
        let state = state_arrays(both.as_mut())?;
        both.merge_batch(&state)?;
        assert_eq!(both.evaluate()?, ScalarValue::Int64(Some(2)));

        // A state of several rows stops looking once both values have been seen.
        let mut only_false = make();
        only_false.update_batch(&[Rc::new(BooleanArray::from(vec![false]))])?;
        let mut only_true = make();
        only_true.update_batch(&[Rc::new(BooleanArray::from(vec![true]))])?;
        let rows = [
            state_arrays(only_false.as_mut())?.remove(0),
            state_arrays(only_true.as_mut())?.remove(0),
            null_state(DataType::Boolean),
        ];
        let refs: Vec<&dyn Array> = rows.iter().map(|row| row.as_ref()).collect();
        let lists = teseladb_columns::compute::concat(&refs).expect("lists of one type");
        let mut merged = make();
        merged.merge_batch(&[lists])?;
        assert_eq!(merged.evaluate()?, ScalarValue::Int64(Some(2)));
        Ok(())
    }
}
