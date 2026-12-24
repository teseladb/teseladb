//! Translated from utils/adt/date.c of the reference (see NOTICE): `time` and `time with time zone` (029 FR-006).

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use crate::datetime::parts::{Asked, Part, type_name};
use crate::datetime::{
    self, DAY, Interval, MAX_DATE_LENGTH, SECOND, Special, Tm, ZoneName, abbreviation_offset_at,
    decode_time, decode_zone_name, encode_time, is_finite, out_of_range, settings, zone_offset,
};
use crate::float::text::short;
use crate::hash::{fold_i64, hash_u32, hash_u32_extended};
use crate::support::{
    Arg, Ret, bad_frame_size, compare, f, get, get_opt, give, ok, soft, soft_with, with,
};
use crate::timestamp::{
    MAX_PRECISION, interval_zone, is_bad_time, overlaps, round_micros, time_of, to_parts,
    typmod_in, typmod_out,
};
use crate::wire::Message;

/// The seconds from UTC that no zone reaches.
const MAX_ZONE: i32 = 16 * 3600;

/// An hour of a zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeTz {
    /// The microseconds since midnight.
    pub time: i64,
    /// The seconds west of UTC.
    pub west: i32,
}

impl TimeTz {
    /// The microseconds since midnight in UTC, which can be of the day before or of the one after.
    fn utc(self) -> i64 {
        self.time.wrapping_add(i64::from(self.west) * SECOND)
    }

    /// The same moment in another zone.
    fn at(self, west: i32) -> TimeTz {
        let time = self.time + i64::from(self.west - west) * SECOND;
        TimeTz { time: time.rem_euclid(DAY), west }
    }
}

impl PartialOrd for TimeTz {
    fn partial_cmp(&self, other: &TimeTz) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimeTz {
    fn cmp(&self, other: &TimeTz) -> Ordering {
        self.utc().cmp(&other.utc()).then(self.west.cmp(&other.west))
    }
}

impl Arg<'_> for TimeTz {
    fn read(value: &Datum) -> SqlResult<Self> {
        let bad = || SqlError::new(states::DATA_CORRUPTED, "an hour does not have its size");
        let bytes: &[u8; 12] = value.as_bytes()?.try_into().map_err(|_| bad())?;
        let [a, b, c, d, e, f, g, h, i, j, k, l] = *bytes;
        Ok(TimeTz {
            time: i64::from_le_bytes([a, b, c, d, e, f, g, h]),
            west: i32::from_le_bytes([i, j, k, l]),
        })
    }
}

impl From<TimeTz> for Datum {
    fn from(value: TimeTz) -> Datum {
        let mut bytes = [0; 12];
        bytes[..8].copy_from_slice(&value.time.to_le_bytes());
        bytes[8..].copy_from_slice(&value.west.to_le_bytes());
        Datum::bytes(bytes)
    }
}

/// An hour with the decimals of the modifier of its type.
pub fn apply_typmod(time: i64, typmod: i32) -> i64 {
    if (0..=MAX_PRECISION).contains(&typmod) { round_micros(time, typmod) } else { time }
}

/// An hour from its text, in the zone of the text or of the session.
pub fn parse(s: &mut Session, text: &str, typmod: i32, has_zone: bool) -> SqlResult<TimeTz> {
    let type_name = if has_zone { "time with time zone" } else { "time" };
    let decoded =
        decode_time(s, text, MAX_DATE_LENGTH + 1).map_err(|e| e.error(text, type_name))?;
    Ok(TimeTz { time: apply_typmod(decoded.tm.time(), typmod), west: decoded.west })
}

/// The text of an hour, with the seconds west of UTC of its zone if it has one.
pub fn to_text(s: &mut Session, time: i64, west: Option<i32>) -> SqlResult<String> {
    let mut tm = Tm::default();
    tm.set_time(time);
    Ok(encode_time(&tm, west, settings(s)?.style))
}

