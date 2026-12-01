// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_remove, array_remove_n, array_remove_all functions.

use crate::scalar::nested::utils;
use std::rc::Rc;
use teseladb_columns::array::{
    Array, ArrayRef, Capacities, GenericListArray, MutableArrayData, NullBufferBuilder,
    OffsetSizeTrait, Scalar, cast::AsArray, make_array, new_null_array,
};
use teseladb_columns::buffer::OffsetBuffer;
use teseladb_columns::datatypes::{DataType, FieldRef};
use teseladb_sqlplan::common::cast::as_int64_array;
use teseladb_sqlplan::common::utils::{ListCoercion, offset_span, offset_span_len};
use teseladb_sqlplan::common::{Result, ScalarValue, utils::take_function_args};
use teseladb_sqlplan::expr::{
    ArrayFunctionArgument, ArrayFunctionSignature, ColumnarValue, Documentation,
    ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignature, Volatility,
};
use teseladb_sqlplan::{exec_err, internal_err};

make_udf_expr_and_func!(
    ArrayRemove,
    array_remove,
    array element,
    "removes the first element from the array equal to the given value. NULL elements already in the array are preserved when removing a non-NULL value. If `element` evaluates to NULL, the result is NULL rather than removing NULL entries.",
    array_remove_udf
);

/// The SQL function `array_remove`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayRemove {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayRemove {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Removes the first element from the array equal to the given value. NULL elements already in the array are preserved when removing a non-NULL value. If `element` evaluates to NULL, the result is NULL rather than removing NULL entries.".to_string(), "array_remove(array, element)".to_string())
                .with_sql_example(r#"```sql
> select array_remove([1, 2, 2, 3, 2, 1, 4], 2);
+----------------------------------------------+
| array_remove(List([1,2,2,3,2,1,4]),Int64(2)) |
+----------------------------------------------+
| [1, 2, 3, 2, 1, 4]                           |
+----------------------------------------------+

> select array_remove([1, 2, NULL, 2, 4], 2);
+---------------------------------------------+
| array_remove(List([1,2,NULL,2,4]),Int64(2)) |
+---------------------------------------------+
| [1, NULL, 2, 4]                             |
+---------------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("element", "Element to be removed from the array.")
                .build()
        })
    }
}

