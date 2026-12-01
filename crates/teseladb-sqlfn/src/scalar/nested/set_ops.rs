// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_union, array_intersect and array_distinct functions.

use crate::scalar::nested::utils::make_scalar_function;
use std::fmt::{Display, Formatter};
use std::rc::Rc;
use teseladb_columns::array::{
    Array, ArrayRef, GenericListArray, OffsetSizeTrait, UInt32Array, UInt64Array, new_empty_array,
    new_null_array,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::compute::{concat, take};
use teseladb_columns::datatypes::DataType::{LargeList, List, Null};
use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_sqlplan::common::HashSet;
use teseladb_sqlplan::common::cast::{as_large_list_array, as_list_array};
use teseladb_sqlplan::common::float_semantics::normalize_floats;
use teseladb_sqlplan::common::utils::{ListCoercion, offset_span};
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use teseladb_sqlplan::{assert_eq_or_internal_err, exec_err, internal_err};

// Create static instances of ScalarUDFs for each function
make_udf_expr_and_func!(
    ArrayUnion,
    array_union,
    array1 array2,
    "returns an array of the elements in the union of array1 and array2 without duplicates.",
    array_union_udf
);

make_udf_expr_and_func!(
    ArrayIntersect,
    array_intersect,
    first_array second_array,
    "returns an array of the elements in the intersection of array1 and array2.",
    array_intersect_udf
);

make_udf_expr_and_func!(
    ArrayDistinct,
    array_distinct,
    array,
    "returns distinct values from the array after removing duplicates.",
    array_distinct_udf
);

/// The SQL function `array_union`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayUnion {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayUnion {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns an array of elements that are present in both arrays (all elements from both arrays) without duplicates.".to_string(), "array_union(array1, array2)".to_string())
                .with_sql_example(r#"```sql
> select array_union([1, 2, 3, 4], [5, 6, 3, 4]);
+----------------------------------------------------+
| array_union([1, 2, 3, 4], [5, 6, 3, 4]);           |
+----------------------------------------------------+
| [1, 2, 3, 4, 5, 6]                                 |
+----------------------------------------------------+
> select array_union([1, 2, 3, 4], [5, 6, 7, 8]);
+----------------------------------------------------+
| array_union([1, 2, 3, 4], [5, 6, 7, 8]);           |
+----------------------------------------------------+
| [1, 2, 3, 4, 5, 6, 7, 8]                           |
+----------------------------------------------------+
```"#)
                .with_argument("array1", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("array2", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for ArrayUnion {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayUnion {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::arrays(
                2,
                Some(ListCoercion::FixedSizedListToList),
                Volatility::Immutable,
            ),
            aliases: vec![String::from("list_union")],
        }
    }
}

impl ScalarUDFImpl for ArrayUnion {
    fn name(&self) -> &str {
        "array_union"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        let [array1, array2] = take_function_args(self.name(), arg_types)?;
        match (array1, array2) {
            (Null, Null) => Ok(DataType::new_list(Null, true)),
            (Null, dt) | (dt, Null) => Ok(dt.clone()),
            (dt, _) => Ok(dt.clone()),
        }
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_union_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// The SQL function `array_intersect`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayIntersect {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayIntersect {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns an array of elements in the intersection of array1 and array2.".to_string(), "array_intersect(array1, array2)".to_string())
                .with_sql_example(r#"```sql
> select array_intersect([1, 2, 3, 4], [5, 6, 3, 4]);
+----------------------------------------------------+
| array_intersect([1, 2, 3, 4], [5, 6, 3, 4]);       |
+----------------------------------------------------+
| [3, 4]                                             |
+----------------------------------------------------+
> select array_intersect([1, 2, 3, 4], [5, 6, 7, 8]);
+----------------------------------------------------+
| array_intersect([1, 2, 3, 4], [5, 6, 7, 8]);       |
+----------------------------------------------------+
| []                                                 |
+----------------------------------------------------+
```"#)
                .with_argument("array1", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("array2", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for ArrayIntersect {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayIntersect {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::arrays(
                2,
                Some(ListCoercion::FixedSizedListToList),
                Volatility::Immutable,
            ),
            aliases: vec![String::from("list_intersect")],
        }
    }
}

impl ScalarUDFImpl for ArrayIntersect {
    fn name(&self) -> &str {
        "array_intersect"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        let [array1, array2] = take_function_args(self.name(), arg_types)?;
        match (array1, array2) {
            (Null, Null) => Ok(DataType::new_list(Null, true)),
            (Null, dt) | (dt, Null) => Ok(dt.clone()),
            (dt, _) => Ok(dt.clone()),
        }
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_intersect_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// The SQL function `array_distinct`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayDistinct {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayDistinct {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns distinct values from the array after removing duplicates, in the order they first appear.".to_string(), "array_distinct(array)".to_string())
                .with_sql_example(r#"```sql
> select array_distinct([1, 3, 2, 3, 1, 2, 4]);
+---------------------------------------+
| array_distinct(List([1,3,2,3,1,2,4])) |
+---------------------------------------+
| [1, 3, 2, 4]                          |
+---------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl ArrayDistinct {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::array(Volatility::Immutable),
            aliases: vec!["list_distinct".to_string()],
        }
    }
}