/// The value of `CURRENT_TIME`, and without its zone of `LOCALTIME`, with the decimals of a modifier.
pub fn current(s: &mut Session, typmod: i32) -> SqlResult<TimeTz> {
    let now = datetime::now(s)?;
    Ok(TimeTz { time: apply_typmod(now.time(), typmod), west: -now.east })
}

fn receive(m: &mut Message<'_>, typmod: i32) -> SqlResult<i64> {
    let time = m.i64()?;
    if !(0..=DAY).contains(&time) {
        return Err(out_of_range("time out of range"));
    }
    Ok(apply_typmod(time, typmod))
}

fn receive_zoned(m: &mut Message<'_>, typmod: i32) -> SqlResult<TimeTz> {
    let (time, west) = (receive(m, typmod)?, m.i32()?);
    if west <= -MAX_ZONE || west >= MAX_ZONE {
        return Err(SqlError::new(
            states::INVALID_TIME_ZONE_DISPLACEMENT_VALUE,
            "time zone displacement out of range",
        ));
    }
    Ok(TimeTz { time, west })
}

/// Adds an interval to an hour, whose days do not count.
fn add(time: i64, span: Interval) -> SqlResult<i64> {
    if !span.is_finite() {
        return Err(out_of_range("cannot add infinite interval to time"));
    }
    Ok(time.wrapping_add(span.time).rem_euclid(DAY))
}

fn sub(time: i64, span: Interval) -> SqlResult<i64> {
    if !span.is_finite() {
        return Err(out_of_range("cannot subtract infinite interval from time"));
    }
    Ok(time.wrapping_sub(span.time).rem_euclid(DAY))
}

/// Whether a value is in the frame of a window that ends at a distance from its base. An end that does not fit is after
/// all hours.
fn in_range(
    offset: Interval,
    base: i64,
    (sub, less): (bool, bool),
    cmp: impl FnOnce(i64) -> Ordering,
) -> SqlResult<bool> {
    if offset.time < 0 {
        return Err(bad_frame_size());
    }
    let end = if sub { base.checked_sub(offset.time) } else { base.checked_add(offset.time) };
    Ok(end.map_or(less, |end| if less { cmp(end).is_le() } else { cmp(end).is_ge() }))
}

fn extract(c: &FnCall<'_>, value: TimeTz, has_zone: bool, is_exact: bool) -> Ret {
    let type_name = if has_zone { type_name::TIME_ZONED } else { type_name::TIME };
    let (asked, part) = Asked::new(get(c.args, 0)?, type_name, is_exact)?;
    let unit = match part {
        Part::Unit(unit) => unit,
        Part::Word(Special::Epoch) => {
            let near = value.time as f64 / 1_000_000.0 + f64::from(value.west);
            return ok(asked.decimal(value.utc().into(), 6, near));
        }
        Part::Word(_) => return Err(asked.unknown()),
    };
    let mut tm = Tm::default();
    tm.set_time(value.time);
    let of_zone = || has_zone.then(|| asked.of_zone(unit, value.west)).flatten();
    ok(asked.of_time(unit, &tm).or_else(of_zone).ok_or_else(|| asked.unsupported())?)
}

fn extract_local(c: &FnCall<'_>, is_exact: bool) -> Ret {
    extract(c, TimeTz { time: get(c.args, 1)?, west: 0 }, false, is_exact)
}

/// The same moment in a zone, as it is now.
fn at_zone(s: &mut Session, zone: &str, value: TimeTz) -> SqlResult<TimeTz> {
    let now = s.env().transaction_start();
    let west = match decode_zone_name(s, zone)? {
        ZoneName::Fixed(east) => -east,
        ZoneName::Dynamic(of) => abbreviation_offset_at(now, zone, &of)?.0,
        ZoneName::Zone(of) => -to_parts(now, Some(&of))?.east,
    };
    Ok(value.at(west))
}

/// The hour of a timestamp. The infinite ones have none.
fn of_timestamp(
    c: &mut FnCall<'_>,
    value: i64,
    zone: Option<&std::rc::Rc<datetime::Tz>>,
    keeps_zone: bool,
) -> Ret {
    if !is_finite(value) {
        return Ok(None);
    }
    let result = to_parts(value, zone).map(|tm| match keeps_zone {
        true => TimeTz { time: tm.time(), west: -tm.east }.into(),
        false => Datum::from(tm.time()),
    });
    give(c, result)
}

