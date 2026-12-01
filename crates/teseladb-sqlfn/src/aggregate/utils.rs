// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Float32Array, Float64Array, RecordBatch};
use teseladb_columns::compute::{cast, max, min};
use teseladb_columns::datatypes::{DataType, Schema};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::ColumnarValue;
use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;
use teseladb_sqlplan::{
    downcast_value, exec_err, exec_error, internal_err, internal_error, plan_err,
};

/// Evaluates a physical expression to extract its scalar value.
///
/// This is used to extract constant values from expressions (like percentile parameters)
/// by evaluating them against an empty record batch.
pub(crate) fn get_scalar_value(expr: &Rc<dyn PhysicalExpr>) -> Result<ScalarValue> {
    let empty_schema = Rc::new(Schema::empty());
    let batch = RecordBatch::new_empty(Rc::clone(&empty_schema));
    if let ColumnarValue::Scalar(s) = expr.evaluate(&batch)? {
        Ok(s)
    } else {
        internal_err!("Didn't expect ColumnarValue::Array")
    }
}

/// Validates that a percentile scalar is a Float32/Float64 value between 0.0 and 1.0.
fn scalar_to_percentile(scalar_value: ScalarValue, fn_name: &str) -> Result<f64> {
    let percentile = match scalar_value {
        ScalarValue::Float32(Some(value)) => value as f64,
        ScalarValue::Float64(Some(value)) => value,
        ScalarValue::Float32(None) | ScalarValue::Float64(None) => {
            return plan_err!(
                "Percentile value for '{fn_name}' must be Float32 or Float64 (got null)"
            );
        }
        sv => {
            return plan_err!(
                "Percentile value for '{fn_name}' must be Float32 or Float64 (got data type {})",
                sv.data_type()
            );
        }
    };

    check_percentile_range(percentile)
}

/// Ensures the percentile is between 0 and 1.
fn check_percentile_range(percentile: f64) -> Result<f64> {
    if !(0.0..=1.0).contains(&percentile) {
        return plan_err!(
            "Percentile value must be between 0.0 and 1.0 inclusive, {percentile} is invalid"
        );
    }
    Ok(percentile)
}

/// State of the PercentileParam resolution.
/// Either already resolved or still requiring a non-empty record batch.
#[derive(Debug, Clone)]
pub(crate) enum PercentileParamState {
    Resolved(f64),
    Pending,
}

/// Percentile argument for `aggregate_fn_name` and its state.
#[derive(Debug)]
pub struct PercentileParam {
    pub aggregate_fn_name: String,
    pub(crate) state: PercentileParamState,
    pub(crate) is_desc: bool,
}

impl PercentileParam {
    /// Try to resolve the percentile eagerly. If the expression can't be
    /// evaluated without row data (i.e. it references a column), defer
    /// resolution to the first batch instead of erroring here.
    pub fn try_new(expr: &Rc<dyn PhysicalExpr>, fn_name: &str, is_desc: bool) -> Result<Self> {
        match get_scalar_value(expr) {
            Ok(scalar_value) => Ok(PercentileParam {
                aggregate_fn_name: fn_name.to_string(),
                state: PercentileParamState::Resolved(scalar_to_percentile(scalar_value, fn_name)?),
                is_desc,
            }),
            Err(_) if !crate::physical::utils::collect_columns(expr).is_empty() => {
                Ok(PercentileParam {
                    aggregate_fn_name: fn_name.to_string(),
                    state: PercentileParamState::Pending,
                    is_desc,
                })
            }
            _ => plan_err!(
                "PercentileParam must be a scalar value or reference a column, got {}",
                expr
            ),
        }
    }

