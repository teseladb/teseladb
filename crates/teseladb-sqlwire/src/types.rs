//! The types of the BI protocol (025 FR-041, FR-069, `contracts/bi-wire.md`, "Tipos"): the type each column type is
//! announced as, and the text and binary form of its values, in results and in parameters.

use crate::errors::{SqlError, sqlstate};

/// The microseconds between 1970-01-01 and 2000-01-01, the protocol's epoch.
const EPOCH_2000_MICROS: i64 = 946_684_800_000_000;
/// The days between the two epochs.
const EPOCH_2000_DAYS: i32 = 10_957;
const MICROS_PER_DAY: i64 = 86_400_000_000;
/// The sign words of the binary form of `numeric`.
const NUMERIC_POSITIVE: u16 = 0x0000;
const NUMERIC_NEGATIVE: u16 = 0x4000;
const NUMERIC_NAN: u16 = 0xC000;
/// The text format of a value and the binary one.
pub const FORMAT_TEXT: i16 = 0;
/// See [`FORMAT_TEXT`].
pub const FORMAT_BINARY: i16 = 1;
/// The version byte of the binary form of `jsonb`.
const JSONB_VERSION: u8 = 1;

/// The identifiers of the types the node announces and reads, shared with the catalogue tables the tools query.
pub use teseladb_names::sql_wire_types::oid;

/// The type of a column of a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnType {
    /// Boolean.
    Boolean,
    /// Int64.
    Int64,
    /// Float64.
    Float64,
    /// Decimal128 with its scale.
    Decimal {
        /// Digits after the point.
        scale: u8,
    },
    /// Utf8.
    Utf8,
    /// Timestamp, in UTC.
    Timestamp,
    /// Date.
    Date,
    /// FixedSizeBinary(12) of an ObjectId.
    ObjectId,
    /// Binary.
    Binary,
    /// Struct, sent as relaxed Extended JSON.
    Struct,
    /// Interval: months, days and a time; also a duration.
    Interval,
    /// Time of day, without a zone.
    Time,
    /// List of a type.
    List(Box<ColumnType>),
}

impl ColumnType {
    /// The type it is announced as.
    pub fn oid(&self) -> u32 {
        match self {
            ColumnType::Boolean => oid::BOOL,
            ColumnType::Int64 => oid::INT8,
            ColumnType::Float64 => oid::FLOAT8,
            ColumnType::Decimal { .. } => oid::NUMERIC,
            ColumnType::Utf8 | ColumnType::ObjectId => oid::TEXT,
            ColumnType::Timestamp => oid::TIMESTAMPTZ,
            ColumnType::Date => oid::DATE,
            ColumnType::Binary => oid::BYTEA,
            ColumnType::Struct => oid::JSONB,
            ColumnType::Interval => oid::INTERVAL,
            ColumnType::Time => oid::TIME,
            ColumnType::List(item) => match **item {
                ColumnType::Boolean => oid::BOOL_ARRAY,
                ColumnType::Int64 => oid::INT8_ARRAY,
                ColumnType::Float64 => oid::FLOAT8_ARRAY,
                ColumnType::Decimal { .. } => oid::NUMERIC_ARRAY,
                ColumnType::Utf8 | ColumnType::ObjectId => oid::TEXT_ARRAY,
                ColumnType::Timestamp => oid::TIMESTAMPTZ_ARRAY,
                ColumnType::Date => oid::DATE_ARRAY,
                ColumnType::Binary => oid::BYTEA_ARRAY,
                ColumnType::Interval => oid::INTERVAL_ARRAY,
                ColumnType::Time => oid::TIME_ARRAY,
                // A list of structs, or of lists, is a document: one jsonb.
                ColumnType::Struct | ColumnType::List(_) => oid::JSONB,
            },
        }
    }

    /// The size of the type in bytes, -1 when it varies.
    pub fn size(&self) -> i16 {
        match self {
            ColumnType::Boolean => 1,
            ColumnType::Date => 4,
            ColumnType::Int64 | ColumnType::Float64 | ColumnType::Timestamp | ColumnType::Time => 8,
            ColumnType::Interval => 16,
            _ => -1,
        }
    }

    /// Whether the values of a list of this type travel as one jsonb.
    fn list_is_json(&self) -> bool {
        matches!(self, ColumnType::List(item) if matches!(**item, ColumnType::Struct | ColumnType::List(_)))
    }
}

