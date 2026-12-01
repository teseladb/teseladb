// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_resize function.

use crate::scalar::nested::utils::make_scalar_function;
use std::rc::Rc;
use teseladb_columns::array::{
    Array, ArrayRef, Capacities, GenericListArray, Int64Array, MutableArrayData, NullBufferBuilder,
    OffsetSizeTrait, new_null_array,
};
use teseladb_columns::buffer::OffsetBuffer;
use teseladb_columns::datatypes::DataType;
use teseladb_columns::datatypes::DataType::{LargeList, List};
use teseladb_columns::datatypes::Field;
use teseladb_sqlplan::common::cast::{as_int64_array, as_large_list_array, as_list_array};
use teseladb_sqlplan::common::utils::ListCoercion;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    ArrayFunctionArgument, ArrayFunctionSignature, ColumnarValue, Documentation,
    ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignature, Volatility,
};
use teseladb_sqlplan::{assert_or_internal_err, exec_err, exec_error, internal_error};

make_udf_expr_and_func!(
    ArrayResize,
    array_resize,
    array size value,
    "returns an array with the specified size filled with the given value.",
    array_resize_udf
);

/// The SQL function `array_resize`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayResize {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayResize {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Resizes the list to contain size elements.".to_string(), "array_resize(array, size[, value])".to_string())
                .with_sql_example(r#"```sql
> select array_resize([1, 2, 3], 5, 0);
+-------------------------------------+
| array_resize(List([1,2,3],5,0))     |
+-------------------------------------+
| [1, 2, 3, 0, 0]                     |
+-------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("size", "New size of given array.")
                .with_argument("value", "If expanding the array, defines the values to fill in. Defaults to null.")
                .build()
        })
    }
}

