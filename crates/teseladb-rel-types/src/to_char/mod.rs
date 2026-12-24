//! Translated from utils/adt/formatting.c of the reference (see NOTICE): dates and numbers in the shape of a format, and
//! read with one (029 FR-006).

mod format;
mod numbers;
mod read;
mod read_number;
mod write;

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use crate::date;
use crate::datetime::{Interval, Tm, is_finite, settings, timestamp_out_of_range, zone_offset};
use crate::numeric::{self, Numeric};
use crate::support::{Ret, call_cache, get, give, ok, out_of_range};
use crate::time::{self, TimeTz};
use crate::timestamp;

use format::{Contents, Node};
use numbers::{Digits, Format, flag};
use write::Moment;

/// The most decimals that a number of eight bytes has.
const MAX_F64_DECIMALS: usize = 1100;

/// The last format of a call site, which is almost always the only one.
type Cache<T> = Option<(String, Rc<T>)>;

fn cached<T: 'static>(
    c: &mut FnCall<'_>,
    text: &str,
    parse: impl FnOnce(&str) -> SqlResult<T>,
) -> SqlResult<Rc<T>> {
    let cache = call_cache(c, Cache::<T>::default)?;
    if let Some((_, format)) = cache.as_ref().filter(|(of, _)| of == text) {
        return Ok(format.clone());
    }
    let format = Rc::new(parse(text)?);
    *cache = Some((text.to_owned(), format.clone()));
    Ok(format)
}

fn date_format(c: &mut FnCall<'_>, text: &str) -> SqlResult<Rc<Vec<Node>>> {
    cached(c, text, |text| format::parse(text, false))
}

/// The text of a date or of an interval, or nothing without a format.
fn write_date(s: &mut Session, c: &mut FnCall<'_>, moment: &Moment) -> Ret {
    let nodes = date_format(c, get(c.args, 1)?)?;
    ok(write::write(s, c.collation, &nodes, moment)?)
}

fn timestamp_to_char(s: &mut Session, c: &mut FnCall<'_>, has_zone: bool) -> Ret {
    let (value, format): (i64, &str) = (get(c.args, 0)?, get(c.args, 1)?);
    if format.is_empty() || !is_finite(value) {
        return Ok(None);
    }
    let zone = if has_zone { Some(settings(s)?.zone.clone()) } else { None };
    let tm = timestamp::to_parts(value, zone.as_ref())?;
    write_date(s, c, &Moment::of_date(&tm))
}

fn interval_to_char(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let (span, format): (Interval, &str) = (get(c.args, 0)?, get(c.args, 1)?);
    if format.is_empty() || !span.is_finite() {
        return Ok(None);
    }
    write_date(s, c, &Moment::of_interval(span))
}

fn read_date(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<read::Moment> {
    let nodes = date_format(c, get(c.args, 1)?)?;
    read::read(s, c.collation, get(c.args, 0)?, &nodes, false)
}

fn to_timestamp(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let mut moment = read_date(s, c)?;
    let west = match moment.west {
        Some(west) => west,
        None => zone_offset(&mut moment.tm, &settings(s)?.zone),
    };
    let value = moment.tm.timestamp(Some(west)).ok_or_else(timestamp_out_of_range)?;
    ok(if moment.precision == 0 {
        value
    } else {
        timestamp::apply_typmod(value, moment.precision)?
    })
}

fn date_of(tm: &Tm, text: &str) -> SqlResult<i32> {
    date::from_parts(tm).ok_or_else(|| {
        let message = format!("date out of range: \"{text}\"");
        SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, message)
    })
}

fn to_date(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let moment = read_date(s, c)?;
    ok(date_of(&moment.tm, get(c.args, 0)?)?)
}

/// What a text is with a format.
pub struct Parsed {
    /// The value.
    pub value: Datum,
    /// Its type, which the fields of the format say.
    pub type_oid: Oid,
    /// The modifier of the type.
    pub type_mod: i32,
    /// The seconds west of UTC of its zone, 0 if it has none.
    pub west: i32,
}