/// A value of a result or of a parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// NULL.
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int64(i64),
    /// A float.
    Float64(f64),
    /// A decimal: its digits as an integer and how many of them are after the point.
    Decimal {
        /// The digits.
        unscaled: i128,
        /// The digits after the point.
        scale: u8,
    },
    /// A text.
    Utf8(String),
    /// An instant, in microseconds since 1970-01-01 UTC.
    Timestamp(i64),
    /// A day, counted from 1970-01-01.
    Date(i32),
    /// The twelve bytes of an ObjectId.
    ObjectId([u8; 12]),
    /// Bytes.
    Binary(Vec<u8>),
    /// A document as relaxed Extended JSON.
    Json(String),
    /// A list.
    List(Vec<Value>),
    /// An interval: its months, its days and its time in microseconds, each with its own sign.
    Interval {
        /// The months.
        months: i32,
        /// The days.
        days: i32,
        /// The time, in microseconds.
        micros: i64,
    },
    /// A time of day, in microseconds since midnight.
    Time(i64),
}

/// What the form of a value depends on besides its type: the session's time zone, as its offset from UTC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// Seconds east of UTC.
    pub offset_seconds: i32,
}

/// The day, month and year of a day counted from 1970-01-01 (proleptic Gregorian calendar).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The day counted from 1970-01-01 of a date (proleptic Gregorian calendar).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn push_date(out: &mut String, days: i64) {
    use std::fmt::Write;
    let (year, month, day) = civil_from_days(days);
    if year <= 0 {
        // The protocol writes the years before 1 as a positive year and BC.
        let _ = write!(out, "{:04}-{month:02}-{day:02} BC", 1 - year);
    } else {
        let _ = write!(out, "{year:04}-{month:02}-{day:02}");
    }
}

fn decimal_text(unscaled: i128, scale: u8) -> String {
    let digits = unscaled.unsigned_abs().to_string();
    let scale = usize::from(scale);
    let mut out = String::with_capacity(digits.len() + 3);
    if unscaled < 0 {
        out.push('-');
    }
    if scale == 0 {
        out.push_str(&digits);
    } else if digits.len() > scale {
        out.push_str(&digits[..digits.len() - scale]);
        out.push('.');
        out.push_str(&digits[digits.len() - scale..]);
    } else {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', scale - digits.len()));
        out.push_str(&digits);
    }
    out
}

fn float_text(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_owned()
    } else if v.is_infinite() {
        if v > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
    } else {
        // The shortest text that reads back as the same value.
        format!("{v}")
    }
}

