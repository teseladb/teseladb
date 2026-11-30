// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`teseladb_sqlplan::expr::HigherOrderUDF`] definitions for array_filter function.

use std::rc::Rc;
use teseladb_columns::{
    array::{Array, ArrayRef, AsArray, BooleanArray, GenericListArray, OffsetSizeTrait},
    compute::{filter as arrow_filter, prep_null_mask_filter},
    datatypes::{DataType, Field, FieldRef},
};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs,
    HigherOrderSignature, HigherOrderUDFImpl, LambdaParametersProgress, ValueOrLambda, Volatility,
};

use crate::scalar::nested::utils::{empty_list_values, prepare_list_filter};

use crate::scalar::nested::lambda_utils::{
    EvaluatedListLambda, SingleListLambdaResult, coerce_single_list_arg,
    evaluate_single_list_predicate, single_list_lambda_parameters, value_lambda_pair,
};

make_higher_order_function_expr_and_func!(
    ArrayFilter,
    array_filter,
    array lambda,
    "filters the values of an array using a boolean lambda",
    array_filter_higher_order_function
);

/// The SQL function `array_filter`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayFilter {
    signature: HigherOrderSignature,
    aliases: Vec<String>,
}

impl ArrayFilter {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "filters the values of an array using a boolean lambda".to_string(), "array_filter(array, x -> x > 2)".to_string())
                .with_sql_example(r#"```sql
> select array_filter([1, 2, 3, 4, 5], x -> x > 2);
+-------------------------------------------+
| array_filter([1, 2, 3, 4, 5], x -> x > 2) |
+-------------------------------------------+
| [3, 4, 5]                                 |
+-------------------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("lambda", "Lambda that returns a boolean. Elements for which the lambda returns true are kept.")
                .build()
        })
    }
}

impl Default for ArrayFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayFilter {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: HigherOrderSignature::exact(
                vec![ValueOrLambda::Value(()), ValueOrLambda::Lambda(())],
                Volatility::Immutable,
            ),
            aliases: vec![String::from("list_filter")],
        }
    }
}

impl HigherOrderUDFImpl for ArrayFilter {
    fn name(&self) -> &str {
        "array_filter"
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn signature(&self) -> &HigherOrderSignature {
        &self.signature
    }

    fn lambda_parameters(
        &self,
        _step: usize,
        fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
    ) -> Result<LambdaParametersProgress> {
        single_list_lambda_parameters(self.name(), fields)
    }

    fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<Rc<Field>> {
        let (list, _lambda) = value_lambda_pair(self.name(), args.arg_fields)?;
        Ok(Rc::new(Field::new("", list.data_type().clone(), list.is_nullable())))
    }

    fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
        let evaluated = match evaluate_single_list_predicate(self.name(), &args)? {
            SingleListLambdaResult::EarlyReturn(v) => return Ok(v),
            SingleListLambdaResult::Ready(v) => v,
        };

        let field = match args.return_field.data_type() {
            DataType::List(field) | DataType::LargeList(field) => Rc::clone(field),
            _ => {
                return exec_err!(
                    "{} expected return_field to be a list, got {}",
                    self.name(),
                    args.return_field
                );
            }
        };

        // ListView and LargeListView are coerced to List/LargeList by coerce_value_types.
        let filtered_list = match evaluated.original_list.data_type() {
            DataType::List(_) => filter_list::<i32>(self.name(), evaluated, field)?,
            DataType::LargeList(_) => filter_list::<i64>(self.name(), evaluated, field)?,
            other => exec_err!("expected list, got {other}")?,
        };

        Ok(ColumnarValue::Array(filtered_list))
    }

    fn coerce_value_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        coerce_single_list_arg(self.name(), arg_types)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// Apply the evaluated predicate and rebuild the result's row offsets.
fn filter_list<O: OffsetSizeTrait>(
    name: &str,
    evaluated: EvaluatedListLambda,
    field: FieldRef,
) -> Result<ArrayRef> {
    let list = evaluated.original_list.as_list::<O>();
    if let ColumnarValue::Scalar(ScalarValue::Boolean(b)) = &evaluated.evaluated_result {
        return match b {
            Some(true) => Ok(evaluated.original_list),
            _ => Ok(empty_list_values(list, field)),
        };
    }

    let predicate = evaluated.boolean_predicate(name)?;
    // Normalize NULL predicate results to false once, so row-offset calculation
    // and filtering use the same keep bitmap. Selected elements may still be NULL.
    let predicate = match predicate.null_count() {
        0 => predicate,
        _ => prep_null_mask_filter(&predicate),
    };
    let (new_offsets, keep_mask) = prepare_list_filter(list, predicate.values());

    let kept_count = new_offsets.last().as_usize();
    if kept_count == evaluated.flattened_values.len() {
        return Ok(evaluated.original_list);
    }
    if kept_count == 0 {
        return Ok(empty_list_values(list, field));
    }

    let filtered_values =
        arrow_filter(evaluated.flattened_values.as_ref(), &BooleanArray::new(keep_mask, None))?;
    Ok(Rc::new(GenericListArray::<O>::new(
        field,
        new_offsets,
        filtered_values,
        list.nulls().cloned(),
    )))
}
