//! Translated from utils/adt/datetime.c of the reference (see NOTICE): the calendar, the time zones and the text of dates,
//! times and intervals (029 FR-006).

mod abbreviations;
mod decode;
mod encode;
mod fields;
mod interval;
pub(crate) mod parts;
mod tokens;
mod zone;
mod zone_names;
mod zone_rows;

use std::rc::Rc;

use teseladb_rel_core::{Datum, FnTable, HashMap, Session, SqlError, SqlResult, states};

use crate::support::Arg;

pub use abbreviations::Abbreviations;
pub use decode::{Decoded, Kind, decode_date_time, decode_time, validate_date};
pub(crate) use encode::{DAYS, MONTHS, Parts};
pub use encode::{encode_date, encode_date_time, encode_interval, encode_time};
pub use fields::{Fault, MAX_DATE_LENGTH, MAX_FIELDS, field, whole_number};
pub use interval::{decode_interval, range};
pub use tokens::{Special, Token, Unit, interval_token, unit_token};
pub use zone::{Tz, abbreviation_offset, abbreviation_offset_at, zone_offset};
pub use zone_names::{
    ZoneName, decode_abbreviation_prefix, decode_zone_name, displacement, zone_of_name,
};

pub(crate) const DAY: i64 = 86_400_000_000;
pub(crate) const HOUR: i64 = 3_600_000_000;
pub(crate) const MINUTE: i64 = 60_000_000;
pub(crate) const SECOND: i64 = 1_000_000;
pub(crate) const SECS_PER_DAY: i64 = 86_400;
/// The Julian day of 1970-01-01.
pub(crate) const UNIX_EPOCH: i32 = 2_440_588;
/// The Julian day of 2000-01-01, from which dates count.
pub(crate) const EPOCH: i32 = 2_451_545;
const MIN_TIMESTAMP: i64 = -211_813_488_000_000_000;
/// The microsecond after the last timestamp.
pub const END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;
/// The Julian day of 294277-01-01, where timestamps end.
pub(crate) const TIMESTAMP_END: i32 = 109_203_528;
const DATE_END: i32 = 2_147_483_494;

/// Whether a date has a Julian day.
pub fn is_julian(year: i32, month: i32, _day: i32) -> bool {
    (year > -4713 || (year == -4713 && month >= 11))
        && (year < 5_874_898 || (year == 5_874_898 && month < 6))
}

/// Whether a timestamp is in the range of its type.
pub fn is_timestamp(value: i64) -> bool {
    (MIN_TIMESTAMP..END_TIMESTAMP).contains(&value)
}

/// Whether a timestamp that is out of its range is before it.
pub(crate) fn is_before_all(value: i64) -> bool {
    value < MIN_TIMESTAMP
}

/// Whether a date is in the range of its type.
pub fn is_date(value: i32) -> bool {
    (-EPOCH..DATE_END - EPOCH).contains(&value)
}

/// Whether a timestamp is not one of the infinite ones.
pub fn is_finite(value: i64) -> bool {
    value != i64::MIN && value != i64::MAX
}

/// The Julian day of a date.
pub fn julian_day(year: i32, month: i32, day: i32) -> i32 {
    let (year, month) = if month > 2 {
        (year.wrapping_add(4800), month + 1)
    } else {
        (year.wrapping_add(4799), month + 13)
    };
    let century = year / 100;
    let days = year.wrapping_mul(365).wrapping_sub(32_167);
    let days = days.wrapping_add(year / 4 - century + century / 4);
    days.wrapping_add(7834 * month / 256).wrapping_add(day)
}

/// The year, month and day of a Julian day.
pub fn date_of(julian_day: i32) -> (i32, i32, i32) {
    let mut julian = (julian_day as u32).wrapping_add(32_044);
    let mut quad = julian / 146_097;
    let extra = (julian - quad * 146_097) * 4 + 3;
    julian = julian.wrapping_add(60 + quad * 3 + extra / 146_097);
    quad = julian / 1461;
    julian -= quad * 1461;
    let mut year = (julian * 4 / 1461) as i32;
    julian = if year != 0 { (julian + 305) % 365 } else { (julian + 306) % 366 } + 123;
    year += (quad * 4) as i32;
    quad = julian * 2141 / 65_536;
    ((year - 4800), ((quad + 10) % 12 + 1) as i32, (julian - 7834 * quad / 256) as i32)
}

