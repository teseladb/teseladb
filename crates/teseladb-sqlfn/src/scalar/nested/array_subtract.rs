// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_subtract function.

use crate::scalar::nested::utils::{
    array_math_binary_op, coerce_array_math_arg_types, make_scalar_function,
};
use teseladb_columns::array::ArrayRef;
use teseladb_columns::datatypes::{
    DataType,
    DataType::{LargeList, List},
};
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};

make_udf_expr_and_func!(
    ArraySubtract,
    array_subtract,
    array1 array2,
    "returns the element-wise difference of two numeric arrays.",
    array_subtract_udf
);

/// The SQL function `array_subtract`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArraySubtract {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArraySubtract {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns the element-wise difference of two numeric arrays of equal length, computed as `array1[i] - array2[i]` per position. NULL is propagated per element: if either input element at position `i` is NULL, the corresponding output element is NULL (positions are preserved). Returns NULL if either entire input array is NULL. Errors if the per-row lengths differ. Returns an empty array if both inputs are empty.".to_string(), "array_subtract(array1, array2)".to_string())
                .with_sql_example(r#"```sql
> select array_subtract([10.0, 20.0, 30.0], [1.0, 2.0, 3.0]);
+--------------------------------------------------------------+
| array_subtract(List([10.0,20.0,30.0]),List([1.0,2.0,3.0]))   |
+--------------------------------------------------------------+
| [9.0, 18.0, 27.0]                                            |
+--------------------------------------------------------------+
```"#)
                .with_argument("array1", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("array2", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for ArraySubtract {
    fn default() -> Self {
        Self::new()
    }
}

impl ArraySubtract {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::user_defined(Volatility::Immutable),
            aliases: vec!["list_subtract".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArraySubtract {
    fn name(&self) -> &str {
        "array_subtract"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        let [_, _] = take_function_args(self.name(), arg_types)?;
        coerce_array_math_arg_types(self.name(), arg_types)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_subtract_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_subtract_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array1, array2] = take_function_args("array_subtract", args)?;
    let sub = |a: f64, b: f64| a - b;
    match (array1.data_type(), array2.data_type()) {
        (List(_), List(_)) => array_math_binary_op::<i32, _>("array_subtract", array1, array2, sub),
        (LargeList(_), LargeList(_)) => {
            array_math_binary_op::<i64, _>("array_subtract", array1, array2, sub)
        }
        (arg_type1, arg_type2) => exec_err!(
            "array_subtract received unexpected types after coercion: {arg_type1} and {arg_type2}"
        ),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn test_sliced_capacity() -> Result<()> {
        crate::scalar::nested::utils::tests::check_sliced_list_behavior(|input| {
            array_subtract_inner(&[Rc::clone(input), Rc::clone(input)])
        })
    }
}