/// Reads a text with a format that says what type it is.
fn parse_with(
    s: &mut Session,
    collation: Oid,
    text: &str,
    nodes: &[Node],
    is_strict: bool,
) -> SqlResult<Parsed> {
    let bad = |message: &str| SqlError::new(states::INVALID_DATETIME_FORMAT, message);
    let moment = read::read(s, collation, text, nodes, is_strict)?;
    let type_mod = if moment.precision == 0 { -1 } else { moment.precision };
    let Contents { has_date, has_time, has_zone } = moment.contents;
    let need_west = |name: &str| {
        let message = format!("missing time zone in input string for type {name}");
        moment.west.ok_or_else(|| bad(&message))
    };
    let (value, type_oid, west) = match (has_date, has_time, has_zone) {
        (true, true, _) => {
            let (name, type_oid) = if has_zone {
                ("timestamptz", pg_type::TIMESTAMPTZOID)
            } else {
                ("timestamp", pg_type::TIMESTAMPOID)
            };
            let west = if has_zone { Some(need_west(name)?) } else { None };
            let value = moment.tm.timestamp(west);
            let value = value.ok_or_else(|| {
                let message = format!("{name} out of range");
                SqlError::new(states::DATETIME_VALUE_OUT_OF_RANGE, message)
            })?;
            (timestamp::apply_typmod(value, type_mod)?.into(), type_oid, west)
        }
        (true, false, true) => return Err(bad("datetime format is zoned but not timed")),
        (true, false, false) => (date_of(&moment.tm, text)?.into(), pg_type::DATEOID, None),
        (false, true, true) => {
            let west = need_west("timetz")?;
            let time = time::apply_typmod(moment.tm.time(), type_mod);
            (TimeTz { time, west }.into(), pg_type::TIMETZOID, Some(west))
        }
        (false, true, false) => {
            let time = time::apply_typmod(moment.tm.time(), type_mod);
            (time.into(), pg_type::TIMEOID, None)
        }
        _ => return Err(bad("datetime format is not dated and not timed")),
    };
    Ok(Parsed { value, type_oid, type_mod, west: west.unwrap_or(0) })
}

