// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::common::error::{
    _internal_error as internal_error, _not_impl_err as not_impl_err, _plan_err as plan_err,
};
use crate::common::{DFSchema, Result, ScalarValue, SqlError};
use crate::expr::expr::{BinaryExpr, Placeholder};
use crate::expr::planner::PlannerResult;
use crate::expr::{Expr, Operator, lit};
use crate::sql::planner::{ContextProvider, PlannerContext, SqlToRel};
use std::borrow::Cow;
use teseladb_columns::compute::kernels::cast_utils::{
    IntervalParseConfig, IntervalUnit, parse_interval_month_day_nano_config,
};
use teseladb_columns::datatypes::{
    DECIMAL128_MAX_PRECISION, DECIMAL256_MAX_PRECISION, FieldRef, i256,
};
use teseladb_sqlparse::ast::{
    BinaryOperator, Expr as SQLExpr, Interval, UnaryOperator, Value, ValueWithSpan,
};
use teseladb_sqlparse::parser::ParserError::ParserError;

impl<S: ContextProvider> SqlToRel<'_, S> {
    pub(crate) fn parse_value(
        &self,
        value: Value,
        param_data_types: &[Option<FieldRef>],
    ) -> Result<Expr> {
        match value {
            Value::Number(n, _) => self.parse_sql_number(&n, false),
            Value::SingleQuotedString(s) | Value::DoubleQuotedString(s) => Ok(lit(s)),
            Value::Null => Ok(Expr::Literal(ScalarValue::Null, None)),
            Value::Boolean(n) => Ok(lit(n)),
            Value::Placeholder(param) => Self::create_placeholder_expr(param, param_data_types),
            Value::HexStringLiteral(s) => {
                if let Some(v) = try_decode_hex_literal(&s) {
                    Ok(lit(v))
                } else {
                    plan_err!("Invalid HexStringLiteral '{s}'")
                }
            }
            Value::DollarQuotedString(s) => Ok(lit(s.value)),
            Value::EscapedStringLiteral(s) => Ok(lit(s)),
            _ => plan_err!("Unsupported Value '{value:?}'"),
        }
    }

    /// Parse number in sql string, convert to Expr::Literal
    pub(super) fn parse_sql_number(&self, unsigned_number: &str, negative: bool) -> Result<Expr> {
        // remove underscores, since the Rust parser used here does not support them
        let signed_number = if !negative && !unsigned_number.contains('_') {
            Cow::Borrowed(unsigned_number)
        } else {
            let mut signed_number =
                String::with_capacity(unsigned_number.len() + usize::from(negative));
            if negative {
                signed_number.push('-');
            }
            unsigned_number.bytes().for_each(|b| {
                if b != b'_' {
                    signed_number.push(b as char);
                }
            });
            Cow::Owned(signed_number)
        };

        let unsigned_number = if negative { &signed_number[1..] } else { &signed_number };

        // Try to parse as i64 first, then u64 if negative is false, then decimal or f64

        if let Ok(n) = signed_number.parse::<i64>() {
            return Ok(lit(n));
        }

        if !negative && let Ok(n) = unsigned_number.parse::<u64>() {
            return Ok(lit(n));
        }

        if self.options.parse_float_as_decimal {
            parse_decimal(unsigned_number, negative)
        } else {
            signed_number.parse::<f64>().map(lit).map_err(|_| {
                SqlError::from(ParserError(format!("Cannot parse {signed_number} as f64")))
            })
        }
    }

    /// Create a placeholder expression
    /// Both named (`$foo`) and positional (`$1`, `$2`, ...) placeholder styles are supported.
    fn create_placeholder_expr(
        param: String,
        param_data_types: &[Option<FieldRef>],
    ) -> Result<Expr> {
        // Try to parse the placeholder as a number. If the placeholder does not have a valid
        // positional value, assume we have a named placeholder.
        let index = param[1..].parse::<usize>();
        let idx = match index {
            Ok(0) => {
                return plan_err!("Invalid placeholder, zero is not a valid index: {param}");
            }
            Ok(index) => index - 1,
            Err(_) => {
                return if param_data_types.is_empty() {
                    Ok(Expr::Placeholder(Placeholder::new_with_field(param, None)))
                } else {
                    // FIXME: This branch is shared by params from PREPARE and CREATE FUNCTION, but
                    // only CREATE FUNCTION currently supports named params. For now, we rewrite
                    // these to positional params.
                    let named_param_pos = param_data_types
                        .iter()
                        .position(|v| v.as_ref().is_some_and(|field| field.name() == &param[1..]));
                    match named_param_pos {
                        Some(pos) => Ok(Expr::Placeholder(Placeholder::new_with_field(
                            format!("${}", pos + 1),
                            param_data_types.get(pos).and_then(|v| v.clone()),
                        ))),
                        None => plan_err!("Unknown placeholder: {param}"),
                    }
                };
            }
        };
        // Check if the placeholder is in the parameter list
        // CreateFunction::try_new validates function placeholders; types stay
        // permissive so PREPARE can defer inference to bind time.
        let param_type = param_data_types.get(idx).and_then(|v| v.clone());
        // Data type of the parameter

        Ok(Expr::Placeholder(Placeholder::new_with_field(param, param_type)))
    }

    pub(super) fn sql_array_literal(
        &self,
        elements: Vec<SQLExpr>,
        schema: &DFSchema,
    ) -> Result<Expr> {
        let values = elements
            .into_iter()
            .map(|element| {
                self.sql_expr_to_logical_expr(element, schema, &mut PlannerContext::new())
            })
            .collect::<Result<Vec<_>>>()?;

        self.try_plan_array_literal(values, schema)
    }

    fn try_plan_array_literal(&self, values: Vec<Expr>, schema: &DFSchema) -> Result<Expr> {
        let mut exprs = values;
        for planner in self.context_provider.get_expr_planners() {
            match planner.plan_array_literal(exprs, schema)? {
                PlannerResult::Planned(expr) => {
                    return Ok(expr);
                }
                PlannerResult::Original(values) => exprs = values,
            }
        }

        not_impl_err!(
            "Could not plan array literal. Hint: the functions on lists are not registered"
        )
    }

    pub(super) fn sql_interval_to_expr(&self, negative: bool, interval: Interval) -> Result<Expr> {
        sql_interval_to_expr_impl(negative, interval)
    }
}