/// The day of the week of a Julian day, from 0 for Sunday.
pub fn weekday(julian_day: i32) -> i32 {
    julian_day.wrapping_add(1).rem_euclid(7)
}

fn is_leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// How many days a month has.
pub fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The Julian day where the first week of the year of ISO 8601 starts.
fn first_week(year: i32) -> i32 {
    let fourth = julian_day(year, 1, 4);
    fourth.wrapping_sub(weekday(fourth.wrapping_sub(1)))
}

/// The Julian day where a week of ISO 8601 starts.
pub fn week_day(year: i32, week: i32) -> i32 {
    week.wrapping_sub(1).wrapping_mul(7).wrapping_add(first_week(year))
}

/// The year and the week of ISO 8601 of a date.
pub fn iso_week(year: i32, month: i32, day: i32) -> (i32, i32) {
    let at = julian_day(year, month, day);
    let mut year = year;
    let mut start = first_week(year);
    if at < start {
        year -= 1;
        start = first_week(year);
    }
    let week = at.wrapping_sub(start) / 7 + 1;
    let next = first_week(year + 1);
    if week >= 52 && at >= next { (year + 1, at.wrapping_sub(next) / 7 + 1) } else { (year, week) }
}

/// A date and an hour, in parts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tm {
    /// The year; 0 is the one before the first.
    pub year: i32,
    /// From 1 to 12.
    pub month: i32,
    /// The day of the month.
    pub day: i32,
    /// The hour.
    pub hour: i32,
    /// The minute.
    pub minute: i32,
    /// The second.
    pub second: i32,
    /// The microseconds.
    pub micros: i32,
    /// The day of the week, from 0 for Sunday.
    pub weekday: i32,
    /// The day of the year, from 1.
    pub year_day: i32,
    /// Whether it is daylight saving time, where the zone says it.
    pub is_dst: Option<bool>,
    /// The seconds east of UTC.
    pub east: i32,
    /// The abbreviation of the zone.
    pub zone: Option<Rc<str>>,
}

impl Tm {
    /// The microseconds since midnight.
    pub fn time(&self) -> i64 {
        i64::from(self.hour) * HOUR
            + i64::from(self.minute) * MINUTE
            + i64::from(self.second) * SECOND
            + i64::from(self.micros)
    }

    /// Puts the hour of some microseconds since midnight.
    pub fn set_time(&mut self, micros: i64) {
        self.hour = (micros / HOUR) as i32;
        self.minute = (micros % HOUR / MINUTE) as i32;
        self.second = (micros % MINUTE / SECOND) as i32;
        self.micros = (micros % SECOND) as i32;
    }

    /// Puts the date of a Julian day.
    pub fn set_date(&mut self, julian_day: i32) {
        (self.year, self.month, self.day) = date_of(julian_day);
    }

    /// The Julian day of the date.
    pub fn julian_day(&self) -> i32 {
        julian_day(self.year, self.month, self.day)
    }

    /// The timestamp of the parts, with the seconds west of UTC of a zone if it has one, or `None` out of the range.
    pub fn timestamp(&self, west: Option<i32>) -> Option<i64> {
        if !is_julian(self.year, self.month, self.day) {
            return None;
        }
        let date = i64::from(self.julian_day() - EPOCH).checked_mul(DAY)?;
        let value = date.checked_add(self.time())?;
        let value = value.wrapping_add(i64::from(west.unwrap_or(0)) * SECOND);
        is_timestamp(value).then_some(value)
    }

    /// The parts of a timestamp without a zone.
    pub fn of(timestamp: i64) -> Option<Tm> {
        let date = i32::try_from(timestamp.div_euclid(DAY) + i64::from(EPOCH)).ok()?;
        if date < 0 {
            return None;
        }
        let mut tm = Tm::default();
        tm.set_date(date);
        tm.set_time(timestamp.rem_euclid(DAY));
        Some(tm)
    }