fn timestamp_text(micros: i64, ctx: Context) -> String {
    use std::fmt::Write;
    let local = micros + i64::from(ctx.offset_seconds) * 1_000_000;
    let days = local.div_euclid(MICROS_PER_DAY);
    let of_day = local.rem_euclid(MICROS_PER_DAY);
    let mut out = String::with_capacity(32);
    let (seconds, fraction) = (of_day / 1_000_000, of_day % 1_000_000);
    let (year, month, day) = civil_from_days(days);
    let bc = year <= 0;
    let _ = write!(
        out,
        "{:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        if bc { 1 - year } else { year },
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fraction != 0 {
        let text = format!("{fraction:06}");
        out.push('.');
        out.push_str(text.trim_end_matches('0'));
    }
    let offset = ctx.offset_seconds;
    let sign = if offset < 0 { '-' } else { '+' };
    let abs = offset.unsigned_abs();
    let _ = write!(out, "{sign}{:02}", abs / 3600);
    if !abs.is_multiple_of(3600) {
        let _ = write!(out, ":{:02}", abs / 60 % 60);
    }
    if bc {
        out.push_str(" BC");
    }
    out
}

/// One part of an interval as the protocol writes it (the `IntervalStyle` of
/// `teseladb_names::SQL_WIRE_INTERVAL_STYLE`): `2 mons`, `-1 years`, and `+3 days` after a negative part; nothing
/// for zero.
fn interval_part(
    out: &mut String,
    value: i64,
    unit: &str,
    is_zero: &mut bool,
    is_before: &mut bool,
) {
    use std::fmt::Write;
    if value == 0 {
        return;
    }
    let space = if *is_zero { "" } else { " " };
    let plus = if *is_before && value > 0 { "+" } else { "" };
    let plural = if value == 1 { "" } else { "s" };
    let _ = write!(out, "{space}{plus}{value} {unit}{plural}");
    *is_before = value < 0;
    *is_zero = false;
}

/// The text of a time of day as the protocol writes it: `HH:MM:SS`, and its fraction without trailing zeros.
fn time_text(micros: i64) -> String {
    use std::fmt::Write;
    let micros = micros.rem_euclid(MICROS_PER_DAY);
    let (seconds, fraction) = (micros / 1_000_000, micros % 1_000_000);
    let mut out = String::with_capacity(15);
    let _ = write!(out, "{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
    if fraction != 0 {
        let digits = format!("{fraction:06}");
        out.push('.');
        out.push_str(digits.trim_end_matches('0'));
    }
    out
}

/// The text of an interval as the protocol writes it: `1 year 2 mons 3 days 04:05:06.5`, `-00:00:01`, `00:00:00`.
fn interval_text(months: i32, days: i32, micros: i64) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(32);
    let (mut is_zero, mut is_before) = (true, false);
    interval_part(&mut out, i64::from(months / 12), "year", &mut is_zero, &mut is_before);
    interval_part(&mut out, i64::from(months % 12), "mon", &mut is_zero, &mut is_before);
    interval_part(&mut out, i64::from(days), "day", &mut is_zero, &mut is_before);
    if is_zero || micros != 0 {
        let sign = if micros < 0 {
            "-"
        } else if is_before {
            "+"
        } else {
            ""
        };
        let abs = micros.unsigned_abs();
        let (hours, minutes) = (abs / 3_600_000_000, abs / 60_000_000 % 60);
        let (seconds, fraction) = (abs / 1_000_000 % 60, abs % 1_000_000);
        let space = if is_zero { "" } else { " " };
        let _ = write!(out, "{space}{sign}{hours:02}:{minutes:02}:{seconds:02}");
        if fraction != 0 {
            let digits = format!("{fraction:06}");
            out.push('.');
            out.push_str(digits.trim_end_matches('0'));
        }
    }
    out
}

fn hex(bytes: &[u8], out: &mut String) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
}

/// The text form of an element of an array, quoted when it needs to be.
fn array_element(text: &str, out: &mut String) {
    let plain = !text.is_empty()
        && !text.eq_ignore_ascii_case("NULL")
        && !text
            .bytes()
            .any(|b| matches!(b, b',' | b'{' | b'}' | b'"' | b'\\') || b.is_ascii_whitespace());
    if plain {
        out.push_str(text);
        return;
    }
    out.push('"');
    for c in text.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
}

/// The text form of a value of a column of type `ty`; `None` for NULL.
pub fn to_text(value: &Value, ty: &ColumnType, ctx: Context) -> Option<String> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(b) => if *b { "t" } else { "f" }.to_owned(),
        Value::Int64(i) => i.to_string(),
        Value::Float64(f) => float_text(*f),
        Value::Decimal { unscaled, scale } => decimal_text(*unscaled, *scale),
        Value::Utf8(s) | Value::Json(s) => s.clone(),
        Value::Timestamp(micros) => timestamp_text(*micros, ctx),
        Value::Date(days) => {
            let mut out = String::with_capacity(10);
            push_date(&mut out, i64::from(*days));
            out
        }
        Value::Interval { months, days, micros } => interval_text(*months, *days, *micros),
        Value::Time(micros) => time_text(*micros),
        Value::ObjectId(bytes) => {
            let mut out = String::with_capacity(24);
            hex(bytes, &mut out);
            out
        }
        Value::Binary(bytes) => {
            let mut out = String::with_capacity(2 + bytes.len() * 2);
            out.push_str("\\x");
            hex(bytes, &mut out);
            out
        }
        Value::List(items) => {
            let item = match ty {
                ColumnType::List(item) => item.as_ref(),
                _ => &ColumnType::Utf8,
            };
            let mut out = String::from("{");
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match to_text(v, item, ctx) {
                    None => out.push_str("NULL"),
                    Some(text) => array_element(&text, &mut out),
                }
            }
            out.push('}');
            out
        }
    })
}