impl Default for ArrayResize {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayResize {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::one_of(
                vec![
                    TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
                        arguments: vec![ArrayFunctionArgument::Array, ArrayFunctionArgument::Index],
                        array_coercion: Some(ListCoercion::FixedSizedListToList),
                    }),
                    TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
                        arguments: vec![
                            ArrayFunctionArgument::Array,
                            ArrayFunctionArgument::Index,
                            ArrayFunctionArgument::Element,
                        ],
                        array_coercion: Some(ListCoercion::FixedSizedListToList),
                    }),
                ],
                Volatility::Immutable,
            ),
            aliases: vec!["list_resize".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArrayResize {
    fn name(&self) -> &str {
        "array_resize"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        match &arg_types[0] {
            List(field) => Ok(List(Rc::clone(field))),
            LargeList(field) => Ok(LargeList(Rc::clone(field))),
            DataType::Null => Ok(List(Rc::new(Field::new_list_field(DataType::Int64, true)))),
            _ => exec_err!("Not reachable, data_type should be List, LargeList or FixedSizeList"),
        }
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_resize_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_resize_inner(arg: &[ArrayRef]) -> Result<ArrayRef> {
    if arg.len() < 2 || arg.len() > 3 {
        return exec_err!("array_resize needs two or three arguments");
    }

    let array = &arg[0];

    // Checks if entire array is null
    if array.logical_null_count() == array.len() {
        let return_type = match array.data_type() {
            List(field) => List(Rc::clone(field)),
            LargeList(field) => LargeList(Rc::clone(field)),
            _ => {
                return exec_err!("array_resize does not support type '{:?}'.", array.data_type());
            }
        };
        return Ok(new_null_array(&return_type, array.len()));
    }

    let new_len = as_int64_array(&arg[1])?;
    let new_element = if arg.len() == 3 { Some(Rc::clone(&arg[2])) } else { None };

    match &arg[0].data_type() {
        List(_) => {
            let array = as_list_array(&arg[0])?;
            general_list_resize::<i32>(array, new_len, new_element)
        }
        LargeList(_) => {
            let array = as_large_list_array(&arg[0])?;
            general_list_resize::<i64>(array, new_len, new_element)
        }
        array_type => exec_err!("array_resize does not support type '{array_type}'."),
    }
}

fn resize_count(count_array: &Int64Array, idx: usize) -> Result<usize> {
    let c = count_array.value(idx);
    usize::try_from(c).map_err(|_| exec_error!("array_resize: size must not be negative, got {c}"))
}

/// array_resize keep the original array and append the default element to the end
fn general_list_resize<O: OffsetSizeTrait + TryInto<i64>>(
    array: &GenericListArray<O>,
    count_array: &Int64Array,
    default_element: Option<ArrayRef>,
) -> Result<ArrayRef> {
    let data_type = array.value_type();

    let values = array.values();
    let original_data = values.to_data();

    // Track the largest per-row growth so the uniform-fill fast path can
    // materialize one reusable fill buffer of the required size.
    let mut max_extra: usize = 0;
    let mut output_values_len: usize = 0;
    for (row_index, offset_window) in array.offsets().windows(2).enumerate() {
        if array.is_null(row_index) || count_array.is_null(row_index) {
            continue;
        }
        let target_count = resize_count(count_array, row_index)?;
        output_values_len = output_values_len
            .checked_add(target_count)
            .ok_or_else(|| internal_error!("array_resize: output size overflow"))?;
        let current_len = (offset_window[1] - offset_window[0]).to_usize().unwrap();
        if target_count > current_len {
            max_extra = max_extra.max(target_count - current_len);
        }
    }

    if output_values_len > max_resize_values(&data_type)
        || O::from_usize(output_values_len).is_none()
    {
        return exec_err!(
            "array_resize: resulting array of {output_values_len} elements exceeds the maximum array size"
        );
    }

    // The fast path is valid when at least one row grows and every row would
    // use the same fill value.
    let use_bulk_fill = max_extra > 0
        && match &default_element {
            None => true,
            Some(fill_array) => {
                let len = fill_array.len();
                let null_count = fill_array.logical_null_count();

                len <= 1
                    || null_count == len
                    || (null_count == 0 && {
                        let first = fill_array.slice(0, 1);
                        (1..len).all(|i| fill_array.slice(i, 1).as_ref() == first.as_ref())
                    })
            }
        };

    if use_bulk_fill {
        // Fast path: materialize one reusable fill buffer for all grown rows.
        let fill_scalar = match &default_element {
            None => ScalarValue::try_from(&data_type)?,
            Some(fill_array) if fill_array.logical_null_count() == fill_array.len() => {
                ScalarValue::try_from(&data_type)?
            }
            Some(fill_array) => ScalarValue::try_from_array(fill_array.as_ref(), 0)?,
        };
        let fill_values = fill_scalar.to_array_of_size(max_extra)?;
        let default_value_data = fill_values.to_data();
        build_resized_list(
            array,
            count_array,
            &original_data,
            Some(&default_value_data),
            output_values_len,
            |mutable, _, extra_count| Ok(mutable.try_extend(1, 0, extra_count)?),
        )
    } else {
        // Handle batches with no growth or with different fill values per row.
        // Growing rows repeat the fill value from their corresponding input slot.
        // Growth without a fill argument always takes the bulk path above, so
        // `default_element` is present whenever a row grows here.
        let default_value_data = if max_extra > 0 {
            default_element.map(|fill_values| fill_values.to_data())
        } else {
            None
        };
        build_resized_list(
            array,
            count_array,
            &original_data,
            default_value_data.as_ref(),
            output_values_len,
            |mutable, row_index, extra_count| {
                for _ in 0..extra_count {
                    mutable.try_extend(1, row_index, row_index + 1)?;
                }
                Ok(())
            },
        )
    }
}

/// Copies the retained prefix of each row from `original_data` (source 0) and
/// calls `append_fill_values(mutable, row_index, extra_count)` for each row
/// that grows. `default_value_data` is registered as source 1 for that
/// callback to read; it may be `None` only when no row grows.
fn build_resized_list<O, F>(
    array: &GenericListArray<O>,
    count_array: &Int64Array,
    original_data: &teseladb_columns::array::ArrayData,
    default_value_data: Option<&teseladb_columns::array::ArrayData>,
    output_values_len: usize,
    mut append_fill_values: F,
) -> Result<ArrayRef>
where
    O: OffsetSizeTrait + TryInto<i64>,
    F: FnMut(&mut MutableArrayData, usize, usize) -> Result<()>,
{
    let capacity = Capacities::Array(output_values_len);
    let mut offsets = Vec::with_capacity(array.len() + 1);
    offsets.push(O::usize_as(0));
    let sources = match default_value_data {
        Some(default_value_data) => vec![original_data, default_value_data],
        None => vec![original_data],
    };
    let mut mutable = MutableArrayData::with_capacities(sources, false, capacity);
    let mut null_builder = NullBufferBuilder::new(array.len());

    for (row_index, offset_window) in array.offsets().windows(2).enumerate() {
        if array.is_null(row_index) || count_array.is_null(row_index) {
            null_builder.append_null();
            offsets.push(offsets[row_index]);
            continue;
        }
        null_builder.append_non_null();

        let count = resize_count(count_array, row_index)?;
        let count = O::usize_as(count);
        let start = offset_window[0];
        if start + count > offset_window[1] {
            assert_or_internal_err!(
                default_value_data.is_some(),
                "fill values are required when growing a list"
            );
            let extra_count = (start + count - offset_window[1]).to_usize().unwrap();
            let end = offset_window[1];
            mutable.try_extend(0, start.to_usize().unwrap(), end.to_usize().unwrap())?;
            append_fill_values(&mut mutable, row_index, extra_count)?;
        } else {
            let end = start + count;
            mutable.try_extend(0, start.to_usize().unwrap(), end.to_usize().unwrap())?;
        }
        offsets.push(offsets[row_index] + count);
    }

    let data = mutable.freeze();

    Ok(Rc::new(GenericListArray::<O>::try_new(
        Rc::clone(array.value_field()),
        OffsetBuffer::<O>::new(offsets.into()),
        teseladb_columns::array::make_array(data),
        null_builder.finish(),
    )?))
}

/// Largest element count whose eager value buffer stays within `isize::MAX`
/// bytes, so `array_resize` rejects oversized results instead of panicking.
/// Only primitive and `FixedSizeBinary` leaves are byte-exact.
fn max_resize_values(value_type: &DataType) -> usize {
    let element_width = match value_type {
        DataType::FixedSizeBinary(size) if *size > 0 => *size as usize,
        _ => value_type.primitive_width().unwrap_or(size_of::<u128>()),
    };

    (isize::MAX as usize) / element_width.max(1)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::array_resize_inner;
    use std::rc::Rc;
    use teseladb_columns::array::{
        ArrayRef, AsArray, FixedSizeBinaryArray, GenericListArray, Int32Array, Int64Array,
        LargeListArray, ListArray, OffsetSizeTrait,
    };
    use teseladb_columns::buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
    use teseladb_columns::datatypes::{DataType, Field, Int32Type, Int64Type};
    use teseladb_sqlplan::common::Result;

    #[test]
    fn array_resize_takes_two_or_three_arguments() {
        let list: ArrayRef =
            Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![Some(vec![Some(1)])]));
        let one = array_resize_inner(&[Rc::clone(&list)]).expect_err("one argument");
        assert!(one.to_string().contains("array_resize needs two or three arguments"), "{one}");
        let four =
            array_resize_inner(&[Rc::clone(&list), Rc::clone(&list), Rc::clone(&list), list])
                .expect_err("four arguments");
        assert!(four.to_string().contains("array_resize needs two or three arguments"), "{four}");
    }

    #[test]
    fn array_resize_fills_each_row_with_one_value_or_with_its_own() -> Result<()> {
        let list: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(vec![Some(1)]),
            Some(vec![Some(2)]),
        ]));
        let sizes: ArrayRef = Rc::new(Int64Array::from(vec![3, 3]));
        let cases: [(Vec<Option<i64>>, [Option<i64>; 2]); 4] = [
            // One value for every row, the same null for every row, a value per row, a value and a null.
            (vec![Some(7), Some(7)], [Some(7), Some(7)]),
            (vec![None, None], [None, None]),
            (vec![Some(7), Some(8)], [Some(7), Some(8)]),
            (vec![Some(7), None], [Some(7), None]),
        ];
        for (fills, [first, second]) in cases {
            let fill: ArrayRef = Rc::new(Int64Array::from(fills));
            let result = array_resize_inner(&[Rc::clone(&list), Rc::clone(&sizes), fill])?;
            let expected = ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
                Some(vec![Some(1), first, first]),
                Some(vec![Some(2), second, second]),
            ]);
            assert_eq!(result.as_list::<i32>(), &expected, "{first:?} {second:?}");
        }
        Ok(())
    }

    #[test]
    fn test_array_resize_sliced_no_growth() -> Result<()> {
        fn check<O: OffsetSizeTrait>() -> Result<()> {
            let array = GenericListArray::<O>::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(90), Some(91), Some(92)]),
                Some(vec![Some(1), None, Some(3)]),
                Some(vec![Some(4), Some(5)]),
                Some(vec![Some(6)]),
                Some(vec![]),
                None,
                Some(vec![Some(7), Some(8)]),
                Some(vec![Some(93), Some(94), Some(95)]),
            ]);
            // Retain the full child array, with unused values before and after
            // the visible rows. None of the valid rows needs a fill value.
            let array: ArrayRef = Rc::new(array.slice(1, 6));
            let size: ArrayRef = Rc::new(Int64Array::from(vec![
                Some(2),
                Some(2),
                Some(0),
                Some(0),
                // The list in this row is NULL, so the size is ignored.
                Some(20),
                None,
            ]));

            let expected = GenericListArray::<O>::from_iter_primitive::<Int32Type, _, _>(vec![
                Some(vec![Some(1), None]),
                Some(vec![Some(4), Some(5)]),
                Some(vec![]),
                Some(vec![]),
                None,
                None,
            ]);
            // The result is the same with or without a fill argument, because
            // no row reads a fill value.
            let fill: ArrayRef = Rc::new(Int32Array::from(vec![10, 20, 30, 40, 50, 60]));
            for args in [vec![Rc::clone(&array), Rc::clone(&size)], vec![array, size, fill]] {
                let result = array_resize_inner(&args)?;
                assert_eq!(result.as_list::<O>(), &expected);
            }

            Ok(())
        }
        check::<i32>()?;
        check::<i64>()
    }

    #[test]
    fn test_array_resize_null_size_returns_null() -> Result<()> {
        let array: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(2), Some(3)]),
            Some(vec![Some(4), Some(5)]),
        ]));
        let size: ArrayRef = Rc::new(Int64Array::new(
            ScalarBuffer::from(vec![2, 1]),
            Some(NullBuffer::from(vec![true, false])),
        ));

        let result = array_resize_inner(&[array, size])?;
        let expected = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(2)]),
            None,
        ]);

        assert_eq!(result.as_list::<i32>(), &expected);

        Ok(())
    }

    #[test]
    fn test_array_resize_large_size_errors_without_panicking() {
        let array: ArrayRef =
            Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![Some(vec![Some(1)])]));
        let size: ArrayRef = Rc::new(Int64Array::from(vec![i64::MAX]));
        let fill: ArrayRef = Rc::new(Int64Array::from(vec![0]));

        let err = array_resize_inner(&[array, size, fill]).unwrap_err();
        assert!(
            err.to_string().contains("exceeds the maximum array size"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_array_resize_fixed_size_binary_large_size_errors_without_panicking() {
        let values = FixedSizeBinaryArray::try_from_iter(vec![vec![0u8; 32]].into_iter()).unwrap();
        let elem_field = Rc::new(Field::new_list_field(DataType::FixedSizeBinary(32), true));
        let offsets = OffsetBuffer::<i64>::new(vec![0i64, 1].into());
        let array: ArrayRef =
            Rc::new(LargeListArray::new(elem_field, offsets, Rc::new(values) as ArrayRef, None));
        // Passes the width-16 bound (isize::MAX / 16) but overflows at width 32.
        let size: ArrayRef = Rc::new(Int64Array::from(vec![400_000_000_000_000_000i64]));

        let err = array_resize_inner(&[array, size]).unwrap_err();
        assert!(
            err.to_string().contains("exceeds the maximum array size"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_array_resize_accumulates_values_across_rows() {
        // Each row's target (6e17) is individually under the width-8 cap
        // (isize::MAX / 8), but their sum (1.2e18) exceeds it, so the guard
        // must reject based on the accumulated total rather than per row.
        let values = Int64Array::from(vec![1, 2]);
        let offsets = OffsetBuffer::<i64>::new(vec![0i64, 1, 2].into());
        let elem_field = Rc::new(Field::new_list_field(DataType::Int64, true));
        let array: ArrayRef =
            Rc::new(LargeListArray::new(elem_field, offsets, Rc::new(values) as ArrayRef, None));
        let size: ArrayRef =
            Rc::new(Int64Array::from(vec![600_000_000_000_000_000i64, 600_000_000_000_000_000i64]));

        let err = array_resize_inner(&[array, size]).unwrap_err();
        assert!(
            err.to_string().contains("1200000000000000000"),
            "expected accumulated total in error: {err}"
        );
        assert!(
            err.to_string().contains("exceeds the maximum array size"),
            "unexpected error: {err}"
        );
    }
}