fn sql_interval_to_expr_impl(negative: bool, interval: Interval) -> Result<Expr> {
    if interval.leading_precision.is_some() {
        return not_impl_err!(
            "Unsupported Interval Expression with leading_precision {:?}",
            interval.leading_precision
        );
    }

    if interval.last_field.is_some() {
        return not_impl_err!(
            "Unsupported Interval Expression with last_field {:?}",
            interval.last_field
        );
    }

    if interval.fractional_seconds_precision.is_some() {
        return not_impl_err!(
            "Unsupported Interval Expression with fractional_seconds_precision {:?}",
            interval.fractional_seconds_precision
        );
    }

    if let SQLExpr::BinaryOp { left, op, right } = *interval.value {
        let df_op = match op {
            BinaryOperator::Plus => Operator::Plus,
            BinaryOperator::Minus => Operator::Minus,
            _ => {
                return not_impl_err!("Unsupported interval operator: {op:?}");
            }
        };
        let left_expr = sql_interval_to_expr_impl(
            negative,
            Interval {
                value: left,
                leading_field: interval.leading_field.clone(),
                leading_precision: None,
                last_field: None,
                fractional_seconds_precision: None,
            },
        )?;
        let right_expr = sql_interval_to_expr_impl(
            false,
            Interval {
                value: right,
                leading_field: interval.leading_field,
                leading_precision: None,
                last_field: None,
                fractional_seconds_precision: None,
            },
        )?;
        return Ok(Expr::BinaryExpr(BinaryExpr::new(
            Box::new(left_expr),
            df_op,
            Box::new(right_expr),
        )));
    }

    let value = interval_literal(*interval.value, negative)?;

    // leading_field really means the unit if specified
    // For example, "month" in  `INTERVAL '5' month`
    let value = match interval.leading_field.as_ref() {
        Some(leading_field) => format!("{value} {leading_field}"),
        None => value,
    };

    let config = IntervalParseConfig::new(IntervalUnit::Second);
    let val = parse_interval_month_day_nano_config(&value, config)?;
    Ok(lit(ScalarValue::IntervalMonthDayNano(Some(val))))
}