/// The `numeric` binary form of a decimal: base-10000 digits, the weight of the first, the sign and the scale.
fn numeric_binary(unscaled: i128, scale: u8, out: &mut Vec<u8>) {
    let sign = if unscaled < 0 { NUMERIC_NEGATIVE } else { NUMERIC_POSITIVE };
    let text = decimal_text(unscaled.abs(), scale);
    let (int_part, frac_part) = text.split_once('.').unwrap_or((&text, ""));
    let int_part = int_part.trim_start_matches('0');
    // Integer digits grouped from the point leftwards, fraction digits from the point rightwards.
    let pad_int = (4 - int_part.len() % 4) % 4;
    let int_padded: String = std::iter::repeat_n('0', pad_int).chain(int_part.chars()).collect();
    let pad_frac = (4 - frac_part.len() % 4) % 4;
    let frac_padded: String = frac_part.chars().chain(std::iter::repeat_n('0', pad_frac)).collect();
    let mut digits: Vec<i16> = int_padded
        .as_bytes()
        .chunks(4)
        .chain(frac_padded.as_bytes().chunks(4))
        .map(|c| c.iter().fold(0i16, |acc, d| acc * 10 + i16::from(d - b'0')))
        .collect();
    let mut weight = i16::try_from(int_padded.len() / 4).unwrap_or(i16::MAX) - 1;
    // Leading and trailing zero groups are not written.
    while digits.first() == Some(&0) {
        digits.remove(0);
        weight -= 1;
    }
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        weight = 0;
    }
    out.extend_from_slice(&i16::try_from(digits.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(&weight.to_be_bytes());
    out.extend_from_slice(&sign.to_be_bytes());
    out.extend_from_slice(&i16::from(scale).to_be_bytes());
    for d in digits {
        out.extend_from_slice(&d.to_be_bytes());
    }
}

/// The binary form of a value of a column of type `ty`; `None` for NULL.
pub fn to_binary(value: &Value, ty: &ColumnType, ctx: Context) -> Option<Vec<u8>> {
    Some(match value {
        Value::Null => return None,
        Value::Bool(b) => vec![u8::from(*b)],
        Value::Int64(i) => i.to_be_bytes().to_vec(),
        Value::Float64(f) => f.to_bits().to_be_bytes().to_vec(),
        Value::Decimal { unscaled, scale } => {
            let mut out = Vec::with_capacity(16);
            numeric_binary(*unscaled, *scale, &mut out);
            out
        }
        Value::Utf8(s) => s.as_bytes().to_vec(),
        Value::Json(s) => {
            let mut out = Vec::with_capacity(1 + s.len());
            out.push(JSONB_VERSION);
            out.extend_from_slice(s.as_bytes());
            out
        }
        Value::Timestamp(micros) => (micros - EPOCH_2000_MICROS).to_be_bytes().to_vec(),
        // The time in microseconds, then the days, then the months.
        Value::Interval { months, days, micros } => {
            let mut out = Vec::with_capacity(16);
            out.extend_from_slice(&micros.to_be_bytes());
            out.extend_from_slice(&days.to_be_bytes());
            out.extend_from_slice(&months.to_be_bytes());
            out
        }
        Value::Date(days) => (days - EPOCH_2000_DAYS).to_be_bytes().to_vec(),
        // Microseconds since midnight.
        Value::Time(micros) => micros.to_be_bytes().to_vec(),
        Value::ObjectId(_) => to_text(value, ty, ctx)?.into_bytes(),
        Value::Binary(bytes) => bytes.clone(),
        Value::List(items) => {
            if ty.list_is_json() {
                let text = to_text(value, ty, ctx)?;
                let mut out = Vec::with_capacity(1 + text.len());
                out.push(JSONB_VERSION);
                out.extend_from_slice(text.as_bytes());
                return Some(out);
            }
            let item = match ty {
                ColumnType::List(item) => item.as_ref(),
                _ => &ColumnType::Utf8,
            };
            let mut out = Vec::new();
            let has_null = items.iter().any(|v| matches!(v, Value::Null));
            out.extend_from_slice(&i32::from(!items.is_empty()).to_be_bytes());
            out.extend_from_slice(&i32::from(has_null).to_be_bytes());
            out.extend_from_slice(
                &ColumnType::List(Box::new(item.clone())).item_oid().to_be_bytes(),
            );
            if !items.is_empty() {
                out.extend_from_slice(
                    &i32::try_from(items.len()).unwrap_or(i32::MAX).to_be_bytes(),
                );
                out.extend_from_slice(&1i32.to_be_bytes());
            }
            for v in items {
                match to_binary(v, item, ctx) {
                    None => out.extend_from_slice(&(-1i32).to_be_bytes()),
                    Some(bytes) => {
                        out.extend_from_slice(
                            &i32::try_from(bytes.len()).unwrap_or(i32::MAX).to_be_bytes(),
                        );
                        out.extend_from_slice(&bytes);
                    }
                }
            }
            out
        }
    })
}

impl ColumnType {
    /// The type of the elements of a list type.
    fn item_oid(&self) -> u32 {
        match self {
            ColumnType::List(item) => item.oid(),
            other => other.oid(),
        }
    }
}

fn bad(what: &str) -> SqlError {
    SqlError::error(
        sqlstate::INVALID_PARAMETER_VALUE,
        format!("invalid input for a parameter of type {what}"),
    )
}

fn utf8(bytes: &[u8]) -> Result<&str, SqlError> {
    std::str::from_utf8(bytes).map_err(|_| {
        SqlError::error(sqlstate::CHARACTER_NOT_IN_REPERTOIRE, "a parameter is not valid UTF-8")
    })
}

fn fixed<const N: usize>(bytes: &[u8], what: &str) -> Result<[u8; N], SqlError> {
    bytes.try_into().map_err(|_| bad(what))
}

/// Reads a decimal written as text: `-12.345`, `1e3` is refused.
pub fn parse_decimal(text: &str) -> Option<(i128, u8)> {
    let text = text.trim();
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (int_part, frac_part) = digits.split_once('.').unwrap_or((digits, ""));
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().chain(frac_part.bytes()).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let scale = u8::try_from(frac_part.len()).ok()?;
    let mut unscaled: i128 = 0;
    for b in int_part.bytes().chain(frac_part.bytes()) {
        unscaled = unscaled.checked_mul(10)?.checked_add(i128::from(b - b'0'))?;
    }
    Some((if negative { -unscaled } else { unscaled }, scale))
}

/// The last year a date or an instant the client writes may have: the last whole year whose microseconds since 1970
/// fit 64 bits, so that a year a client typed far past it is refused, never wrapped into another instant.
const MAX_YEAR: i64 = 294_246;

/// The largest offset from UTC an instant may be written with, in hours (`±15:59`, as the protocol's tools take).
const MAX_OFFSET_HOURS: i64 = 15;

fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.splitn(3, '-');
    let year: i64 = parts.next()?.parse().ok()?;
    if year > MAX_YEAR {
        return None;
    }
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.get(..2)?.parse().ok()?;
    let max = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => return None,
    };
    (1..=max).contains(&day).then(|| days_from_civil(year, month, day))
}

