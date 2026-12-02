// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for `array_append`, `array_prepend` and `array_concat` functions.

use std::rc::Rc;

use crate::iter::Itertools;
use crate::scalar::nested::make_array::make_array_inner;
use crate::scalar::nested::utils::{
    align_array_dimensions, check_datatypes, list_inner_field, list_type_with_element,
    make_scalar_function,
};
use teseladb_columns::array::{
    Array, ArrayData, ArrayRef, Capacities, GenericListArray, MutableArrayData, OffsetSizeTrait,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::utils::{
    base_type, coerced_fixed_size_list_to_list, offset_span_len,
};
use teseladb_sqlplan::common::{
    cast::as_generic_list_array,
    utils::{list_ndims, take_function_args},
};
use teseladb_sqlplan::expr::binary::type_union_resolution;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDFImpl, Signature,
    Volatility,
};
use teseladb_sqlplan::{exec_err, internal_err, plan_err};

make_udf_expr_and_func!(
    ArrayAppend,
    array_append,
    array element,                                // arg name
    "appends an element to the end of an array.", // doc
    array_append_udf                              // internal function name
);

/// The SQL function `array_append`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayAppend {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayAppend {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Appends an element to the end of an array.".to_string(), "array_append(array, element)".to_string())
                .with_sql_example(r#"```sql
> select array_append([1, 2, 3], 4);
+--------------------------------------+
| array_append(List([1,2,3]),Int64(4)) |
+--------------------------------------+
| [1, 2, 3, 4]                         |
+--------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("element", "Element to append to the array.")
                .build()
        })
    }
}

impl Default for ArrayAppend {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayAppend {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::array_and_element(Volatility::Immutable),
            aliases: vec![
                String::from("list_append"),
                String::from("array_push_back"),
                String::from("list_push_back"),
            ],
        }
    }
}

