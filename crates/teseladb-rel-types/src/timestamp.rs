//! Translated from utils/adt/timestamp.c of the reference (see NOTICE): `timestamp` and `timestamp with time zone`
//! (029 FR-006).

use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, Severity, SqlError, SqlResult, states};

mod functions;

pub(crate) use functions::register;

use crate::datetime::parts::{self, Asked, Part, type_name};
use crate::datetime::{
    self, DAY, DateStyle, EPOCH, HOUR, Interval, Kind, MAX_DATE_LENGTH, MAX_FIELDS, MINUTE, SECOND,
    Special, TIMESTAMP_END, Tm, Tz, UNIX_EPOCH, Unit, ZoneName, abbreviation_offset,
    abbreviation_offset_at, decode_date_time, decode_zone_name, encode_date_time, field, is_finite,
    is_julian, is_timestamp, out_of_range, settings, timestamp_out_of_range, validate_date,
    zone_of_name, zone_offset,
};
use crate::float::text::short;
use crate::interval;
use crate::support::{
    Ret, bad_frame_size, bad_parameter, compare, f, get, get_opt, ok, soft, soft_with, with,
};
use crate::varchar::integer_modifiers;
use crate::wire::Message;

/// The most decimals of a second.
pub(crate) const MAX_PRECISION: i32 = 6;
/// 1970-01-01.
const UNIX_START: i64 = (UNIX_EPOCH - EPOCH) as i64 * DAY;

/// Why a value has no timestamp of its own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Edge {
    /// It is infinite, and so is its timestamp.
    Same(i64),
    /// It is beyond this extreme.
    Beyond(i64),
}

pub(crate) fn or_edge(value: Result<i64, Edge>) -> Result<i64, i64> {
    match value {
        Ok(value) | Err(Edge::Same(value)) => Ok(value),
        Err(Edge::Beyond(extreme)) => Err(extreme),
    }
}

