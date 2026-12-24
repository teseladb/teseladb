//! Translated from utils/adt/date.c of the reference (see NOTICE): `date` (029 FR-006).

use std::cmp::Ordering;

use teseladb_rel_core::{FnTable, Session, SqlError, SqlResult, states};

use crate::datetime::parts::{self, Asked, Part, type_name};
use crate::datetime::{
    self, DAY, EPOCH, Interval, Kind, MAX_DATE_LENGTH, SECOND, SECS_PER_DAY, Special,
    TIMESTAMP_END, Tm, UNIX_EPOCH, Unit, decode_date_time, encode_date, field, is_before_all,
    is_date, is_finite, is_julian, is_timestamp, out_of_range, settings, timestamp_out_of_range,
    validate_date, zone_offset,
};
use crate::hash::{hash_u32, hash_u32_extended};
use crate::support::{Ret, compare, f, ok, soft, soft_with, with};
use crate::timestamp::{self, Edge, add_interval, or_edge};
use crate::wire::Message;

/// Whether a date is one of the infinite ones.
pub fn is_infinite(date: i32) -> bool {
    date == i32::MIN || date == i32::MAX
}

/// A date from its text.
pub fn parse(s: &mut Session, text: &str) -> SqlResult<i32> {
    let decoded =
        decode_date_time(s, text, MAX_DATE_LENGTH + 1).map_err(|e| e.error(text, "date"))?;
    let bad = || {
        let message = format!("date out of range: \"{text}\"");
        SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, message)
    };
    match decoded.kind {
        Kind::Late => Ok(i32::MAX),
        Kind::Early => Ok(i32::MIN),
        Kind::Epoch => Ok(UNIX_EPOCH - EPOCH),
        Kind::Date => from_parts(&decoded.tm).ok_or_else(bad),
    }
}

/// The date of its parts, if it is in the range of the type.
pub fn from_parts(tm: &Tm) -> Option<i32> {
    if !is_julian(tm.year, tm.month, tm.day) {
        return None;
    }
    Some(tm.julian_day().wrapping_sub(EPOCH)).filter(|date| is_date(*date))
}

/// The parts of a date, without an hour.
pub fn to_parts(date: i32) -> Tm {
    let mut tm = Tm::default();
    tm.set_date(date.wrapping_add(EPOCH));
    tm
}

/// The text of a date.
pub fn to_text(s: &mut Session, date: i32) -> SqlResult<String> {
    let settings = settings(s)?;
    Ok(match date {
        i32::MIN => "-infinity".into(),
        i32::MAX => "infinity".into(),
        _ => encode_date(&to_parts(date), &settings, settings.style),
    })
}

/// The date of today in the zone of the session.
pub fn current(s: &mut Session) -> SqlResult<i32> {
    Ok(datetime::now(s)?.julian_day() - EPOCH)
}

fn checked(date: Option<i32>) -> SqlResult<i32> {
    date.filter(|d| is_date(*d)).ok_or_else(|| out_of_range("date out of range"))
}

/// A date that is not infinite and the extreme it becomes when a timestamp cannot be so late.
fn finite(date: i32) -> Result<i64, Edge> {
    match date {
        i32::MIN => Err(Edge::Same(i64::MIN)),
        i32::MAX => Err(Edge::Same(i64::MAX)),
        _ if date >= TIMESTAMP_END - EPOCH => Err(Edge::Beyond(i64::MAX)),
        _ => Ok(i64::from(date) * DAY),
    }
}

/// The midnight of a date, or the extreme that it is beyond.
pub fn to_timestamp(date: i32) -> Result<i64, i64> {
    or_edge(finite(date))
}

/// The midnight of a date in the zone of the session, or the extreme that it is beyond.
pub fn to_timestamp_zoned(s: &mut Session, date: i32) -> SqlResult<Result<i64, i64>> {
    let midnight = match finite(date) {
        Ok(midnight) => midnight,
        edge => return Ok(or_edge(edge)),
    };
    let west = zone_offset(&mut to_parts(date), &settings(s)?.zone);
    let value = midnight + i64::from(west) * SECOND;
    if is_timestamp(value) {
        return Ok(Ok(value));
    }
    Ok(Err(if is_before_all(value) { i64::MIN } else { i64::MAX }))
}

#[cold]
fn beyond(_: i64) -> SqlError {
    out_of_range("date out of range for timestamp")
}

fn midnight(date: i32) -> SqlResult<i64> {
    to_timestamp(date).map_err(beyond)
}

/// The date of a timestamp in the zone of the session or, without it, as it is, or the extreme that it is beyond.
fn of_timestamp(value: i64, tm: impl FnOnce() -> Option<Tm>) -> Result<i32, i32> {
    match value {
        i64::MIN => Ok(i32::MIN),
        i64::MAX => Ok(i32::MAX),
        _ => match tm() {
            Some(tm) => Ok(tm.julian_day() - EPOCH),
            None => Err(if value < 0 { i32::MIN } else { i32::MAX }),
        },
    }
}