    /// Resolve using the current batch if `Pending`
    /// and validate that the argument is constant across all batches.
    pub(crate) fn resolve(&mut self, array: &ArrayRef) -> Result<()> {
        if array.null_count() >= array.len() {
            return Ok(());
        }

        let (batch_min, batch_max) = match array.data_type() {
            DataType::Float64 => {
                let float_array = downcast_value!(array, Float64Array);
                (min(float_array), max(float_array))
            }
            DataType::Float32 => {
                let float_array = downcast_value!(array, Float32Array);
                (min(float_array).map(|v| v as f64), max(float_array).map(|v| v as f64))
            }
            data_type => {
                return exec_err!(
                    "Percentile value for {} must be Float32 or Float64 (got {})",
                    self.aggregate_fn_name,
                    data_type
                );
            }
        };
        let batch_min =
            batch_min.ok_or_else(|| internal_error!("expected a non-null percentile value"))?;
        let batch_max =
            batch_max.ok_or_else(|| internal_error!("expected a non-null percentile value"))?;
        if batch_min.is_nan() || batch_max.is_nan() {
            return exec_err!(
                "Percentile value must be between 0.0 and 1.0 inclusive, NaN is invalid"
            );
        }
        if batch_min != batch_max {
            return exec_err!(
                "Percentile value for '{}' must be constant across the aggregation, found differing values {} and {}",
                self.aggregate_fn_name,
                batch_min,
                batch_max
            );
        }

        match self.state {
            PercentileParamState::Resolved(resolved) => {
                if batch_min != resolved {
                    return exec_err!(
                        "Percentile value for '{}' must be constant across the aggregation, found differing values {} and {}",
                        self.aggregate_fn_name,
                        batch_min,
                        resolved
                    );
                }
            }
            PercentileParamState::Pending => {
                let resolved = scalar_to_percentile(
                    ScalarValue::Float64(Some(batch_min)),
                    &self.aggregate_fn_name,
                )
                .map_err(|e| exec_error!("{e}"))?;
                self.state = PercentileParamState::Resolved(resolved);
            }
        }

        Ok(())
    }

    /// Returns the resolved percentile.
    /// Errors if it has not been yet resolved.
    pub(crate) fn get(&self) -> Result<f64> {
        match self.state {
            PercentileParamState::Resolved(value) => Ok(value),
            PercentileParamState::Pending => {
                let aggregate_fn_name = self.aggregate_fn_name.clone();
                exec_err!(
                    "Percentile value for '{aggregate_fn_name}' could not be determined: no non-null percentile value was seen"
                )
            }
        }
    }

    /// The percentile to use, applying the `1.0 - p` flip for descending
    /// `WITHIN GROUP (ORDER BY ... DESC)`.
    pub(crate) fn effective_percentile(&self) -> Result<f64> {
        Ok(self.apply_order(self.get()?))
    }

    /// Applies the `1.0 - p` flip for descending `WITHIN GROUP (ORDER BY ... DESC)`.
    pub(crate) fn apply_order(&self, percentile: f64) -> f64 {
        if self.is_desc { 1.0 - percentile } else { percentile }
    }

    /// Returns `true` if the percentile must be read from the input rows,
    /// i.e. it was given as a column reference rather than a literal.
    pub(crate) fn is_col_ref(&self) -> bool {
        matches!(self.state, PercentileParamState::Pending)
    }

    /// Casts a percentile argument array to `Float64`.
    pub(crate) fn to_float64_array(&self, array: &ArrayRef) -> Result<Float64Array> {
        match array.data_type() {
            DataType::Float64 | DataType::Float32 => {
                let array = cast(array, &DataType::Float64)?;
                Ok(downcast_value!(array, Float64Array).clone())
            }
            data_type => {
                let agg_fn_name = &self.aggregate_fn_name;
                exec_err!(
                    "Percentile value for {agg_fn_name} must be Float32 or Float64 (got {data_type})"
                )
            }
        }
    }

    /// Validates `value` as the percentile of a single group: it must be in
    /// range and agree with the group's `current` percentile, if any.
    pub(crate) fn resolve_group_value(&self, current: Option<f64>, value: f64) -> Result<f64> {
        match current {
            Some(current) if current == value => Ok(current),
            Some(current) => {
                let agg_fn_name = &self.aggregate_fn_name;
                exec_err!(
                    "Percentile value for '{agg_fn_name}' must be constant across the aggregation, found differing values {} and {}",
                    current,
                    value
                )
            }
            None => check_percentile_range(value).map_err(|e| exec_error!("{e}")),
        }
    }