/// Compares a value of another type with a timestamp. What is beyond an extreme is after or before all the others.
pub(crate) fn cmp_edge(value: Result<i64, i64>, other: i64) -> Ordering {
    match value {
        Ok(value) => value.cmp(&other),
        Err(i64::MAX) => {
            if other == i64::MAX {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        Err(_) => {
            if other == i64::MIN {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
    }
}

/// The type of a timestamp, with or without a zone, in the errors and in the modifiers.
fn name_of(has_zone: bool) -> &'static str {
    if has_zone { type_name::TIMESTAMP_ZONED } else { type_name::TIMESTAMP }
}

/// The modifier of a type of hours: how many decimals its seconds have.
pub(crate) fn typmod_in(
    s: &Session,
    array: &Datum,
    type_name: &str,
    has_zone: bool,
) -> SqlResult<i32> {
    let precision = match integer_modifiers(array)?[..] {
        [precision] => precision,
        _ => return Err(bad_parameter("invalid type modifier")),
    };
    check_precision(s, precision, type_name, has_zone)
}

/// The decimals that a type can have, with a warning if they are too many.
pub fn check_precision(s: &Session, precision: i32, name: &str, has_zone: bool) -> SqlResult<i32> {
    let zone = if has_zone { " WITH TIME ZONE" } else { "" };
    if precision < 0 {
        return Err(bad_parameter(format!(
            "{name}({precision}){zone} precision must not be negative"
        )));
    }
    if precision > MAX_PRECISION {
        let message = format!(
            "{name}({precision}){zone} precision reduced to maximum allowed, {MAX_PRECISION}"
        );
        let code = states::INVALID_PARAMETER_VALUE;
        s.notice(SqlError::message(Severity::Warning, code, message));
    }
    Ok(precision.min(MAX_PRECISION))
}

/// The text of the modifier of a type of hours.
pub(crate) fn typmod_out(typmod: i32, has_zone: bool) -> String {
    let zone = if has_zone { " with time zone" } else { " without time zone" };
    if typmod >= 0 { format!("({typmod}){zone}") } else { zone.into() }
}

/// Rounds microseconds to some decimals of a second, half away from zero.
pub(crate) fn round_micros(value: i64, precision: i32) -> i64 {
    let unit = 10i64.pow((MAX_PRECISION - precision) as u32);
    let half = if precision == MAX_PRECISION { 0 } else { unit / 2 };
    (value.abs() + half) / unit * unit * value.signum()
}

/// A timestamp with the decimals of the modifier of its type.
pub fn apply_typmod(value: i64, typmod: i32) -> SqlResult<i64> {
    if !is_finite(value) || typmod == -1 || typmod == MAX_PRECISION {
        return Ok(value);
    }
    if !(0..=MAX_PRECISION).contains(&typmod) {
        return Err(bad_parameter(format!(
            "timestamp({typmod}) precision must be between 0 and {MAX_PRECISION}"
        )));
    }
    Ok(round_micros(value, typmod))
}

/// A timestamp from its text.
pub fn parse(s: &mut Session, text: &str, typmod: i32, has_zone: bool) -> SqlResult<i64> {
    let type_name = if has_zone { "timestamp with time zone" } else { "timestamp" };
    let decoded = decode_date_time(s, text, MAX_DATE_LENGTH + MAX_FIELDS)
        .map_err(|fault| fault.error(text, type_name))?;
    let value = match decoded.kind {
        Kind::Late => i64::MAX,
        Kind::Early => i64::MIN,
        Kind::Epoch => UNIX_START,
        Kind::Date => decoded.tm.timestamp(has_zone.then_some(decoded.west)).ok_or_else(|| {
            let message = format!("timestamp out of range: \"{text}\"");
            SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, message)
        })?,
    };
    apply_typmod(value, typmod)
}

/// The text of a timestamp in some style.
pub fn to_text_as(
    s: &mut Session,
    value: i64,
    has_zone: bool,
    style: DateStyle,
) -> SqlResult<String> {
    let settings = settings(s)?;
    Ok(match value {
        i64::MIN => "-infinity".into(),
        i64::MAX => "infinity".into(),
        _ => encode_date_time(
            &to_parts(value, has_zone.then_some(&settings.zone))?,
            &settings,
            style,
        ),
    })
}

/// The text of a timestamp.
pub fn to_text(s: &mut Session, value: i64, has_zone: bool) -> SqlResult<String> {
    let style = settings(s)?.style;
    to_text_as(s, value, has_zone, style)
}

/// The parts of a timestamp, in a zone if it has one.
pub fn to_parts(value: i64, zone: Option<&Rc<Tz>>) -> SqlResult<Tm> {
    let tm = match zone {
        Some(zone) => Tm::at(value, zone),
        None => Tm::of(value),
    };
    tm.ok_or_else(timestamp_out_of_range)
}

/// The timestamp of its parts, in a zone if it has one.
pub fn from_parts(tm: &mut Tm, zone: Option<&Rc<Tz>>) -> SqlResult<i64> {
    let west = zone.map(|zone| zone_offset(tm, zone));
    tm.timestamp(west).ok_or_else(timestamp_out_of_range)
}

fn checked(value: Option<i64>) -> SqlResult<i64> {
    value.filter(|v| is_timestamp(*v)).ok_or_else(timestamp_out_of_range)
}

fn receive(bytes: &[u8], typmod: i32, zone: Option<&Rc<Tz>>) -> SqlResult<i64> {
    let value = Message::whole(bytes, Message::i64)?;
    if is_finite(value) {
        to_parts(value, zone)?;
        checked(Some(value))?;
    }
    apply_typmod(value, typmod)
}

/// The timestamp with a zone of a local time of the session, or the extreme that it is beyond.
pub fn to_zoned(s: &mut Session, value: i64) -> SqlResult<Result<i64, i64>> {
    if !is_finite(value) {
        return Ok(Ok(value));
    }
    let settings = settings(s)?;
    let zoned = Tm::of(value)
        .map(|mut tm| value.wrapping_add(i64::from(zone_offset(&mut tm, &settings.zone)) * SECOND));
    let extreme = if value < 0 { i64::MIN } else { i64::MAX };
    Ok(zoned.filter(|v| is_timestamp(*v)).ok_or(extreme))
}

/// The local time of the session of a timestamp with a zone, or the extreme that it is beyond.
pub fn to_local(s: &mut Session, value: i64) -> SqlResult<Result<i64, i64>> {
    if !is_finite(value) {
        return Ok(Ok(value));
    }
    let settings = settings(s)?;
    let local = Tm::at(value, &settings.zone).and_then(|tm| tm.timestamp(None));
    Ok(local.ok_or(if value < 0 { i64::MIN } else { i64::MAX }))
}

fn zoned(s: &mut Session, value: i64) -> SqlResult<i64> {
    to_zoned(s, value)?.map_err(|_| timestamp_out_of_range())
}

fn local(s: &mut Session, value: i64) -> SqlResult<i64> {
    to_local(s, value)?.map_err(|_| timestamp_out_of_range())
}

/// The value of `CURRENT_TIMESTAMP` or, without a zone, of `LOCALTIMESTAMP`, with the decimals of a modifier.
pub fn current(s: &mut Session, typmod: i32, has_zone: bool) -> SqlResult<i64> {
    let start = s.env().transaction_start();
    let value = if has_zone { start } else { local(s, start)? };
    if typmod >= 0 { apply_typmod(value, typmod) } else { Ok(value) }
}

/// Adds an interval to a timestamp. Its months and days are the ones of the calendar of a zone if it has one.
pub fn add_interval(value: i64, span: Interval, zone: Option<&Rc<Tz>>) -> SqlResult<i64> {
    if !span.is_finite() {
        let (extreme, opposite) =
            if span == Interval::EARLY { (i64::MIN, i64::MAX) } else { (i64::MAX, i64::MIN) };
        return if value == opposite { Err(timestamp_out_of_range()) } else { Ok(extreme) };
    }
    if !is_finite(value) {
        return Ok(value);
    }
    let mut value = value;
    if span.months != 0 {
        let mut tm = to_parts(value, zone)?;
        parts::add_months(&mut tm, span.months).ok_or_else(timestamp_out_of_range)?;
        value = from_parts(&mut tm, zone)?;
    }
    if span.days != 0 {
        let mut tm = to_parts(value, zone)?;
        // The first day in a zone can be the one before in UTC.
        let least = if zone.is_some() { -1 } else { 0 };
        let day = tm.julian_day().checked_add(span.days).filter(|day| *day >= least);
        tm.set_date(day.ok_or_else(timestamp_out_of_range)?);
        value = from_parts(&mut tm, zone)?;
    }
    checked(value.checked_add(span.time))
}

fn sub_interval(value: i64, span: Interval, zone: Option<&Rc<Tz>>) -> SqlResult<i64> {
    add_interval(value, span.negated()?, zone)
}

/// The interval between two values that can be infinite, or what `finite` gives for two that are not.
fn between(a: i64, b: i64, finite: impl FnOnce() -> SqlResult<Interval>) -> SqlResult<Interval> {
    if is_finite(a) && is_finite(b) {
        return finite();
    }
    if a == b {
        return Err(interval::out_of_range());
    }
    Ok(if a == i64::MIN || b == i64::MAX { Interval::EARLY } else { Interval::LATE })
}

/// The days and the hours between two timestamps.
pub fn subtract(a: i64, b: i64) -> SqlResult<Interval> {
    between(a, b, || {
        let time = a.checked_sub(b).ok_or_else(interval::out_of_range)?;
        interval::justify_hours(Interval { time, days: 0, months: 0 })
    })
}

/// The years, months, days and hours between two timestamps.
fn age(a: i64, b: i64, zone: Option<&Rc<Tz>>) -> SqlResult<Interval> {
    between(a, b, || {
        let (one, two) = (to_parts(a, zone)?, to_parts(b, zone)?);
        let is_negative = a < b;
        let (late, early) = if is_negative { (&two, &one) } else { (&one, &two) };
        let mut time = late.time() - early.time();
        let mut days = late.day - early.day;
        let mut months = (late.year - early.year) * 12 + late.month - early.month;
        // The hour of the zone can make the later one the earlier one.
        let borrowed = -time.div_euclid(DAY).min(0);
        time += borrowed * DAY;
        days -= borrowed as i32;
        while days < 0 {
            days += datetime::days_in_month(early.year, early.month);
            months -= 1;
        }
        let years = months.div_euclid(12);
        let sign = if is_negative { -1 } else { 1 };
        let months = (years * 12 + months.rem_euclid(12)) * sign;
        Ok(Interval { time: time * i64::from(sign), days: days * sign, months })
    })
}

/// The start of the period with a length that a value is in, from an origin.
fn bin(stride: Interval, value: i64, origin: i64) -> SqlResult<i64> {
    if !is_finite(value) {
        return Ok(value);
    }
    if !is_finite(origin) {
        return Err(out_of_range("origin out of range"));
    }
    if !stride.is_finite() {
        return Err(out_of_range("timestamps cannot be binned into infinite intervals"));
    }
    if stride.months != 0 {
        return Err(SqlError::new(
            states::FEATURE_NOT_SUPPORTED,
            "timestamps cannot be binned into intervals containing months or years",
        ));
    }
    let days = i64::from(stride.days).checked_mul(DAY);
    let length =
        days.and_then(|d| d.checked_add(stride.time)).ok_or_else(interval::out_of_range)?;
    if length <= 0 {
        return Err(out_of_range("stride must be greater than zero"));
    }
    let distance = value.checked_sub(origin).ok_or_else(interval::out_of_range)?;
    let rest = distance % length;
    let start = origin + (distance - rest);
    if rest < 0 { checked(start.checked_sub(length)) } else { Ok(start) }
}

fn truncate(name: &str, value: i64, zone: Option<&Rc<Tz>>) -> SqlResult<i64> {
    let (asked, unit) = Asked::to_truncate(name, name_of(zone.is_some()))?;
    if !parts::can_truncate(unit) {
        // A value that has no parts fails before.
        if is_finite(value) {
            to_parts(value, zone)?;
        }
        return Err(asked.unsupported());
    }
    if !is_finite(value) {
        return Ok(value);
    }
    let mut tm = to_parts(value, zone)?;
    let west = zone.map(|_| -tm.east);
    if parts::truncate(unit, &mut tm) {
        return from_parts(&mut tm, zone);
    }
    tm.timestamp(west).ok_or_else(timestamp_out_of_range)
}

fn infinite_part(asked: &Asked, part: Part, value: i64) -> Ret {
    match part {
        Part::Unit(
            Unit::Year
            | Unit::Decade
            | Unit::Century
            | Unit::Millennium
            | Unit::Julian
            | Unit::IsoYear,
        )
        | Part::Word(Special::Epoch) => asked.infinite(value < 0).map(Some),
        Part::Unit(_) => Ok(None),
        Part::Word(_) => Err(asked.unsupported()),
    }
}

fn extract(c: &FnCall<'_>, zone: Option<&Rc<Tz>>, is_exact: bool) -> Ret {
    let (name, value): (&str, i64) = (get(c.args, 0)?, get(c.args, 1)?);
    let (asked, part) = Asked::new(name, name_of(zone.is_some()), is_exact)?;
    if !is_finite(value) {
        return infinite_part(&asked, part, value);
    }
    let unit = match part {
        Part::Unit(unit) => unit,
        Part::Word(Special::Epoch) => {
            let near = match value.checked_sub(UNIX_START) {
                Some(micros) if value < i64::MAX + UNIX_START => micros as f64,
                _ => value as f64 - UNIX_START as f64,
            };
            let exact = i128::from(value) - i128::from(UNIX_START);
            return ok(asked.decimal(exact, 6, near / 1_000_000.0));
        }
        Part::Word(_) => return Err(asked.unsupported()),
    };
    let tm = to_parts(value, zone)?;
    if unit == Unit::Julian {
        return asked.julian(&tm).map(Some);
    }
    let of_zone = || zone.and_then(|_| asked.of_zone(unit, -tm.east));
    let of_date = || parts::of_date(unit, &tm).map(|v| asked.whole(v));
    let value = asked.of_time(unit, &tm).or_else(of_date).or_else(of_zone);
    ok(value.ok_or_else(|| asked.unsupported())?)
}

/// The seconds west of UTC of a zone that a function gets as a text, at a local time.
fn west_of(s: &mut Session, tm: &mut Tm, zone: &str) -> SqlResult<i32> {
    if zone.starts_with(|c: char| c.is_ascii_digit()) {
        let message = format!("invalid input syntax for type numeric time zone: \"{zone}\"");
        return Err(bad_parameter(message)
            .hint("Numeric time zones must have \"-\" or \"+\" as first character."));
    }
    match datetime::displacement(zone) {
        Ok(west) => return Ok(west),
        Err(datetime::Fault::Displacement) => {
            return Err(bad_parameter(format!("numeric time zone \"{zone}\" out of range")));
        }
        Err(_) => {}
    }
    Ok(match decode_zone_name(s, zone)? {
        ZoneName::Fixed(east) => -east,
        ZoneName::Dynamic(of) => abbreviation_offset(tm, zone, &of),
        ZoneName::Zone(of) => zone_offset(tm, &of),
    })
}

/// Whether an hour with decimals in its seconds is out of a day.
pub(crate) fn is_bad_time(hour: i32, minute: i32, second: f64) -> bool {
    let is_whole = (0..=24).contains(&hour) && (0..60).contains(&minute);
    let micros = (second * SECOND as f64).round_ties_even();
    let is_second = (0.0..=(60 * SECOND) as f64).contains(&micros);
    !is_whole || !is_second || time_of(hour, minute, second) > DAY
}

/// The microseconds of an hour.
pub(crate) fn time_of(hour: i32, minute: i32, second: f64) -> i64 {
    let micros = (second * SECOND as f64).round_ties_even() as i64;
    i64::from(hour) * HOUR + i64::from(minute) * MINUTE + micros
}

/// The arguments of the functions that make a timestamp.
fn make(c: &FnCall<'_>) -> SqlResult<i64> {
    let part = |n| get::<i32>(c.args, n);
    let (year, month, day, hour, minute) = (part(0)?, part(1)?, part(2)?, part(3)?, part(4)?);
    let second: f64 = get(c.args, 5)?;
    let date = format!("{year}-{month:02}-{day:02}");
    let time = || format!("{hour}:{minute:02}:{}", short(second));
    let bad_field = |what| SqlError::new(states::DATETIME_FIELD_OVERFLOW, what);
    let bad_value = |what| SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, what);
    let is_bc = year < 0;
    let mut tm = Tm { year: year.wrapping_abs(), month, day, ..Tm::default() };
    if validate_date(field::DATE, (false, false, is_bc), &mut tm).is_err() {
        return Err(bad_field(format!("date field value out of range: {date}")));
    }
    if !is_julian(tm.year, tm.month, tm.day) {
        return Err(bad_value(format!("date out of range: {date}")));
    }
    if is_bad_time(hour, minute, second) {
        return Err(bad_field(format!("time field value out of range: {}", time())));
    }
    let midnight = i64::from(tm.julian_day() - EPOCH).checked_mul(DAY);
    let value = midnight.and_then(|m| m.checked_add(time_of(hour, minute, second)));
    value
        .filter(|v| is_timestamp(*v))
        .ok_or_else(|| bad_value(format!("timestamp out of range: {date} {}", time())))
}

/// The timestamp of some seconds from 1970.
fn from_seconds(seconds: f64) -> SqlResult<i64> {
    if seconds.is_nan() {
        return Err(out_of_range("timestamp cannot be NaN"));
    }
    if seconds.is_infinite() {
        return Ok(if seconds < 0.0 { i64::MIN } else { i64::MAX });
    }
    let bad = || {
        let message =
            format!("timestamp out of range: \"{}\"", crate::float::percent_g(seconds, 6));
        SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, message)
    };
    let of_day = |day: i32| f64::from(day - UNIX_EPOCH) * 86_400.0;
    if seconds < of_day(0) || seconds >= of_day(TIMESTAMP_END) {
        return Err(bad());
    }
    let micros = (seconds - of_day(EPOCH)) * SECOND as f64;
    Some(micros.round_ties_even() as i64).filter(|v| is_timestamp(*v)).ok_or_else(bad)
}

