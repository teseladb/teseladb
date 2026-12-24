//! Translated from utils/adt/timestamp.c of the reference (see NOTICE): `interval` (029 FR-006).

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, Severity, SqlError, SqlResult, states};

use crate::datetime::parts::{Asked, Part, type_name};
use crate::datetime::{
    self, DAY, HOUR, Interval, IntervalStyle, MINUTE, Parts, SECOND, SECS_PER_DAY, Special, Tm,
    Unit, decode_interval, encode_interval, field, range, settings,
};
use crate::float;
use crate::hash::{fold_i64, hash_u32, hash_u32_extended};
use crate::support::{
    Ret, agg_state, agg_state_opt, bad_frame_size, bad_parameter, combine_states, compare,
    division_by_zero, f, get, get_opt, ok, soft, soft_with, with,
};
use crate::timestamp::{MAX_PRECISION, round_micros};
use crate::varchar::integer_modifiers;
use crate::wire::Message;

const DAYS_PER_MONTH: i32 = 30;
/// The precision of a modifier that does not say it.
const ANY_PRECISION: i32 = 0xffff;
const DAY_TO_SECOND: u32 = field::DAY | HOUR_TO_SECOND;
const HOUR_TO_SECOND: u32 = field::HOUR | range::MINUTE_TO_SECOND;

/// The parts that a modifier can keep and their names.
const RANGES: [(u32, &str); 14] = [
    (field::YEAR, " year"),
    (field::MONTH, " month"),
    (field::DAY, " day"),
    (field::HOUR, " hour"),
    (field::MINUTE, " minute"),
    (field::SECOND, " second"),
    (range::YEAR_TO_MONTH, " year to month"),
    (range::DAY_TO_HOUR, " day to hour"),
    (range::DAY_TO_MINUTE, " day to minute"),
    (DAY_TO_SECOND, " day to second"),
    (range::HOUR_TO_MINUTE, " hour to minute"),
    (HOUR_TO_SECOND, " hour to second"),
    (range::MINUTE_TO_SECOND, " minute to second"),
    (range::ALL, ""),
];

/// `interval out of range`.
#[cold]
pub fn out_of_range() -> SqlError {
    datetime::out_of_range("interval out of range")
}

/// The interval of some parts that could not fit, or that together are one of the infinite ones.
fn checked(time: Option<i64>, days: Option<i32>, months: Option<i32>) -> SqlResult<Interval> {
    let span = match (time, days, months) {
        (Some(time), Some(days), Some(months)) => Interval { time, days, months },
        _ => return Err(out_of_range()),
    };
    if span.is_finite() { Ok(span) } else { Err(out_of_range()) }
}

impl Interval {
    /// Its microseconds, with months of thirty days, which is how intervals are compared.
    pub fn span(self) -> i128 {
        let days = i64::from(self.months) * 30 + i64::from(self.days);
        i128::from(self.time) + i128::from(days) * i128::from(DAY)
    }

    /// The opposite one.
    pub fn negated(self) -> SqlResult<Interval> {
        match self {
            Interval::EARLY => Ok(Interval::LATE),
            Interval::LATE => Ok(Interval::EARLY),
            _ => {
                checked(self.time.checked_neg(), self.days.checked_neg(), self.months.checked_neg())
            }
        }
    }

    fn cmp(self, other: Interval) -> Ordering {
        self.span().cmp(&other.span())
    }

    /// The hash is of the low bits.
    fn hashed(self) -> u32 {
        fold_i64(self.span() as i64)
    }
}

/// The parts and the precision of a modifier.
fn typmod_parts(typmod: i32) -> (u32, i32) {
    (typmod as u32 >> 16 & range::ALL, typmod & ANY_PRECISION)
}

fn typmod_in(s: &Session, array: &Datum) -> SqlResult<i32> {
    let bad = || bad_parameter("invalid INTERVAL type modifier");
    let modifiers = integer_modifiers(array)?;
    let parts = *modifiers.first().ok_or_else(bad)?;
    if !RANGES.iter().any(|r| r.0 as i32 == parts) {
        return Err(bad());
    }
    let precision = match modifiers[..] {
        [_] if parts == range::ALL as i32 => return Ok(-1),
        [_] => ANY_PRECISION,
        [_, precision] => precision,
        _ => return Err(bad()),
    };
    if precision < 0 {
        return Err(bad_parameter(format!("INTERVAL({precision}) precision must not be negative")));
    }
    let is_long = modifiers.len() == 2 && precision > MAX_PRECISION;
    if is_long {
        let message =
            format!("INTERVAL({precision}) precision reduced to maximum allowed, {MAX_PRECISION}");
        let code = states::INVALID_PARAMETER_VALUE;
        s.notice(SqlError::message(Severity::Warning, code, message));
    }
    Ok(parts << 16 | if is_long { MAX_PRECISION } else { precision })
}

