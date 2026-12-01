// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for cardinality function.

use crate::scalar::nested::utils::make_scalar_function;
use std::rc::Rc;
use teseladb_columns::array::{Array, ArrayRef, GenericListArray, OffsetSizeTrait, UInt64Array};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::datatypes::{
    DataType,
    DataType::{FixedSizeList, LargeList, LargeListView, List, ListView, Map, Null, UInt64},
};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::cast::{
    as_fixed_size_list_array, as_large_list_array, as_large_list_view_array, as_list_array,
    as_list_view_array, as_map_array,
};
use teseladb_sqlplan::common::utils::{ListCoercion, take_function_args};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ArrayFunctionArgument, ArrayFunctionSignature, ColumnarValue, Documentation,
    ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignature, Volatility,
};

make_udf_expr_and_func!(
    Cardinality,
    cardinality,
    array,
    "returns the total number of elements in the array or map.",
    cardinality_udf
);

impl Cardinality {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::one_of(
                vec![
                    TypeSignature::ArraySignature(ArrayFunctionSignature::Array {
                        arguments: vec![ArrayFunctionArgument::Array],
                        array_coercion: Some(ListCoercion::FixedSizedListToList),
                    }),
                    TypeSignature::ArraySignature(ArrayFunctionSignature::MapArray),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

/// The SQL function `cardinality`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Cardinality {
    signature: Signature,
}

impl Cardinality {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns the total number of elements in the array.".to_string(), "cardinality(array)".to_string())
                .with_sql_example(r#"```sql
> select cardinality([[1, 2, 3, 4], [5, 6, 7, 8]]);
+--------------------------------------+
| cardinality(List([1,2,3,4,5,6,7,8])) |
+--------------------------------------+
| 8                                    |
+--------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for Cardinality {
    fn default() -> Self {
        Self::new()
    }
}
impl ScalarUDFImpl for Cardinality {
    fn name(&self) -> &str {
        "cardinality"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(UInt64)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(cardinality_inner)(&args.args)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn cardinality_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array] = take_function_args("cardinality", args)?;
    match array.data_type() {
        Null => Ok(Rc::new(UInt64Array::new_null(array.len()))),
        List(_) => {
            let list_array = as_list_array(array)?;
            generic_list_cardinality::<i32>(list_array)
        }
        LargeList(_) => {
            let list_array = as_large_list_array(array)?;
            generic_list_cardinality::<i64>(list_array)
        }
        Map(_, _) => {
            let map_array = as_map_array(array)?;
            Ok(cardinality_from_offsets(map_array.offsets(), map_array.nulls()))
        }
        arg_type => {
            exec_err!("cardinality does not support type {arg_type}")
        }
    }
}

fn cardinality_from_offsets<O: OffsetSizeTrait>(
    offsets: &OffsetBuffer<O>,
    nulls: Option<&NullBuffer>,
) -> ArrayRef {
    let values = offsets.lengths().map(|len| len as u64).collect::<Vec<_>>();
    Rc::new(UInt64Array::new(values.into(), nulls.cloned()))
}

fn generic_list_cardinality<O: OffsetSizeTrait>(array: &GenericListArray<O>) -> Result<ArrayRef> {
    // Nested lists require recursive counting; for all other lists, we can
    // compute the cardinality from offsets, which is much faster.
    if !array.values().data_type().is_list() {
        return Ok(cardinality_from_offsets(array.offsets(), array.nulls()));
    }

    let result = array
        .iter()
        .map(|arr| match arr {
            Some(arr) => value_cardinality(&arr).map(Some),
            None => Ok(None),
        })
        .collect::<Result<UInt64Array>>()?;
    Ok(Rc::new(result) as ArrayRef)
}

fn value_cardinality(array: &ArrayRef) -> Result<u64> {
    match array.data_type() {
        List(_) => {
            let list = as_list_array(&array)?;
            sum_list_cardinality(list.iter())
        }
        LargeList(_) => {
            let list = as_large_list_array(&array)?;
            sum_list_cardinality(list.iter())
        }
        ListView(_) => {
            let list = as_list_view_array(&array)?;
            sum_list_cardinality(list.iter())
        }
        LargeListView(_) => {
            let list = as_large_list_view_array(&array)?;
            sum_list_cardinality(list.iter())
        }
        FixedSizeList(..) => {
            let list = as_fixed_size_list_array(&array)?;
            sum_list_cardinality(list.iter())
        }
        _ => Ok(array.len() as u64),
    }
}

fn sum_list_cardinality<I>(mut iter: I) -> Result<u64>
where
    I: Iterator<Item = Option<ArrayRef>>,
{
    iter.try_fold(0u64, |total, arr| {
        let value_count = match arr {
            Some(arr) => value_cardinality(&arr)?,
            None => 0,
        };
        total
            .checked_add(value_count)
            .ok_or_else(|| teseladb_sqlplan::exec_error!("cardinality overflowed u64"))
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_columns::array::{Int32Array, MapArray, StructArray};
    use teseladb_columns::datatypes::Field;

    fn check_slices(array: &dyn Array) -> Result<()> {
        let expected = UInt64Array::from(vec![Some(1), Some(2), Some(0), None]);
        // Slices retain nonzero offsets into the values and validity buffers.
        for (offset, len) in [(0, 4), (1, 3), (2, 0)] {
            let result = cardinality_inner(&[array.slice(offset, len)])?;
            assert_eq!(result.as_ref(), &expected.slice(offset, len));
        }
        Ok(())
    }

    #[test]
    fn cardinality_flat_list_offsets() -> Result<()> {
        fn check<O: OffsetSizeTrait>() -> Result<()> {
            let values = Rc::new(Int32Array::from(vec![Some(1), None, Some(3), Some(4), Some(5)]));
            let array = GenericListArray::<O>::new(
                Rc::new(Field::new_list_field(DataType::Int32, true)),
                OffsetBuffer::from_lengths([1, 2, 0, 2]),
                values,
                Some(NullBuffer::from(vec![true, true, true, false])),
            );
            check_slices(&array)
        }
        check::<i32>()?;
        check::<i64>()
    }

    #[test]
    fn cardinality_map_offsets() -> Result<()> {
        let entries = StructArray::from(vec![
            (
                Rc::new(Field::new("key", DataType::Int32, false)),
                Rc::new(Int32Array::from(vec![1, 2, 3, 4, 5])) as ArrayRef,
            ),
            (
                Rc::new(Field::new("value", DataType::Int32, true)),
                Rc::new(Int32Array::from(vec![Some(1), None, Some(3), Some(4), Some(5)]))
                    as ArrayRef,
            ),
        ]);
        let array = MapArray::new(
            Rc::new(Field::new("entries", entries.data_type().clone(), false)),
            OffsetBuffer::from_lengths([1, 2, 0, 2]),
            entries,
            Some(NullBuffer::from(vec![true, true, true, false])),
            false,
        );
        check_slices(&array)
    }
}