impl Default for ArrayDistinct {
    fn default() -> Self {
        Self::new()
    }
}

impl ScalarUDFImpl for ArrayDistinct {
    fn name(&self) -> &str {
        "array_distinct"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_distinct_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// array_distinct SQL function
/// example: from list [1, 3, 2, 3, 1, 2, 4] to [1, 3, 2, 4]
fn array_distinct_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array] = take_function_args("array_distinct", args)?;
    match array.data_type() {
        Null => Ok(Rc::clone(array)),
        List(field) => {
            let array = as_list_array(&array)?;
            general_array_distinct(array, field)
        }
        LargeList(field) => {
            let array = as_large_list_array(&array)?;
            general_array_distinct(array, field)
        }
        arg_type => exec_err!("array_distinct does not support type {arg_type}"),
    }
}

#[derive(Debug, PartialEq, Copy, Clone)]
enum SetOp {
    Union,
    Intersect,
}

impl Display for SetOp {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            SetOp::Union => write!(f, "array_union"),
            SetOp::Intersect => write!(f, "array_intersect"),
        }
    }
}

pub(crate) fn normalize_visible_values<OffsetSize: OffsetSizeTrait>(
    array: &GenericListArray<OffsetSize>,
) -> ArrayRef {
    let (first, len) = offset_span(array.offsets());
    if first == 0 && len == array.values().len() {
        normalize_floats(array.values())
    } else {
        normalize_floats(&array.values().slice(first, len))
    }
}

fn generic_set_lists<OffsetSize: OffsetSizeTrait>(
    l: &GenericListArray<OffsetSize>,
    r: &GenericListArray<OffsetSize>,
    set_op: SetOp,
) -> Result<ArrayRef> {
    if l.is_empty() || l.value_type().is_null() {
        let field = Rc::new(Field::new_list_field(r.value_type(), true));
        return general_array_distinct::<OffsetSize>(r, &field);
    } else if r.is_empty() || r.value_type().is_null() {
        let field = Rc::new(Field::new_list_field(l.value_type(), true));
        return general_array_distinct::<OffsetSize>(l, &field);
    }

    assert_eq_or_internal_err!(
        l.value_type(),
        r.value_type(),
        "{set_op:?} is not implemented for '{l:?}' and '{r:?}'"
    );

    let converter = RowConverter::new(vec![SortField::new(l.value_type())])?;

    // Normalize -0.0 → +0.0 so RowConverter (which uses IEEE 754 totalOrder
    // and treats ±0 as distinct) groups them together. Use the normalized
    // arrays for both row conversion and the final output values.
    let l_values_norm = normalize_visible_values(l);
    let r_values_norm = normalize_visible_values(r);

    let rows_l = converter.convert_columns(&[Rc::clone(&l_values_norm)])?;
    let rows_r = converter.convert_columns(&[Rc::clone(&r_values_norm)])?;

    // Indices from the row converter are 0-based in the per-side slice;
    // concatenating those same slices lets indices map directly into the
    // combined values array.
    let combined_values = concat(&[l_values_norm.as_ref(), r_values_norm.as_ref()])?;
    let r_offset = l_values_norm.len();

    match set_op {
        SetOp::Union => {
            generic_set_loop::<OffsetSize, true>(l, r, &rows_l, &rows_r, &combined_values, r_offset)
        }
        SetOp::Intersect => generic_set_loop::<OffsetSize, false>(
            l,
            r,
            &rows_l,
            &rows_r,
            &combined_values,
            r_offset,
        ),
    }
}