/// The date of a timestamp without a zone, or the extreme that it is beyond.
pub fn from_timestamp(value: i64) -> Result<i32, i32> {
    of_timestamp(value, || Tm::of(value))
}

/// The date of a timestamp in the zone of the session, or the extreme that it is beyond.
pub fn from_timestamp_zoned(s: &mut Session, value: i64) -> SqlResult<Result<i32, i32>> {
    let settings = settings(s)?;
    Ok(of_timestamp(value, || Tm::at(value, &settings.zone)))
}

fn cmp_timestamp(date: i32, other: i64) -> Ordering {
    timestamp::cmp_edge(to_timestamp(date), other)
}

fn cmp_zoned(s: &mut Session, date: i32, other: i64) -> SqlResult<Ordering> {
    Ok(timestamp::cmp_edge(to_timestamp_zoned(s, date)?, other))
}

/// A date from its year, whose sign says the era, its month and its day.
fn make(year: i32, month: i32, day: i32) -> SqlResult<i32> {
    let mut tm = Tm { year, month, day, ..Tm::default() };
    let error = |code, what: &str, tm: &Tm| {
        let (year, month, day) = (tm.year, tm.month, tm.day);
        SqlError::new(code, format!("{what} out of range: {year}-{month:02}-{day:02}"))
    };
    let bad_field = |tm: &Tm| error(states::DATETIME_FIELD_OVERFLOW, "date field value", tm);
    let is_bc = year < 0;
    if is_bc {
        tm.year = year.checked_neg().ok_or_else(|| bad_field(&tm))?;
    }
    if validate_date(field::DATE, (false, false, is_bc), &mut tm).is_err() {
        return Err(bad_field(&tm));
    }
    from_parts(&tm).ok_or_else(|| error(states::DATETIME_VALUE_OUT_OF_RANGE, "date", &tm))
}

fn extract(name: &str, date: i32) -> Ret {
    let (asked, part) = Asked::new(name, type_name::DATE, true)?;
    let epoch = Part::Word(Special::Epoch);
    if is_infinite(date) {
        return match part {
            Part::Unit(
                Unit::Day
                | Unit::Month
                | Unit::Quarter
                | Unit::Week
                | Unit::Weekday
                | Unit::IsoWeekday
                | Unit::YearDay,
            ) => Ok(None),
            Part::Unit(
                Unit::Year
                | Unit::Decade
                | Unit::Century
                | Unit::Millennium
                | Unit::Julian
                | Unit::IsoYear,
            ) => asked.infinite(date < 0).map(Some),
            _ if part == epoch => asked.infinite(date < 0).map(Some),
            _ => Err(asked.unsupported()),
        };
    }
    let julian = i64::from(date) + i64::from(EPOCH);
    let value = match part {
        Part::Unit(Unit::Julian) => Some(julian),
        Part::Unit(unit) => parts::of_date(unit, &to_parts(date)),
        _ if part == epoch => Some((julian - i64::from(UNIX_EPOCH)) * SECS_PER_DAY),
        Part::Word(_) => None,
    };
    ok(asked.whole(value.ok_or_else(|| asked.unsupported())?))
}

/// A date and an hour, which has the seconds west of UTC of its zone if it has one.
fn with_time(date: i32, time: i64, west: Option<i32>) -> SqlResult<i64> {
    let midnight = midnight(date)?;
    if !is_finite(midnight) {
        return Ok(midnight);
    }
    let value = midnight + time + i64::from(west.unwrap_or(0)) * SECOND;
    if is_timestamp(value) {
        return Ok(value);
    }
    Err(if west.is_some() { beyond(value) } else { timestamp_out_of_range() })
}