fn typmod_out(typmod: i32) -> SqlResult<String> {
    if typmod < 0 {
        return Ok(String::new());
    }
    let (parts, precision) = typmod_parts(typmod);
    let known = RANGES.iter().find(|r| r.0 == parts);
    let (_, name) = known
        .ok_or_else(|| SqlError::internal(format!("invalid INTERVAL typmod: 0x{typmod:x}")))?;
    Ok(if precision == ANY_PRECISION { (*name).into() } else { format!("{name}({precision})") })
}

/// An interval with the parts and the decimals of the modifier of its type.
pub fn apply_typmod(span: Interval, typmod: i32) -> SqlResult<Interval> {
    if !span.is_finite() || typmod < 0 {
        return Ok(span);
    }
    let mut span = span;
    let (parts, precision) = typmod_parts(typmod);
    match parts {
        field::YEAR => {
            span = Interval { time: 0, days: 0, months: span.months / 12 * 12 };
        }
        field::MONTH | range::YEAR_TO_MONTH => (span.days, span.time) = (0, 0),
        field::DAY => span.time = 0,
        field::HOUR | range::DAY_TO_HOUR => span.time -= span.time % HOUR,
        field::MINUTE | range::DAY_TO_MINUTE | range::HOUR_TO_MINUTE => {
            span.time -= span.time % MINUTE;
        }
        _ if RANGES.iter().any(|r| r.0 == parts) => {}
        _ => return Err(SqlError::internal(format!("unrecognized interval typmod: {typmod}"))),
    }
    if precision == ANY_PRECISION {
        return Ok(span);
    }
    if precision > MAX_PRECISION {
        return Err(bad_parameter(format!(
            "interval({precision}) precision must be between 0 and {MAX_PRECISION}"
        )));
    }
    let half = 10i64.pow((MAX_PRECISION - precision) as u32) / 2;
    if span.time.checked_abs().and_then(|t| t.checked_add(half)).is_none() {
        return Err(out_of_range());
    }
    Ok(Interval { time: round_micros(span.time, precision), ..span })
}

/// An interval from its text.
pub fn parse(s: &mut Session, text: &str, typmod: i32) -> SqlResult<Interval> {
    let parts = if typmod >= 0 { typmod_parts(typmod).0 } else { range::ALL };
    let span = decode_interval(s, text, parts).map_err(|fault| fault.error(text, "interval"))?;
    apply_typmod(span.ok_or_else(out_of_range)?, typmod)
}

/// The text of an interval in some style.
pub fn to_text_as(span: Interval, style: IntervalStyle) -> String {
    match span {
        Interval::EARLY => "-infinity".into(),
        Interval::LATE => "infinity".into(),
        _ => encode_interval(span, style),
    }
}

/// The text of an interval.
pub fn to_text(s: &mut Session, span: Interval) -> SqlResult<String> {
    Ok(to_text_as(span, settings(s)?.interval_style))
}

fn receive(m: &mut Message<'_>) -> SqlResult<Interval> {
    Ok(Interval { time: m.i64()?, days: m.i32()?, months: m.i32()? })
}

fn make(c: &FnCall<'_>) -> SqlResult<Interval> {
    let part = |n| get::<i32>(c.args, n);
    let seconds: f64 = get(c.args, 6)?;
    if !seconds.is_finite() {
        return Err(out_of_range());
    }
    let months = part(0)?.checked_mul(12).and_then(|m| Some(m.checked_add(part(1).ok()?)));
    let days = part(2)?.checked_mul(7).and_then(|d| Some(d.checked_add(part(3).ok()?)));
    let (months, days) = (months.flatten(), days.flatten());
    if months.is_none() || days.is_none() {
        return Err(out_of_range());
    }
    let time = i64::from(part(4)?) * HOUR + i64::from(part(5)?) * MINUTE;
    let micros = float::mul(seconds, SECOND as f64)?.round_ties_even();
    checked(to_i64(micros).and_then(|m| time.checked_add(m)), days, months)
}