fn make(hour: i32, minute: i32, second: f64) -> SqlResult<i64> {
    if is_bad_time(hour, minute, second) {
        let time = format!("{hour}:{minute:02}:{}", short(second));
        let message = format!("time field value out of range: {time}");
        return Err(SqlError::new(states::DATETIME_FIELD_OVERFLOW, message));
    }
    Ok(time_of(hour, minute, second))
}

/// Registers the functions.
pub(crate) fn register(table: &mut FnTable) {
    register_local(table);
    register_zoned(table);
    table.add(&compare!(
        i64,
        |a: i64, b: i64| a.cmp(&b),
        ["time_eq", "time_ne", "time_lt", "time_le", "time_gt", "time_ge"]
    ));
    table.add(&compare!(
        TimeTz,
        |a: TimeTz, b: TimeTz| a.cmp(&b),
        ["timetz_eq", "timetz_ne", "timetz_lt", "timetz_le", "timetz_gt", "timetz_ge"]
    ));
}

fn register_local(table: &mut FnTable) {
    table.add(&[
        (
            "time_in",
            soft_with!(|s, text: &str, _type: u32, typmod: i32| {
                parse(s, text, typmod, false).map(|t| t.time)
            }),
        ),
        ("time_out", with!(|s, time: i64| to_text(s, time, None)?)),
        (
            "time_recv",
            f!(|bytes: &[u8], _type: u32, typmod: i32| {
                Message::whole(bytes, |m| receive(m, typmod))?
            }),
        ),
        ("time_send", f!(|time: i64| time.to_be_bytes().to_vec())),
        ("timetypmodin", with!(|s, array: &Datum| typmod_in(s, array, "TIME", false)?)),
        ("timetypmodout", f!(|typmod: i32| typmod_out(typmod, false))),
        ("make_time", f!(|hour: i32, minute: i32, second: f64| make(hour, minute, second)?)),
        ("time_scale", f!(|time: i64, typmod: i32| apply_typmod(time, typmod))),
        ("time_cmp", f!(|a: i64, b: i64| a.cmp(&b) as i32)),
        ("time_larger", f!(|a: i64, b: i64| a.max(b))),
        ("time_smaller", f!(|a: i64, b: i64| a.min(b))),
        ("time_hash", f!(|time: i64| hash_u32(fold_i64(time)) as i32)),
        (
            "time_hash_extended",
            f!(|time: i64, seed: u64| hash_u32_extended(fold_i64(time), seed) as i64),
        ),
        ("overlaps_time", |_, c| {
            let end = |n| get_opt::<i64>(c.args, n);
            Ok(overlaps([end(0)?, end(1)?, end(2)?, end(3)?], |a, b| a.cmp(&b)).map(Datum::from))
        }),
        ("timestamp_time", |_, c| of_timestamp(c, get(c.args, 0)?, None, false)),
        ("timestamptz_time", |s, c| {
            let zone = settings(s)?.zone.clone();
            of_timestamp(c, get(c.args, 0)?, Some(&zone), false)
        }),
        ("time_interval", f!(|time: i64| Interval { time, days: 0, months: 0 })),
        (
            "interval_time",
            soft!(|span: Interval| if span.is_finite() {
                Ok(span.time.rem_euclid(DAY))
            } else {
                Err(out_of_range("cannot convert infinite interval to time"))
            }),
        ),
        ("time_mi_time", f!(|a: i64, b: i64| Interval { time: a - b, days: 0, months: 0 })),
        ("time_pl_interval", f!(|time: i64, span: Interval| add(time, span)?)),
        ("time_mi_interval", f!(|time: i64, span: Interval| sub(time, span)?)),
        (
            "in_range_time_interval",
            f!(|value: i64, base: i64, offset: Interval, sub: bool, less: bool| {
                in_range(offset, base, (sub, less), |end| value.cmp(&end))?
            }),
        ),
        ("time_part", |_, c| extract_local(c, false)),
        ("extract_time", |_, c| extract_local(c, true)),
    ]);
}