/// The seconds east of UTC of an interval that is a zone.
pub(crate) fn interval_zone(s: &mut Session, zone: Interval) -> SqlResult<i32> {
    let what = if !zone.is_finite() {
        "must be finite"
    } else if zone.months != 0 || zone.days != 0 {
        "must not include months or days"
    } else {
        return Ok((zone.time / SECOND) as i32);
    };
    let text = interval::to_text(s, zone)?;
    Err(bad_parameter(format!("interval time zone \"{text}\" {what}")))
}

/// The timestamp with a zone of a local time of a zone.
fn at_zone(s: &mut Session, zone: &str, value: i64) -> SqlResult<i64> {
    if !is_finite(value) {
        return Ok(value);
    }
    let west = match decode_zone_name(s, zone)? {
        ZoneName::Fixed(east) => -east,
        ZoneName::Dynamic(of) => abbreviation_offset(&mut to_parts(value, None)?, zone, &of),
        ZoneName::Zone(of) => return from_parts(&mut to_parts(value, None)?, Some(&of)),
    };
    checked(value.checked_add(i64::from(west) * SECOND))
}

/// The local time of a zone of a timestamp with a zone.
fn in_zone(s: &mut Session, zone: &str, value: i64) -> SqlResult<i64> {
    if !is_finite(value) {
        return Ok(value);
    }
    let west = match decode_zone_name(s, zone)? {
        ZoneName::Fixed(east) => -east,
        ZoneName::Dynamic(of) => abbreviation_offset_at(value, zone, &of)?.0,
        ZoneName::Zone(of) => {
            return to_parts(value, Some(&of))?.timestamp(None).ok_or_else(timestamp_out_of_range);
        }
    };
    checked(value.checked_sub(i64::from(west) * SECOND))
}

