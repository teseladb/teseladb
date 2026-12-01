// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Utility functions for the interval arithmetic library

use teseladb_columns::array::types::{IntervalDayTime, IntervalMonthDayNano};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::Operator;
use teseladb_sqlplan::expr::interval_arithmetic::Interval;
use teseladb_sqlplan::internal_err;

// This function returns the inverse operator of the given operator.
/// The operator that undoes an arithmetic operator: `+` for `-` and `-` for `+`.
pub fn get_inverse_op(op: Operator) -> Result<Operator> {
    match op {
        Operator::Plus => Ok(Operator::Minus),
        Operator::Minus => Ok(Operator::Plus),
        Operator::Multiply => Ok(Operator::Divide),
        Operator::Divide => Ok(Operator::Multiply),
        _ => internal_err!("Interval arithmetic does not support the operator {}", op),
    }
}

/// Converts an [`Interval`] of time intervals to one of `Duration`s, if applicable. Otherwise, returns [`None`].
pub fn convert_interval_type_to_duration(interval: &Interval) -> Option<Interval> {
    if let (Some(lower), Some(upper)) = (
        convert_interval_bound_to_duration(interval.lower()),
        convert_interval_bound_to_duration(interval.upper()),
    ) {
        Interval::try_new(lower, upper).ok()
    } else {
        None
    }
}

/// Converts an [`ScalarValue`] containing a time interval to one containing a `Duration`, if applicable. Otherwise, returns [`None`].
fn convert_interval_bound_to_duration(interval_bound: &ScalarValue) -> Option<ScalarValue> {
    match interval_bound {
        ScalarValue::IntervalMonthDayNano(Some(mdn)) => interval_mdn_to_duration_ns(mdn)
            .ok()
            .map(|duration| ScalarValue::DurationNanosecond(Some(duration))),
        ScalarValue::IntervalDayTime(Some(dt)) => interval_dt_to_duration_ms(dt)
            .ok()
            .map(|duration| ScalarValue::DurationMillisecond(Some(duration))),
        _ => None,
    }
}

/// Converts an [`Interval`] of `Duration`s to one of time intervals, if applicable. Otherwise, returns [`None`].
pub fn convert_duration_type_to_interval(interval: &Interval) -> Option<Interval> {
    if let (Some(lower), Some(upper)) = (
        convert_duration_bound_to_interval(interval.lower()),
        convert_duration_bound_to_interval(interval.upper()),
    ) {
        Interval::try_new(lower, upper).ok()
    } else {
        None
    }
}

/// Converts a [`ScalarValue`] containing a `Duration` to one containing a time interval, if applicable. Otherwise, returns [`None`].
fn convert_duration_bound_to_interval(interval_bound: &ScalarValue) -> Option<ScalarValue> {
    match interval_bound {
        ScalarValue::DurationNanosecond(Some(duration)) => {
            Some(ScalarValue::new_interval_mdn(0, 0, *duration))
        }
        ScalarValue::DurationMicrosecond(Some(duration)) => {
            Some(ScalarValue::new_interval_mdn(0, 0, *duration * 1000))
        }
        ScalarValue::DurationMillisecond(Some(duration)) => {
            Some(ScalarValue::new_interval_dt(0, *duration as i32))
        }
        ScalarValue::DurationSecond(Some(duration)) => {
            Some(ScalarValue::new_interval_dt(0, *duration as i32 * 1000))
        }
        _ => None,
    }
}

/// If both the month and day fields of [`ScalarValue::IntervalMonthDayNano`] are zero, this function returns the nanoseconds part.
/// Otherwise, it returns an error.
fn interval_mdn_to_duration_ns(mdn: &IntervalMonthDayNano) -> Result<i64> {
    if mdn.months == 0 && mdn.days == 0 {
        Ok(mdn.nanoseconds)
    } else {
        internal_err!(
            "The interval cannot have a non-zero month or day value for duration convertibility"
        )
    }
}

/// If the day field of the [`ScalarValue::IntervalDayTime`] is zero, this function returns the milliseconds part.
/// Otherwise, it returns an error.
fn interval_dt_to_duration_ms(dt: &IntervalDayTime) -> Result<i64> {
    if dt.days == 0 {
        // Safe to cast i32 to i64
        Ok(dt.milliseconds as i64)
    } else {
        internal_err!("The interval cannot have a non-zero day value for duration convertibility")
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn between(lower: ScalarValue, upper: ScalarValue) -> Interval {
        Interval::try_new(lower, upper).expect("ordered bounds")
    }

    fn point(value: ScalarValue) -> Interval {
        between(value.clone(), value)
    }

    #[test]
    fn the_inverse_of_each_arithmetic_operator_undoes_it() {
        for (op, inverse) in [
            (Operator::Plus, Operator::Minus),
            (Operator::Minus, Operator::Plus),
            (Operator::Multiply, Operator::Divide),
            (Operator::Divide, Operator::Multiply),
        ] {
            assert_eq!(get_inverse_op(op).expect("an arithmetic operator"), inverse);
        }
        let err = get_inverse_op(Operator::Modulo).expect_err("modulo has no inverse");
        assert!(err.to_string().contains("does not support the operator"), "{err}");
    }

    #[test]
    fn durations_of_every_unit_become_time_intervals() {
        for (duration, interval) in [
            (ScalarValue::DurationNanosecond(Some(5)), ScalarValue::new_interval_mdn(0, 0, 5)),
            (ScalarValue::DurationMicrosecond(Some(5)), ScalarValue::new_interval_mdn(0, 0, 5_000)),
            (ScalarValue::DurationMillisecond(Some(5)), ScalarValue::new_interval_dt(0, 5)),
            (ScalarValue::DurationSecond(Some(5)), ScalarValue::new_interval_dt(0, 5_000)),
        ] {
            assert_eq!(convert_duration_type_to_interval(&point(duration)), Some(point(interval)));
        }
        let numbers = between(ScalarValue::Int64(Some(1)), ScalarValue::Int64(Some(2)));
        assert_eq!(convert_duration_type_to_interval(&numbers), None);
    }

    #[test]
    fn only_time_intervals_without_months_or_days_become_durations() {
        let nanos =
            between(ScalarValue::new_interval_mdn(0, 0, 7), ScalarValue::new_interval_mdn(0, 0, 9));
        assert_eq!(
            convert_interval_type_to_duration(&nanos),
            Some(between(
                ScalarValue::DurationNanosecond(Some(7)),
                ScalarValue::DurationNanosecond(Some(9))
            ))
        );
        let millis =
            between(ScalarValue::new_interval_dt(0, 7), ScalarValue::new_interval_dt(0, 9));
        assert_eq!(
            convert_interval_type_to_duration(&millis),
            Some(between(
                ScalarValue::DurationMillisecond(Some(7)),
                ScalarValue::DurationMillisecond(Some(9))
            ))
        );
        for calendar in [
            point(ScalarValue::new_interval_mdn(1, 0, 0)),
            point(ScalarValue::new_interval_mdn(0, 1, 0)),
            point(ScalarValue::new_interval_dt(1, 0)),
            between(ScalarValue::Int64(Some(1)), ScalarValue::Int64(Some(2))),
        ] {
            assert_eq!(convert_interval_type_to_duration(&calendar), None, "{calendar}");
        }
    }
}