/// Reads an instant written as text: `YYYY-MM-DD[ T]HH:MM:SS[.ffffff][Z|±HH[:MM]]`; without an offset it is in
/// the session's zone.
pub fn parse_timestamp(text: &str, ctx: Context) -> Option<i64> {
    let text = text.trim();
    let (date, time) = text.split_once([' ', 'T']).unwrap_or((text, "00:00:00"));
    let days = parse_date(date)?;
    let (clock, offset) = match time.find(['+', '-', 'Z']) {
        Some(i) => (&time[..i], Some(&time[i..])),
        None => (time, None),
    };
    let (hms, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let mut parts = hms.split(':');
    let hours: i64 = parts.next()?.parse().ok()?;
    let minutes: i64 = parts.next()?.parse().ok()?;
    let seconds: i64 = parts.next().map_or(Some(0), |s| s.parse().ok())?;
    if hours > 23 || minutes > 59 || seconds > 60 || fraction.len() > 9 {
        return None;
    }
    let micros_of_fraction: i64 = if fraction.is_empty() {
        0
    } else {
        let padded = format!("{fraction:0<6}");
        padded.get(..6)?.parse().ok()?
    };
    let offset_seconds = match offset {
        None => i64::from(ctx.offset_seconds),
        Some("Z") => 0,
        Some(o) => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            let body = &o[1..];
            let (h, m) =
                body.split_once(':').unwrap_or((body.get(..2)?, body.get(2..).unwrap_or("")));
            let h: i64 = h.parse().ok()?;
            let m: i64 = if m.is_empty() { 0 } else { m.parse().ok()? };
            if !(0..=MAX_OFFSET_HOURS).contains(&h) || !(0..=59).contains(&m) {
                return None;
            }
            sign * (h * 3600 + m * 60)
        }
    };
    // A text the client wrote may name an instant past what 64 bits of microseconds hold: refused, not wrapped.
    let clock_micros = ((hours * 60 + minutes) * 60 + seconds) * 1_000_000 + micros_of_fraction;
    days.checked_mul(MICROS_PER_DAY)?
        .checked_add(clock_micros)?
        .checked_sub(offset_seconds.checked_mul(1_000_000)?)
}