impl ScalarUDFImpl for ArrayAppend {
    fn name(&self) -> &str {
        "array_append"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be used instead")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let [array_field, element_field] = take_function_args(self.name(), args.arg_fields)?;
        let data_type = append_prepend_return_type(
            array_field.data_type(),
            element_field.data_type(),
            element_field.is_nullable(),
        );
        Ok(Rc::new(Field::new(self.name(), data_type, true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let return_type = args.return_field.data_type().clone();
        make_scalar_function(|args: &[ArrayRef]| array_append_inner(args, &return_type))(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

make_udf_expr_and_func!(
    ArrayPrepend,
    array_prepend,
    element array,
    "Prepends an element to the beginning of an array.",
    array_prepend_udf
);

/// The SQL function `array_prepend`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayPrepend {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayPrepend {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Prepends an element to the beginning of an array.".to_string(), "array_prepend(element, array)".to_string())
                .with_sql_example(r#"```sql
> select array_prepend(1, [2, 3, 4]);
+---------------------------------------+
| array_prepend(Int64(1),List([2,3,4])) |
+---------------------------------------+
| [1, 2, 3, 4]                          |
+---------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("element", "Element to prepend to the array.")
                .build()
        })
    }
}

impl Default for ArrayPrepend {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayPrepend {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::element_and_array(Volatility::Immutable),
            aliases: vec![
                String::from("list_prepend"),
                String::from("array_push_front"),
                String::from("list_push_front"),
            ],
        }
    }
}

impl ScalarUDFImpl for ArrayPrepend {
    fn name(&self) -> &str {
        "array_prepend"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be used instead")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let [element_field, array_field] = take_function_args(self.name(), args.arg_fields)?;
        let data_type = append_prepend_return_type(
            array_field.data_type(),
            element_field.data_type(),
            element_field.is_nullable(),
        );
        Ok(Rc::new(Field::new(self.name(), data_type, true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let return_type = args.return_field.data_type().clone();
        make_scalar_function(|args: &[ArrayRef]| array_prepend_inner(args, &return_type))(
            &args.args,
        )
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

make_udf_expr_and_func!(ArrayConcat, array_concat, "Concatenates arrays.", array_concat_udf);

/// The SQL function `array_concat`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayConcat {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayConcat {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Concatenates arrays.".to_string(), "array_concat(array[, ..., array_n])".to_string())
                .with_sql_example(r#"```sql
> select array_concat([1, 2], [3, 4], [5, 6]);
+---------------------------------------------------+
| array_concat(List([1,2]),List([3,4]),List([5,6])) |
+---------------------------------------------------+
| [1, 2, 3, 4, 5, 6]                                |
+---------------------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("array_n", "Subsequent array column or literal array to concatenate.")
                .build()
        })
    }
}

impl Default for ArrayConcat {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayConcat {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::user_defined(Volatility::Immutable),
            aliases: vec![
                String::from("array_cat"),
                String::from("list_concat"),
                String::from("list_cat"),
            ],
        }
    }
}

impl ScalarUDFImpl for ArrayConcat {
    fn name(&self) -> &str {
        "array_concat"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        array_concat_return_type(self.name(), arg_types)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let return_type = args.return_field.data_type().clone();
        make_scalar_function(|args: &[ArrayRef]| array_concat_with_return_type(args, &return_type))(
            &args.args,
        )
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        let return_type = self.return_type(arg_types)?;
        let return_ndims = list_ndims(&return_type);

        Ok(arg_types
            .iter()
            .map(|arg_type| {
                let arg_ndims = list_ndims(arg_type);
                if arg_ndims == 0 {
                    return_type.clone()
                } else {
                    peel_list_type(&return_type, return_ndims - arg_ndims)
                }
            })
            .collect())
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_concat_return_type(name: &str, arg_types: &[DataType]) -> Result<DataType> {
    let mut max_dims = 0;
    let wrap_with_large_list =
        arg_types.iter().any(|arg_type| matches!(arg_type, DataType::LargeList(_)));
    let mut aligned_types = Vec::with_capacity(arg_types.len());

    for arg_type in arg_types {
        match arg_type {
            DataType::Null
            | DataType::List(_)
            | DataType::FixedSizeList(..)
            | DataType::LargeList(_) => (),
            arg_type => {
                return plan_err!("{name} does not support type {arg_type}");
            }
        }

        max_dims = max_dims.max(list_ndims(arg_type));
    }

    if max_dims == 0 {
        return Ok(DataType::Null);
    }

    if max_dims == 1 {
        let element_types: Vec<DataType> = arg_types.iter().map(base_type).collect();
        let Some(element_type) = type_union_resolution(&element_types) else {
            return plan_err!(
                "Failed to unify argument types of {name}: [{}]",
                arg_types.iter().join(", ")
            );
        };
        return Ok(if wrap_with_large_list {
            DataType::new_large_list(element_type, true)
        } else {
            DataType::new_list(element_type, true)
        });
    }

    for arg_type in arg_types {
        aligned_types.push(align_type_dimensions(arg_type, max_dims, wrap_with_large_list));
    }

    if let Some(return_type) = type_union_resolution(&aligned_types) {
        Ok(return_type)
    } else {
        plan_err!("Failed to unify argument types of {name}: [{}]", arg_types.iter().join(", "))
    }
}

fn align_type_dimensions(
    data_type: &DataType,
    max_dims: u64,
    wrap_with_large_list: bool,
) -> DataType {
    let mut aligned_type = coerced_fixed_size_list_to_list(data_type);

    for _ in list_ndims(data_type)..max_dims {
        aligned_type = if wrap_with_large_list {
            DataType::new_large_list(aligned_type, true)
        } else {
            DataType::new_list(aligned_type, true)
        };
    }

    aligned_type
}

fn peel_list_type(data_type: &DataType, levels: u64) -> DataType {
    let mut peeled_type = data_type.clone();

    for _ in 0..levels {
        peeled_type = match peeled_type {
            DataType::List(field)
            | DataType::LargeList(field)
            | DataType::FixedSizeList(field, _) => field.data_type().clone(),
            other => other,
        };
    }

    peeled_type
}

/// Array concat inner.
pub fn array_concat_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let arg_types: Vec<DataType> = args.iter().map(|arg| arg.data_type().clone()).collect();
    let return_type = array_concat_return_type("array_concat", &arg_types)?;
    array_concat_with_return_type(args, &return_type)
}

fn array_concat_with_return_type(args: &[ArrayRef], return_type: &DataType) -> Result<ArrayRef> {
    if args.is_empty() {
        return exec_err!("array_concat expects at least one argument");
    }

    // A row is NULL when all its arguments are NULL (concat_internal reads that per row, before
    // the dimensions are aligned); a batch where every argument is NULL is that case for each row.
    let all_null = args
        .iter()
        .filter(|arg| arg.data_type() != &DataType::Null)
        .all(|arg| arg.null_count() == arg.len());

    if all_null {
        Ok(teseladb_columns::array::make_array(ArrayData::new_null(return_type, args[0].len())))
    } else {
        let field = list_inner_field("array_concat", return_type)?;
        match return_type {
            DataType::List(_) => concat_internal::<i32>(args, Some(&field), RowNulls::Inputs),
            DataType::LargeList(_) => concat_internal::<i64>(args, Some(&field), RowNulls::Inputs),
            arg_type => exec_err!("array_concat does not support type {arg_type}"),
        }
    }
}

/// Return type shared by `array_append` and `array_prepend`: the input list
/// type, except that its inner field is nullable whenever the appended or
/// prepended element may be null.
fn append_prepend_return_type(
    array_type: &DataType,
    element_type: &DataType,
    element_nullable: bool,
) -> DataType {
    if array_type.is_null() {
        DataType::new_list(element_type.clone(), true)
    } else {
        list_type_with_element(array_type, element_nullable)
    }
}

/// Which arrays say that a row of [`concat_internal`]'s output is NULL.
#[derive(Clone, Copy)]
enum RowNulls {
    /// The arguments as given: `array_concat` answers NULL for a row whose arguments are all
    /// NULL, also when one of them has fewer dimensions than the result, whatever the other rows
    /// of the batch are (025 FR-007).
    Inputs,
    /// The arguments once their dimensions are aligned, where a wrapped NULL is a list holding a
    /// null element: `array_append` and `array_prepend` of a nested element.
    Aligned,
}

/// The null buffer of a row-wise concatenation: a row is NULL only if it is NULL in every
/// array, the OR of their validity bits. An array without a null buffer makes every row valid.
fn row_nulls_of<'a>(nulls: impl Iterator<Item = Option<&'a NullBuffer>>) -> Option<NullBuffer> {
    nulls
        .map(|n| n.map(|n| n.inner().clone()))
        .reduce(|a, b| Some(&a? | &b?))
        .flatten()
        .map(NullBuffer::new)
}

/// Concatenates the list arrays in `args` row-wise.
///
/// `field` is the list field the output must carry. `array_concat` passes the
/// inner field of its planned return type, and `array_append` / `array_prepend`
/// pass their input's field. `None` derives the field from the aligned inputs.
fn concat_internal<O: OffsetSizeTrait>(
    args: &[ArrayRef],
    field: Option<&FieldRef>,
    row_nulls: RowNulls,
) -> Result<ArrayRef> {
    let input_nulls = row_nulls_of(args.iter().map(|arg| arg.nulls()));
    let args = align_array_dimensions::<O>(args.to_vec())?;

    let list_arrays =
        args.iter().map(|arg| as_generic_list_array::<O>(arg)).collect::<Result<Vec<_>>>()?;
    let row_count = list_arrays[0].len();

    // Extract underlying values ArrayData from each list array for MutableArrayData.
    let values_data: Vec<ArrayData> = list_arrays.iter().map(|la| la.values().to_data()).collect();
    let values_data_refs: Vec<&ArrayData> = values_data.iter().collect();

    // Only reserve for values covered by the visible rows of each input.
    let total_capacity: usize =
        list_arrays.iter().map(|array| offset_span_len(array.offsets())).sum();

    let mut mutable = MutableArrayData::with_capacities(
        values_data_refs,
        false,
        Capacities::Array(total_capacity),
    );
    let mut offsets: Vec<O> = Vec::with_capacity(row_count + 1);
    offsets.push(O::zero());

    let valid = match row_nulls {
        RowNulls::Inputs => input_nulls,
        RowNulls::Aligned => row_nulls_of(list_arrays.iter().map(|la| la.nulls())),
    };

    for row_idx in 0..row_count {
        if valid.as_ref().is_some_and(|nulls| nulls.is_null(row_idx)) {
            offsets.push(O::usize_as(mutable.len()));
            continue;
        }
        for (arr_idx, list_array) in list_arrays.iter().enumerate() {
            if list_array.is_null(row_idx) {
                continue;
            }
            let start = list_array.offsets()[row_idx].to_usize().unwrap();
            let end = list_array.offsets()[row_idx + 1].to_usize().unwrap();
            if start < end {
                mutable.try_extend(arr_idx, start, end)?;
            }
        }
        offsets.push(O::usize_as(mutable.len()));
    }

    let field = match field {
        Some(field) => Rc::clone(field),
        None => Rc::new(Field::new_list_field(list_arrays[0].value_type(), true)),
    };
    let data = mutable.freeze();

    Ok(Rc::new(GenericListArray::<O>::try_new(
        field,
        OffsetBuffer::new(offsets.into()),
        teseladb_columns::array::make_array(data),
        valid,
    )?))
}

// Kernel functions

fn array_append_inner(args: &[ArrayRef], return_type: &DataType) -> Result<ArrayRef> {
    let [array, values] = take_function_args("array_append", args)?;
    match array.data_type() {
        DataType::Null => make_array_inner(&[Rc::clone(values)]),
        DataType::List(_) => general_append_and_prepend::<i32>(args, true, return_type),
        DataType::LargeList(_) => general_append_and_prepend::<i64>(args, true, return_type),
        arg_type => exec_err!("array_append does not support type {arg_type}"),
    }
}

fn array_prepend_inner(args: &[ArrayRef], return_type: &DataType) -> Result<ArrayRef> {
    let [values, array] = take_function_args("array_prepend", args)?;
    match array.data_type() {
        DataType::Null => make_array_inner(&[Rc::clone(values)]),
        DataType::List(_) => general_append_and_prepend::<i32>(args, false, return_type),
        DataType::LargeList(_) => general_append_and_prepend::<i64>(args, false, return_type),
        arg_type => exec_err!("array_prepend does not support type {arg_type}"),
    }
}

fn general_append_and_prepend<O: OffsetSizeTrait>(
    args: &[ArrayRef],
    is_append: bool,
    return_type: &DataType,
) -> Result<ArrayRef>
where
    i64: TryInto<O>,
{
    let (list_array, element_array) = if is_append {
        let list_array = as_generic_list_array::<O>(&args[0])?;
        let element_array = &args[1];
        check_datatypes("array_append", &[element_array, list_array.values()])?;
        (list_array, element_array)
    } else {
        let list_array = as_generic_list_array::<O>(&args[1])?;
        let element_array = &args[0];
        check_datatypes("array_prepend", &[list_array.values(), element_array])?;
        (list_array, element_array)
    };

    let name = if is_append { "array_append" } else { "array_prepend" };
    let field = list_inner_field(name, return_type)?;

    let res = match list_array.value_type() {
        DataType::List(_) | DataType::LargeList(_) => {
            concat_internal::<O>(args, Some(&field), RowNulls::Aligned)?
        }
        _ => {
            return generic_append_and_prepend::<O>(list_array, element_array, field, is_append);
        }
    };

    Ok(res)
}

/// Appends or prepends elements to a ListArray.
///
/// This function takes a ListArray, an ArrayRef, a FieldRef, and a boolean flag
/// indicating whether to append or prepend the elements. It returns a `Result<ArrayRef>`
/// representing the resulting ListArray after the operation. A NULL list is
/// treated as an empty list, so its result holds only the element.
///
/// # Arguments
///
/// * `list_array` - A reference to the ListArray to which elements will be appended/prepended.
/// * `element_array` - A reference to the Array containing elements to be appended/prepended.
/// * `field` - The list field the output must carry, taken from the promised return type.
/// * `is_append` - A boolean flag indicating whether to append (`true`) or prepend (`false`) elements.
///
/// # Examples
///
/// ```text
/// generic_append_and_prepend(
///     [1, 2, 3], 4, append => [1, 2, 3, 4]
///     5, [6, 7, 8], prepend => [5, 6, 7, 8]
///     NULL, 4, append => [4]
/// )
/// ```
fn generic_append_and_prepend<O: OffsetSizeTrait>(
    list_array: &GenericListArray<O>,
    element_array: &ArrayRef,
    field: FieldRef,
    is_append: bool,
) -> Result<ArrayRef>
where
    i64: TryInto<O>,
{
    let mut offsets = Vec::with_capacity(list_array.len() + 1);
    offsets.push(O::usize_as(0));
    let values = list_array.values();
    let original_data = values.to_data();
    let element_data = element_array.to_data();
    let capacity = Capacities::Array(offset_span_len(list_array.offsets()) + element_array.len());

    let mut mutable =
        MutableArrayData::with_capacities(vec![&original_data, &element_data], false, capacity);

    let values_index = 0;
    let element_index = 1;

    for (row_index, offset_window) in list_array.offsets().windows(2).enumerate() {
        let (start, end) = if list_array.is_null(row_index) {
            (0, 0)
        } else {
            (offset_window[0].to_usize().unwrap(), offset_window[1].to_usize().unwrap())
        };
        if is_append {
            mutable.try_extend(values_index, start, end)?;
            mutable.try_extend(element_index, row_index, row_index + 1)?;
        } else {
            mutable.try_extend(element_index, row_index, row_index + 1)?;
            mutable.try_extend(values_index, start, end)?;
        }
        offsets.push(offsets[row_index] + O::usize_as(end - start + 1));
    }

    let data = mutable.freeze();

    Ok(Rc::new(GenericListArray::<O>::try_new(
        field,
        OffsetBuffer::new(offsets.into()),
        teseladb_columns::array::make_array(data),
        None,
    )?))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn test_concat_sliced_capacity() -> Result<()> {
        crate::scalar::nested::utils::tests::check_sliced_list_behavior(|input| {
            array_concat_inner(&[Rc::clone(input), Rc::clone(input)])
        })
    }

    /// `array_concat(<2-D NULL>, <1-D NULL>)` is NULL: a row whose arguments are all NULL is
    /// NULL, even when one of them has fewer dimensions than the result.
    #[test]
    fn test_concat_all_null_batch_with_lower_dimension_is_null() -> Result<()> {
        let one_d = DataType::new_list(DataType::Int64, true);
        let two_d = DataType::new_list(one_d.clone(), true);
        let result = array_concat_inner(&[
            teseladb_columns::array::new_null_array(&two_d, 1),
            teseladb_columns::array::new_null_array(&one_d, 1),
        ])?;
        assert_eq!(result.data_type(), &two_d);
        assert!(result.is_null(0));
        Ok(())
    }

    /// The same row is NULL in a batch with other rows: its value does not depend on how the
    /// scan cuts the rows into batches (025 FR-007). A NULL argument of fewer dimensions only
    /// adds nothing to a row that another argument makes a list.
    #[test]
    fn test_concat_all_null_row_with_lower_dimension_is_null_in_any_batch() -> Result<()> {
        use teseladb_columns::array::ListArray;
        use teseladb_columns::datatypes::Int64Type;

        let one_d =
            ListArray::from_iter_primitive::<Int64Type, _, _>(vec![Some(vec![Some(1)]), None]);
        let one_d_type = one_d.data_type().clone();
        // [[[1]], NULL] as List(List(Int64)).
        let two_d: ArrayRef = Rc::new(GenericListArray::<i32>::try_new(
            Rc::new(Field::new_list_field(one_d_type.clone(), true)),
            OffsetBuffer::new(vec![0, 1, 1].into()),
            Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![Some(vec![Some(1)])])),
            Some(NullBuffer::from(vec![true, false])),
        )?);
        // [NULL, NULL] and [[2], NULL] as List(Int64).
        let partly_null: ArrayRef =
            Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
                Some(vec![Some(2)]),
                None,
            ]));
        let one_d_nulls = teseladb_columns::array::new_null_array(&one_d_type, 2);
        let result = array_concat_inner(&[Rc::clone(&two_d), Rc::clone(&partly_null)])?;
        let list = as_generic_list_array::<i32>(&result)?;
        assert!(!list.is_null(0));
        assert_eq!(list.value(0).len(), 2, "[[1], [2]]");
        assert!(list.is_null(1), "both arguments NULL in row 1");
        let result = array_concat_inner(&[two_d, one_d_nulls])?;
        let list = as_generic_list_array::<i32>(&result)?;
        assert_eq!(list.value(0).len(), 2, "[[1], NULL]");
        assert!(list.is_null(1), "both arguments NULL in row 1");
        Ok(())
    }

    /// Lists of the same dimensions, all null in the batch, still give NULL.
    #[test]
    fn test_concat_all_null_batch_same_dimension_is_null() -> Result<()> {
        let one_d = DataType::new_list(DataType::Int64, true);
        let result = array_concat_inner(&[
            teseladb_columns::array::new_null_array(&one_d, 2),
            teseladb_columns::array::new_null_array(&one_d, 2),
        ])?;
        assert_eq!(result.null_count(), 2);
        Ok(())
    }

    #[test]
    fn test_append_sliced_capacity() -> Result<()> {
        crate::scalar::nested::utils::tests::check_sliced_list_behavior(|input| {
            array_append_inner(
                &[
                    Rc::clone(input),
                    Rc::new(teseladb_columns::array::Float64Array::from(vec![3.0; input.len()])),
                ],
                input.data_type(),
            )
        })
    }
}
