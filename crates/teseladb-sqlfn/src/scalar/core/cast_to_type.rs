// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`CastToTypeFunc`]: Implementation of the `cast_to_type` function

use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_sqlplan::common::{Result, utils::take_function_args};
use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, Expr, ReturnFieldArgs, ScalarFunctionArgs,
    ScalarUDFImpl, Signature, TypeSignatureClass, Volatility,
};
use teseladb_sqlplan::internal_err;

/// Casts the first argument to the data type of the second argument.
///
/// Only the type of the second argument is used; its value is ignored.
/// This is useful in macros or generic SQL where you need to preserve
/// or match types dynamically.
///
/// For example:
/// ```sql
/// select cast_to_type('42', NULL::INTEGER);
/// ```
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct CastToTypeFunc {
    signature: Signature,
}

impl CastToTypeFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Other Functions"), "Casts the first argument to the data type of the second argument. Only the type of the second argument is used; its value is ignored.".to_string(), "cast_to_type(expression, reference)".to_string())
                .with_sql_example(r#"```sql
> select cast_to_type('42', NULL::INTEGER) as a;
+----+
| a  |
+----+
| 42 |
+----+

> select cast_to_type(1 + 2, NULL::DOUBLE) as b;
+-----+
| b   |
+-----+
| 3.0 |
+-----+
```"#)
                .with_argument("expression", "The expression to cast. It can be a constant, column, or function, and any combination of operators.")
                .with_argument("reference", "Reference expression whose data type determines the target cast type. The value is ignored.")
                .build()
        })
    }
}

impl Default for CastToTypeFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl CastToTypeFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::coercible(
                vec![
                    Coercion::new_exact(TypeSignatureClass::Any),
                    Coercion::new_exact(TypeSignatureClass::Any),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for CastToTypeFunc {
    fn name(&self) -> &str {
        "cast_to_type"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be called instead")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let [source_field, reference_field] = take_function_args(self.name(), args.arg_fields)?;
        let target_type = reference_field.data_type().clone();
        // Nullability is inherited only from the first argument (the value
        // being cast).  The second argument is used solely for its type, so
        // its own nullability is irrelevant.  The one exception is when the
        // target type is Null – that type is inherently nullable.
        let nullable = source_field.is_nullable() || target_type == DataType::Null;
        Ok(Field::new(self.name(), target_type, nullable).into())
    }

    fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        internal_err!("cast_to_type should have been simplified to cast")
    }

    fn simplify(&self, args: Vec<Expr>, info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        let [source_arg, type_arg] = take_function_args(self.name(), args)?;
        let target_type = info.get_data_type(&type_arg)?;
        let source_type = info.get_data_type(&source_arg)?;
        let new_expr = if source_type == target_type {
            // the argument's data type is already the correct type
            source_arg
        } else {
            let nullable = info.nullable(&source_arg)? || target_type == DataType::Null;
            // Use an actual cast to get the correct type
            Expr::Cast(teseladb_sqlplan::expr::Cast {
                expr: Box::new(source_arg),
                field: Field::new("", target_type, nullable).into(),
            })
        };
        Ok(ExprSimplifyResult::Simplified(new_expr))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