/// The value of a parameter of type `type_oid` sent in `format` (0 text, 1 binary). A parameter of unspecified
/// type in text is text, which the statement converts.
pub fn parse_param(
    bytes: Option<&[u8]>,
    type_oid: u32,
    format: i16,
    ctx: Context,
) -> Result<Value, SqlError> {
    let Some(bytes) = bytes else {
        return Ok(Value::Null);
    };
    if format == FORMAT_BINARY {
        return Ok(match type_oid {
            oid::BOOL => match bytes {
                [b] => Value::Bool(*b != 0),
                _ => return Err(bad("bool")),
            },
            oid::INT2 => Value::Int64(i64::from(i16::from_be_bytes(fixed(bytes, "int2")?))),
            oid::INT4 => Value::Int64(i64::from(i32::from_be_bytes(fixed(bytes, "int4")?))),
            oid::INT8 => Value::Int64(i64::from_be_bytes(fixed(bytes, "int8")?)),
            oid::FLOAT4 => Value::Float64(f64::from(f32::from_bits(u32::from_be_bytes(fixed(
                bytes, "float4",
            )?)))),
            oid::FLOAT8 => {
                Value::Float64(f64::from_bits(u64::from_be_bytes(fixed(bytes, "float8")?)))
            }
            oid::NUMERIC => numeric_from_binary(bytes)?,
            oid::DATE => Value::Date(
                i32::from_be_bytes(fixed(bytes, "date")?).saturating_add(EPOCH_2000_DAYS),
            ),
            oid::TIMESTAMP | oid::TIMESTAMPTZ => Value::Timestamp(
                i64::from_be_bytes(fixed(bytes, "timestamptz")?).saturating_add(EPOCH_2000_MICROS),
            ),
            oid::BYTEA => Value::Binary(bytes.to_vec()),
            oid::TIME => Value::Time(i64::from_be_bytes(fixed(bytes, "time")?)),
            oid::INTERVAL => {
                let raw: [u8; 16] = fixed(bytes, "interval")?;
                let (time, rest) = raw.split_at(8);
                let (days, months) = rest.split_at(4);
                Value::Interval {
                    micros: i64::from_be_bytes(fixed(time, "interval")?),
                    days: i32::from_be_bytes(fixed(days, "interval")?),
                    months: i32::from_be_bytes(fixed(months, "interval")?),
                }
            }
            oid::JSONB => match bytes.split_first() {
                Some((&JSONB_VERSION, rest)) => Value::Json(utf8(rest)?.to_owned()),
                _ => return Err(bad("jsonb")),
            },
            oid::JSON => Value::Json(utf8(bytes)?.to_owned()),
            oid::TEXT | oid::VARCHAR | oid::UNSPECIFIED | oid::NAME | oid::BPCHAR => {
                Value::Utf8(utf8(bytes)?.to_owned())
            }
            // The catalogue's identifiers, which the drivers' metadata queries bind.
            oid::OID => Value::Int64(i64::from(u32::from_be_bytes(fixed(bytes, "oid")?))),
            // Sixteen bytes, given to the statement as the protocol's text of a UUID.
            oid::UUID => Value::Utf8(uuid_text(&fixed::<16>(bytes, "uuid")?)),
            _ => return Err(bad("an unknown type")),
        });
    }
    let text = utf8(bytes)?;
    Ok(match type_oid {
        oid::BOOL => match text.trim().to_ascii_lowercase().as_str() {
            "t" | "true" | "yes" | "on" | "1" => Value::Bool(true),
            "f" | "false" | "no" | "off" | "0" => Value::Bool(false),
            _ => return Err(bad("bool")),
        },
        oid::INT2 | oid::INT4 | oid::INT8 | oid::OID => {
            Value::Int64(text.trim().parse().map_err(|_| bad("int8"))?)
        }
        oid::FLOAT4 | oid::FLOAT8 => Value::Float64(match text.trim() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            t => t.parse().map_err(|_| bad("float8"))?,
        }),
        oid::NUMERIC => {
            let (unscaled, scale) = parse_decimal(text).ok_or_else(|| bad("numeric"))?;
            Value::Decimal { unscaled, scale }
        }
        oid::DATE => Value::Date(
            parse_date(text.trim())
                .and_then(|d| i32::try_from(d).ok())
                .ok_or_else(|| bad("date"))?,
        ),
        oid::TIMESTAMP | oid::TIMESTAMPTZ => {
            Value::Timestamp(parse_timestamp(text, ctx).ok_or_else(|| bad("timestamptz"))?)
        }
        oid::BYTEA => Value::Binary(bytea_from_text(text).ok_or_else(|| bad("bytea"))?),
        oid::JSON | oid::JSONB => Value::Json(text.to_owned()),
        // Any other type in text (interval, uuid, time, name, char, an array) is converted by the statement, as an
        // untyped text is: the protocol's own text of each is what the client wrote.
        _ => Value::Utf8(text.to_owned()),
    })
}