/// `parse_datetime(text, format, strict)`: the value, whose type, modifier and seconds west of UTC stay in the state of the
/// call. The errors of the text can be soft; the ones of a strict format are not.
fn parse_datetime(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let (text, format, is_strict): (&str, &str, bool) =
        (get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
    let nodes = format::parse(format, is_strict)?;
    let parsed = parse_with(s, c.collation, text, &nodes, is_strict).map(|parsed| {
        c.state.extra = Some(Box::new((parsed.type_oid, parsed.type_mod, parsed.west)));
        parsed.value
    });
    give(c, parsed)
}

/// Whether a format has a zone.
pub fn has_zone(format: &str) -> SqlResult<bool> {
    Ok(Contents::of(&format::parse(format, false)?).has_zone)
}

/// Writes a number of a type that `value` reads, with the digits that `digits` gives.
fn write_number<T>(
    c: &mut FnCall<'_>,
    value: T,
    roman: impl FnOnce(&T) -> i32,
    exponent: impl FnOnce(&T, &Format) -> SqlResult<String>,
    digits: impl FnOnce(&T, &mut Format) -> SqlResult<String>,
) -> Ret {
    let text: &str = get(c.args, 1)?;
    if text.is_empty() {
        return ok("");
    }
    let format = cached(c, text, Format::parse)?;
    if format.has(flag::EXPONENT) {
        return ok(exponent(&value, &format)?);
    }
    if format.has(flag::ROMAN) {
        let text = numbers::to_roman(roman(&value));
        return ok(numbers::write(&format, &Digits { text, spaces: 0, is_negative: false })?);
    }
    let mut format = Format::clone(&format);
    if format.has(flag::MULTIPLY) {
        format.whole += format.shift;
    }
    let text = digits(&value, &mut format)?;
    ok(numbers::write(&format, &Digits::of(&text, &format))?)
}

/// A power of ten.
fn power_of_ten(exponent: i32) -> f64 {
    format!("1e{exponent}").parse().unwrap_or(f64::INFINITY)
}

/// A number with an exponent of two digits at least, and a space as the sign of one that is not negative.
fn scientific(value: f64, decimals: i32) -> String {
    let decimals = decimals as usize;
    let shown = decimals.min(MAX_F64_DECIMALS);
    let text = format!("{value:.shown$e}");
    let (number, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let sign = if number.starts_with('-') { "" } else { " " };
    let zeros = "0".repeat(decimals - shown);
    let exponent: i32 = exponent.parse().unwrap_or(0);
    format!("{sign}{number}{zeros}e{exponent:+03}")
}

/// The digits of a whole number, with the zeros of the decimals of the format.
fn whole_digits(value: i64, format: &Format) -> String {
    if format.decimals == 0 {
        return value.to_string();
    }
    format!("{value}.{}", "0".repeat(format.decimals as usize))
}

fn int4_to_char(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let value: i32 = get(c.args, 0)?;
    let digits = |value: &i32, format: &mut Format| {
        let mut value = i64::from(*value);
        if format.has(flag::MULTIPLY) {
            let power = i32::try_from(10i64.saturating_pow(format.shift as u32)).ok();
            let product = power.and_then(|p| (value as i32).checked_mul(p));
            value = product.ok_or_else(|| out_of_range("integer"))?.into();
        }
        Ok(whole_digits(value, format))
    };
    write_number(c, value, |v| *v, |v, f| Ok(scientific((*v).into(), f.decimals)), digits)
}

fn numeric_scientific(value: &Numeric, format: &Format) -> SqlResult<String> {
    if value.is_special() {
        return Ok(numbers::no_exponent(format));
    }
    let text = value.to_scientific(format.decimals)?;
    Ok(if text.starts_with('-') { text } else { format!(" {text}") })
}

fn int8_to_char(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let value: i64 = get(c.args, 0)?;
    let digits = |value: &i64, format: &mut Format| {
        let mut value = *value;
        if format.has(flag::MULTIPLY) {
            let product = 10i64.checked_pow(format.shift as u32).and_then(|p| value.checked_mul(p));
            value = product.ok_or_else(|| out_of_range("bigint"))?;
        }
        Ok(whole_digits(value, format))
    };
    let exponent = |value: &i64, format: &Format| numeric_scientific(&(*value).into(), format);
    write_number(c, value, |v| i32::try_from(*v).unwrap_or(i32::MAX), exponent, digits)
}

fn numeric_to_char(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let value: Numeric = get(c.args, 0)?;
    let digits = |value: &Numeric, format: &mut Format| {
        let mut value = value.clone();
        if format.has(flag::MULTIPLY) {
            let power = numeric::power(&10i64.into(), &i64::from(format.shift).into())?;
            value = numeric::mul(&value, &power)?;
        }
        Ok(numeric::round(value, format.decimals)?.to_text())
    };
    let roman = |value: &Numeric| value.to_integer("integer").unwrap_or(i32::MAX);
    write_number(c, value, roman, numeric_scientific, digits)
}

/// The digits of a number that is not exact, with no more than the ones its type can keep.
fn float_digits(value: f64, max: usize, format: &mut Format) -> String {
    let text = |value: f64, decimals: usize| match value {
        v if v.is_nan() => "NaN".into(),
        f64::INFINITY => "Infinity".into(),
        f64::NEG_INFINITY => "-Infinity".into(),
        v => format!("{v:.decimals$}"),
    };
    let length = text(value.abs(), 0).len();
    format.decimals = format.decimals.min(max.saturating_sub(length) as i32);
    text(value, format.decimals as usize)
}

fn float_scientific(value: f64, format: &Format) -> SqlResult<String> {
    Ok(if value.is_finite() {
        scientific(value, format.decimals)
    } else {
        numbers::no_exponent(format)
    })
}

fn float4_to_char(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let value: f32 = get(c.args, 0)?;
    let digits = |value: &f32, format: &mut Format| {
        let mut value = *value;
        if format.has(flag::MULTIPLY) {
            value *= power_of_ten(format.shift) as f32;
        }
        Ok(float_digits(value.into(), f32::DIGITS as usize, format))
    };
    let exponent = |value: &f32, format: &Format| float_scientific((*value).into(), format);
    write_number(c, value, |v| nearest((*v).into()), exponent, digits)
}

fn float8_to_char(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let value: f64 = get(c.args, 0)?;
    let digits = |value: &f64, format: &mut Format| {
        let mut value = *value;
        if format.has(flag::MULTIPLY) {
            value *= power_of_ten(format.shift);
        }
        Ok(float_digits(value, f64::DIGITS as usize, format))
    };
    write_number(c, value, |v| nearest(*v), |v, format| float_scientific(*v, format), digits)
}

/// The nearest whole number, or the largest one if it does not fit.
fn nearest(value: f64) -> i32 {
    let value = value.round_ties_even();
    let limit = -f64::from(i32::MIN);
    if (-limit..limit).contains(&value) { value as i32 } else { i32::MAX }
}

fn to_number(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let (input, text): (&str, &str) = (get(c.args, 0)?, get(c.args, 1)?);
    if text.is_empty() {
        return Ok(None);
    }
    let format = cached(c, text, Format::parse)?;
    let number = read_number::read(&format, input)?;
    let scale = number.decimals;
    let precision = number.whole + format.shift + scale;
    let typmod = (precision.wrapping_shl(16) | scale).wrapping_add(4);
    let value = numeric::parse(&number.text, typmod)?;
    if !format.has(flag::MULTIPLY) {
        return ok(value);
    }
    let power = numeric::power(&10i64.into(), &i64::from(-format.shift).into())?;
    ok(numeric::mul(&value, &power)?)
}

/// Registers the functions. `parse_datetime` and `datetime_format_has_tz` are for the paths of JSON, which look for them
/// by their name.
pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("timestamp_to_char", |s, c| timestamp_to_char(s, c, false)),
        ("timestamptz_to_char", |s, c| timestamp_to_char(s, c, true)),
        ("interval_to_char", interval_to_char),
        ("to_timestamp", to_timestamp),
        ("to_date", to_date),
        ("parse_datetime", parse_datetime),
        ("datetime_format_has_tz", |_, c| ok(has_zone(get(c.args, 0)?)?)),
        ("int4_to_char", int4_to_char),
        ("int8_to_char", int8_to_char),
        ("float4_to_char", float4_to_char),
        ("float8_to_char", float8_to_char),
        ("numeric_to_char", numeric_to_char),
        ("numeric_to_number", to_number),
    ]);
}
