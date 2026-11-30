// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;
use teseladb_columns::array::{ArrayRef, AsArray, Int64Array};

use teseladb_columns::datatypes::DataType::Int64;
use teseladb_columns::datatypes::{DataType, Int64Type};

use teseladb_sqlplan::common::{Result, ScalarValue, utils::take_function_args};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};
use teseladb_sqlplan::expr_common::sort_properties::{ExprProperties, SortProperties};
use teseladb_sqlplan::{exec_err, internal_err};

/// The SQL function `factorial`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct FactorialFunc {
    signature: Signature,
}

impl FactorialFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Math Functions"), "Factorial of a non-negative integer. Errors if the argument is negative or the result overflows.".to_string(), "factorial(numeric_expression)".to_string())
                .with_sql_example(r#"```sql
> SELECT factorial(5);
+---------------+
| factorial(5)  |
+---------------+
| 120           |
+---------------+
```"#)
                .with_standard_argument("numeric_expression", Some("Numeric"))
                .build()
        })
    }
}

impl Default for FactorialFunc {
    fn default() -> Self {
        FactorialFunc::new()
    }
}

impl FactorialFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { signature: Signature::uniform(1, vec![Int64], Volatility::Immutable) }
    }
}

impl ScalarUDFImpl for FactorialFunc {
    fn name(&self) -> &str {
        "factorial"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(Int64)
    }

    fn is_strict(&self) -> bool {
        true
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [arg] = take_function_args(self.name(), args.args)?;

        match arg {
            ColumnarValue::Scalar(scalar) => {
                if scalar.is_null() {
                    return Ok(ColumnarValue::Scalar(ScalarValue::Int64(None)));
                }

                match scalar {
                    ScalarValue::Int64(Some(v)) => {
                        let result = compute_factorial(v)?;
                        Ok(ColumnarValue::Scalar(ScalarValue::Int64(Some(result))))
                    }
                    _ => {
                        internal_err!(
                            "Unexpected data type {:?} for function factorial",
                            scalar.data_type()
                        )
                    }
                }
            }
            ColumnarValue::Array(array) => match array.data_type() {
                Int64 => {
                    let result: Int64Array =
                        array.as_primitive::<Int64Type>().try_unary(compute_factorial)?;
                    Ok(ColumnarValue::Array(Rc::new(result) as ArrayRef))
                }
                other => {
                    internal_err!("Unexpected data type {other:?} for function factorial")
                }
            },
        }
    }

    fn output_ordering(&self, inputs: &[ExprProperties]) -> Result<SortProperties> {
        // Keep the same ordering as the input
        Ok(inputs[0].sort_properties)
    }

    fn strictly_order_preserving(&self, _inputs: &[ExprProperties]) -> Result<bool> {
        // factorial(0) == factorial(1) == 1 so ordering is not preserved
        Ok(false)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

const FACTORIALS: [i64; 21] = [
    1,
    1,
    2,
    6,
    24,
    120,
    720,
    5040,
    40320,
    362880,
    3628800,
    39916800,
    479001600,
    6227020800,
    87178291200,
    1307674368000,
    20922789888000,
    355687428096000,
    6402373705728000,
    121645100408832000,
    2432902008176640000,
]; // if return type changes, this constant needs to be updated accordingly

fn compute_factorial(n: i64) -> Result<i64> {
    if n < 0 {
        exec_err!("factorial of a negative number is undefined")
    } else if n < FACTORIALS.len() as i64 {
        Ok(FACTORIALS[n as usize])
    } else {
        exec_err!("Overflow happened on FACTORIAL({n})")
    }
}
