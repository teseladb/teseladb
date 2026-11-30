// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ArrowTryCastFunc`]: Implementation of the `arrow_try_cast`

use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_columns::error::ArrowError;
use teseladb_sqlplan::common::{
    Result, datatype::DataTypeExt, types::logical_string, utils::take_function_args,
};
use teseladb_sqlplan::{arrow_error, exec_err, exec_error, internal_err};

use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, Expr, ExprSchemable, ReturnFieldArgs,
    ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignatureClass, Volatility,
};

use super::cast_by_type_name::data_type_from_type_arg;

/// This is implemented by simplifying `arrow_try_cast(expr, 'Type')` into
/// `Expr::TryCast` during optimization.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrowTryCastFunc {
    signature: Signature,
}

impl ArrowTryCastFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Other Functions"), "Casts a value to a specific Arrow data type, returning NULL if the cast fails.".to_string(), "arrow_try_cast(expression, datatype)".to_string())
                .with_sql_example(r#"```sql
> select arrow_try_cast('123', 'Int64') as a,
         arrow_try_cast('not_a_number', 'Int64') as b;

+-----+------+
| a   | b    |
+-----+------+
| 123 | NULL |
+-----+------+
```"#)
                .with_argument("expression", "Expression to cast. The expression can be a constant, column, or function, and any combination of operators.")
                .with_argument("datatype", "[Arrow data type](https://docs.rs/arrow/latest/arrow/datatypes/enum.DataType.html) name to cast to, as a string. The format is the same as that returned by [`arrow_typeof`]")
                .build()
        })
    }
}

impl Default for ArrowTryCastFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrowTryCastFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::coercible(
                vec![
                    Coercion::new_exact(TypeSignatureClass::Any),
                    Coercion::new_exact(TypeSignatureClass::Native(logical_string())),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for ArrowTryCastFunc {
    fn name(&self) -> &str {
        "arrow_try_cast"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be called instead")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        // TryCast can always return NULL (on cast failure), so always nullable
        let [_, type_arg] = take_function_args(self.name(), args.scalar_arguments)?;

        type_arg.and_then(|sv| sv.try_as_str().flatten().filter(|s| !s.is_empty())).map_or_else(
            || {
                exec_err!(
                    "{} requires its second argument to be a non-empty constant string",
                    self.name()
                )
            },
            |casted_type| match casted_type.parse::<DataType>() {
                Ok(data_type) => Ok(Field::new(self.name(), data_type, true).into()),
                Err(ArrowError::ParseError(e)) => Err(exec_error!("{e}")),
                Err(e) => Err(arrow_error!(e)),
            },
        )
    }

    fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        internal_err!("arrow_try_cast should have been simplified to try_cast")
    }

    fn simplify(&self, args: Vec<Expr>, info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        let [source_arg, type_arg] = take_function_args(self.name(), args)?;
        let target_type = data_type_from_type_arg(self.name(), &type_arg)?;

        let source_type = info.get_data_type(&source_arg)?;

        // We can skip the cast only if:
        // 1. The source and target types are the same
        // 2. The source has no extension metadata that needs to be stripped
        let new_expr = if source_type == target_type {
            // Check if source has extension metadata
            let source_field = source_arg.to_field(info.schema())?;
            let has_extension_metadata =
                source_field.1.metadata().contains_key("ARROW:extension:name");
            if has_extension_metadata {
                // Need to create a try_cast to strip extension metadata
                Expr::TryCast(teseladb_sqlplan::expr::TryCast {
                    expr: Box::new(source_arg),
                    field: target_type.into_nullable_field_ref(),
                })
            } else {
                source_arg
            }
        } else {
            Expr::TryCast(teseladb_sqlplan::expr::TryCast {
                expr: Box::new(source_arg),
                field: target_type.into_nullable_field_ref(),
            })
        };
        Ok(ExprSimplifyResult::Simplified(new_expr))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