impl Default for ArrayRemove {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayRemove {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::array_and_element(Volatility::Immutable),
            aliases: vec!["list_remove".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArrayRemove {
    fn name(&self) -> &str {
        "array_remove"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be used instead")
    }

    fn return_field_from_args(
        &self,
        args: teseladb_sqlplan::expr::ReturnFieldArgs,
    ) -> Result<FieldRef> {
        let array_field = args.arg_fields[0].as_ref().clone();
        let nullable = args.arg_fields.iter().any(|f| f.is_nullable());
        Ok(Rc::new(array_field.with_nullable(nullable)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [list_arg, element_arg] = take_function_args(self.name(), &args.args)?;
        let num_rows = args.number_rows;
        let list_array = list_arg.to_array(num_rows)?;
        match element_arg {
            ColumnarValue::Scalar(scalar_element)
                if !scalar_element.is_null() && !scalar_element.data_type().is_nested() =>
            {
                let result = array_remove_with_scalar_args(&list_array, scalar_element, 1i64)?;
                Ok(ColumnarValue::Array(result))
            }
            element_arg => {
                let element_array = element_arg.to_array(num_rows)?;
                let result = array_remove_internal(&list_array, &element_array, &[Some(1)])?;
                Ok(ColumnarValue::Array(result))
            }
        }
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

make_udf_expr_and_func!(
    ArrayRemoveN,
    array_remove_n,
    array element max,
    "removes the first `max` elements from the array equal to the given value. NULL elements already in the array are preserved when removing a non-NULL value. If `element` evaluates to NULL, the result is NULL rather than removing NULL entries.",
    array_remove_n_udf
);

/// The SQL function `array_remove_n`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayRemoveN {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayRemoveN {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Removes the first `max` elements from the array equal to the given value. NULL elements already in the array are preserved when removing a non-NULL value. If `element` evaluates to NULL, the result is NULL rather than removing NULL entries.".to_string(), "array_remove_n(array, element, max)".to_string())
                .with_sql_example(r#"```sql
> select array_remove_n([1, 2, 2, 3, 2, 1, 4], 2, 2);
+---------------------------------------------------------+
| array_remove_n(List([1,2,2,3,2,1,4]),Int64(2),Int64(2)) |
+---------------------------------------------------------+
| [1, 3, 2, 1, 4]                                         |
+---------------------------------------------------------+

> select array_remove_n([1, 2, NULL, 2, 4], 2, 2);
+--------------------------------------------------------+
| array_remove_n(List([1,2,NULL,2,4]),Int64(2),Int64(2)) |
+--------------------------------------------------------+
| [1, NULL, 4]                                           |
+--------------------------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("element", "Element to be removed from the array.")
                .with_argument("max", "Number of first occurrences to remove.")
                .build()
        })
    }
}

impl Default for ArrayRemoveN {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayRemoveN {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::new(
                TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
                    arguments: vec![
                        ArrayFunctionArgument::Array,
                        ArrayFunctionArgument::Element,
                        ArrayFunctionArgument::Index,
                    ],
                    array_coercion: Some(ListCoercion::FixedSizedListToList),
                }),
                Volatility::Immutable,
            ),
            aliases: vec!["list_remove_n".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArrayRemoveN {
    fn name(&self) -> &str {
        "array_remove_n"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be used instead")
    }

    fn return_field_from_args(
        &self,
        args: teseladb_sqlplan::expr::ReturnFieldArgs,
    ) -> Result<FieldRef> {
        let array_field = args.arg_fields[0].as_ref().clone();
        let nullable = args.arg_fields.iter().any(|f| f.is_nullable());
        Ok(Rc::new(array_field.with_nullable(nullable)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [list_arg, element_arg, max_arg] = take_function_args(self.name(), &args.args)?;
        let num_rows = args.number_rows;
        let list_array = list_arg.to_array(num_rows)?;
        match (element_arg, max_arg) {
            (ColumnarValue::Scalar(scalar_element), ColumnarValue::Scalar(scalar_max))
                if !scalar_element.is_null() && !scalar_element.data_type().is_nested() =>
            {
                let ScalarValue::Int64(Some(n)) = scalar_max else {
                    return Ok(ColumnarValue::Array(new_null_array(
                        list_array.data_type(),
                        num_rows,
                    )));
                };
                let result = array_remove_with_scalar_args(&list_array, scalar_element, *n)?;
                Ok(ColumnarValue::Array(result))
            }
            (element_arg, max_arg) => {
                let element_array = element_arg.to_array(num_rows)?;
                let max_array = max_arg.to_array(num_rows)?;
                let arr_n = as_int64_array(&max_array)?.iter().collect::<Vec<_>>();
                let result = array_remove_internal(&list_array, &element_array, &arr_n)?;
                Ok(ColumnarValue::Array(result))
            }
        }
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

make_udf_expr_and_func!(
    ArrayRemoveAll,
    array_remove_all,
    array element,
    "removes all elements from the array equal to the given value. NULL elements already in the array are preserved when removing a non-NULL value. If `element` evaluates to NULL, the result is NULL rather than removing NULL entries.",
    array_remove_all_udf
);

/// The SQL function `array_remove_all`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayRemoveAll {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayRemoveAll {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Removes all elements from the array equal to the given value. NULL elements already in the array are preserved when removing a non-NULL value. If `element` evaluates to NULL, the result is NULL rather than removing NULL entries.".to_string(), "array_remove_all(array, element)".to_string())
                .with_sql_example(r#"```sql
> select array_remove_all([1, 2, 2, 3, 2, 1, 4], 2);
+--------------------------------------------------+
| array_remove_all(List([1,2,2,3,2,1,4]),Int64(2)) |
+--------------------------------------------------+
| [1, 3, 1, 4]                                     |
+--------------------------------------------------+

> select array_remove_all([1, 2, NULL, 2, 4], 2);
+-------------------------------------------------+
| array_remove_all(List([1,2,NULL,2,4]),Int64(2)) |
+-------------------------------------------------+
| [1, NULL, 4]                                    |
+-------------------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("element", "Element to be removed from the array.")
                .build()
        })
    }
}

impl Default for ArrayRemoveAll {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayRemoveAll {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::array_and_element(Volatility::Immutable),
            aliases: vec!["list_remove_all".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArrayRemoveAll {
    fn name(&self) -> &str {
        "array_remove_all"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be used instead")
    }

    fn return_field_from_args(
        &self,
        args: teseladb_sqlplan::expr::ReturnFieldArgs,
    ) -> Result<FieldRef> {
        let array_field = args.arg_fields[0].as_ref().clone();
        let nullable = args.arg_fields.iter().any(|f| f.is_nullable());
        Ok(Rc::new(array_field.with_nullable(nullable)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [list_arg, element_arg] = take_function_args(self.name(), &args.args)?;
        let num_rows = args.number_rows;
        let list_array = list_arg.to_array(num_rows)?;
        match element_arg {
            ColumnarValue::Scalar(scalar_element)
                if !scalar_element.is_null() && !scalar_element.data_type().is_nested() =>
            {
                let result = array_remove_with_scalar_args(&list_array, scalar_element, i64::MAX)?;
                Ok(ColumnarValue::Array(result))
            }
            element_arg => {
                let element_array = element_arg.to_array(num_rows)?;
                let result = array_remove_internal(&list_array, &element_array, &[Some(i64::MAX)])?;
                Ok(ColumnarValue::Array(result))
            }
        }
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_remove_internal(
    array: &ArrayRef,
    element_array: &ArrayRef,
    arr_n: &[Option<i64>],
) -> Result<ArrayRef> {
    match array.data_type() {
        DataType::List(_) => {
            let list_array = array.as_list::<i32>();
            general_remove::<i32>(list_array, element_array, arr_n)
        }
        DataType::LargeList(_) => {
            let list_array = array.as_list::<i64>();
            general_remove::<i64>(list_array, element_array, arr_n)
        }
        DataType::Null => Ok(new_null_array(array.data_type(), array.len())),
        array_type => {
            exec_err!("array_remove_all does not support type '{array_type}'.")
        }
    }
}

/// Fast path for `array_remove` when the needle is a non-null, non-nested scalar.
/// Dispatches to the bulk `not_distinct` comparison kernel.
fn array_remove_with_scalar_args(
    array: &ArrayRef,
    scalar_needle: &ScalarValue,
    max_removals: i64,
) -> Result<ArrayRef> {
    match array.data_type() {
        DataType::List(_) => {
            let list_array = array.as_list::<i32>();
            general_remove_with_scalar::<i32>(list_array, scalar_needle, max_removals)
        }
        DataType::LargeList(_) => {
            let list_array = array.as_list::<i64>();
            general_remove_with_scalar::<i64>(list_array, scalar_needle, max_removals)
        }
        DataType::Null => Ok(new_null_array(array.data_type(), array.len())),
        array_type => exec_err!(
            "array_remove/array_remove_n/array_remove_all does not support type '{array_type}'."
        ),
    }
}

/// For each element of `list_array[i]`, removed up to `arr_n[i]` occurrences
/// of `element_array[i]`.
///
/// The type of each **element** in `list_array` must be the same as the type of
/// `element_array`. This function also handles nested arrays
/// ([`teseladb_columns::array::ListArray`] of [`teseladb_columns::array::ListArray`]s)
///
/// For example, when called to remove a list array (where each element is a
/// list of int32s, the second argument are int32 arrays, and the
/// third argument is the number of occurrences to remove
///
/// ```text
/// general_remove(
///   [1, 2, 3, 2], 2, 1    ==> [1, 3, 2]   (only the first 2 is removed)
///   [4, 5, 6, 5], 5, 2    ==> [4, 6]  (both 5s are removed)
/// )
/// ```
fn general_remove<OffsetSize: OffsetSizeTrait>(
    list_array: &GenericListArray<OffsetSize>,
    element_array: &ArrayRef,
    arr_n: &[Option<i64>],
) -> Result<ArrayRef> {
    let original_data = list_array.values().to_data();
    // Build up the offsets for the final output array
    let mut offsets = Vec::<OffsetSize>::with_capacity(list_array.len() + 1);
    offsets.push(OffsetSize::zero());

    let mut mutable = MutableArrayData::with_capacities(
        vec![&original_data],
        false,
        Capacities::Array(offset_span_len(list_array.offsets())),
    );
    let mut valid = NullBufferBuilder::new(list_array.len());

    for (row_index, offset_window) in list_array.offsets().windows(2).enumerate() {
        if list_array.is_null(row_index) || element_array.is_null(row_index) {
            offsets.push(offsets[row_index]);
            valid.append_null();
            continue;
        }

        let n = if arr_n.len() == 1 { arr_n[0] } else { arr_n[row_index] };
        let Some(n) = n else {
            offsets.push(offsets[row_index]);
            valid.append_null();
            continue;
        };

        let start = offset_window[0].to_usize().unwrap();
        let end = offset_window[1].to_usize().unwrap();

        // compare each element in the list, `false` means the element matches and should be removed
        let eq_array = utils::compare_element_to_list(
            &list_array.value(row_index),
            element_array,
            row_index,
            false,
        )?;

        let num_to_remove = eq_array.false_count();

        // Fast path: no elements to remove, copy entire row
        if num_to_remove == 0 {
            mutable.try_extend(0, start, end)?;
            offsets.push(offsets[row_index] + OffsetSize::usize_as(end - start));
            valid.append_non_null();
            continue;
        }

        // Remove at most `n` matching elements
        let max_removals = n.min(num_to_remove as i64);
        let mut removed = 0i64;
        let mut copied = 0usize;
        // marks the beginning of a range of elements pending to be copied.
        let mut pending_batch_to_retain: Option<usize> = None;
        for (i, keep) in eq_array.iter().enumerate() {
            if keep == Some(false) && removed < max_removals {
                // Flush pending batch before skipping this element
                if let Some(bs) = pending_batch_to_retain {
                    mutable.try_extend(0, start + bs, start + i)?;
                    copied += i - bs;
                    pending_batch_to_retain = None;
                }
                removed += 1;
            } else if pending_batch_to_retain.is_none() {
                pending_batch_to_retain = Some(i);
            }
        }

        // Flush remaining batch
        if let Some(bs) = pending_batch_to_retain {
            mutable.try_extend(0, start + bs, start + eq_array.len())?;
            copied += eq_array.len() - bs;
        }

        offsets.push(offsets[row_index] + OffsetSize::usize_as(copied));
        valid.append_non_null();
    }

    let new_values = make_array(mutable.freeze());
    Ok(Rc::new(GenericListArray::<OffsetSize>::try_new(
        Rc::clone(list_array.value_field()),
        OffsetBuffer::new(offsets.into()),
        new_values,
        valid.finish(),
    )?))
}

/// For each element of `list_array[i]`, removes up to `max_removals` occurrences
/// of the scalar needle.
///
/// This is a specialized version of `general_remove` for scalar elements that
/// uses bulk comparison for better performance.
fn general_remove_with_scalar<OffsetSize: OffsetSizeTrait>(
    list_array: &GenericListArray<OffsetSize>,
    scalar_needle: &ScalarValue,
    max_removals: i64,
) -> Result<ArrayRef> {
    if max_removals <= 0 {
        return Ok(Rc::new(list_array.clone()));
    }

    let list_offsets = list_array.offsets();
    let (first_offset, values_range_len) = offset_span(list_offsets);
    let values_slice = list_array.values().slice(first_offset, values_range_len);
    let original_data = values_slice.to_data();
    let mut offsets = Vec::<OffsetSize>::with_capacity(list_array.len() + 1);
    offsets.push(OffsetSize::zero());

    let mut mutable = MutableArrayData::with_capacities(
        vec![&original_data],
        false,
        Capacities::Array(original_data.len()),
    );
    let nulls = list_array.nulls().cloned();
    let needle = scalar_needle.to_array_of_size(1)?;
    let remove_mask =
        teseladb_columns::compute::ord::cmp::not_distinct(&values_slice, &Scalar::new(needle))?;
    let remove_bits = remove_mask.values();

    for (row_index, offset_window) in list_offsets.windows(2).enumerate() {
        if nulls.as_ref().is_some_and(|nulls| nulls.is_null(row_index)) {
            offsets.push(offsets[row_index]);
            continue;
        }

        let start = offset_window[0].to_usize().unwrap() - first_offset;
        let end = offset_window[1].to_usize().unwrap() - first_offset;
        let row_len = end - start;

        let row_remove_bits = remove_bits.slice(start, row_len);
        let num_to_remove = row_remove_bits.count_set_bits();

        if num_to_remove == 0 {
            mutable.try_extend(0, start, end)?;
            offsets.push(offsets[row_index] + OffsetSize::usize_as(row_len));
            continue;
        }

        let removals_to_apply = max_removals.min(num_to_remove as i64) as usize;

        // Iterate only over the removal positions via set_indices. This is
        // efficient when the number of removals is small relative to the row
        // length (common case), since it skips over retained elements.
        let mut removed = 0usize;
        let mut copied = 0usize;
        let mut prev_end = start;
        for remove_pos in row_remove_bits.set_indices() {
            let abs_pos = start + remove_pos;
            if abs_pos > prev_end {
                mutable.try_extend(0, prev_end, abs_pos)?;
                copied += abs_pos - prev_end;
            }
            prev_end = abs_pos + 1;
            removed += 1;
            if removed == removals_to_apply {
                break;
            }
        }
        // Copy the remaining tail after the last removal
        if prev_end < end {
            mutable.try_extend(0, prev_end, end)?;
            copied += end - prev_end;
        }

        offsets.push(offsets[row_index] + OffsetSize::usize_as(copied));
    }

    let new_values = make_array(mutable.freeze());
    Ok(Rc::new(GenericListArray::<OffsetSize>::try_new(
        Rc::clone(list_array.value_field()),
        OffsetBuffer::new(offsets.into()),
        new_values,
        nulls,
    )?))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::scalar::nested::remove::{ArrayRemove, ArrayRemoveAll, ArrayRemoveN};
    use std::ops::Deref;
    use std::rc::Rc;
    use teseladb_columns::array::{
        Array, ArrayRef, AsArray, GenericListArray, Int32Array, Int64Array, ListArray,
        OffsetSizeTrait,
    };
    use teseladb_columns::buffer::{NullBuffer, ScalarBuffer};
    use teseladb_columns::datatypes::{DataType, Field, Int32Type};
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr::{ReturnFieldArgs, ScalarFunctionArgs, ScalarUDFImpl};
    use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;

    #[test]
    fn test_array_remove_nullability() {
        for nullability in [true, false] {
            for item_nullability in [true, false] {
                for element_nullability in [true, false] {
                    let input_field = Rc::new(Field::new(
                        "num",
                        DataType::new_list(DataType::Int32, item_nullability),
                        nullability,
                    ));
                    let args_fields = vec![
                        Rc::clone(&input_field),
                        Rc::new(Field::new("a", DataType::Int32, element_nullability)),
                    ];
                    let scalar_args = vec![None, Some(&ScalarValue::Int32(Some(1)))];

                    let result = ArrayRemove::new()
                        .return_field_from_args(ReturnFieldArgs {
                            arg_fields: &args_fields,
                            scalar_arguments: &scalar_args,
                        })
                        .unwrap();

                    let expected = Rc::new(
                        input_field
                            .as_ref()
                            .clone()
                            .with_nullable(nullability || element_nullability),
                    );

                    assert_eq!(result, expected);
                }
            }
        }
    }

    #[test]
    fn test_array_remove_n_nullability() {
        for nullability in [true, false] {
            for item_nullability in [true, false] {
                for element_nullability in [true, false] {
                    for count_nullability in [true, false] {
                        let input_field = Rc::new(Field::new(
                            "num",
                            DataType::new_list(DataType::Int32, item_nullability),
                            nullability,
                        ));
                        let args_fields = vec![
                            Rc::clone(&input_field),
                            Rc::new(Field::new("a", DataType::Int32, element_nullability)),
                            Rc::new(Field::new("b", DataType::Int64, count_nullability)),
                        ];
                        let scalar_args = vec![
                            None,
                            Some(&ScalarValue::Int32(Some(1))),
                            Some(&ScalarValue::Int64(Some(1))),
                        ];

                        let result = ArrayRemoveN::new()
                            .return_field_from_args(ReturnFieldArgs {
                                arg_fields: &args_fields,
                                scalar_arguments: &scalar_args,
                            })
                            .unwrap();

                        let expected_nullable =
                            nullability || element_nullability || count_nullability;
                        let expected =
                            Rc::new(input_field.as_ref().clone().with_nullable(expected_nullable));

                        assert_eq!(result, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn test_array_remove_all_nullability() {
        for nullability in [true, false] {
            for item_nullability in [true, false] {
                for element_nullability in [true, false] {
                    let input_field = Rc::new(Field::new(
                        "num",
                        DataType::new_list(DataType::Int32, item_nullability),
                        nullability,
                    ));
                    let args_fields = vec![
                        Rc::clone(&input_field),
                        Rc::new(Field::new("a", DataType::Int32, element_nullability)),
                    ];
                    let scalar_args = vec![None, Some(&ScalarValue::Int32(Some(1)))];
                    let result = ArrayRemoveAll::new()
                        .return_field_from_args(ReturnFieldArgs {
                            arg_fields: &args_fields,
                            scalar_arguments: &scalar_args,
                        })
                        .unwrap();

                    let expected = Rc::new(
                        input_field
                            .as_ref()
                            .clone()
                            .with_nullable(nullability || element_nullability),
                    );

                    assert_eq!(result, expected);
                }
            }
        }
    }

    fn ensure_field_nullability<O: OffsetSizeTrait>(
        field_nullable: bool,
        list: GenericListArray<O>,
    ) -> GenericListArray<O> {
        let (field, offsets, values, nulls) = list.into_parts();

        if field.is_nullable() == field_nullable {
            return GenericListArray::new(field, offsets, values, nulls);
        }
        if !field_nullable {
            assert_eq!(nulls, None);
        }

        let field = Rc::new(field.deref().clone().with_nullable(field_nullable));

        GenericListArray::new(field, offsets, values, nulls)
    }

    #[test]
    fn test_array_remove_non_nullable() {
        let input_list = Rc::new(ensure_field_nullability(
            false,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(([1, 2, 2, 3, 2, 1, 4]).iter().copied().map(Some)),
                Some(([42, 2, 55, 63, 2]).iter().copied().map(Some)),
            ]),
        ));
        let expected_list = ensure_field_nullability(
            false,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(([1, 2, 3, 2, 1, 4]).iter().copied().map(Some)),
                Some(([42, 55, 63, 2]).iter().copied().map(Some)),
            ]),
        );

        let element_to_remove = ScalarValue::Int32(Some(2));

        assert_array_remove(input_list, expected_list, element_to_remove);
    }

    #[test]
    fn test_array_remove_nullable() {
        let input_list = Rc::new(ensure_field_nullability(
            true,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), Some(2), Some(2), Some(3), None, Some(1), Some(4)]),
                Some(vec![Some(42), Some(2), None, Some(63), Some(2)]),
            ]),
        ));
        let expected_list = ensure_field_nullability(
            true,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), Some(2), Some(3), None, Some(1), Some(4)]),
                Some(vec![Some(42), None, Some(63), Some(2)]),
            ]),
        );

        let element_to_remove = ScalarValue::Int32(Some(2));

        assert_array_remove(input_list, expected_list, element_to_remove);
    }

    fn assert_array_remove(
        input_list: ArrayRef,
        expected_list: GenericListArray<i32>,
        element_to_remove: ScalarValue,
    ) {
        assert_eq!(input_list.data_type(), expected_list.data_type());
        assert_eq!(expected_list.value_type(), element_to_remove.data_type());
        let input_list_len = input_list.len();
        let input_list_data_type = input_list.data_type().clone();

        let udf = ArrayRemove::new();
        let args_fields = vec![
            Rc::new(Field::new("num", input_list.data_type().clone(), false)),
            Rc::new(Field::new("el", element_to_remove.data_type(), element_to_remove.is_null())),
        ];
        let scalar_args = vec![None, Some(&element_to_remove)];

        let return_field = udf
            .return_field_from_args(ReturnFieldArgs {
                arg_fields: &args_fields,
                scalar_arguments: &scalar_args,
            })
            .unwrap();

        let result = udf
            .invoke_with_args(ScalarFunctionArgs {
                args: vec![
                    ColumnarValue::Array(input_list),
                    ColumnarValue::Scalar(element_to_remove),
                ],
                arg_fields: args_fields,
                number_rows: input_list_len,
                return_field,
                config_options: Rc::new(Default::default()),
            })
            .unwrap();

        assert_eq!(result.data_type(), input_list_data_type);
        match result {
            ColumnarValue::Array(array) => {
                let result_list = array.as_list::<i32>();
                assert_eq!(result_list, &expected_list);
            }
            _ => panic!("Expected ColumnarValue::Array"),
        }
    }

    #[test]
    fn test_array_remove_n_non_nullable() {
        let input_list = Rc::new(ensure_field_nullability(
            false,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(([1, 2, 2, 3, 2, 1, 4]).iter().copied().map(Some)),
                Some(([42, 2, 55, 63, 2]).iter().copied().map(Some)),
            ]),
        ));
        let expected_list = ensure_field_nullability(
            false,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(([1, 3, 2, 1, 4]).iter().copied().map(Some)),
                Some(([42, 55, 63]).iter().copied().map(Some)),
            ]),
        );

        let element_to_remove = ScalarValue::Int32(Some(2));

        assert_array_remove_n(input_list, expected_list, element_to_remove, 2);
    }

