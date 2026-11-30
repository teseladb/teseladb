// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ArrowCastFunc`]: Implementation

use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_columns::error::ArrowError;
use teseladb_sqlplan::common::{
    Result, ScalarValue, datatype::DataTypeExt, types::logical_string, utils::take_function_args,
};
use teseladb_sqlplan::{arrow_error, exec_err, exec_error, internal_err};

use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, Expr, ExprSchemable, ReturnFieldArgs,
    ScalarFunctionArgs, ScalarUDFImpl, Signature, TypeSignatureClass, Volatility,
};

/// Implements casting to arbitrary arrow types (rather than SQL types)
///
/// It is implemented by calling the same underlying arrow `cast` kernel as
/// normal SQL casts.
///
/// For example to cast to `int` using SQL  (which is then mapped to the arrow
/// type `Int32`)
///
/// ```sql
/// select cast(column_x as int) ...
/// ```
///
/// For example
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ArrowCastFunc {
    signature: Signature,
}

impl ArrowCastFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Other Functions"), "Casts a value to a specific Arrow data type.".to_string(), format!("{}(expression, datatype)", teseladb_names::SQL_FUNCTION_CAST_BY_TYPE_NAME))
                .with_sql_example(r#"```sql
> select
  cast_by_type_name(-5,    'Int8') as a,
  cast_by_type_name('foo', 'Dictionary(Int32, Utf8)') as b,
  cast_by_type_name('bar', 'LargeUtf8') as c;

+----+-----+-----+
| a  | b   | c   |
+----+-----+-----+
| -5 | foo | bar |
+----+-----+-----+

> select
  cast_by_type_name('2023-01-02T12:53:02', 'Timestamp(µs, "+08:00")') as d,
  cast_by_type_name('2023-01-02T12:53:02', 'Timestamp(µs)') as e;

+---------------------------+---------------------+
| d                         | e                   |
+---------------------------+---------------------+
| 2023-01-02T12:53:02+08:00 | 2023-01-02T12:53:02 |
+---------------------------+---------------------+
```"#.replace("cast_by_type_name(", &format!("{}(", teseladb_names::SQL_FUNCTION_CAST_BY_TYPE_NAME)))
                .with_argument("expression", "Expression to cast. The expression can be a constant, column, or function, and any combination of operators.")
                .with_argument("datatype", "[Arrow data type](https://docs.rs/arrow/latest/arrow/datatypes/enum.DataType.html) name to cast to, as a string. The format is the same as that returned by [`arrow_typeof`]")
                .build()
        })
    }
}

impl Default for ArrowCastFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrowCastFunc {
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

impl ScalarUDFImpl for ArrowCastFunc {
    fn name(&self) -> &str {
        teseladb_names::SQL_FUNCTION_CAST_BY_TYPE_NAME
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("return_field_from_args should be called instead")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let nullable = args.arg_fields.iter().any(|f| f.is_nullable());

        let [_, type_arg] = take_function_args(self.name(), args.scalar_arguments)?;

        type_arg.and_then(|sv| sv.try_as_str().flatten().filter(|s| !s.is_empty())).map_or_else(
            || {
                exec_err!(
                    "{} requires its second argument to be a non-empty constant string",
                    self.name()
                )
            },
            |casted_type| match casted_type.parse::<DataType>() {
                Ok(data_type) => Ok(Field::new(self.name(), data_type, nullable).into()),
                Err(ArrowError::ParseError(e)) => Err(exec_error!("{e}")),
                Err(e) => Err(arrow_error!(e)),
            },
        )
    }

    fn invoke_with_args(&self, _args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        internal_err!(
            "{} should have been simplified to cast",
            teseladb_names::SQL_FUNCTION_CAST_BY_TYPE_NAME
        )
    }

    fn simplify(&self, args: Vec<Expr>, info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        // convert this into a real cast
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
                // Need to create a cast to strip extension metadata
                Expr::Cast(teseladb_sqlplan::expr::Cast {
                    expr: Box::new(source_arg),
                    field: target_type.into_nullable_field_ref(),
                })
            } else {
                // the argument's data type is already the correct type
                source_arg
            }
        } else {
            // Use an actual cast to get the correct type
            Expr::Cast(teseladb_sqlplan::expr::Cast {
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

/// Returns the requested type from the type argument
pub(crate) fn data_type_from_type_arg(name: &str, type_arg: &Expr) -> Result<DataType> {
    let Expr::Literal(ScalarValue::Utf8(Some(val)), _) = type_arg else {
        return exec_err!(
            "{name} requires its second argument to be a constant string, got {:?}",
            type_arg
        );
    };

    val.parse().map_err(|e| match e {
        // If the data type cannot be parsed, return a Plan error to signal an
        // error in the input rather than a more general ArrowError
        ArrowError::ParseError(e) => exec_error!("{e}"),
        e => arrow_error!(e),
    })
}
