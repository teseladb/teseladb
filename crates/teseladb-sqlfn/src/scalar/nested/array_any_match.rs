// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`teseladb_sqlplan::expr::HigherOrderUDF`] definitions for array_any_match function.

use std::{fmt::Debug, rc::Rc};
use teseladb_columns::{
    array::{Array, BooleanArray, BooleanBuilder},
    buffer::NullBuffer,
    datatypes::{DataType, Field, FieldRef},
};
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs,
    HigherOrderSignature, HigherOrderUDFImpl, LambdaParametersProgress, ValueOrLambda, Volatility,
};
use teseladb_sqlplan::plan_err;

use crate::scalar::nested::lambda_utils::{
    SingleListLambdaResult, coerce_single_list_arg, evaluate_single_list_predicate,
};

make_higher_order_function_expr_and_func!(
    ArrayAnyMatch,
    array_any_match,
    array lambda,
    "returns true if any element in the array satisfies the predicate",
    array_any_match_higher_order_function
);

/// The SQL function `array_any_match`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrayAnyMatch {
    signature: HigherOrderSignature,
    aliases: Vec<String>,
}

impl ArrayAnyMatch {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Array Functions"), "Returns whether any elements of an array match the given predicate. Returns true if one or more elements match, false if none match (including empty arrays), and null if the predicate returns null for some elements and false for all others.".to_string(), "any_match(array, predicate)".to_string())
                .with_sql_example(r#"```sql
> select any_match([1, 2, 3], x -> x > 2);
+----------------------------------+
| any_match([1, 2, 3], x -> x > 2) |
+----------------------------------+
| true                             |
+----------------------------------+
```"#)
                .with_argument("array", "Array expression. Can be a constant, column, or function, and any combination of array operators.")
                .with_argument("predicate", "Lambda predicate that returns a boolean")
                .build()
        })
    }
}

impl Default for ArrayAnyMatch {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayAnyMatch {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: HigherOrderSignature::exact(
                vec![ValueOrLambda::Value(()), ValueOrLambda::Lambda(())],
                Volatility::Immutable,
            ),
            aliases: vec![String::from("any_match"), String::from("list_any_match")],
        }
    }
}

// Returns Some(true) if any element in [start, end) is true,
// None if no element is true but some are null,
// Some(false) if all are false or range is empty.
fn any_match_for_range(predicate: &BooleanArray, start: usize, end: usize) -> Option<bool> {
    let any_true = (start..end).any(|j| predicate.is_valid(j) && predicate.value(j));
    if any_true {
        return Some(true);
    }
    let any_null = (start..end).any(|j| predicate.is_null(j));
    if any_null { None } else { Some(false) }
}

impl HigherOrderUDFImpl for ArrayAnyMatch {
    fn name(&self) -> &str {
        "array_any_match"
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
        let [list, _] = take_function_args(self.name(), fields)?;
        let ValueOrLambda::Value(list) = list else {
            return plan_err!("{} expects a value as first argument", self.name());
        };

        let field = match list.data_type() {
            DataType::List(field) => field,
            DataType::LargeList(field) => field,
            other => return plan_err!("expected list, got {other}"),
        };

        Ok(LambdaParametersProgress::Complete(vec![vec![Rc::clone(field)]]))
    }

    fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<Rc<Field>> {
        let [ValueOrLambda::Value(list), ValueOrLambda::Lambda(lambda)] =
            take_function_args(self.name(), args.arg_fields)?
        else {
            return plan_err!("{} expects a value as first argument", self.name());
        };
        let nullable = list.is_nullable() || lambda.is_nullable();
        Ok(Rc::new(Field::new("", DataType::Boolean, nullable)))
    }

    fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
        let evaluated = match evaluate_single_list_predicate(self.name(), &args)? {
            SingleListLambdaResult::EarlyReturn(v) => return Ok(v),
            SingleListLambdaResult::Ready(v) => v,
        };

        let predicate = evaluated.boolean_predicate(self.name())?;
        let row_offsets = evaluated.row_offsets()?;

        let mut values = BooleanBuilder::with_capacity(evaluated.len());
        for window in row_offsets.windows(2) {
            let (start, end) = (window[0], window[1]);
            // any_match_for_range returns None when nulls poison the result;
            // null rows produce an empty range and return Some(false), but their
            // null bit is preserved by attaching the original null bitmap below.
            values.append_option(any_match_for_range(&predicate, start, end));
        }

        let (boolean_buffer, predicate_nulls) = values.finish().into_parts();
        // Merge: a row is null if the input list row was null or the predicate returned null.
        let nulls = NullBuffer::union(evaluated.nulls(), predicate_nulls.as_ref());
        Ok(ColumnarValue::Array(Rc::new(BooleanArray::new(boolean_buffer, nulls))))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