/// Registers the functions.
pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("date_in", soft_with!(|s, text: &str| parse(s, text))),
        ("date_out", with!(|s, date: i32| to_text(s, date)?)),
        (
            "date_recv",
            f!(|bytes: &[u8]| {
                let date = Message::whole(bytes, Message::i32)?;
                if is_infinite(date) { date } else { checked(Some(date))? }
            }),
        ),
        ("date_send", f!(|date: i32| date.to_be_bytes().to_vec())),
        ("make_date", f!(|year: i32, month: i32, day: i32| make(year, month, day)?)),
        ("date_finite", f!(|date: i32| !is_infinite(date))),
        ("date_cmp", f!(|a: i32, b: i32| a.cmp(&b) as i32)),
        ("date_larger", f!(|a: i32, b: i32| a.max(b))),
        ("date_smaller", f!(|a: i32, b: i32| a.min(b))),
        ("hashdate", f!(|date: i32| hash_u32(date as u32) as i32)),
        (
            "hashdateextended",
            f!(|date: i32, seed: u64| hash_u32_extended(date as u32, seed) as i64),
        ),
        (
            "date_mi",
            f!(|a: i32, b: i32| {
                if is_infinite(a) || is_infinite(b) {
                    return Err(out_of_range("cannot subtract infinite dates"));
                }
                a.wrapping_sub(b)
            }),
        ),
        (
            "date_pli",
            f!(|date: i32, days: i32| {
                if is_infinite(date) { date } else { checked(date.checked_add(days))? }
            }),
        ),
        (
            "date_mii",
            f!(|date: i32, days: i32| {
                if is_infinite(date) { date } else { checked(date.checked_sub(days))? }
            }),
        ),
        ("extract_date", |_, c| {
            extract(crate::support::get(c.args, 0)?, crate::support::get(c.args, 1)?)
        }),
        ("date_pl_interval", f!(|d: i32, span: Interval| add_interval(midnight(d)?, span, None)?)),
        (
            "date_mi_interval",
            f!(|d: i32, span: Interval| {
                let start = midnight(d)?;
                add_interval(start, span.negated()?, None)?
            }),
        ),
        ("date_timestamp", soft!(|date: i32| midnight(date))),
        (
            "date_timestamptz",
            soft_with!(|s, date: i32| to_timestamp_zoned(s, date)?.map_err(beyond)),
        ),
        (
            "timestamp_date",
            soft!(|value: i64| from_timestamp(value).map_err(|_| timestamp_out_of_range())),
        ),
        (
            "timestamptz_date",
            soft_with!(|s, value: i64| {
                from_timestamp_zoned(s, value)?.map_err(|_| timestamp_out_of_range())
            }),
        ),
        ("datetime_timestamp", f!(|date: i32, time: i64| with_time(date, time, None)?)),
        (
            "datetimetz_timestamptz",
            f!(|date: i32, time: crate::time::TimeTz| {
                with_time(date, time.time, Some(time.west))?
            }),
        ),
        (
            "in_range_date_interval",
            f!(|value: i32, base: i32, offset: Interval, sub: bool, less: bool| {
                let (value, base) = (midnight(value)?, midnight(base)?);
                timestamp::in_range(value, base, offset, (sub, less), None)?
            }),
        ),
    ]);
    table.add(&compare!(
        i32,
        |a: i32, b: i32| a.cmp(&b),
        ["date_eq", "date_ne", "date_lt", "date_le", "date_gt", "date_ge"]
    ));
    register_mixed(table);
}

/// The comparisons of a date and a timestamp with a zone, in both orders.
macro_rules! zoned {
    ($test:expr) => {
        [
            with!(|s, date: i32, other: i64| $test(cmp_zoned(s, date, other)?)),
            with!(|s, other: i64, date: i32| $test(cmp_zoned(s, date, other)?.reverse())),
        ]
    };
}

fn register_mixed(table: &mut FnTable) {
    table.add(&compare!(
        i32,
        i64,
        cmp_timestamp,
        [
            "date_eq_timestamp",
            "date_ne_timestamp",
            "date_lt_timestamp",
            "date_le_timestamp",
            "date_gt_timestamp",
            "date_ge_timestamp"
        ]
    ));
    table.add(&compare!(
        i64,
        i32,
        |value: i64, date: i32| cmp_timestamp(date, value).reverse(),
        [
            "timestamp_eq_date",
            "timestamp_ne_date",
            "timestamp_lt_date",
            "timestamp_le_date",
            "timestamp_gt_date",
            "timestamp_ge_date"
        ]
    ));
    let [eq, eq_back] = zoned!(Ordering::is_eq);
    let [ne, ne_back] = zoned!(Ordering::is_ne);
    let [lt, lt_back] = zoned!(Ordering::is_lt);
    let [le, le_back] = zoned!(Ordering::is_le);
    let [gt, gt_back] = zoned!(Ordering::is_gt);
    let [ge, ge_back] = zoned!(Ordering::is_ge);
    let [cmp, cmp_back] = zoned!(|o: Ordering| o as i32);
    table.add(&[
        ("date_cmp_timestamp", f!(|a: i32, b: i64| cmp_timestamp(a, b) as i32)),
        ("timestamp_cmp_date", f!(|a: i64, b: i32| cmp_timestamp(b, a).reverse() as i32)),
        ("date_eq_timestamptz", eq),
        ("date_ne_timestamptz", ne),
        ("date_lt_timestamptz", lt),
        ("date_le_timestamptz", le),
        ("date_gt_timestamptz", gt),
        ("date_ge_timestamptz", ge),
        ("date_cmp_timestamptz", cmp),
        ("timestamptz_eq_date", eq_back),
        ("timestamptz_ne_date", ne_back),
        ("timestamptz_lt_date", lt_back),
        ("timestamptz_le_date", le_back),
        ("timestamptz_gt_date", gt_back),
        ("timestamptz_ge_date", ge_back),
        ("timestamptz_cmp_date", cmp_back),
    ]);
}
