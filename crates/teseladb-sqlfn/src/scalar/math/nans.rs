// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Math function: `isnan()`.

use std::rc::Rc;
use teseladb_columns::array::{ArrayRef, AsArray, BooleanArray};
use teseladb_columns::datatypes::DataType::{
    Decimal32, Decimal64, Decimal128, Decimal256, Float32, Float64, Int8, Int16, Int32, Int64,
    Null, UInt8, UInt16, UInt32, UInt64,
};
use teseladb_columns::datatypes::{
    DataType, Decimal32Type, Decimal64Type, Decimal128Type, Decimal256Type, Float32Type,
    Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type, UInt32Type,
    UInt64Type,
};
use teseladb_sqlplan::common::{Result, ScalarValue, utils::take_function_args};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature,
    TypeSignatureClass, Volatility,
};

/// The SQL function `isnan`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct IsNanFunc {
    signature: Signature,
}

impl IsNanFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Math Functions"),
                "Returns true if a given number is +NaN or -NaN otherwise returns false."
                    .to_string(),
                "isnan(numeric_expression)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> SELECT isnan(1);
+----------+
| isnan(1) |
+----------+
| false    |
+----------+
```"#,
            )
            .with_standard_argument("numeric_expression", Some("Numeric"))
            .build()
        })
    }
}

impl Default for IsNanFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl IsNanFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        // Accept any numeric type (ints, uints, floats, decimals) without implicit casts.
        let numeric = Coercion::new_exact(TypeSignatureClass::Numeric);
        Self { signature: Signature::coercible(vec![numeric], Volatility::Immutable) }
    }
}

impl ScalarUDFImpl for IsNanFunc {
    fn name(&self) -> &str {
        "isnan"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Boolean)
    }

    fn is_strict(&self) -> bool {
        true
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [arg] = take_function_args(self.name(), args.args)?;

        match arg {
            ColumnarValue::Scalar(scalar) => {
                if scalar.is_null() {
                    return Ok(ColumnarValue::Scalar(ScalarValue::Boolean(None)));
                }

                let result = match scalar {
                    ScalarValue::Float64(Some(v)) => Some(v.is_nan()),
                    ScalarValue::Float32(Some(v)) => Some(v.is_nan()),

                    // Non-float numeric inputs are never NaN
                    ScalarValue::Int8(_)
                    | ScalarValue::Int16(_)
                    | ScalarValue::Int32(_)
                    | ScalarValue::Int64(_)
                    | ScalarValue::UInt8(_)
                    | ScalarValue::UInt16(_)
                    | ScalarValue::UInt32(_)
                    | ScalarValue::UInt64(_)
                    | ScalarValue::Decimal32(_, _, _)
                    | ScalarValue::Decimal64(_, _, _)
                    | ScalarValue::Decimal128(_, _, _)
                    | ScalarValue::Decimal256(_, _, _) => Some(false),

                    other => {
                        return exec_err!(
                            "Unsupported data type {other:?} for function {}",
                            self.name()
                        );
                    }
                };

                Ok(ColumnarValue::Scalar(ScalarValue::Boolean(result)))
            }
            ColumnarValue::Array(array) => {
                // NOTE: BooleanArray::from_unary preserves nulls.
                let arr: ArrayRef =
                    match array.data_type() {
                        Null => Rc::new(BooleanArray::new_null(array.len())) as ArrayRef,

                        Float64 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Float64Type>(),
                            f64::is_nan,
                        )) as ArrayRef,
                        Float32 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Float32Type>(),
                            f32::is_nan,
                        )) as ArrayRef,

                        // Non-float numeric arrays are never NaN
                        Decimal32(_, _) => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Decimal32Type>(),
                            |_| false,
                        )) as ArrayRef,
                        Decimal64(_, _) => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Decimal64Type>(),
                            |_| false,
                        )) as ArrayRef,
                        Decimal128(_, _) => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Decimal128Type>(),
                            |_| false,
                        )) as ArrayRef,
                        Decimal256(_, _) => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Decimal256Type>(),
                            |_| false,
                        )) as ArrayRef,

                        Int8 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Int8Type>(),
                            |_| false,
                        )) as ArrayRef,
                        Int16 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Int16Type>(),
                            |_| false,
                        )) as ArrayRef,
                        Int32 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Int32Type>(),
                            |_| false,
                        )) as ArrayRef,
                        Int64 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<Int64Type>(),
                            |_| false,
                        )) as ArrayRef,
                        UInt8 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<UInt8Type>(),
                            |_| false,
                        )) as ArrayRef,
                        UInt16 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<UInt16Type>(),
                            |_| false,
                        )) as ArrayRef,
                        UInt32 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<UInt32Type>(),
                            |_| false,
                        )) as ArrayRef,
                        UInt64 => Rc::new(BooleanArray::from_unary(
                            array.as_primitive::<UInt64Type>(),
                            |_| false,
                        )) as ArrayRef,

                        other => {
                            return exec_err!(
                                "Unsupported data type {other:?} for function {}",
                                self.name()
                            );
                        }
                    };

                Ok(ColumnarValue::Array(arr))
            }
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
