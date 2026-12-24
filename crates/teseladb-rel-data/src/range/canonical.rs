//! The one form of the ranges whose values can be counted, `[a,b)`, and the distance between two bounds.

use teseladb_rel_core::functions as f;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::{Range, RangeInfo, take_apart};
use crate::support::{Read, finish, soft};

/// The days of a date before the first of January of 2000 and after it.
const FIRST_DATE: i32 = -2_451_545;
const LAST_DATE: i32 = 2_147_483_494 - 2_451_545;
const MICROSECONDS: f64 = 1_000_000.0;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("int4range_canonical", |s, call| canonical(s, call, int4)),
        ("int8range_canonical", |s, call| canonical(s, call, int8)),
        ("daterange_canonical", |s, call| canonical(s, call, date)),
        ("int4range_subdiff", days),
        ("daterange_subdiff", days),
        ("int8range_subdiff", |_, call| {
            Ok(Some((call.arg_i64(0)? as f64 - call.arg_i64(1)? as f64).into()))
        }),
        ("numrange_subdiff", numrange_subdiff),
        ("tsrange_subdiff", seconds),
        ("tstzrange_subdiff", seconds),
    ]);
}

type Canonical = fn(&mut Session, &RangeInfo, Range) -> Read<Range>;

fn canonical(
    s: &mut Session,
    call: &mut FnCall<'_>,
    change: Canonical,
) -> SqlResult<Option<Datum>> {
    let (info, range) = take_apart(s, call.arg(0)?)?;
    let value = change(s, &info, range).and_then(|r| Ok(Some(r.to_datum(&info)?)));
    finish(call, value)
}

/// Moves the bounds to the form `[a,b)` with the function that gives the next value.
fn half_open(
    s: &mut Session,
    info: &RangeInfo,
    mut range: Range,
    next: impl Fn(&Datum) -> Read<Option<Datum>>,
) -> Read<Range> {
    if range.empty {
        return Ok(range);
    }
    for (bound, wanted) in [(&mut range.lower, true), (&mut range.upper, false)] {
        if let Some(value) = &bound.value
            && bound.inclusive != wanted
            && let Some(value) = next(value)?
        {
            bound.value = Some(value);
            bound.inclusive = wanted;
        }
    }
    info.plain(s, range.lower, range.upper)
}

fn out_of_range<T>(what: &str) -> Read<T> {
    soft(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, format!("{what} out of range")))
}

pub(super) fn int4(s: &mut Session, info: &RangeInfo, range: Range) -> Read<Range> {
    half_open(s, info, range, |v| match v.as_i32()?.checked_add(1) {
        Some(next) => Ok(Some(next.into())),
        None => out_of_range("integer"),
    })
}

pub(super) fn int8(s: &mut Session, info: &RangeInfo, range: Range) -> Read<Range> {
    half_open(s, info, range, |v| match v.as_i64()?.checked_add(1) {
        Some(next) => Ok(Some(next.into())),
        None => out_of_range("bigint"),
    })
}

pub(super) fn date(s: &mut Session, info: &RangeInfo, range: Range) -> Read<Range> {
    half_open(s, info, range, |v| {
        let day = v.as_i32()?;
        // `infinity` and `-infinity` stay as they are.
        if matches!(day, i32::MIN | i32::MAX) {
            return Ok(None);
        }
        if !(FIRST_DATE..LAST_DATE).contains(&(day + 1)) {
            return soft(SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, "date out of range"));
        }
        Ok(Some((day + 1).into()))
    })
}

fn days(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some((f64::from(call.arg_i32(0)?) - f64::from(call.arg_i32(1)?)).into()))
}

fn seconds(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (a, b) = (call.arg_i64(0)? as f64, call.arg_i64(1)? as f64);
    Ok(Some(((a - b) / MICROSECONDS).into()))
}

/// A distance too large for its type is infinite.
fn numrange_subdiff(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let too_large = |e: &SqlError| e.code == states::NUMERIC_VALUE_OUT_OF_RANGE;
    let result = match s.call(f::F_NUMERIC_SUB, Oid::INVALID, call.args) {
        Ok(difference) => s.call(f::F_FLOAT8_NUMERIC, Oid::INVALID, &[difference]),
        Err(e) => Err(e),
    };
    match result {
        Err(e) if too_large(&e) => {
            let less = s.call(f::F_NUMERIC_LT, Oid::INVALID, call.args)?;
            let less = less.map_or(Ok(false), |v| v.as_bool())?;
            Ok(Some(if less { f64::NEG_INFINITY } else { f64::INFINITY }.into()))
        }
        other => other,
    }
}
