// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_sort function.

use crate::scalar::nested::utils::make_scalar_function;
use std::rc::Rc;
use teseladb_columns::array::BooleanBufferBuilder;
use teseladb_columns::array::{
    Array, ArrayRef, ArrowPrimitiveType, GenericListArray, OffsetSizeTrait, PrimitiveArray,
    UInt32Array, UInt64Array, new_empty_array, new_null_array,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::datatypes::{ArrowNativeTypeOp, DataType};
use teseladb_columns::row::{RowConverter, Rows, SortField};
use teseladb_columns::util::bit_iterator::BitIterator;
use teseladb_columns::{compute, compute::SortOptions, downcast_primitive_array};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::cast::{as_large_list_array, as_list_array, as_string_array};
use teseladb_sqlplan::common::utils::{ListCoercion, offset_span};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ArrayFunctionArgument, ArrayFunctionSignature, ColumnarValue, Documentation,
    ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignature, Volatility,
};

make_udf_expr_and_func!(
    ArraySort,
    array_sort,
    array desc null_first,
    "returns sorted array.",
    array_sort_udf
);

/// Implementation of `array_sort` function
///
/// `array_sort` sorts the elements of an array
///
/// # Example
///
/// `array_sort([3, 1, 2])` returns `[1, 2, 3]`
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArraySort {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArraySort {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Sort array.".to_string(), "array_sort(array[, order[, nulls_order]])".to_string())
                .with_sql_example(r#"```sql
> select array_sort([3, 1, 2]);
+-----------------------------+
| array_sort(List([3,1,2]))   |
+-----------------------------+
| [1, 2, 3]                   |
+-----------------------------+
> select array_sort([3, 1, NULL, 2], 'desc', 'nulls last');
+--------------------------------------------------+
| array_sort(List(3,1,NULL,2),'desc','nulls last') |
+--------------------------------------------------+
| [3, 2, 1, NULL]                                  |
+--------------------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("order", "Whether to sort in ascending (`ASC`) or descending (`DESC`) order. The default is `ASC`.")
                .with_argument("nulls_order", "Whether to sort nulls first (`NULLS FIRST`) or last (`NULLS LAST`). The default is `NULLS FIRST`.")
                .build()
        })
    }
}

impl Default for ArraySort {
    fn default() -> Self {
        Self::new()
    }
}