/// Inner loop for set operations, parameterized by const generic to
/// avoid branching inside the hot loop.
fn generic_set_loop<OffsetSize: OffsetSizeTrait, const IS_UNION: bool>(
    l: &GenericListArray<OffsetSize>,
    r: &GenericListArray<OffsetSize>,
    rows_l: &teseladb_columns::row::Rows,
    rows_r: &teseladb_columns::row::Rows,
    combined_values: &ArrayRef,
    r_offset: usize,
) -> Result<ArrayRef> {
    let l_offsets = l.value_offsets();
    let r_offsets = r.value_offsets();
    let l_first = l.offsets()[0].as_usize();
    let r_first = r.offsets()[0].as_usize();

    let mut result_offsets = Vec::with_capacity(l.len() + 1);
    result_offsets.push(OffsetSize::usize_as(0));
    let initial_capacity = if IS_UNION {
        // Union can include all elements from both sides
        rows_l.num_rows()
    } else {
        // Intersect result is bounded by the smaller side
        rows_l.num_rows().min(rows_r.num_rows())
    };

    let mut indices: Vec<usize> = Vec::with_capacity(initial_capacity);

    // Reuse hash sets across iterations
    let mut seen: HashSet<_> = HashSet::default();
    let mut lookup_set: HashSet<_> = HashSet::default();
    for i in 0..l.len() {
        let last_offset = *result_offsets.last().unwrap();

        if l.is_null(i) || r.is_null(i) {
            result_offsets.push(last_offset);
            continue;
        }

        let l_start = l_offsets[i].as_usize() - l_first;
        let l_end = l_offsets[i + 1].as_usize() - l_first;
        let r_start = r_offsets[i].as_usize() - r_first;
        let r_end = r_offsets[i + 1].as_usize() - r_first;

        seen.clear();

        if IS_UNION {
            for idx in l_start..l_end {
                let row = rows_l.row(idx);
                if seen.insert(row) {
                    indices.push(idx);
                }
            }
            for idx in r_start..r_end {
                let row = rows_r.row(idx);
                if seen.insert(row) {
                    indices.push(idx + r_offset);
                }
            }
        } else {
            let l_len = l_end - l_start;
            let r_len = r_end - r_start;

            // Select shorter side for lookup, longer side for probing.
            // Track the probe side's offset into the combined values array.
            let (lookup_rows, lookup_range, probe_rows, probe_range, probe_offset) =
                if l_len < r_len {
                    (rows_l, l_start..l_end, rows_r, r_start..r_end, r_offset)
                } else {
                    (rows_r, r_start..r_end, rows_l, l_start..l_end, 0)
                };
            lookup_set.clear();
            lookup_set.reserve(lookup_range.len());

            // Build lookup table
            for idx in lookup_range {
                lookup_set.insert(lookup_rows.row(idx));
            }

            // Probe and emit distinct intersected rows
            for idx in probe_range {
                let row = probe_rows.row(idx);
                if lookup_set.contains(&row) && seen.insert(row) {
                    indices.push(idx + probe_offset);
                }
            }
        }
        result_offsets.push(last_offset + OffsetSize::usize_as(seen.len()));
    }

    // Gather distinct values by index from the combined values array.
    // Use UInt64Array for LargeList to support values arrays exceeding u32::MAX.
    let final_values = if indices.is_empty() {
        new_empty_array(&l.value_type())
    } else if OffsetSize::IS_LARGE {
        let indices = UInt64Array::from(indices.into_iter().map(|i| i as u64).collect::<Vec<_>>());
        take(combined_values.as_ref(), &indices, None)?
    } else {
        let indices = UInt32Array::from(indices.into_iter().map(|i| i as u32).collect::<Vec<_>>());
        take(combined_values.as_ref(), &indices, None)?
    };

    let arr = GenericListArray::<OffsetSize>::try_new(
        Rc::clone(l.value_field()),
        OffsetBuffer::new(result_offsets.into()),
        final_values,
        NullBuffer::union(l.nulls(), r.nulls()),
    )?;
    Ok(Rc::new(arr))
}

fn general_set_op(array1: &ArrayRef, array2: &ArrayRef, set_op: SetOp) -> Result<ArrayRef> {
    let len = array1.len();
    match (array1.data_type(), array2.data_type()) {
        (Null, Null) => Ok(new_null_array(&DataType::new_list(Null, true), len)),
        (Null, dt @ List(_))
        | (Null, dt @ LargeList(_))
        | (dt @ List(_), Null)
        | (dt @ LargeList(_), Null) => Ok(new_null_array(dt, len)),
        (List(_), List(_)) => {
            let array1 = as_list_array(&array1)?;
            let array2 = as_list_array(&array2)?;
            generic_set_lists::<i32>(array1, array2, set_op)
        }
        (LargeList(_), LargeList(_)) => {
            let array1 = as_large_list_array(&array1)?;
            let array2 = as_large_list_array(&array2)?;
            generic_set_lists::<i64>(array1, array2, set_op)
        }
        (data_type1, data_type2) => {
            internal_err!("{set_op} does not support types '{data_type1:?}' and '{data_type2:?}'")
        }
    }
}

