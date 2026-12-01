// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use teseladb_columns::array::AsArray;
use teseladb_columns::datatypes::DataType::{Float32, Float64};
use teseladb_columns::datatypes::{DataType, Float32Type, Float64Type};

use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::sort_properties::{ExprProperties, SortProperties};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use teseladb_sqlplan::internal_err;

/// The SQL function `signum`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct SignumFunc {
    signature: Signature,
}

impl SignumFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Math Functions"),
                r#"Returns the sign of a number.
Negative numbers return `-1`.
Zero returns `0`.
Positive numbers return `1`."#
                    .to_string(),
                "signum(numeric_expression)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> SELECT signum(-42);
+-------------+
| signum(-42) |
+-------------+
| -1          |
+-------------+
```"#,
            )
            .with_standard_argument("numeric_expression", Some("Numeric"))
            .build()
        })
    }
}

impl Default for SignumFunc {
    fn default() -> Self {
        SignumFunc::new()
    }
}

impl SignumFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        use DataType::*;
        Self { signature: Signature::uniform(1, vec![Float64, Float32], Volatility::Immutable) }
    }
}

impl ScalarUDFImpl for SignumFunc {
    fn name(&self) -> &str {
        "signum"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        match &arg_types[0] {
            Float32 => Ok(Float32),
            _ => Ok(Float64),
        }
    }

    fn is_strict(&self) -> bool {
        true
    }

    fn output_ordering(&self, input: &[ExprProperties]) -> Result<SortProperties> {
        // Non-decreasing for all real numbers x.
        Ok(input[0].sort_properties)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let return_type = args.return_type().clone();
        let [arg] = take_function_args(self.name(), args.args)?;

        match arg {
            ColumnarValue::Scalar(scalar) => {
                if scalar.is_null() {
                    return ColumnarValue::Scalar(ScalarValue::Null).cast_to(&return_type, None);
                }

                match scalar {
                    ScalarValue::Float64(Some(v)) => {
                        let result = if v == 0.0 { 0.0 } else { v.signum() };
                        Ok(ColumnarValue::Scalar(ScalarValue::Float64(Some(result))))
                    }
                    ScalarValue::Float32(Some(v)) => {
                        let result = if v == 0.0 { 0.0 } else { v.signum() };
                        Ok(ColumnarValue::Scalar(ScalarValue::Float32(Some(result))))
                    }
                    _ => {
                        internal_err!("Unexpected scalar type for signum: {:?}", scalar.data_type())
                    }
                }
            }
            ColumnarValue::Array(array) => match array.data_type() {
                Float64 => Ok(ColumnarValue::Array(Rc::new(
                    array
                        .as_primitive::<Float64Type>()
                        .unary::<_, Float64Type>(|x: f64| if x == 0.0 { 0.0 } else { x.signum() }),
                ))),
                Float32 => Ok(ColumnarValue::Array(Rc::new(
                    array
                        .as_primitive::<Float32Type>()
                        .unary::<_, Float32Type>(|x: f32| if x == 0.0 { 0.0 } else { x.signum() }),
                ))),
                other => {
                    internal_err!("Unsupported data type {other:?} for function signum")
                }
            },
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod test {
    use std::rc::Rc;

    use teseladb_columns::array::{ArrayRef, Float32Array, Float64Array};
    use teseladb_columns::datatypes::{DataType, Field};
    use teseladb_sqlplan::common::cast::{as_float32_array, as_float64_array};
    use teseladb_sqlplan::common::config::ConfigOptions;
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl};

    use crate::scalar::math::signum::SignumFunc;

    #[test]
    fn test_signum_f32() {
        let array = Rc::new(Float32Array::from(vec![
            -1.0,
            -0.0,
            0.0,
            1.0,
            -0.01,
            0.01,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ]));
        let arg_fields = vec![Field::new("a", DataType::Float32, false).into()];
        let args = ScalarFunctionArgs {
            args: vec![ColumnarValue::Array(Rc::clone(&array) as ArrayRef)],
            arg_fields,
            number_rows: array.len(),
            return_field: Field::new("f", DataType::Float32, true).into(),
            config_options: Rc::new(ConfigOptions::default()),
        };
        let result =
            SignumFunc::new().invoke_with_args(args).expect("failed to initialize function signum");

        match result {
            ColumnarValue::Array(arr) => {
                let floats =
                    as_float32_array(&arr).expect("failed to convert result to a Float32Array");

                assert_eq!(floats.len(), 9);
                assert_eq!(floats.value(0), -1.0);
                assert_eq!(floats.value(1), 0.0);
                assert_eq!(floats.value(2), 0.0);
                assert_eq!(floats.value(3), 1.0);
                assert_eq!(floats.value(4), -1.0);
                assert_eq!(floats.value(5), 1.0);
                assert!(floats.value(6).is_nan());
                assert_eq!(floats.value(7), 1.0);
                assert_eq!(floats.value(8), -1.0);
            }
            ColumnarValue::Scalar(_) => {
                panic!("Expected an array value")
            }
        }
    }

    #[test]
    fn test_signum_f64() {
        let array = Rc::new(Float64Array::from(vec![
            -1.0,
            -0.0,
            0.0,
            1.0,
            -0.01,
            0.01,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ]));
        let arg_fields = vec![Field::new("a", DataType::Float64, false).into()];
        let args = ScalarFunctionArgs {
            args: vec![ColumnarValue::Array(Rc::clone(&array) as ArrayRef)],
            arg_fields,
            number_rows: array.len(),
            return_field: Field::new("f", DataType::Float64, true).into(),
            config_options: Rc::new(ConfigOptions::default()),
        };
        let result =
            SignumFunc::new().invoke_with_args(args).expect("failed to initialize function signum");

        match result {
            ColumnarValue::Array(arr) => {
                let floats =
                    as_float64_array(&arr).expect("failed to convert result to a Float32Array");

                assert_eq!(floats.len(), 9);
                assert_eq!(floats.value(0), -1.0);
                assert_eq!(floats.value(1), 0.0);
                assert_eq!(floats.value(2), 0.0);
                assert_eq!(floats.value(3), 1.0);
                assert_eq!(floats.value(4), -1.0);
                assert_eq!(floats.value(5), 1.0);
                assert!(floats.value(6).is_nan());
                assert_eq!(floats.value(7), 1.0);
                assert_eq!(floats.value(8), -1.0);
            }
            ColumnarValue::Scalar(_) => {
                panic!("Expected an array value")
            }
        }
    }
}