impl ArraySort {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::one_of(
                vec![
                    TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
                        arguments: vec![ArrayFunctionArgument::Array],
                        array_coercion: Some(ListCoercion::FixedSizedListToList),
                    }),
                    TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
                        arguments: vec![
                            ArrayFunctionArgument::Array,
                            ArrayFunctionArgument::String,
                        ],
                        array_coercion: Some(ListCoercion::FixedSizedListToList),
                    }),
                    TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
                        arguments: vec![
                            ArrayFunctionArgument::Array,
                            ArrayFunctionArgument::String,
                            ArrayFunctionArgument::String,
                        ],
                        array_coercion: Some(ListCoercion::FixedSizedListToList),
                    }),
                ],
                Volatility::Immutable,
            ),
            aliases: vec!["list_sort".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArraySort {
    fn name(&self) -> &str {
        "array_sort"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_sort_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_sort_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    if args.is_empty() || args.len() > 3 {
        return exec_err!("array_sort expects one to three arguments");
    }

    if args[0].is_empty() || args[0].data_type().is_null() {
        return Ok(Rc::clone(&args[0]));
    }

    if args[1..].iter().any(|array| array.is_null(0)) {
        return Ok(new_null_array(args[0].data_type(), args[0].len()));
    }

    let sort_options = if args.len() >= 2 {
        let order = as_string_array(&args[1])?.value(0);
        let descending = order_desc(order)?;
        let nulls_first = if args.len() >= 3 {
            order_nulls_first(as_string_array(&args[2])?.value(0))?
        } else {
            true
        };
        Some(SortOptions { descending, nulls_first })
    } else {
        None
    };

    match args[0].data_type() {
        DataType::List(field) | DataType::LargeList(field) if field.data_type().is_null() => {
            Ok(Rc::clone(&args[0]))
        }
        DataType::List(_) => {
            let array = as_list_array(&args[0])?;
            array_sort_generic(array, sort_options)
        }
        DataType::LargeList(_) => {
            let array = as_large_list_array(&args[0])?;
            array_sort_generic(array, sort_options)
        }
        // Signature should prevent this arm ever occurring
        _ => exec_err!("array_sort expects list for first argument"),
    }
}

fn array_sort_generic<OffsetSize: OffsetSizeTrait>(
    list_array: &GenericListArray<OffsetSize>,
    sort_options: Option<SortOptions>,
) -> Result<ArrayRef> {
    let values = list_array.values();

    if values.data_type().is_primitive() {
        array_sort_primitive(list_array, sort_options)
    } else {
        array_sort_non_primitive(list_array, sort_options)
    }
}

/// Sort each row of a primitive-typed ListArray using a custom in-place sort
/// kernel.
fn array_sort_primitive<OffsetSize: OffsetSizeTrait>(
    list_array: &GenericListArray<OffsetSize>,
    sort_options: Option<SortOptions>,
) -> Result<ArrayRef> {
    let values = list_array.values().as_ref();
    downcast_primitive_array! {
        values => sort_primitive_list(values, list_array, sort_options),
        _ => exec_err!("array_sort: unsupported primitive type")
    }
}

fn sort_primitive_list<T: ArrowPrimitiveType, OffsetSize: OffsetSizeTrait>(
    prim_values: &PrimitiveArray<T>,
    list_array: &GenericListArray<OffsetSize>,
    sort_options: Option<SortOptions>,
) -> Result<ArrayRef>
where
    T::Native: ArrowNativeTypeOp,
{
    let descending = sort_options.is_some_and(|o| o.descending);
    let nulls_first = sort_options.is_none_or(|o| o.nulls_first);
    let list_nulls = list_array.nulls();
    let offsets = list_array.offsets();

    let (values, validity) = match prim_values.nulls() {
        Some(element_nulls) if element_nulls.null_count() > 0 => {
            let (values, validity) = sort_rows_with_nulls(
                prim_values.values(),
                element_nulls,
                offsets,
                list_nulls,
                descending,
                nulls_first,
            );
            (values, Some(validity))
        }
        _ => (sort_rows_no_nulls(prim_values.values(), offsets, list_nulls, descending), None),
    };

    let sorted_values = Rc::new(
        PrimitiveArray::<T>::new(values.into(), validity)
            .with_data_type(prim_values.data_type().clone()),
    );

    Ok(Rc::new(GenericListArray::<OffsetSize>::try_new(
        Rc::clone(list_array.value_field()),
        rebase_offsets(offsets),
        sorted_values,
        list_nulls.cloned(),
    )?))
}

/// Sorts one row's values in place.
///
/// [`ArrowNativeTypeOp::compare`] is a total order, so a descending sort is the
/// reverse of the ascending one. Sorting one way and reversing keeps a single
/// instantiation of the standard library's sort per native type, instead of one
/// per comparator closure.
#[inline]
fn sort_row<N: ArrowNativeTypeOp>(row: &mut [N], descending: bool) {
    row.sort_unstable_by(|a, b| a.compare(*b));
    if descending {
        row.reverse();
    }
}

/// Fast path for primitive values with no element-level nulls. Copies all
/// values into a single `Vec` and sorts each row's slice in-place.
fn sort_rows_no_nulls<N: ArrowNativeTypeOp, O: OffsetSizeTrait>(
    src_values: &[N],
    offsets: &OffsetBuffer<O>,
    list_nulls: Option<&NullBuffer>,
    descending: bool,
) -> Vec<N> {
    let (values_start, total_values) = offset_span(offsets);

    // Copy all values into a mutable buffer
    let mut values = src_values[values_start..values_start + total_values].to_vec();

    for (row_index, window) in offsets.windows(2).enumerate() {
        if list_nulls.is_some_and(|n| n.is_null(row_index)) {
            continue;
        }
        let start = window[0].as_usize() - values_start;
        let end = window[1].as_usize() - values_start;
        sort_row(&mut values[start..end], descending);
    }

    values
}

/// Slow path for primitive values with element-level nulls.
fn sort_rows_with_nulls<N: ArrowNativeTypeOp, O: OffsetSizeTrait>(
    src_values: &[N],
    src_nulls: &NullBuffer,
    offsets: &OffsetBuffer<O>,
    list_nulls: Option<&NullBuffer>,
    descending: bool,
    nulls_first: bool,
) -> (Vec<N>, NullBuffer) {
    let (values_start, total_values) = offset_span(offsets);

    let mut out_values: Vec<N> = vec![N::default(); total_values];
    let mut validity = BooleanBufferBuilder::new(total_values);

    for (row_index, window) in offsets.windows(2).enumerate() {
        let start = window[0].as_usize();
        let end = window[1].as_usize();
        let row_len = end - start;
        let out_start = start - values_start;

        if list_nulls.is_some_and(|n| n.is_null(row_index)) || row_len == 0 {
            validity.append_n(row_len, false);
            continue;
        }

        // Compact valid values to the start of the row's output region and
        // count them. The loop writes every value to the next slot but
        // advances only past valid values, so it doesn't branch on each
        // validity bit; that branch would be hard to predict when NULLs are
        // scattered through the row.
        let validity_bits =
            BitIterator::new(src_nulls.validity(), src_nulls.offset() + start, row_len);
        let mut write_pos = out_start;
        for (&value, is_valid) in src_values[start..end].iter().zip(validity_bits) {
            out_values[write_pos] = value;
            write_pos += is_valid as usize;
        }
        let valid_count = write_pos - out_start;
        let null_count = row_len - valid_count;

        sort_row(&mut out_values[out_start..write_pos], descending);

        // Build validity bits. With nulls_first, move the sorted values after
        // the NULLs.
        if nulls_first {
            if null_count > 0 {
                out_values.copy_within(out_start..write_pos, out_start + null_count);
            }
            validity.append_n(null_count, false);
            validity.append_n(valid_count, true);
        } else {
            validity.append_n(valid_count, true);
            validity.append_n(null_count, false);
        }
    }

    (out_values, NullBuffer::from(validity.finish()))
}

/// Sort a non-pritive-typed ListArray by converting all rows at once using
/// `RowConverter`, and then sort row indices by comparing encoded bytes (sort
/// direction and null ordering are baked into the encoding), and materialize
/// the result with a single `take()`.
fn array_sort_non_primitive<OffsetSize: OffsetSizeTrait>(
    list_array: &GenericListArray<OffsetSize>,
    sort_options: Option<SortOptions>,
) -> Result<ArrayRef> {
    let row_count = list_array.len();
    let values = list_array.values();
    let offsets = list_array.offsets();
    let (values_start, total_values) = offset_span(offsets);

    let converter = RowConverter::new(vec![SortField::new_with_options(
        values.data_type().clone(),
        sort_options.unwrap_or_default(),
    )])?;
    let values_sliced = values.slice(values_start, total_values);
    let rows = converter.convert_columns(&[Rc::clone(&values_sliced)])?;

    let mut indices: Vec<OffsetSize> = Vec::with_capacity(total_values);
    let mut new_offsets = Vec::with_capacity(row_count + 1);
    new_offsets.push(OffsetSize::usize_as(0));

    let mut sort_scratch: Vec<usize> = Vec::new();

    for (row_index, window) in offsets.windows(2).enumerate() {
        let start = window[0];
        let end = window[1];

        if list_array.is_null(row_index) {
            new_offsets.push(new_offsets[row_index]);
            continue;
        }

        let len = (end - start).as_usize();
        let local_start = start.as_usize() - values_start;

        if len <= 1 {
            indices.extend((local_start..local_start + len).map(OffsetSize::usize_as));
        } else {
            sort_row_indices(&mut sort_scratch, &rows, local_start, len);
            indices.extend(sort_scratch.iter().map(|&i| OffsetSize::usize_as(i)));
        }

        new_offsets.push(new_offsets[row_index] + (end - start));
    }

    let sorted_values = if indices.is_empty() {
        new_empty_array(values.data_type())
    } else {
        take_by_indices(&values_sliced, indices)?
    };

    Ok(Rc::new(GenericListArray::<OffsetSize>::try_new(
        Rc::clone(list_array.value_field()),
        OffsetBuffer::<OffsetSize>::new(new_offsets.into()),
        sorted_values,
        list_array.nulls().cloned(),
    )?))
}

/// Sorts `scratch` to hold the indices `start..start + len` ordered by their
/// encoded rows. Kept free of the offset width so the standard library's sort
/// is instantiated once rather than once per list type.
fn sort_row_indices(scratch: &mut Vec<usize>, rows: &Rows, start: usize, len: usize) {
    scratch.clear();
    scratch.extend(start..start + len);
    scratch.sort_unstable_by(|&a, &b| rows.row(a).cmp(&rows.row(b)));
}

/// Select elements from `values` at the given `indices` using `compute::take`.
/// We consume `indices` in order to avoid an intermediate copy.
fn take_by_indices<OffsetSize: OffsetSizeTrait>(
    values: &ArrayRef,
    indices: Vec<OffsetSize>,
) -> Result<ArrayRef> {
    let len = indices.len();
    let buffer = teseladb_columns::buffer::Buffer::from_vec(indices);
    let indices_array: ArrayRef = if OffsetSize::IS_LARGE {
        Rc::new(UInt64Array::new(teseladb_columns::buffer::ScalarBuffer::new(buffer, 0, len), None))
    } else {
        Rc::new(UInt32Array::new(teseladb_columns::buffer::ScalarBuffer::new(buffer, 0, len), None))
    };
    Ok(compute::take(values.as_ref(), &indices_array, None)?)
}

/// Rebase offsets so they start at 0. For non-sliced ListArrays (the common
/// case) offsets already start at 0 and we can clone the Rc-backed buffer
/// cheaply instead of allocating a new Vec.
fn rebase_offsets<OffsetSize: OffsetSizeTrait>(
    offsets: &OffsetBuffer<OffsetSize>,
) -> OffsetBuffer<OffsetSize> {
    offsets.clone().subtract(offsets[0])
}

fn order_desc(modifier: &str) -> Result<bool> {
    match modifier.to_uppercase().as_str() {
        "DESC" => Ok(true),
        "ASC" => Ok(false),
        _ => exec_err!("the second parameter of array_sort expects DESC or ASC"),
    }
}

fn order_nulls_first(modifier: &str) -> Result<bool> {
    match modifier.to_uppercase().as_str() {
        "NULLS FIRST" => Ok(true),
        "NULLS LAST" => Ok(false),
        _ => exec_err!("the third parameter of array_sort expects NULLS FIRST or NULLS LAST"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;
    use teseladb_columns::array::{Array, ArrayRef, Int32Array, ListArray, StringArray};
    use teseladb_columns::buffer::OffsetBuffer;
    use teseladb_columns::datatypes::{DataType, Field, Int32Type};

    fn int_lists(rows: Vec<Option<Vec<Option<i32>>>>) -> ArrayRef {
        Rc::new(ListArray::from_iter_primitive::<Int32Type, _, _>(rows))
    }

    fn order(text: &str) -> ArrayRef {
        Rc::new(StringArray::from(vec![text]))
    }

    #[test]
    fn array_sort_takes_one_to_three_arguments_and_a_null_order_gives_nulls()
    -> teseladb_sqlplan::common::Result<()> {
        let list = int_lists(vec![Some(vec![Some(2), Some(1)])]);
        let none = super::array_sort_inner(&[]).expect_err("no arguments");
        assert!(none.to_string().contains("array_sort expects one to three arguments"), "{none}");
        let four = [Rc::clone(&list), order("ASC"), order("NULLS FIRST"), order("ASC")];
        let four = super::array_sort_inner(&four).expect_err("four arguments");
        assert!(four.to_string().contains("array_sort expects one to three arguments"), "{four}");

        let null_order: ArrayRef = Rc::new(StringArray::from(vec![None::<&str>]));
        let sorted = super::array_sort_inner(&[list, null_order])?;
        assert_eq!(sorted.len(), 1);
        assert!(sorted.is_null(0));
        Ok(())
    }

    #[test]
    fn array_sort_of_numbers_skips_null_lists_and_places_nulls_where_asked()
    -> teseladb_sqlplan::common::Result<()> {
        // A null list among lists without null elements.
        let lists = int_lists(vec![Some(vec![Some(3), Some(1)]), None, Some(vec![Some(2)])]);
        let sorted = super::array_sort_inner(&[lists, order("DESC")])?;
        let expected = int_lists(vec![Some(vec![Some(3), Some(1)]), None, Some(vec![Some(2)])]);
        assert_eq!(&sorted, &expected);

        // A row without nulls next to a row with one, nulls first.
        let lists = int_lists(vec![Some(vec![Some(3), Some(1)]), Some(vec![None, Some(2)])]);
        let sorted = super::array_sort_inner(&[lists, order("ASC"), order("NULLS FIRST")])?;
        let expected = int_lists(vec![Some(vec![Some(1), Some(3)]), Some(vec![None, Some(2)])]);
        assert_eq!(&sorted, &expected);

        // A validity buffer without nulls takes the path without nulls.
        let values: ArrayRef = Rc::new(Int32Array::new(
            vec![2, 1].into(),
            Some(teseladb_columns::buffer::NullBuffer::from(vec![true, true])),
        ));
        let field = Rc::new(Field::new_list_field(DataType::Int32, true));
        let lists: ArrayRef =
            Rc::new(ListArray::new(field, OffsetBuffer::new(vec![0_i32, 2].into()), values, None));
        let sorted = super::array_sort_inner(&[lists])?;
        assert_eq!(&sorted, &int_lists(vec![Some(vec![Some(1), Some(2)])]));
        Ok(())
    }

    #[test]
    fn array_sort_of_texts_skips_null_lists_and_short_rows_and_takes_large_lists()
    -> teseladb_sqlplan::common::Result<()> {
        use teseladb_columns::array::builder::GenericListBuilder;
        use teseladb_columns::array::{GenericListArray, OffsetSizeTrait, StringBuilder};

        fn texts<O: OffsetSizeTrait>(rows: &[Option<&[&str]>]) -> ArrayRef {
            let mut builder = GenericListBuilder::<O, _>::new(StringBuilder::new());
            for row in rows {
                match row {
                    Some(values) => {
                        for value in *values {
                            builder.values().append_value(value);
                        }
                        builder.append(true);
                    }
                    None => builder.append(false),
                }
            }
            Rc::new(builder.finish())
        }
        fn check<O: OffsetSizeTrait>() -> teseladb_sqlplan::common::Result<()> {
            let input = texts::<O>(&[Some(&["b", "a"]), None, Some(&["z"]), Some(&[])]);
            let sorted = super::array_sort_inner(&[input])?;
            let expected = texts::<O>(&[Some(&["a", "b"]), None, Some(&["z"]), Some(&[])]);
            assert_eq!(&sorted, &expected);
            // Only null and empty lists: nothing to take.
            let input = texts::<O>(&[None, Some(&[])]);
            let sorted = super::array_sort_inner(&[Rc::clone(&input)])?;
            assert_eq!(&sorted, &input);
            assert!(sorted.as_any().downcast_ref::<GenericListArray<O>>().is_some());
            Ok(())
        }
        check::<i32>()?;
        check::<i64>()
    }

    #[test]
    fn test_sliced_list() -> teseladb_sqlplan::common::Result<()> {
        crate::scalar::nested::utils::tests::check_sliced_list_behavior(|input| {
            super::array_sort_inner(&[Rc::clone(input)])
        })
    }

    #[test]
    fn test_sliced_values() -> teseladb_sqlplan::common::Result<()> {
        // Slicing the child array makes its validity bitmap start partway
        // through a byte.
        let values = Int32Array::from(vec![
            Some(0),
            Some(0),
            Some(0),
            Some(3),
            None,
            Some(1),
            Some(2),
            None,
        ]);
        let input: ArrayRef = Rc::new(ListArray::new(
            Rc::new(Field::new_list_field(DataType::Int32, true)),
            OffsetBuffer::from_lengths([3, 2]),
            Rc::new(values.slice(3, 5)),
            None,
        ));
        for (nulls, expected) in [
            ("NULLS FIRST", [vec![None, Some(1), Some(3)], vec![None, Some(2)]]),
            ("NULLS LAST", [vec![Some(1), Some(3), None], vec![Some(2), None]]),
        ] {
            let result = super::array_sort_inner(&[
                Rc::clone(&input),
                Rc::new(StringArray::from(vec!["ASC"; 2])),
                Rc::new(StringArray::from(vec![nulls; 2])),
            ])?;
            let expected =
                ListArray::from_iter_primitive::<Int32Type, _, _>(expected.into_iter().map(Some));
            assert_eq!(result.as_ref(), &expected as &dyn Array, "{nulls}");
        }
        Ok(())
    }
}