fn array_union_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array1, array2] = take_function_args("array_union", args)?;
    general_set_op(array1, array2, SetOp::Union)
}

fn array_intersect_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array1, array2] = take_function_args("array_intersect", args)?;
    general_set_op(array1, array2, SetOp::Intersect)
}

fn general_array_distinct<OffsetSize: OffsetSizeTrait>(
    array: &GenericListArray<OffsetSize>,
    field: &FieldRef,
) -> Result<ArrayRef> {
    if array.is_empty() {
        return Ok(Rc::new(array.clone()) as ArrayRef);
    }
    let value_offsets = array.value_offsets();
    let dt = array.value_type();
    let mut offsets = Vec::with_capacity(array.len() + 1);
    offsets.push(OffsetSize::usize_as(0));

    let converter = RowConverter::new(vec![SortField::new(dt.clone())])?;

    // Normalize -0.0 → +0.0 so RowConverter (which uses IEEE 754 totalOrder
    // and treats ±0 as distinct) groups them together, and so the output
    // carries the canonical sign.
    let first_offset = value_offsets[0].as_usize();
    let values_norm = normalize_visible_values(array);
    let rows = converter.convert_columns(&[Rc::clone(&values_norm)])?;

    let mut indices: Vec<usize> = Vec::with_capacity(rows.num_rows());
    let mut seen: HashSet<_> = HashSet::default();
    for i in 0..array.len() {
        let last_offset = *offsets.last().unwrap();

        // Null list entries produce no output; just carry forward the offset.
        if array.is_null(i) {
            offsets.push(last_offset);
            continue;
        }

        let start = value_offsets[i].as_usize() - first_offset;
        let end = value_offsets[i + 1].as_usize() - first_offset;
        seen.clear();
        seen.reserve(end - start);

        // Walk the sub-array and keep only the first occurrence of each value.
        for idx in start..end {
            let row = rows.row(idx);
            if seen.insert(row) {
                indices.push(idx);
            }
        }
        offsets.push(last_offset + OffsetSize::usize_as(seen.len()));
    }

    // Gather distinct values in a single pass, using the computed `indices`.
    // Indices are relative to the visible, normalized values array.
    // Use UInt64Array for LargeList to support values arrays exceeding u32::MAX.
    let final_values = if indices.is_empty() {
        new_empty_array(&dt)
    } else if OffsetSize::IS_LARGE {
        let indices = UInt64Array::from(indices.into_iter().map(|i| i as u64).collect::<Vec<_>>());
        take(values_norm.as_ref(), &indices, None)?
    } else {
        let indices = UInt32Array::from(indices.into_iter().map(|i| i as u32).collect::<Vec<_>>());
        take(values_norm.as_ref(), &indices, None)?
    };

    Ok(Rc::new(GenericListArray::<OffsetSize>::try_new(
        Rc::clone(field),
        OffsetBuffer::new(offsets.into()),
        final_values,
        // Keep the list nulls
        array.nulls().cloned(),
    )?))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::{
        array::{Array, AsArray, Int32Array, LargeListArray, ListArray},
        buffer::OffsetBuffer,
        datatypes::{DataType, Field, Float64Type, Int32Type},
    };
    use teseladb_sqlplan::common::{Result, SqlError, config::ConfigOptions};
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl};

    use crate::scalar::nested::set_ops::{
        ArrayDistinct, ArrayIntersect, ArrayUnion, SetOp, array_distinct_udf,
        general_array_distinct, generic_set_lists,
    };

    /// Build two sliced ListArrays and return them along with the shared list
    /// field.
    ///
    /// l: [[1,2], [3,4], [5,6], [7,8]]  →  slice(1,2)  →  [[3,4], [5,6]]
    /// r: [[1,3], [3,5], [5,7], [7,1]]  →  slice(1,2)  →  [[3,5], [5,7]]
    fn make_sliced_pair() -> (ListArray, ListArray, Rc<Field>) {
        let l = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(2)]),
            Some(vec![Some(3), Some(4)]),
            Some(vec![Some(5), Some(6)]),
            Some(vec![Some(7), Some(8)]),
        ]);
        let r = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(3)]),
            Some(vec![Some(3), Some(5)]),
            Some(vec![Some(5), Some(7)]),
            Some(vec![Some(7), Some(1)]),
        ]);
        let field = Rc::new(Field::new("item", l.data_type().clone(), true));
        (l.slice(1, 2), r.slice(1, 2), field)
    }

    fn collect_i32_list(list: &ListArray) -> Vec<Vec<i32>> {
        (0..list.len())
            .map(|i| {
                let arr = list.value(i);
                arr.as_any().downcast_ref::<Int32Array>().unwrap().values().to_vec()
            })
            .collect()
    }

    fn collect_f64_bits<OffsetSize: teseladb_columns::array::OffsetSizeTrait>(
        list: &teseladb_columns::array::GenericListArray<OffsetSize>,
        row: usize,
    ) -> Vec<Option<u64>> {
        list.value(row)
            .as_primitive::<Float64Type>()
            .iter()
            .map(|value| value.map(f64::to_bits))
            .collect()
    }

    #[test]
    fn test_array_union_sliced_lists() -> Result<()> {
        let (l, r, field) = make_sliced_pair();

        let result = ArrayUnion::new().invoke_with_args(ScalarFunctionArgs {
            args: vec![ColumnarValue::Array(Rc::new(l)), ColumnarValue::Array(Rc::new(r))],
            arg_fields: vec![Rc::clone(&field), Rc::clone(&field)],
            number_rows: 2,
            return_field: Rc::clone(&field),
            config_options: Rc::new(ConfigOptions::default()),
        })?;

        let output = result.into_array(2)?;
        let output = output.as_list::<i32>();
        let rows = collect_i32_list(output);

        // Row 0: union([3,4], [3,5]) = [3,4,5]
        assert_eq!(rows[0], vec![3, 4, 5]);
        // Row 1: union([5,6], [5,7]) = [5,6,7]
        assert_eq!(rows[1], vec![5, 6, 7]);
        Ok(())
    }

    #[test]
    fn test_array_intersect_sliced_lists() -> Result<()> {
        let (l, r, field) = make_sliced_pair();

        let result = ArrayIntersect::new().invoke_with_args(ScalarFunctionArgs {
            args: vec![ColumnarValue::Array(Rc::new(l)), ColumnarValue::Array(Rc::new(r))],
            arg_fields: vec![Rc::clone(&field), Rc::clone(&field)],
            number_rows: 2,
            return_field: Rc::clone(&field),
            config_options: Rc::new(ConfigOptions::default()),
        })?;

        let output = result.into_array(2)?;
        let output = output.as_list::<i32>();
        let rows = collect_i32_list(output);

        // Row 0: intersect([3,4], [3,5]) = [3]
        assert_eq!(rows[0], vec![3]);
        // Row 1: intersect([5,6], [5,7]) = [5]
        assert_eq!(rows[1], vec![5]);
        Ok(())
    }

    #[test]
    fn test_array_distinct_sliced_list() -> Result<()> {
        // [[1,1], [3,3,4], [5,5,6], [7,7]]  →  slice(1,2)  →  [[3,3,4], [5,5,6]]
        let list = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![
            Some(vec![Some(1), Some(1)]),
            Some(vec![Some(3), Some(3), Some(4)]),
            Some(vec![Some(5), Some(5), Some(6)]),
            Some(vec![Some(7), Some(7)]),
        ]);
        let sliced = list.slice(1, 2);
        let field = Rc::new(Field::new("item", sliced.data_type().clone(), true));

        let result = ArrayDistinct::new().invoke_with_args(ScalarFunctionArgs {
            args: vec![ColumnarValue::Array(Rc::new(sliced))],
            arg_fields: vec![Rc::clone(&field)],
            number_rows: 2,
            return_field: field,
            config_options: Rc::new(ConfigOptions::default()),
        })?;

        let output = result.into_array(2)?;
        let output = output.as_list::<i32>();
        let rows = collect_i32_list(output);

        // Row 0: distinct([3,3,4]) = [3,4]
        assert_eq!(rows[0], vec![3, 4]);
        // Row 1: distinct([5,5,6]) = [5,6]
        assert_eq!(rows[1], vec![5, 6]);
        Ok(())
    }

    #[test]
    fn test_sliced_float_set_ops_preserve_semantics() -> Result<()> {
        let nan = f64::from_bits(0x7ff8_0000_0000_0042);
        let l = ListArray::from_iter_primitive::<Float64Type, _, _>(vec![
            Some(vec![Some(99.0)]),
            Some(vec![Some(-0.0), Some(0.0), Some(1.0), Some(nan), Some(nan), None, None]),
            None,
            Some(vec![Some(-99.0)]),
        ])
        .slice(1, 2);
        let r = ListArray::from_iter_primitive::<Float64Type, _, _>(vec![
            Some(vec![Some(98.0)]),
            Some(vec![Some(0.0), Some(2.0), Some(nan), None]),
            Some(vec![Some(1.0)]),
            Some(vec![Some(-98.0)]),
        ])
        .slice(1, 2);
        let distinct = general_array_distinct::<i32>(&l, l.value_field())?;
        let distinct = distinct.as_list::<i32>();
        assert_eq!(
            collect_f64_bits(distinct, 0),
            vec![Some(0.0_f64.to_bits()), Some(1.0_f64.to_bits()), Some(nan.to_bits()), None,]
        );
        assert!(distinct.is_null(1));

        let union = generic_set_lists::<i32>(&l, &r, SetOp::Union)?;
        let union = union.as_list::<i32>();
        assert_eq!(
            collect_f64_bits(union, 0),
            vec![
                Some(0.0_f64.to_bits()),
                Some(1.0_f64.to_bits()),
                Some(nan.to_bits()),
                None,
                Some(2.0_f64.to_bits()),
            ]
        );
        assert!(union.is_null(1));

        let intersect = generic_set_lists::<i32>(&l, &r, SetOp::Intersect)?;
        let intersect = intersect.as_list::<i32>();
        assert_eq!(
            collect_f64_bits(intersect, 0),
            vec![Some(0.0_f64.to_bits()), Some(nan.to_bits()), None]
        );
        assert!(intersect.is_null(1));
        Ok(())
    }

    #[test]
    fn test_array_distinct_sliced_float_large_list() -> Result<()> {
        let list = LargeListArray::from_iter_primitive::<Float64Type, _, _>(vec![
            Some(vec![Some(99.0)]),
            Some(vec![Some(-0.0), Some(0.0), Some(1.0), None, None]),
            Some(vec![Some(-99.0)]),
        ]);
        let sliced = list.slice(1, 1);
        let result = general_array_distinct::<i64>(&sliced, sliced.value_field())?;
        let result = result.as_list::<i64>();
        assert_eq!(
            collect_f64_bits(result, 0),
            vec![Some(0.0_f64.to_bits()), Some(1.0_f64.to_bits()), None]
        );
        Ok(())
    }

    #[test]
    fn test_array_distinct_sliced_empty_float_list() -> Result<()> {
        let list = ListArray::from_iter_primitive::<Float64Type, _, _>(vec![
            Some(vec![Some(-0.0), Some(99.0)]),
            Some(Vec::<Option<f64>>::new()),
            Some(vec![Some(-0.0), Some(0.0)]),
        ]);
        let sliced = list.slice(1, 1);
        let result = general_array_distinct::<i32>(&sliced, sliced.value_field())?;
        let result = result.as_list::<i32>();
        assert_eq!(result.len(), 1);
        assert_eq!(result.value_length(0), 0);
        Ok(())
    }

    #[test]
    fn test_array_distinct_inner_nullability_result_type_match_return_type() -> Result<(), SqlError>
    {
        let udf = array_distinct_udf();

        for inner_nullable in [true, false] {
            let inner_field = Field::new_list_field(DataType::Int32, inner_nullable);
            let input_field = Field::new_list("input", Rc::new(inner_field.clone()), true);

            // [[1, 1, 2]]
            let input_array = ListArray::new(
                inner_field.into(),
                OffsetBuffer::new(vec![0, 3].into()),
                Rc::new(Int32Array::new(vec![1, 1, 2].into(), None)),
                None,
            );

            let input_array = ColumnarValue::Array(Rc::new(input_array));

            let result = udf.invoke_with_args(ScalarFunctionArgs {
                args: vec![input_array],
                arg_fields: vec![input_field.clone().into()],
                number_rows: 1,
                return_field: input_field.clone().into(),
                config_options: Rc::new(ConfigOptions::default()),
            })?;

            assert_eq!(result.data_type(), udf.return_type(&[input_field.data_type().clone()])?);
        }
        Ok(())
    }
}