fn interval_literal(interval_value: SQLExpr, negative: bool) -> Result<String> {
    let s = match interval_value {
        SQLExpr::Value(ValueWithSpan {
            value: Value::SingleQuotedString(s) | Value::DoubleQuotedString(s),
            span: _,
        }) => s,
        SQLExpr::Value(ValueWithSpan { value: Value::Number(ref v, long), span: _ }) => {
            if long {
                return not_impl_err!(
                    "Unsupported interval argument. Long number not supported: {interval_value:?}"
                );
            } else {
                v.to_string()
            }
        }
        SQLExpr::UnaryOp { op, expr } => {
            let negative = match op {
                UnaryOperator::Minus => !negative,
                UnaryOperator::Plus => negative,
                _ => {
                    return not_impl_err!("Unsupported SQL unary operator in interval {op:?}");
                }
            };
            interval_literal(*expr, negative)?
        }
        _ => {
            return not_impl_err!(
                "Unsupported interval argument. Expected string literal or number, got: {interval_value:?}"
            );
        }
    };
    if negative { Ok(format!("-{s}")) } else { Ok(s) }
}

/// Try to decode bytes from hex literal string.
///
/// None will be returned if the input literal is hex-invalid.
fn try_decode_hex_literal(s: &str) -> Option<Vec<u8>> {
    let hex_bytes = s.as_bytes();

    let mut decoded_bytes = Vec::with_capacity(hex_bytes.len().div_ceil(2));

    let start_idx = hex_bytes.len() % 2;
    if start_idx > 0 {
        // The first byte is formed of only one char.
        decoded_bytes.push(try_decode_hex_char(hex_bytes[0])?);
    }

    for i in (start_idx..hex_bytes.len()).step_by(2) {
        let high = try_decode_hex_char(hex_bytes[i])?;
        let low = try_decode_hex_char(hex_bytes[i + 1])?;
        decoded_bytes.push((high << 4) | low);
    }

    Some(decoded_bytes)
}

/// Try to decode a byte from a hex char.
///
/// None will be returned if the input char is hex-invalid.
const fn try_decode_hex_char(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'F' => Some(c - b'A' + 10),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'0'..=b'9' => Some(c - b'0'),
        _ => None,
    }
}

/// The digits of a decimal number written in the text of a statement, without its leading zeros, and its scale:
/// `123.456e-2` is `123456` with scale 5, and `123456e128` is `123456` with scale -128. `None` when the text is
/// not a decimal number.
fn decimal_digits(text: &str) -> Option<(&str, i64)> {
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(at) => (&text[..at], text[at + 1..].parse::<i64>().ok()?),
        None => (text, 0),
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if integer.len() + fraction.len() == 0 || !all_digits(integer) || !all_digits(fraction) {
        return None;
    }
    let scale = i64::try_from(fraction.len()).ok()?.checked_sub(exponent)?;
    Some((mantissa, scale))
}

