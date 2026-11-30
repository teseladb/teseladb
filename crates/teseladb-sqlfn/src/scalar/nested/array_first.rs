// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`teseladb_sqlplan::expr::HigherOrderUDF`] definitions for array_first function.

use std::rc::Rc;
use teseladb_columns::{
    array::{Array, BooleanArray, UInt64Array, UInt64Builder},
    compute::take,
    datatypes::{DataType, FieldRef},
};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs,
    HigherOrderSignature, HigherOrderUDFImpl, LambdaParametersProgress, ValueOrLambda, Volatility,
};
use teseladb_sqlplan::{exec_err, plan_err};

use crate::scalar::nested::lambda_utils::{
    SingleListLambdaResult, coerce_single_list_arg, evaluate_single_list_predicate,
    single_list_lambda_parameters, value_lambda_pair,
};

make_higher_order_function_expr_and_func!(
    ArrayFirst,
    array_first,
    array lambda,
    "returns the first element of an array that satisfies the predicate",
    array_first_higher_order_function
);

/// The SQL function `array_first`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayFirst {
    signature: HigherOrderSignature,
    aliases: Vec<String>,
}

impl ArrayFirst {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns the first element of an array that satisfies the given predicate. Returns null if the array is empty or no element matches. A predicate that returns null for an element is treated as not matching.".to_string(), "array_first(array, predicate)".to_string())
                .with_sql_example(r#"```sql
> select array_first([1, 2, 3, 4], x -> x > 2);
+----------------------------------------+
| array_first([1,2,3,4],x -> x > 2)      |
+----------------------------------------+
| 3                                      |
+----------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("predicate", "Lambda predicate that returns a boolean. The first element for which it returns true is returned.")
                .build()
        })
    }
}

impl Default for ArrayFirst {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayFirst {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: HigherOrderSignature::exact(
                vec![ValueOrLambda::Value(()), ValueOrLambda::Lambda(())],
                Volatility::Immutable,
            ),
            aliases: vec![String::from("list_first")],
        }
    }
}

impl HigherOrderUDFImpl for ArrayFirst {
    fn name(&self) -> &str {
        "array_first"
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn signature(&self) -> &HigherOrderSignature {
        &self.signature
    }

    fn coerce_value_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        coerce_single_list_arg(self.name(), arg_types)
    }

    fn lambda_parameters(
        &self,
        _step: usize,
        fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
    ) -> Result<LambdaParametersProgress> {
        single_list_lambda_parameters(self.name(), fields)
    }

    fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<FieldRef> {
        let (list, _lambda) = value_lambda_pair(self.name(), args.arg_fields)?;

        let element_field = match list.data_type() {
            DataType::List(field) | DataType::LargeList(field) => field,
            other => {
                return plan_err!("{} expected a list as first argument, got {other}", self.name());
            }
        };

        // The result is a single element of the array. It is always nullable
        // because an empty array (or no matching element) yields null.
        Ok(Rc::new(element_field.as_ref().clone().with_name("").with_nullable(true)))
    }

    fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
        let evaluated = match evaluate_single_list_predicate(self.name(), &args)? {
            SingleListLambdaResult::EarlyReturn(v) => return Ok(v),
            SingleListLambdaResult::Ready(v) => v,
        };

        let predicate = evaluated.boolean_predicate(self.name())?;
        let indices = match evaluated.original_list.data_type() {
            DataType::List(_) | DataType::LargeList(_) => {
                first_match_indices(&evaluated.row_offsets()?, &predicate)
            }
            other => return exec_err!("expected list, got {other}"),
        };

        let result = take(evaluated.flattened_values.as_ref(), &indices, None)?;
        Ok(ColumnarValue::Array(result))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// Builds a `UInt64` index array (one entry per sublist) pointing at the first
/// element whose predicate is true, or null when no element matches. Indices are
/// absolute into the (sliced) flat values array, so `take` gathers the matches.
///
/// A null predicate value is treated as not matching. The matched element itself
/// may be null and is still returned.
fn first_match_indices(row_offsets: &[usize], predicate: &BooleanArray) -> UInt64Array {
    let mut builder = UInt64Builder::with_capacity(row_offsets.len() - 1);

    for window in row_offsets.windows(2) {
        let (start, end) = (window[0], window[1]);

        match (start..end).find(|&j| predicate.is_valid(j) && predicate.value(j)) {
            Some(j) => builder.append_value(j as u64),
            None => builder.append_null(),
        }
    }

    builder.finish()
}
