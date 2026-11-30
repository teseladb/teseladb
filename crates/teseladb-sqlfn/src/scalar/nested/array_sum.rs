// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_sum function.

use crate::scalar::nested::utils::make_scalar_function;
use std::rc::Rc;
use teseladb_columns::array::{Array, ArrayRef, Float64Array, OffsetSizeTrait};
use teseladb_columns::datatypes::{
    DataType,
    DataType::{FixedSizeList, LargeList, List, Null},
    Field,
};
use teseladb_sqlplan::common::cast::{as_float64_array, as_generic_list_array};
use teseladb_sqlplan::common::utils::{ListCoercion, coerced_type_with_base_type_only};
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use teseladb_sqlplan::{internal_err, plan_err};

make_udf_expr_and_func!(
    ArraySum,
    array_sum,
    array,
    "returns the sum of elements in a numeric array.",
    array_sum_udf
);

/// The SQL function `array_sum`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArraySum {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArraySum {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns the sum of the elements of the input array, computed as `array[0] + array[1] + ...`. NULL elements are skipped (per SQL aggregate convention). Returns NULL if the input row is NULL, every element is NULL, or the array is empty.".to_string(), "array_sum(array)".to_string())
                .with_sql_example(r#"```sql
> select array_sum([1.0, 2.0, 3.0]);
+--------------------------------+
| array_sum(List([1.0,2.0,3.0])) |
+--------------------------------+
| 6.0                            |
+--------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for ArraySum {
    fn default() -> Self {
        Self::new()
    }
}

impl ArraySum {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::user_defined(Volatility::Immutable),
            aliases: vec!["list_sum".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArraySum {
    fn name(&self) -> &str {
        "array_sum"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Float64)
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        let [arg_type] = take_function_args(self.name(), arg_types)?;
        let coercion = Some(&ListCoercion::FixedSizedListToList);

        if !matches!(arg_type, Null | List(_) | LargeList(_) | FixedSizeList(..)) {
            return plan_err!("{} does not support type {arg_type}", self.name());
        }

        let coerced = if matches!(arg_type, Null) {
            List(Rc::new(Field::new_list_field(DataType::Float64, true)))
        } else {
            coerced_type_with_base_type_only(arg_type, &DataType::Float64, coercion)
        };

        Ok(vec![coerced])
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_sum_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_sum_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array] = take_function_args("array_sum", args)?;
    match array.data_type() {
        List(_) => general_array_sum::<i32>(array),
        LargeList(_) => general_array_sum::<i64>(array),
        arg_type => {
            internal_err!("array_sum received unexpected type after coercion: {arg_type}")
        }
    }
}

fn general_array_sum<O: OffsetSizeTrait>(array: &ArrayRef) -> Result<ArrayRef> {
    let list_array = as_generic_list_array::<O>(array)?;
    let values = as_float64_array(list_array.values())?;
    let offsets = list_array.value_offsets();

    let mut builder = Float64Array::builder(list_array.len());

    for row in 0..list_array.len() {
        if list_array.is_null(row) {
            builder.append_null();
            continue;
        }

        let start = offsets[row].as_usize();
        let end = offsets[row + 1].as_usize();

        // Empty arrays and all-NULL arrays both yield NULL — same behavior as SQL SUM over an empty
        // set or all-NULL column.
        let mut sum = 0.0_f64;
        let mut any_valid = false;
        for i in start..end {
            if values.is_valid(i) {
                sum += values.value(i);
                any_valid = true;
            }
        }

        if any_valid {
            builder.append_value(sum);
        } else {
            builder.append_null();
        }
    }

    Ok(Rc::new(builder.finish()))
}