    /// The parts of a timestamp in a zone.
    pub fn at(timestamp: i64, zone: &Tz) -> Option<Tm> {
        let mut tm = Tm::of(timestamp)?;
        let kind = zone.at(unix_time(timestamp))?;
        let local = timestamp.div_euclid(SECOND) + i64::from(kind.east);
        let date = local.div_euclid(SECS_PER_DAY) + i64::from(EPOCH);
        let micros = tm.micros;
        tm.set_date(i32::try_from(date).ok()?);
        tm.set_time(local.rem_euclid(SECS_PER_DAY) * SECOND);
        tm.micros = micros;
        (tm.is_dst, tm.east, tm.zone) = (Some(kind.is_dst), kind.east, Some(kind.name.clone()));
        Some(tm)
    }
}

/// The seconds from 1970 of a timestamp.
pub(crate) fn unix_time(timestamp: i64) -> i64 {
    timestamp.div_euclid(SECOND) + i64::from(EPOCH - UNIX_EPOCH) * SECS_PER_DAY
}

#[cold]
pub(crate) fn out_of_range(what: &'static str) -> SqlError {
    SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, what)
}

#[cold]
pub(crate) fn timestamp_out_of_range() -> SqlError {
    out_of_range("timestamp out of range")
}

/// An interval of time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interval {
    /// The microseconds.
    pub time: i64,
    /// The days.
    pub days: i32,
    /// The months.
    pub months: i32,
}

impl Interval {
    /// The one before all.
    pub const EARLY: Interval = Interval { time: i64::MIN, days: i32::MIN, months: i32::MIN };
    /// The one after all.
    pub const LATE: Interval = Interval { time: i64::MAX, days: i32::MAX, months: i32::MAX };

    /// Whether it is not one of the infinite ones.
    pub fn is_finite(self) -> bool {
        self != Interval::EARLY && self != Interval::LATE
    }
}

impl Arg<'_> for Interval {
    fn read(value: &Datum) -> SqlResult<Self> {
        let bad = || SqlError::new(states::DATA_CORRUPTED, "an interval does not have its size");
        let bytes: &[u8; 16] = value.as_bytes()?.try_into().map_err(|_| bad())?;
        let [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p] = *bytes;
        Ok(Interval {
            time: i64::from_le_bytes([a, b, c, d, e, f, g, h]),
            days: i32::from_le_bytes([i, j, k, l]),
            months: i32::from_le_bytes([m, n, o, p]),
        })
    }
}

impl From<Interval> for Datum {
    fn from(value: Interval) -> Datum {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&value.time.to_le_bytes());
        bytes[8..12].copy_from_slice(&value.days.to_le_bytes());
        bytes[12..].copy_from_slice(&value.months.to_le_bytes());
        Datum::bytes(bytes)
    }
}

/// How dates are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateStyle {
    /// `2001-02-03 04:05:06`.
    Iso,
    /// `02/03/2001 04:05:06`.
    Sql,
    /// `03.02.2001 04:05:06`.
    German,
    /// `Sat Feb 03 04:05:06 2001`.
    Traditional,
    /// `2001-02-03T04:05:06`, of XML and JSON.
    Xsd,
}

/// The order of the numbers of a date that does not say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateOrder {
    /// The year first.
    Ymd,
    /// The day first.
    Dmy,
    /// The month first.
    Mdy,
}

/// How intervals are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntervalStyle {
    /// `1 year 2 mons 03:04:05`.
    Short,
    /// `@ 1 year 2 mons 3 hours 4 mins 5 secs`.
    Verbose,
    /// `+1-2 +0 +3:04:05`.
    Standard,
    /// `P1Y2MT3H4M5S`.
    Iso,
}

/// The variables of a session that dates and times look at.
#[derive(Debug)]
pub struct Settings {
    /// The zone of the session.
    pub zone: Rc<Tz>,
    /// The abbreviations of zones it knows.
    pub abbreviations: Rc<Abbreviations>,
    /// How dates are written.
    pub style: DateStyle,
    /// The order of the numbers of a date.
    pub order: DateOrder,
    /// How intervals are written.
    pub interval_style: IntervalStyle,
}