/// The same with an interval as the zone. The sign says if the value is a local time.
fn at_interval(s: &mut Session, zone: Interval, value: i64, sign: i64) -> SqlResult<i64> {
    if !is_finite(value) {
        return Ok(value);
    }
    let east = i64::from(interval_zone(s, zone)?);
    checked(value.checked_sub(east * SECOND * sign))
}

/// Whether a value is in the frame of a window that ends at a distance from its base.
pub(crate) fn in_range(
    value: i64,
    base: i64,
    offset: Interval,
    (sub, less): (bool, bool),
    zone: Option<&Rc<Tz>>,
) -> SqlResult<bool> {
    if offset.span() < 0 {
        return Err(bad_frame_size());
    }
    if offset == Interval::LATE && base == if sub { i64::MAX } else { i64::MIN } {
        return Ok(true);
    }
    let end =
        if sub { sub_interval(base, offset, zone)? } else { add_interval(base, offset, zone)? };
    Ok(if less { value <= end } else { value >= end })
}

/// Whether two periods have a moment in common, or nothing if their nulls do not let know it. The ends of a period can be
/// in any order.
pub(crate) fn overlaps<T: Copy>(
    [start_a, end_a, start_b, end_b]: [Option<T>; 4],
    cmp: impl Fn(T, T) -> Ordering,
) -> Option<bool> {
    let ordered = |start: Option<T>, end: Option<T>| match (start, end) {
        (Some(start), Some(end)) if cmp(start, end).is_gt() => Some((end, Some(start))),
        (Some(start), end) => Some((start, end)),
        (None, end) => end.map(|end| (end, None)),
    };
    let (a, b) = (ordered(start_a, end_a)?, ordered(start_b, end_b)?);
    let (first, second) = match cmp(a.0, b.0) {
        Ordering::Equal => return a.1.and(b.1).map(|_| true),
        Ordering::Greater => (b, a),
        Ordering::Less => (a, b),
    };
    if cmp(second.0, first.1?).is_lt() {
        return Some(true);
    }
    second.1.map(|_| false)
}