/// A number that fits in eight bytes, without its decimals.
fn to_i64(value: f64) -> Option<i64> {
    let limit = -(i64::MIN as f64);
    (value >= -limit && value < limit).then_some(value as i64)
}

/// The same in four bytes.
fn to_i32(value: f64) -> Option<i32> {
    let limit = -f64::from(i32::MIN);
    (value >= -limit && value < limit).then_some(value as i32)
}

/// Moves the whole days of the hours to the days.
pub fn justify_hours(span: Interval) -> SqlResult<Interval> {
    if !span.is_finite() {
        return Ok(span);
    }
    let days = i64::from(span.days) + span.time / DAY;
    let mut days = i32::try_from(days).map_err(|_| out_of_range())?;
    let mut time = span.time % DAY;
    balance(&mut days, &mut time, DAY);
    Ok(Interval { time, days, ..span })
}

/// Gives the smaller part the sign of the larger one.
fn balance<T>(large: &mut i32, small: &mut T, size: T)
where
    T: Copy + Default + PartialOrd + std::ops::AddAssign + std::ops::SubAssign,
{
    if *large > 0 && *small < T::default() {
        *small += size;
        *large -= 1;
    } else if *large < 0 && *small > T::default() {
        *small -= size;
        *large += 1;
    }
}

/// Moves the whole months of the days, of thirty days, to the months.
fn months_of_days(span: Interval) -> SqlResult<Interval> {
    let months = span.months.checked_add(span.days / DAYS_PER_MONTH).ok_or_else(out_of_range)?;
    Ok(Interval { days: span.days % DAYS_PER_MONTH, months, ..span })
}

fn justify_days(span: Interval) -> SqlResult<Interval> {
    if !span.is_finite() {
        return Ok(span);
    }
    let mut span = months_of_days(span)?;
    balance(&mut span.months, &mut span.days, DAYS_PER_MONTH);
    Ok(span)
}

fn justify(span: Interval) -> SqlResult<Interval> {
    if !span.is_finite() {
        return Ok(span);
    }
    let mut span = span;
    // This way the days do not overflow.
    if (span.days > 0 && span.time > 0) || (span.days < 0 && span.time < 0) {
        span = months_of_days(span)?;
    }
    span.days += (span.time / DAY) as i32;
    span.time %= DAY;
    span = months_of_days(span)?;
    let is_before = span.days < 0 || (span.days == 0 && span.time < 0);
    let is_after = span.days > 0 || (span.days == 0 && span.time > 0);
    if span.months > 0 && is_before {
        (span.days, span.months) = (span.days + DAYS_PER_MONTH, span.months - 1);
    } else if span.months < 0 && is_after {
        (span.days, span.months) = (span.days - DAYS_PER_MONTH, span.months + 1);
    }
    balance(&mut span.days, &mut span.time, DAY);
    Ok(span)
}

fn add_finite(a: Interval, b: Interval) -> SqlResult<Interval> {
    let (time, days) = (a.time.checked_add(b.time), a.days.checked_add(b.days));
    checked(time, days, a.months.checked_add(b.months))
}

fn sub_finite(a: Interval, b: Interval) -> SqlResult<Interval> {
    let (time, days) = (a.time.checked_sub(b.time), a.days.checked_sub(b.days));
    checked(time, days, a.months.checked_sub(b.months))
}

/// Adds two intervals.
pub fn add(a: Interval, b: Interval) -> SqlResult<Interval> {
    match (a.is_finite(), b.is_finite()) {
        (true, true) => add_finite(a, b),
        (false, false) if a != b => Err(out_of_range()),
        (false, _) => Ok(a),
        (true, false) => Ok(b),
    }
}

/// Takes an interval out of another one.
pub fn sub(a: Interval, b: Interval) -> SqlResult<Interval> {
    match (a.is_finite(), b.is_finite()) {
        (true, true) => sub_finite(a, b),
        (false, false) if a == b => Err(out_of_range()),
        (false, _) => Ok(a),
        (true, false) => b.negated(),
    }
}

/// An infinite interval with the sign of a factor.
fn signed(span: Interval, factor: f64) -> SqlResult<Interval> {
    if factor < 0.0 { span.negated() } else { Ok(span) }
}