#[derive(Default)]
struct Cache {
    version: u64,
    settings: Option<Rc<Settings>>,
    zones: HashMap<String, Rc<Tz>>,
}

/// The variables of the session, which are read again when one changes.
pub fn settings(s: &mut Session) -> SqlResult<Rc<Settings>> {
    let version = s.guc.version();
    let cache = s.slot::<Cache>();
    if let Some(settings) = cache.settings.as_ref().filter(|_| cache.version == version) {
        return Ok(settings.clone());
    }
    let new = Rc::new(read_settings(s)?);
    let cache = s.slot::<Cache>();
    (cache.version, cache.settings) = (version, Some(new.clone()));
    Ok(new)
}

fn read_settings(s: &mut Session) -> SqlResult<Settings> {
    let bad = |name: &str, value: &str| {
        let message = format!("invalid value for parameter \"{name}\": \"{value}\"");
        SqlError::new(states::INVALID_PARAMETER_VALUE, message)
    };
    let text = |s: &Session, name, default: &str| s.guc.get(name).unwrap_or(default).to_owned();
    let zone = text(s, "timezone", "GMT");
    let zone = named_zone(s, &zone).ok_or_else(|| bad("TimeZone", &zone))?;
    let set = text(s, "timezone_abbreviations", "Default");
    let set = Abbreviations::named(&set).ok_or_else(|| bad("timezone_abbreviations", &set))?;
    let dates = text(s, "datestyle", "ISO, MDY").to_ascii_lowercase();
    let (mut style, mut order) = (DateStyle::Iso, DateOrder::Mdy);
    for word in dates.split(',').map(str::trim) {
        match word {
            "iso" => style = DateStyle::Iso,
            "sql" => style = DateStyle::Sql,
            "german" => style = DateStyle::German,
            "ymd" => order = DateOrder::Ymd,
            "dmy" => order = DateOrder::Dmy,
            "mdy" => order = DateOrder::Mdy,
            _ => style = DateStyle::Traditional,
        }
    }
    let interval_style = match text(s, "intervalstyle", "").to_ascii_lowercase().as_str() {
        "sql_standard" => IntervalStyle::Standard,
        "iso_8601" => IntervalStyle::Iso,
        name if name.ends_with("_verbose") => IntervalStyle::Verbose,
        _ => IntervalStyle::Short,
    };
    Ok(Settings { zone, abbreviations: Rc::new(set), style, order, interval_style })
}

/// The zone with a name, whatever its case, or with a rule like the ones of `TZ`.
pub fn named_zone(s: &mut Session, name: &str) -> Option<Rc<Tz>> {
    let key = name.to_ascii_uppercase();
    if let Some(zone) = s.slot::<Cache>().zones.get(&key) {
        return Some(zone.clone());
    }
    let zone = Rc::new(Tz::named(&key)?);
    s.slot::<Cache>().zones.insert(key, zone.clone());
    Some(zone)
}

/// The zone at some seconds west of UTC all the time.
pub fn fixed_zone(s: &mut Session, west: i32) -> Option<Rc<Tz>> {
    let seconds = west.unsigned_abs();
    let mut text = format!("{:02}", seconds / 3600);
    if !seconds.is_multiple_of(3600) {
        text += &format!(":{:02}", seconds % 3600 / 60);
        if !seconds.is_multiple_of(60) {
            text += &format!(":{:02}", seconds % 60);
        }
    }
    let (sign, other) = if west > 0 { ('-', '+') } else { ('+', '-') };
    named_zone(s, &format!("<{sign}{text}>{other}{text}"))
}

/// When the transaction started, in parts, in the zone of the session.
pub fn now(s: &mut Session) -> SqlResult<Tm> {
    let settings = settings(s)?;
    let start = s.env().transaction_start();
    Tm::at(start, &settings.zone).ok_or_else(timestamp_out_of_range)
}

/// Registers the functions that list the time zones.
pub fn register(table: &mut FnTable) {
    zone_rows::register(table);
}
