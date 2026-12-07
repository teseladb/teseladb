// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Math function: `power()`.
use crate::scalar::utils::calculate_binary_math;
use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::datatypes::{DataType, Float64Type};
use teseladb_columns::error::ArrowError;
use teseladb_sqlplan::common::types::{NativeType, logical_float64};
use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::simplify::{ExprSimplifyResult, SimplifyContext};
use teseladb_sqlplan::expr::{
    Cast, Coercion, ColumnarValue, Documentation, Expr, ScalarFunctionArgs, ScalarUDFImpl,
    Signature, TypeSignatureClass, Volatility, lit,
};
use teseladb_sqlplan::internal_err;

#[inline]
fn float64_power_checked(base: f64, exp: f64) -> Result<f64, ArrowError> {
    if base == 0.0 && exp < 0.0 {
        return Err(ArrowError::ComputeError(
            "zero raised to a negative power is undefined".to_string(),
        ));
    }
    Ok(base.powf(exp))
}

/// The SQL function `power`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct PowerFunc {
    signature: Signature,
    aliases: Vec<String>,
}

impl PowerFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("Math Functions"),
                "Returns a base expression raised to the power of an exponent.".to_string(),
                "power(base, exponent)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> SELECT power(2, 3);
+-------------+
| power(2,3)  |
+-------------+
| 8           |
+-------------+
```"#,
            )
            .with_standard_argument("base", Some("Numeric"))
            .with_standard_argument("exponent", Some("Exponent numeric"))
            .build()
        })
    }
}

impl Default for PowerFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        let float = Coercion::new_implicit(
            TypeSignatureClass::Native(logical_float64()),
            vec![TypeSignatureClass::Numeric],
            NativeType::Float64,
        );
        Self {
            signature: Signature::coercible(vec![float; 2], Volatility::Immutable),
            aliases: vec![String::from("pow")],
        }
    }
}

impl ScalarUDFImpl for PowerFunc {
    fn name(&self) -> &str {
        "power"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        let [_base, _exponent] = take_function_args(self.name(), arg_types)?;
        Ok(DataType::Float64)
    }

    fn is_strict(&self) -> bool {
        true
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [base, exponent] = take_function_args(self.name(), &args.args)?;
        let base = base.to_array(args.number_rows)?;

        let arr: ArrayRef = match (base.data_type(), exponent.data_type()) {
            (DataType::Float64, DataType::Float64) => {
                calculate_binary_math::<Float64Type, Float64Type, Float64Type, _>(
                    &base,
                    exponent,
                    float64_power_checked,
                )?
            }
            (base_type, exp_type) => {
                return internal_err!(
                    "Unsupported data types for base {base_type:?} and exponent {exp_type:?} for power"
                );
            }
        };
        Ok(ColumnarValue::Array(arr))
    }

    /// Simplify the `power` function by the relevant rules:
    /// 1. Power(a, 0) ===> 1
    /// 2. Power(a, 1) ===> a
    fn simplify(&self, args: Vec<Expr>, info: &SimplifyContext) -> Result<ExprSimplifyResult> {
        let [base, exponent] = take_function_args("power", args)?;
        let base_type = info.get_data_type(&base)?;
        let exponent_type = info.get_data_type(&exponent)?;
        let base_nullable = info.nullable(&base)?;
        let return_type = self.return_type(&[base_type.clone(), exponent_type.clone()])?;

        // Null propagation
        if base_type.is_null() || exponent_type.is_null() {
            return Ok(ExprSimplifyResult::Simplified(lit(
                ScalarValue::Null.cast_to(&return_type)?
            )));
        }

        let cast_to_return_type = |expr: Expr, expr_type: &DataType| {
            if expr_type == &return_type {
                expr
            } else {
                Expr::Cast(Cast::new(Box::new(expr), return_type.clone()))
            }
        };

        match exponent {
            Expr::Literal(value, _)
                if value == ScalarValue::new_zero(&exponent_type)? && !base_nullable =>
            {
                Ok(ExprSimplifyResult::Simplified(lit(ScalarValue::new_one(&return_type)?)))
            }
            Expr::Literal(value, _) if value == ScalarValue::new_one(&exponent_type)? => {
                Ok(ExprSimplifyResult::Simplified(cast_to_return_type(base, &base_type)))
            }
            _ => Ok(ExprSimplifyResult::Original(vec![base, exponent])),
        }
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn test_float64_power_checked_zero_negative_exp() {
        assert_eq!(float64_power_checked(0.0, 1.0).unwrap(), 0.0);
        assert_eq!(float64_power_checked(2.0, -1.0).unwrap(), 0.5);
        for base in [0.0f64, -0.0] {
            assert!(float64_power_checked(base, -1.0).is_err());
            assert!(float64_power_checked(base, -0.5).is_err());
        }
    }

    fn simplified(base: Expr, exponent: Expr) -> Result<ExprSimplifyResult> {
        use teseladb_columns::datatypes::{Field, Schema};
        use teseladb_sqlplan::common::DFSchema;
        let schema = DFSchema::try_from(Schema::new(vec![
            Field::new("x", DataType::Float64, false),
            Field::new("y", DataType::Float64, true),
            Field::new("i", DataType::Int64, false),
            Field::new("n", DataType::Null, true),
        ]))?;
        let context = SimplifyContext::builder().with_schema(std::rc::Rc::new(schema)).build();
        PowerFunc::new().simplify(vec![base, exponent], &context)
    }

    fn rewritten(result: ExprSimplifyResult) -> Option<String> {
        match result {
            ExprSimplifyResult::Simplified(expr) => Some(expr.to_string()),
            ExprSimplifyResult::Original(_) => None,
        }
    }

    #[test]
    fn power_by_zero_one_or_null_is_simplified() -> Result<()> {
        use teseladb_sqlplan::expr::col;
        assert_eq!(rewritten(simplified(col("n"), lit(2.0))?).as_deref(), Some("Float64(NULL)"));
        assert_eq!(rewritten(simplified(col("x"), col("n"))?).as_deref(), Some("Float64(NULL)"));
        assert_eq!(rewritten(simplified(col("x"), lit(0.0))?).as_deref(), Some("Float64(1)"));
        // A nullable base to the power of zero may be null, so it stays.
        assert_eq!(rewritten(simplified(col("y"), lit(0.0))?), None);
        assert_eq!(rewritten(simplified(col("x"), lit(1.0))?).as_deref(), Some("x"));
        assert_eq!(
            rewritten(simplified(col("i"), lit(1_i64))?).as_deref(),
            Some("CAST(i AS Float64)")
        );
        assert_eq!(rewritten(simplified(col("x"), lit(2.0))?), None);
        Ok(())
    }
}