/// Multiplies or divides each part, and moves the fractions of the months and of the days to the parts below.
fn scale(span: Interval, by: impl Fn(f64) -> f64) -> SqlResult<Interval> {
    let round = |value: f64| (value * 1_000_000.0).round_ties_even() / 1_000_000.0;
    let day = SECS_PER_DAY as f64;
    let (all_months, all_days) = (by(span.months.into()), by(span.days.into()));
    let months = to_i32(all_months).ok_or_else(out_of_range)?;
    let mut days = to_i32(all_days).ok_or_else(out_of_range)?;
    let more_days = round((all_months - f64::from(months)) * f64::from(DAYS_PER_MONTH));
    let seconds = all_days - f64::from(days) + more_days - f64::from(more_days as i32);
    let mut seconds = round(seconds * day);
    if seconds.abs() >= day {
        let whole = (seconds / day) as i32;
        days = days.checked_add(whole).ok_or_else(out_of_range)?;
        seconds -= f64::from(whole) * day;
    }
    let days = days.checked_add(more_days as i32);
    let time = (by(span.time as f64) + seconds * SECOND as f64).round_ties_even();
    checked(to_i64(time), days, Some(months))
}

fn mul(span: Interval, factor: f64) -> SqlResult<Interval> {
    if factor.is_nan() {
        return Err(out_of_range());
    }
    if !span.is_finite() {
        return if factor == 0.0 { Err(out_of_range()) } else { signed(span, factor) };
    }
    if factor.is_infinite() {
        return match span.span().signum() {
            0 => Err(out_of_range()),
            sign => signed(Interval::LATE, factor * sign as f64),
        };
    }
    scale(span, |part| part * factor)
}

/// Divides an interval by a number.
pub fn div(span: Interval, factor: f64) -> SqlResult<Interval> {
    if factor == 0.0 {
        return Err(division_by_zero());
    }
    if factor.is_nan() || (!span.is_finite() && factor.is_infinite()) {
        return Err(out_of_range());
    }
    if span.is_finite() { scale(span, |part| part / factor) } else { signed(span, factor) }
}

/// What the averages and the sums keep.
#[derive(Clone, Copy, Debug, Default)]
struct State {
    count: i64,
    sum: Interval,
    late: i64,
    early: i64,
}

impl State {
    fn add(&mut self, value: Interval, sign: i64) -> SqlResult<()> {
        match value {
            Interval::EARLY => self.early += sign,
            Interval::LATE => self.late += sign,
            _ => {
                self.count += sign;
                self.sum = if sign > 0 {
                    add_finite(self.sum, value)?
                } else if self.count > 0 {
                    sub_finite(self.sum, value)?
                } else {
                    Interval::default()
                };
            }
        }
        Ok(())
    }

    fn total(&self) -> i64 {
        self.count + self.late + self.early
    }

    /// The sum, if any value is infinite.
    fn infinite(&self) -> SqlResult<Option<Interval>> {
        match (self.late > 0, self.early > 0) {
            (true, true) => Err(out_of_range()),
            (true, false) => Ok(Some(Interval::LATE)),
            (false, true) => Ok(Some(Interval::EARLY)),
            (false, false) => Ok(None),
        }
    }

    fn to_bytes(self) -> Vec<u8> {
        let sum = self.sum;
        [
            &self.count.to_be_bytes()[..],
            &sum.time.to_be_bytes()[..],
            &sum.days.to_be_bytes()[..],
            &sum.months.to_be_bytes()[..],
            &self.late.to_be_bytes()[..],
            &self.early.to_be_bytes()[..],
        ]
        .concat()
    }
}

fn accumulate(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let value: Option<Interval> = get_opt(c.args, 1)?;
    let state = agg_state(c, State::default)?;
    if let Some(value) = value {
        state.add(value, 1)?;
    }
    Ok(None)
}

fn discard(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let value: Option<Interval> = get_opt(c.args, 1)?;
    let state: &mut State = agg_state_opt(c)?
        .ok_or_else(|| SqlError::internal("interval_avg_accum_inv called with NULL state"))?;
    if let Some(value) = value {
        state.add(value, -1)?;
    }
    Ok(None)
}

fn combine(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let mut result = Ok(());
    combine_states(c, |all: &mut State, other: &State| {
        (all.count, all.late) = (all.count + other.count, all.late + other.late);
        all.early += other.early;
        if other.count > 0 {
            match add_finite(all.sum, other.sum) {
                Ok(sum) => all.sum = sum,
                Err(error) => result = Err(error),
            }
        }
    })?;
    result.map(|()| None)
}

fn serialize(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let state: &mut State = agg_state_opt(c)?
        .ok_or_else(|| SqlError::internal("interval_avg_serialize called with NULL state"))?;
    ok(state.to_bytes())
}