    /// Returns the resolved percentile of a group.
    /// Errors if no percentile was seen for it.
    pub(crate) fn get_group_value(&self, value: Option<f64>) -> Result<f64> {
        value.ok_or_else(|| {
            exec_error!(
                "Percentile value for '{}' could not be determined: no non-null percentile value was seen",
                &self.aggregate_fn_name
            )
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::physical::expressions::{CastExpr, Column, Literal};

    fn from_column(is_desc: bool) -> Result<PercentileParam> {
        let column: Rc<dyn PhysicalExpr> = Rc::new(Column::new("p", 0));
        PercentileParam::try_new(&column, "percentile_cont", is_desc)
    }

    fn floats(values: Vec<f64>) -> ArrayRef {
        Rc::new(Float64Array::from(values))
    }

    fn assert_error<T: std::fmt::Debug>(result: Result<T>, text: &str) {
        let message = result.expect_err(text).to_string();
        assert!(message.contains(text), "{message} does not say {text}");
    }

    #[test]
    fn a_percentile_neither_constant_nor_read_from_a_column_is_refused() {
        let text: Rc<dyn PhysicalExpr> =
            Rc::new(Literal::new(ScalarValue::Utf8(Some("half".to_string()))));
        let failing: Rc<dyn PhysicalExpr> = Rc::new(CastExpr::new(text, DataType::Float64, None));
        assert_error(
            PercentileParam::try_new(&failing, "percentile_cont", false),
            "PercentileParam must be a scalar value or reference a column",
        );
    }

    #[test]
    fn a_percentile_read_from_a_column_is_resolved_by_its_first_rows() -> Result<()> {
        let mut param = from_column(false)?;
        assert!(param.is_col_ref());
        let quarters: ArrayRef = Rc::new(Float32Array::from(vec![0.25_f32, 0.25]));
        param.resolve(&quarters)?;
        assert_eq!(param.get()?, 0.25);
        // The same value again is accepted, another one is not.
        param.resolve(&floats(vec![0.25]))?;
        assert_error(param.resolve(&floats(vec![0.5])), "found differing values 0.5 and 0.25");
        Ok(())
    }

    #[test]
    fn a_percentile_read_from_a_column_must_be_one_number_between_zero_and_one() -> Result<()> {
        assert_error(from_column(false)?.resolve(&floats(vec![f64::NAN])), "NaN is invalid");
        assert_error(from_column(false)?.resolve(&floats(vec![0.5, f64::NAN])), "NaN is invalid");
        assert_error(
            from_column(false)?.resolve(&floats(vec![0.1, 0.2])),
            "found differing values 0.1 and 0.2",
        );
        assert_error(
            from_column(false)?.resolve(&floats(vec![1.5])),
            "must be between 0.0 and 1.0 inclusive",
        );
        Ok(())
    }

    #[test]
    fn a_descending_order_takes_the_percentile_from_the_other_end() -> Result<()> {
        let mut param = from_column(true)?;
        param.resolve(&floats(vec![0.25]))?;
        assert_eq!(param.effective_percentile()?, 0.75);
        Ok(())
    }

    #[test]
    fn the_percentile_of_a_group_is_one_value_in_range() -> Result<()> {
        let param = from_column(false)?;
        assert_eq!(param.resolve_group_value(Some(0.5), 0.5)?, 0.5);
        assert_error(
            param.resolve_group_value(Some(0.5), 0.6),
            "found differing values 0.5 and 0.6",
        );
        assert_error(param.resolve_group_value(None, 2.0), "must be between 0.0 and 1.0 inclusive");
        assert_eq!(param.resolve_group_value(None, 0.3)?, 0.3);
        assert_eq!(param.get_group_value(Some(0.3))?, 0.3);
        assert_error(param.get_group_value(None), "could not be determined");
        Ok(())
    }
}