    #[test]
    fn test_array_remove_n_nullable() {
        let input_list = Rc::new(ensure_field_nullability(
            true,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), Some(2), Some(2), Some(3), None, Some(1), Some(4)]),
                Some(vec![Some(42), Some(2), None, Some(63), Some(2)]),
            ]),
        ));
        let expected_list = ensure_field_nullability(
            true,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), Some(3), None, Some(1), Some(4)]),
                Some(vec![Some(42), None, Some(63)]),
            ]),
        );

        let element_to_remove = ScalarValue::Int32(Some(2));

        assert_array_remove_n(input_list, expected_list, element_to_remove, 2);
    }

    #[test]
    fn test_array_remove_n_null_count_returns_null() {
        let array: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(2), Some(2)]),
            Some(vec![Some(4), Some(2)]),
        ]));
        let element: ArrayRef = Rc::new(Int32Array::from(vec![2, 2]));
        let max: ArrayRef = Rc::new(Int64Array::new(
            ScalarBuffer::from(vec![1, 1]),
            Some(NullBuffer::from(vec![true, false])),
        ));

        let udf = ArrayRemoveN::new();
        let args_fields = vec![
            Rc::new(Field::new("num", array.data_type().clone(), false)),
            Rc::new(Field::new("el", DataType::Int32, false)),
            Rc::new(Field::new("count", DataType::Int64, true)),
        ];
        let scalar_args = vec![None, None, None];
        let return_field = udf
            .return_field_from_args(ReturnFieldArgs {
                arg_fields: &args_fields,
                scalar_arguments: &scalar_args,
            })
            .unwrap();
        let result = udf
            .invoke_with_args(ScalarFunctionArgs {
                args: vec![
                    ColumnarValue::Array(array),
                    ColumnarValue::Array(element),
                    ColumnarValue::Array(max),
                ],
                arg_fields: args_fields,
                number_rows: 2,
                return_field,
                config_options: Rc::new(Default::default()),
            })
            .unwrap();
        let expected = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(2)]),
            None,
        ]);

        match result {
            ColumnarValue::Array(array) => {
                assert_eq!(array.as_list::<i32>(), &expected);
            }
            _ => panic!("Expected ColumnarValue::Array"),
        }
    }

    fn assert_array_remove_n(
        input_list: ArrayRef,
        expected_list: GenericListArray<i32>,
        element_to_remove: ScalarValue,
        n: i64,
    ) {
        assert_eq!(input_list.data_type(), expected_list.data_type());
        assert_eq!(expected_list.value_type(), element_to_remove.data_type());
        let input_list_len = input_list.len();
        let input_list_data_type = input_list.data_type().clone();

        let count_scalar = ScalarValue::Int64(Some(n));

        let udf = ArrayRemoveN::new();
        let args_fields = vec![
            Rc::new(Field::new("num", input_list.data_type().clone(), false)),
            Rc::new(Field::new("el", element_to_remove.data_type(), element_to_remove.is_null())),
            Rc::new(Field::new("count", DataType::Int64, false)),
        ];
        let scalar_args = vec![None, Some(&element_to_remove), Some(&count_scalar)];

        let return_field = udf
            .return_field_from_args(ReturnFieldArgs {
                arg_fields: &args_fields,
                scalar_arguments: &scalar_args,
            })
            .unwrap();

        let result = udf
            .invoke_with_args(ScalarFunctionArgs {
                args: vec![
                    ColumnarValue::Array(input_list),
                    ColumnarValue::Scalar(element_to_remove),
                    ColumnarValue::Scalar(count_scalar),
                ],
                arg_fields: args_fields,
                number_rows: input_list_len,
                return_field,
                config_options: Rc::new(Default::default()),
            })
            .unwrap();

        assert_eq!(result.data_type(), input_list_data_type);
        match result {
            ColumnarValue::Array(array) => {
                let result_list = array.as_list::<i32>();
                assert_eq!(result_list, &expected_list);
            }
            _ => panic!("Expected ColumnarValue::Array"),
        }
    }

    #[test]
    fn test_array_remove_all_non_nullable() {
        let input_list = Rc::new(ensure_field_nullability(
            false,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(([1, 2, 2, 3, 2, 1, 4]).iter().copied().map(Some)),
                Some(([42, 2, 55, 63, 2]).iter().copied().map(Some)),
            ]),
        ));
        let expected_list = ensure_field_nullability(
            false,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(([1, 3, 1, 4]).iter().copied().map(Some)),
                Some(([42, 55, 63]).iter().copied().map(Some)),
            ]),
        );

        let element_to_remove = ScalarValue::Int32(Some(2));

        assert_array_remove_all(input_list, expected_list, element_to_remove);
    }

    #[test]
    fn test_array_remove_all_nullable() {
        let input_list = Rc::new(ensure_field_nullability(
            true,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), Some(2), Some(2), Some(3), None, Some(1), Some(4)]),
                Some(vec![Some(42), Some(2), None, Some(63), Some(2)]),
            ]),
        ));
        let expected_list = ensure_field_nullability(
            true,
            ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), Some(3), None, Some(1), Some(4)]),
                Some(vec![Some(42), None, Some(63)]),
            ]),
        );

        let element_to_remove = ScalarValue::Int32(Some(2));

        assert_array_remove_all(input_list, expected_list, element_to_remove);
    }

    fn assert_array_remove_all(
        input_list: ArrayRef,
        expected_list: GenericListArray<i32>,
        element_to_remove: ScalarValue,
    ) {
        assert_eq!(input_list.data_type(), expected_list.data_type());
        assert_eq!(expected_list.value_type(), element_to_remove.data_type());
        let input_list_len = input_list.len();
        let input_list_data_type = input_list.data_type().clone();

        let udf = ArrayRemoveAll::new();
        let args_fields = vec![
            Rc::new(Field::new("num", input_list.data_type().clone(), false)),
            Rc::new(Field::new("el", element_to_remove.data_type(), element_to_remove.is_null())),
        ];
        let scalar_args = vec![None, Some(&element_to_remove)];

        let return_field = udf
            .return_field_from_args(ReturnFieldArgs {
                arg_fields: &args_fields,
                scalar_arguments: &scalar_args,
            })
            .unwrap();

        let result = udf
            .invoke_with_args(ScalarFunctionArgs {
                args: vec![
                    ColumnarValue::Array(input_list),
                    ColumnarValue::Scalar(element_to_remove),
                ],
                arg_fields: args_fields,
                number_rows: input_list_len,
                return_field,
                config_options: Rc::new(Default::default()),
            })
            .unwrap();

        assert_eq!(result.data_type(), input_list_data_type);
        match result {
            ColumnarValue::Array(array) => {
                let result_list = array.as_list::<i32>();
                assert_eq!(result_list, &expected_list);
            }
            _ => panic!("Expected ColumnarValue::Array"),
        }
    }

    #[test]
    fn test_sliced_capacity() -> teseladb_sqlplan::common::Result<()> {
        crate::scalar::nested::utils::tests::check_sliced_list_behavior(|input| {
            let element: ArrayRef =
                Rc::new(teseladb_columns::array::Float64Array::from(vec![3.0; input.len()]));
            super::array_remove_internal(input, &element, &vec![Some(1); input.len()])
        })
    }
}
