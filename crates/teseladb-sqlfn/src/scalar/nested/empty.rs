// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for array_empty function.

use crate::scalar::nested::utils::make_scalar_function;
use std::rc::Rc;
use teseladb_columns::array::{Array, ArrayRef, BooleanArray, OffsetSizeTrait};
use teseladb_columns::buffer::BooleanBuffer;
use teseladb_columns::datatypes::{
    DataType,
    DataType::{Boolean, FixedSizeList, LargeList, List},
};
use teseladb_sqlplan::common::cast::as_generic_list_array;
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};

make_udf_expr_and_func!(
    ArrayEmpty,
    array_empty,
    array,
    "returns true for an empty array or false for a non-empty array.",
    array_empty_udf
);

/// The SQL function `empty`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayEmpty {
    signature: Signature,
    aliases: Vec<String>,
}

impl ArrayEmpty {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns true for an empty array or false for a non-empty array.".to_string(), "empty(array)".to_string())
                .with_sql_example(r#"```sql
> select empty([1]);
+------------------+
| empty(List([1])) |
+------------------+
| false            |
+------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .build()
        })
    }
}

impl Default for ArrayEmpty {
    fn default() -> Self {
        Self::new()
    }
}
impl ArrayEmpty {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::arrays(1, None, Volatility::Immutable),
            aliases: vec!["array_empty".to_string(), "list_empty".to_string()],
        }
    }
}

impl ScalarUDFImpl for ArrayEmpty {
    fn name(&self) -> &str {
        "empty"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(Boolean)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(array_empty_inner)(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn array_empty_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [array] = take_function_args("array_empty", args)?;
    match array.data_type() {
        List(_) => general_array_empty::<i32>(array),
        LargeList(_) => general_array_empty::<i64>(array),
        FixedSizeList(_, size) => {
            let values = if *size == 0 {
                BooleanBuffer::new_set(array.len())
            } else {
                BooleanBuffer::new_unset(array.len())
            };
            Ok(Rc::new(BooleanArray::new(values, array.nulls().cloned())))
        }
        arg_type => exec_err!("array_empty does not support type {arg_type}"),
    }
}

fn general_array_empty<O: OffsetSizeTrait>(array: &ArrayRef) -> Result<ArrayRef> {
    let result = as_generic_list_array::<O>(array)?;
    let is_empty_iter = result.offsets().lengths().map(|n| n == 0);
    let values = teseladb_columns::buffer::BooleanBuffer::from_iter(is_empty_iter);

    // Add the nulls
    let result = BooleanArray::new(values, result.nulls().filter(|n| n.null_count() > 0).cloned());

    Ok(Rc::new(result))
}