/// The protocol's text of a UUID: 8-4-4-4-12 lower-case hexadecimal digits.
fn uuid_text(bytes: &[u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for (i, chunk) in [&bytes[..4], &bytes[4..6], &bytes[6..8], &bytes[8..10], &bytes[10..]]
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            out.push('-');
        }
        hex(chunk, &mut out);
    }
    out
}

fn bytea_from_text(text: &str) -> Option<Vec<u8>> {
    let digits = text.strip_prefix("\\x")?;
    if digits.len() % 2 != 0 {
        return None;
    }
    digits
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn numeric_from_binary(bytes: &[u8]) -> Result<Value, SqlError> {
    let word = |at: usize| -> Result<i16, SqlError> {
        let b = bytes.get(at..at + 2).ok_or_else(|| bad("numeric"))?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    };
    let ndigits_word = word(0)?;
    let ndigits = usize::try_from(ndigits_word).map_err(|_| bad("numeric"))?;
    let weight = i32::from(word(2)?);
    let sign =
        u16::from_be_bytes(fixed::<2>(bytes.get(4..6).ok_or_else(|| bad("numeric"))?, "numeric")?);
    let scale = u8::try_from(word(6)?).map_err(|_| bad("numeric"))?;
    if sign == NUMERIC_NAN || (sign != NUMERIC_POSITIVE && sign != NUMERIC_NEGATIVE) {
        return Err(bad("numeric"));
    }
    if bytes.len() != 8 + 2 * ndigits {
        return Err(bad("numeric"));
    }
    // value = sum(d_i * 10000^(weight - i)); unscaled = value * 10^scale.
    let mut unscaled: i128 = 0;
    // The count of digits is a 16-bit word, so it always fits the exponent's 32 bits.
    let exponent_of_last = weight - i32::from(ndigits_word) + 1;
    for i in 0..ndigits {
        let d = word(8 + 2 * i)?;
        if !(0..10_000).contains(&d) {
            return Err(bad("numeric"));
        }
        unscaled = unscaled
            .checked_mul(10_000)
            .and_then(|u| u.checked_add(i128::from(d)))
            .ok_or_else(|| bad("numeric"))?;
    }
    // Now unscaled = value * 10000^(-exponent_of_last); bring it to 10^scale.
    let shift = i32::from(scale) + 4 * exponent_of_last;
    let pow = |n: u32| 10i128.checked_pow(n).ok_or_else(|| bad("numeric"));
    unscaled = if shift >= 0 {
        unscaled.checked_mul(pow(shift.unsigned_abs())?).ok_or_else(|| bad("numeric"))?
    } else {
        unscaled / pow(shift.unsigned_abs())?
    };
    Ok(Value::Decimal {
        unscaled: if sign == NUMERIC_NEGATIVE { -unscaled } else { unscaled },
        scale,
    })
}
