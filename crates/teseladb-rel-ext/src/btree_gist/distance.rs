//! The distances between two values, which are operators of the extension. Translated from the file of each type of
//! contrib/btree_gist of the reference (see NOTICE).

use teseladb_rel_core::{Datum, FnCall, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_types::datetime::Interval;
use teseladb_rel_types::support::Arg;
use teseladb_rel_types::{date, float, interval, timestamp};

fn out_of_range(type_name: &str) -> SqlError {
    let message = format!("{type_name} out of range");
    SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message)
}

/// An interval as seconds, more or less: its months have thirty days.
pub(super) fn seconds(span: Interval) -> f64 {
    span.time as f64 / 1_000_000.0
        + f64::from(span.days) * 86_400.0
        + f64::from(span.months) * (30.0 * 86_400.0)
}

/// The days between two dates.
pub(super) fn between_dates(a: i32, b: i32) -> SqlResult<i32> {
    if date::is_infinite(a) || date::is_infinite(b) {
        let message = "cannot subtract infinite dates";
        return Err(SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, message));
    }
    Ok(a.wrapping_sub(b))
}

/// The distance between two numbers: nothing between those that are the same, also when they are infinite or `NaN`.
pub(super) fn between_f64(a: f64, b: f64) -> SqlResult<f64> {
    let apart = a - b;
    if apart.is_infinite() && a.is_finite() && b.is_finite() {
        return Err(float::overflow());
    }
    if apart.is_nan() {
        return Ok(if a.is_nan() == b.is_nan() { 0.0 } else { f64::INFINITY });
    }
    Ok(apart.abs())
}

fn between_f32(a: f32, b: f32) -> SqlResult<f32> {
    let apart = a - b;
    if apart.is_infinite() && a.is_finite() && b.is_finite() {
        return Err(float::overflow());
    }
    between_f64(a.into(), b.into()).map(|n| n as f32)
}

fn positive(span: Interval) -> SqlResult<Interval> {
    if span.span() < 0 { span.negated() } else { Ok(span) }
}

fn between_stamps(a: i64, b: i64) -> SqlResult<Interval> {
    if [a, b].iter().any(|v| [i64::MIN, i64::MAX].contains(v)) {
        return Ok(Interval::LATE);
    }
    positive(timestamp::subtract(a, b)?)
}

/// The two arguments of a call.
fn two<'a, T: Arg<'a>>(c: &'a FnCall<'_>) -> SqlResult<(T, T)> {
    Ok((T::read(c.arg(0)?)?, T::read(c.arg(1)?)?))
}

macro_rules! distance {
    ($type:ty, $between:expr) => {
        |_: &mut Session, c: &mut FnCall<'_>| -> SqlResult<Option<Datum>> {
            let (a, b) = two::<$type>(c)?;
            let between: fn($type, $type) -> SqlResult<_> = $between;
            Ok(Some(Datum::from(between(a, b)?)))
        }
    };
}

macro_rules! integers {
    ($type:ty, $name:literal) => {
        distance!($type, |a, b| {
            let apart = a.checked_sub(b).and_then(<$type>::checked_abs);
            apart.ok_or_else(|| out_of_range($name))
        })
    };
}

/// The functions.
pub(super) const FUNCTIONS: &[(&str, PgFn)] = &[
    ("int2_dist", integers!(i16, "smallint")),
    ("int4_dist", integers!(i32, "integer")),
    ("int8_dist", integers!(i64, "bigint")),
    ("cash_dist", integers!(i64, "money")),
    ("oid_dist", |_, c| {
        let (a, b) = (c.arg_oid(0)?, c.arg_oid(1)?);
        Ok(Some(teseladb_rel_core::Oid(a.0.abs_diff(b.0)).into()))
    }),
    ("float4_dist", distance!(f32, between_f32)),
    ("float8_dist", distance!(f64, between_f64)),
    ("date_dist", distance!(i32, |a, b| Ok(between_dates(a, b)?.wrapping_abs()))),
    ("time_dist", distance!(i64, |a, b| positive(Interval { time: a - b, days: 0, months: 0 }))),
    ("ts_dist", distance!(i64, between_stamps)),
    ("tstz_dist", distance!(i64, between_stamps)),
    ("interval_dist", distance!(Interval, |a, b| positive(interval::sub(a, b)?))),
];