fn deserialize(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let state = Message::whole(get(c.args, 0)?, |m| {
        let (count, sum) = (m.i64()?, receive(m)?);
        Ok(State { count, sum, late: m.i64()?, early: m.i64()? })
    })?;
    crate::support::agg(c)?.internal = Some(Box::new(state));
    Ok(None)
}

fn finish(c: &mut FnCall<'_>, result: fn(&State) -> SqlResult<Interval>) -> Ret {
    match agg_state_opt::<State>(c)? {
        Some(state) if state.total() != 0 => match state.infinite()? {
            Some(value) => ok(value),
            None => ok(result(state)?),
        },
        _ => Ok(None),
    }
}

/// The parts of an interval as the ones of an hour, whose hours do not matter.
fn time_parts(parts: &Parts) -> Tm {
    let (minute, second, micros) = (parts.minutes, parts.seconds, parts.micros);
    Tm { minute, second, micros, ..Tm::default() }
}

fn extract(c: &FnCall<'_>, is_exact: bool) -> Ret {
    let (name, span): (&str, Interval) = (get(c.args, 0)?, get(c.args, 1)?);
    let (asked, part) = Asked::new(name, type_name::INTERVAL, is_exact)?;
    let epoch = Part::Word(Special::Epoch);
    if !span.is_finite() {
        return match part {
            Part::Unit(
                Unit::Hour
                | Unit::Day
                | Unit::Year
                | Unit::Decade
                | Unit::Century
                | Unit::Millennium,
            ) => asked.infinite(span == Interval::EARLY).map(Some),
            Part::Unit(
                Unit::Microsecond
                | Unit::Millisecond
                | Unit::Second
                | Unit::Minute
                | Unit::Week
                | Unit::Month
                | Unit::Quarter,
            ) => Ok(None),
            _ if part == epoch => asked.infinite(span == Interval::EARLY).map(Some),
            _ => Err(asked.unsupported()),
        };
    }
    let unit = match part {
        Part::Unit(unit) => unit,
        _ if part == epoch => return ok(seconds_of(&asked, span)),
        Part::Word(_) => return Err(asked.unknown()),
    };
    let parts = Parts::of(span);
    let whole = |value: i32| asked.whole(value.into());
    ok(match unit {
        Unit::Hour => asked.whole(parts.hours),
        Unit::Day => asked.whole(parts.days),
        Unit::Week => asked.whole(parts.days / 7),
        Unit::Month => whole(parts.months),
        Unit::Quarter if span.months >= 0 => whole(parts.months / 3 + 1),
        Unit::Quarter => whole(-(span.months.wrapping_neg() % 12 / 3 + 1)),
        Unit::Year => whole(parts.years),
        Unit::Decade => whole(parts.years / 10),
        Unit::Century => whole(parts.years / 100),
        Unit::Millennium => whole(parts.years / 1000),
        _ => asked.of_time(unit, &time_parts(&parts)).ok_or_else(|| asked.unsupported())?,
    })
}

/// All the seconds of an interval, with years of 365.25 days.
fn seconds_of(asked: &Asked, span: Interval) -> Datum {
    let (years, months) = (span.months / 12, span.months % 12);
    let quarters = 1461 * i64::from(years) + 120 * i64::from(months) + 4 * i64::from(span.days);
    let seconds = quarters * (SECS_PER_DAY / 4);
    let exact = i128::from(seconds) * 1_000_000 + i128::from(span.time);
    let day = SECS_PER_DAY as f64;
    let mut near = span.time as f64 / 1_000_000.0;
    near += 365.25 * day * f64::from(years);
    near += 30.0 * day * f64::from(months);
    near += day * f64::from(span.days);
    asked.decimal(exact, 6, near)
}

fn truncate(name: &str, span: Interval) -> SqlResult<Interval> {
    let (asked, unit) = Asked::to_truncate(name, type_name::INTERVAL)?;
    let months = |size: i32| Interval { time: 0, days: 0, months: span.months / size * size };
    let time = |size: i64| Interval { time: span.time / size * size, ..span };
    let result = match unit {
        Unit::Millennium => months(12_000),
        Unit::Century => months(1200),
        Unit::Decade => months(120),
        Unit::Year => months(12),
        Unit::Quarter => months(3),
        Unit::Month => months(1),
        Unit::Day => Interval { time: 0, ..span },
        Unit::Hour => time(HOUR),
        Unit::Minute => time(MINUTE),
        Unit::Second => time(SECOND),
        Unit::Millisecond => time(1000),
        Unit::Microsecond => span,
        Unit::Week => {
            return Err(asked.unsupported().detail("Months usually have fractional weeks."));
        }
        _ => return Err(asked.unsupported()),
    };
    Ok(if span.is_finite() { result } else { span })
}