/// The values of a series.
struct Series {
    current: i64,
    end: i64,
    step: Interval,
    zone: Option<Rc<Tz>>,
}

fn series(s: &mut Session, c: &mut FnCall<'_>, has_zone: bool) -> Ret {
    if c.state.extra.is_none() {
        let (current, end, step): (i64, i64, Interval) =
            (get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
        let zone = match get_opt::<&str>(c.args, 3)? {
            Some(name) => Some(zone_of_name(s, name)?),
            None if has_zone => Some(settings(s)?.zone.clone()),
            None => None,
        };
        if step.span() == 0 {
            return Err(bad_parameter("step size cannot equal zero"));
        }
        if !step.is_finite() {
            return Err(bad_parameter("step size cannot be infinite"));
        }
        c.state.extra = Some(Box::new(Series { current, end, step, zone }));
    }
    let series = c.state.extra.as_mut().and_then(|e| e.downcast_mut::<Series>());
    let series =
        series.ok_or_else(|| SqlError::internal("a call site was used for two functions"))?;
    let value = series.current;
    let is_in = if series.step.span() > 0 { value <= series.end } else { value >= series.end };
    if !is_in {
        (c.state.extra, c.state.set.done) = (None, true);
        return Ok(None);
    }
    series.current = add_interval(value, series.step, series.zone.as_ref())?;
    ok(value)
}

/// The hour of the clock in the traditional form, with its microseconds.
fn time_of_day(s: &mut Session) -> SqlResult<String> {
    let settings = settings(s)?;
    let tm = to_parts(s.env().now(), Some(&settings.zone))?;
    let day = &datetime::DAYS[datetime::weekday(tm.julian_day()) as usize][..3];
    let month = &datetime::MONTHS[(tm.month - 1) as usize][..3];
    let zone = tm.zone.as_deref().unwrap_or_default();
    Ok(format!(
        "{day} {month} {:02} {:02}:{:02}:{:02}.{:06} {} {zone}",
        tm.day, tm.hour, tm.minute, tm.second, tm.micros, tm.year
    ))
}

/// The zone of the session.
fn session_zone(s: &mut Session) -> SqlResult<Rc<Tz>> {
    Ok(settings(s)?.zone.clone())
}
