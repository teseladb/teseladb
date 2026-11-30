// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for flatten function.

use crate::scalar::nested::utils::make_scalar_function;
use std::rc::Rc;
use teseladb_columns::array::{Array, ArrayRef, GenericListArray, OffsetSizeTrait};
use teseladb_columns::buffer::OffsetBuffer;
use teseladb_columns::datatypes::{
    DataType,
    DataType::{FixedSizeList, LargeList, List, Null},
};
use teseladb_sqlplan::common::cast::{as_large_list_array, as_list_array};
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};

make_udf_expr_and_func!(
    Flatten,
    flatten,
    array,
    "flattens an array of arrays into a single array.",
    flatten_udf
);

/// The SQL function `flatten`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Flatten {
    signature: Signature,
    aliases: Vec<String>,
}

impl Flatten {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Converts an array of arrays to a flat array.\n\n- Applies to any depth of nested arrays\n- Does not change arrays that are already flat\n\nThe flattened array contains all the elements from all source arrays.".to_string(), "flatten(array)".to_string())
                .with_sql_example(r#"```sql
> select flatten([[1, 2], [3, 4]]);
+------------------------------+
| flatten(List([1,2], [3,4]))  |
+------------------------------+
| [1, 2, 3, 4]                 |
+------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for Flatten {
    fn default() -> Self {
        Self::new()
    }
}

impl Flatten {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { signature: Signature::array(Volatility::Immutable), aliases: vec![] }
    }
}

impl ScalarUDFImpl for Flatten {
    fn name(&self) -> &str {
        "flatten"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        let data_type = match &arg_types[0] {
            List(field) => match field.data_type() {
                List(field) | FixedSizeList(field, _) => List(Rc::clone(field)),
                LargeList(field) => LargeList(Rc::clone(field)),
                _ => arg_types[0].clone(),
            },
            LargeList(field) => match field.data_type() {
                List(field) | LargeList(field) | FixedSizeList(field, _) => {
                    LargeList(Rc::clone(field))
                }
                _ => arg_types[0].clone(),
            },
            Null => Null,
            _ => exec_err!("Not reachable, data_type should be List, LargeList or FixedSizeList")?,
        };

        Ok(data_type)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(flatten_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn flatten_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array] = take_function_args("flatten", args)?;

    match array.data_type() {
        List(_) => {
            let (_field, offsets, values, nulls) = as_list_array(&array)?.clone().into_parts();
            let values = cast_fsl_to_list(values)?;

            match values.data_type() {
                List(_) => {
                    let (inner_field, inner_offsets, inner_values, _) =
                        as_list_array(&values)?.clone().into_parts();
                    let offsets = get_offsets_for_flatten::<i32, i32>(inner_offsets, &offsets);
                    let flattened_array =
                        GenericListArray::<i32>::new(inner_field, offsets, inner_values, nulls);

                    Ok(Rc::new(flattened_array) as ArrayRef)
                }
                LargeList(_) => {
                    let (inner_field, inner_offsets, inner_values, _) =
                        as_large_list_array(&values)?.clone().into_parts();
                    let offsets = get_offsets_for_flatten::<i64, i32>(inner_offsets, &offsets);
                    let flattened_array =
                        GenericListArray::<i64>::new(inner_field, offsets, inner_values, nulls);
                    Ok(Rc::new(flattened_array) as ArrayRef)
                }
                _ => Ok(Rc::clone(array) as ArrayRef),
            }
        }
        LargeList(_) => {
            let (_field, offsets, values, nulls) =
                as_large_list_array(&array)?.clone().into_parts();
            let values = cast_fsl_to_list(values)?;

            match values.data_type() {
                List(_) => {
                    let (inner_field, inner_offsets, inner_values, _) =
                        as_list_array(&values)?.clone().into_parts();
                    let offsets = get_large_offsets_for_flatten(inner_offsets, &offsets);
                    let flattened_array =
                        GenericListArray::<i64>::new(inner_field, offsets, inner_values, nulls);

                    Ok(Rc::new(flattened_array) as ArrayRef)
                }
                LargeList(_) => {
                    let (inner_field, inner_offsets, inner_values, _) =
                        as_large_list_array(&values)?.clone().into_parts();
                    let offsets = get_offsets_for_flatten::<i64, i64>(inner_offsets, &offsets);
                    let flattened_array =
                        GenericListArray::<i64>::new(inner_field, offsets, inner_values, nulls);

                    Ok(Rc::new(flattened_array) as ArrayRef)
                }
                _ => Ok(Rc::clone(array) as ArrayRef),
            }
        }
        Null => Ok(Rc::clone(array)),
        _ => {
            exec_err!("flatten does not support type '{}'", array.data_type())
        }
    }
}

// Create new offsets that are equivalent to `flatten` the array.
fn get_offsets_for_flatten<O: OffsetSizeTrait, P: OffsetSizeTrait>(
    inner_offsets: OffsetBuffer<O>,
    outer_offsets: &OffsetBuffer<P>,
) -> OffsetBuffer<O> {
    let buffer = inner_offsets.into_inner();
    let offsets: Vec<O> = outer_offsets.iter().map(|i| buffer[i.to_usize().unwrap()]).collect();
    OffsetBuffer::new(offsets.into())
}

// Create new large offsets that are equivalent to `flatten` the array.
fn get_large_offsets_for_flatten<O: OffsetSizeTrait, P: OffsetSizeTrait>(
    inner_offsets: OffsetBuffer<O>,
    outer_offsets: &OffsetBuffer<P>,
) -> OffsetBuffer<i64> {
    let buffer = inner_offsets.into_inner();
    let offsets: Vec<i64> =
        outer_offsets.iter().map(|i| buffer[i.to_usize().unwrap()].to_i64().unwrap()).collect();
    OffsetBuffer::new(offsets.into())
}

fn cast_fsl_to_list(array: ArrayRef) -> Result<ArrayRef> {
    match array.data_type() {
        FixedSizeList(field, _) => {
            Ok(teseladb_columns::compute::cast(&array, &List(Rc::clone(field)))?)
        }
        _ => Ok(array),
    }
}