fn parse_decimal(unsigned_number: &str, negative: bool) -> Result<Expr> {
    let Some((mantissa, scale)) = decimal_digits(unsigned_number) else {
        return Err(SqlError::from(ParserError(format!(
            "Cannot parse {unsigned_number} as a decimal"
        ))));
    };
    let written: String = mantissa.chars().filter(|c| *c != '.').collect();
    let significant = written.trim_start_matches('0');
    let significant = if significant.is_empty() { "0" } else { significant };
    let digits = significant.len() as u64;
    let int_val = if negative { format!("-{significant}") } else { significant.to_string() };
    if scale < i8::MIN as i64 {
        return not_impl_err!(
            "Decimal scale {} exceeds the minimum supported scale: {}",
            scale,
            i8::MIN
        );
    }
    let precision = if scale > 0 {
        // Requires the precision to include the positive scale.
        std::cmp::max(digits, scale.unsigned_abs())
    } else {
        digits
    };
    if precision <= DECIMAL128_MAX_PRECISION as u64 {
        let val = int_val.parse::<i128>().map_err(|_| {
            // Failures are unexpected here as we have already checked the precision
            internal_error!("Unexpected overflow when converting {} to i128", int_val)
        })?;
        Ok(Expr::Literal(ScalarValue::Decimal128(Some(val), precision as u8, scale as i8), None))
    } else if precision <= DECIMAL256_MAX_PRECISION as u64 {
        let val = i256::from_string(&int_val).ok_or_else(|| {
            // Failures are unexpected here as we have already checked the precision
            internal_error!("Unexpected overflow when converting {} to i256", int_val)
        })?;
        Ok(Expr::Literal(ScalarValue::Decimal256(Some(val), precision as u8, scale as i8), None))
    } else {
        not_impl_err!(
            "Decimal precision {} exceeds the maximum supported precision: {}",
            precision,
            DECIMAL256_MAX_PRECISION
        )
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn test_decode_hex_literal() {
        let cases = [
            ("", Some(vec![])),
            ("FF00", Some(vec![255, 0])),
            ("a00a", Some(vec![160, 10])),
            ("FF0", Some(vec![15, 240])),
            ("f", Some(vec![15])),
            ("FF0X", None),
            ("X0", None),
            ("XX", None),
            ("x", None),
        ];

        for (input, expect) in cases {
            let output = try_decode_hex_literal(input);
            assert_eq!(output, expect);
        }
    }

    #[test]
    fn a_decimal_is_its_digits_and_its_scale() {
        assert_eq!(decimal_digits("123.45"), Some(("123.45", 2)));
        assert_eq!(decimal_digits("123.456e-2"), Some(("123.456", 5)));
        assert_eq!(decimal_digits("1E+3"), Some(("1", -3)));
        assert_eq!(decimal_digits(".5"), Some((".5", 1)));
        for text in ["", ".", "1x", "1e", "1.2.3", "e5", "1e99999999999999999999"] {
            assert_eq!(decimal_digits(text), None, "{text}");
        }
        assert!(parse_decimal("1.2.3", false).is_err());
        // The largest and the smallest values of 76 digits fit, and one more digit does not.
        let largest = "9".repeat(76);
        let expected = i256::from_string(&largest).expect("76 digits");
        assert_eq!(
            parse_decimal(&largest, false).expect("fits"),
            Expr::Literal(ScalarValue::Decimal256(Some(expected), 76, 0), None)
        );
        assert_eq!(
            parse_decimal(&largest, true).expect("fits"),
            Expr::Literal(ScalarValue::Decimal256(Some(expected.wrapping_neg()), 76, 0), None)
        );
        assert!(parse_decimal(&format!("{largest}9"), false).is_err());
    }

    #[test]
    fn test_parse_decimal() {
        // Supported cases
        let cases = [
            ("0", ScalarValue::Decimal128(Some(0), 1, 0)),
            ("1", ScalarValue::Decimal128(Some(1), 1, 0)),
            ("123.45", ScalarValue::Decimal128(Some(12345), 5, 2)),
            // Digit count is less than scale
            ("0.001", ScalarValue::Decimal128(Some(1), 3, 3)),
            // Scientific notation
            ("123.456e-2", ScalarValue::Decimal128(Some(123456), 6, 5)),
            // Negative scale
            ("123456e128", ScalarValue::Decimal128(Some(123456), 6, -128)),
            // Decimal256
            (
                &("9".repeat(39) + "." + "99999"),
                ScalarValue::Decimal256(Some(i256::from_string(&"9".repeat(44)).unwrap()), 44, 5),
            ),
        ];
        for (input, expect) in cases {
            let output = parse_decimal(input, true).unwrap();
            assert_eq!(output, Expr::Literal(expect.arithmetic_negate().unwrap(), None));

            let output = parse_decimal(input, false).unwrap();
            assert_eq!(output, Expr::Literal(expect, None));
        }

        // scale < i8::MIN
        assert_eq!(
            parse_decimal("1e129", false).unwrap_err().strip_backtrace(),
            "This feature is not implemented: Decimal scale -129 exceeds the minimum supported scale: -128"
        );

        // Unsupported precision
        assert_eq!(
            parse_decimal(&"1".repeat(77), false).unwrap_err().strip_backtrace(),
            "This feature is not implemented: Decimal precision 77 exceeds the maximum supported precision: 76"
        );
    }
}