/// Whether a value is in the frame of a window that ends at a distance from its base.
fn in_range(
    value: Interval,
    base: Interval,
    offset: Interval,
    (is_sub, less): (bool, bool),
) -> SqlResult<bool> {
    if offset.span() < 0 {
        return Err(bad_frame_size());
    }
    let first = if is_sub { Interval::LATE } else { Interval::EARLY };
    if offset == Interval::LATE && base == first {
        return Ok(true);
    }
    let end = if is_sub { sub(base, offset)? } else { add(base, offset)? };
    Ok(if less { value.cmp(end).is_le() } else { value.cmp(end).is_ge() })
}

/// Registers the functions.
pub(crate) fn register(table: &mut FnTable) {
    table.add(&compare!(
        Interval,
        Interval::cmp,
        ["interval_eq", "interval_ne", "interval_lt", "interval_le", "interval_gt", "interval_ge"]
    ));
    table.add(&[
        (
            "interval_in",
            soft_with!(|s, text: &str, _type: u32, typmod: i32| parse(s, text, typmod)),
        ),
        ("interval_out", with!(|s, span: Interval| to_text(s, span)?)),
        (
            "interval_recv",
            f!(|bytes: &[u8], _type: u32, typmod: i32| {
                apply_typmod(Message::whole(bytes, receive)?, typmod)?
            }),
        ),
        (
            "interval_send",
            f!(|span: Interval| {
                let (days, months) = (span.days.to_be_bytes(), span.months.to_be_bytes());
                [&span.time.to_be_bytes()[..], &days[..], &months[..]].concat()
            }),
        ),
        ("intervaltypmodin", with!(|s, array: &Datum| typmod_in(s, array)?)),
        ("intervaltypmodout", f!(|typmod: i32| typmod_out(typmod)?)),
        ("interval_scale", soft!(|span: Interval, typmod: i32| apply_typmod(span, typmod))),
        ("make_interval", |_, c| ok(make(c)?)),
        ("interval_finite", f!(|span: Interval| span.is_finite())),
        ("interval_cmp", f!(|a: Interval, b: Interval| a.cmp(b) as i32)),
        ("interval_hash", f!(|span: Interval| hash_u32(span.hashed()) as i32)),
        (
            "interval_hash_extended",
            f!(|span: Interval, seed: u64| hash_u32_extended(span.hashed(), seed) as i64),
        ),
        ("interval_smaller", f!(|a: Interval, b: Interval| if a.cmp(b).is_lt() { a } else { b })),
        ("interval_larger", f!(|a: Interval, b: Interval| if a.cmp(b).is_gt() { a } else { b })),
        ("interval_um", f!(|span: Interval| span.negated()?)),
        ("interval_pl", f!(|a: Interval, b: Interval| add(a, b)?)),
        ("interval_mi", f!(|a: Interval, b: Interval| sub(a, b)?)),
        ("interval_mul", f!(|span: Interval, factor: f64| mul(span, factor)?)),
        ("mul_d_interval", f!(|factor: f64, span: Interval| mul(span, factor)?)),
        ("interval_div", f!(|span: Interval, factor: f64| div(span, factor)?)),
        ("interval_justify_interval", f!(|span: Interval| justify(span)?)),
        ("interval_justify_hours", f!(|span: Interval| justify_hours(span)?)),
        ("interval_justify_days", f!(|span: Interval| justify_days(span)?)),
        ("interval_trunc", f!(|unit: &str, span: Interval| truncate(unit, span)?)),
        ("interval_part", |_, c| extract(c, false)),
        ("extract_interval", |_, c| extract(c, true)),
        (
            "in_range_interval_interval",
            f!(|value: Interval, base: Interval, offset: Interval, sub: bool, less: bool| {
                in_range(value, base, offset, (sub, less))?
            }),
        ),
        ("interval_avg_accum", accumulate),
        ("interval_avg_accum_inv", discard),
        ("interval_avg_combine", combine),
        ("interval_avg_serialize", serialize),
        ("interval_avg_deserialize", deserialize),
        ("interval_avg", |_, c| finish(c, |state| div(state.sum, state.count as f64))),
        ("interval_sum", |_, c| finish(c, |state| Ok(state.sum))),
    ]);
}