fn register_zoned(table: &mut FnTable) {
    table.add(&[
        (
            "timetz_in",
            soft_with!(|s, text: &str, _type: u32, typmod: i32| parse(s, text, typmod, true)),
        ),
        ("timetz_out", with!(|s, value: TimeTz| to_text(s, value.time, Some(value.west))?)),
        (
            "timetz_recv",
            f!(|bytes: &[u8], _type: u32, typmod: i32| {
                Message::whole(bytes, |m| receive_zoned(m, typmod))?
            }),
        ),
        (
            "timetz_send",
            f!(|value: TimeTz| {
                [&value.time.to_be_bytes()[..], &value.west.to_be_bytes()[..]].concat()
            }),
        ),
        ("timetztypmodin", with!(|s, array: &Datum| typmod_in(s, array, "TIME", true)?)),
        ("timetztypmodout", f!(|typmod: i32| typmod_out(typmod, true))),
        (
            "timetz_scale",
            f!(|v: TimeTz, typmod: i32| TimeTz { time: apply_typmod(v.time, typmod), ..v }),
        ),
        ("timetz_cmp", f!(|a: TimeTz, b: TimeTz| a.cmp(&b) as i32)),
        ("timetz_larger", f!(|a: TimeTz, b: TimeTz| a.max(b))),
        ("timetz_smaller", f!(|a: TimeTz, b: TimeTz| a.min(b))),
        (
            "timetz_hash",
            f!(|v: TimeTz| (hash_u32(fold_i64(v.time)) ^ hash_u32(v.west as u32)) as i32),
        ),
        (
            "timetz_hash_extended",
            f!(|v: TimeTz, seed: u64| {
                let time = hash_u32_extended(fold_i64(v.time), seed);
                (time ^ hash_u32_extended(v.west as u32, seed)) as i64
            }),
        ),
        ("overlaps_timetz", |_, c| {
            let end = |n| get_opt::<TimeTz>(c.args, n);
            Ok(overlaps([end(0)?, end(1)?, end(2)?, end(3)?], |a, b| a.cmp(&b)).map(Datum::from))
        }),
        ("timetz_time", f!(|value: TimeTz| value.time)),
        (
            "time_timetz",
            with!(|s, time: i64| {
                let (mut tm, settings) = (datetime::now(s)?, settings(s)?);
                tm.set_time(time);
                TimeTz { time, west: zone_offset(&mut tm, &settings.zone) }
            }),
        ),
        ("timestamptz_timetz", |s, c| {
            let zone = settings(s)?.zone.clone();
            of_timestamp(c, get(c.args, 0)?, Some(&zone), true)
        }),
        (
            "timetz_pl_interval",
            f!(|v: TimeTz, span: Interval| TimeTz { time: add(v.time, span)?, ..v }),
        ),
        (
            "timetz_mi_interval",
            f!(|v: TimeTz, span: Interval| TimeTz { time: sub(v.time, span)?, ..v }),
        ),
        (
            "in_range_timetz_interval",
            f!(|value: TimeTz, base: TimeTz, offset: Interval, sub: bool, less: bool| {
                let west = base.west;
                in_range(offset, base.time, (sub, less), |time| value.cmp(&TimeTz { time, west }))?
            }),
        ),
        ("timetz_part", |_, c| extract(c, get(c.args, 1)?, true, false)),
        ("extract_timetz", |_, c| extract(c, get(c.args, 1)?, true, true)),
        ("timetz_zone", with!(|s, zone: &str, value: TimeTz| at_zone(s, zone, value)?)),
        (
            "timetz_izone",
            with!(|s, zone: Interval, value: TimeTz| value.at(-interval_zone(s, zone)?)),
        ),
        (
            "timetz_at_local",
            with!(|s, value: TimeTz| {
                let settings = settings(s)?;
                at_zone(s, settings.zone.name(), value)?
            }),
        ),
    ]);
}
