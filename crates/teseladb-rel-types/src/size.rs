//! Translated from the part of utils/adt/dbsize.c of the reference (see NOTICE) that writes and reads sizes.

use teseladb_rel_core::{FnTable, SqlError, SqlResult, states};

use crate::numeric::{Numeric, compare, div_trunc, mul, parse};
use crate::numutils::is_space;
use crate::support::f;

/// A unit: its name, the size from which the next one is used, whether it is rounded by halves and the power of two that it
/// is.
struct Unit {
    name: &'static str,
    limit: i64,
    is_rounded: bool,
    bits: u32,
}

const fn unit(name: &'static str, bits: u32) -> Unit {
    Unit { name, limit: 20 * 1024 - 1, is_rounded: true, bits }
}

const UNITS: [Unit; 6] = [
    Unit { name: "bytes", limit: 10 * 1024, is_rounded: false, bits: 0 },
    unit("kB", 10),
    unit("MB", 20),
    unit("GB", 30),
    unit("TB", 40),
    unit("PB", 50),
];

/// Another name of the first unit.
const ALIAS: &str = "B";

/// What a size in a unit is divided by for the next one, which keeps a bit more when it is rounded by halves.
fn step(unit: &Unit, next: &Unit) -> i64 {
    1 << (next.bits - unit.bits - u32::from(next.is_rounded) + u32::from(unit.is_rounded))
}

fn pretty(mut size: i64) -> String {
    let mut units = UNITS.iter().peekable();
    while let Some(unit) = units.next() {
        match units.peek() {
            Some(next) if size.unsigned_abs() >= unit.limit as u64 => size /= step(unit, next),
            _ if unit.is_rounded => {
                return format!("{} {}", (size + if size < 0 { -1 } else { 1 }) / 2, unit.name);
            }
            _ => return format!("{size} {}", unit.name),
        }
    }
    String::new()
}

fn pretty_numeric(mut size: Numeric) -> SqlResult<String> {
    let mut units = UNITS.iter().peekable();
    while let Some(unit) = units.next() {
        match units.peek() {
            Some(next) if compare(&size.clone().abs(), &unit.limit.into()).is_ge() => {
                size = div_trunc(&size, &step(unit, next).into())?;
            }
            _ => {
                if unit.is_rounded {
                    let is_negative = compare(&size, &0i64.into()).is_lt();
                    let one = if is_negative { -1i64 } else { 1 };
                    size = div_trunc(&crate::numeric::add(&size, &one.into())?, &2i64.into())?;
                }
                return Ok(format!("{} {}", size.to_text(), unit.name));
            }
        }
    }
    Ok(String::new())
}

/// How many of the first bytes are digits.
fn digits(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|b| b.is_ascii_digit()).count()
}

fn spaces(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|b| is_space(**b)).count()
}

/// Where the number that a text starts with ends. `None` when it does not start with one.
fn end_of_number(bytes: &[u8]) -> Option<usize> {
    let mut at = usize::from(matches!(bytes.first(), Some(b'-' | b'+')));
    let whole = digits(&bytes[at..]);
    at += whole;
    let mut count = whole;
    if bytes.get(at) == Some(&b'.') {
        let decimals = digits(&bytes[at + 1..]);
        count += decimals;
        at += 1 + decimals;
    }
    if count == 0 {
        return None;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        // What follows an `e` that is not a number is a unit. An exponent can have spaces before for who looks for its
        // end, and the number is not valid then.
        let mut end = at + 1 + spaces(&bytes[at + 1..]);
        end += usize::from(matches!(bytes.get(end), Some(b'-' | b'+')));
        let exponent = digits(&bytes[end..]);
        if exponent > 0 {
            at = end + exponent;
        }
    }
    Some(at)
}

fn bytes_of(text: &str) -> SqlResult<i64> {
    let invalid = || {
        let message = format!("invalid size: \"{text}\"");
        SqlError::new(states::INVALID_PARAMETER_VALUE, message)
    };
    let start = &text[spaces(text.as_bytes())..];
    let end = end_of_number(start.as_bytes()).ok_or_else(invalid)?;
    let mut size = parse(&start[..end], -1)?;
    let unit = &start[end..];
    let unit = &unit[spaces(unit.as_bytes())..];
    if !unit.is_empty() {
        let unit = unit.trim_end_matches(|c: char| u8::try_from(c).is_ok_and(is_space));
        let known = UNITS.iter().find(|u| u.name.eq_ignore_ascii_case(unit));
        let known = known.or_else(|| UNITS.first().filter(|_| unit.eq_ignore_ascii_case(ALIAS)));
        let known = known.ok_or_else(|| {
            invalid().detail(format!("Invalid size unit: \"{unit}\".")).hint(
                "Valid units are \"bytes\", \"B\", \"kB\", \"MB\", \"GB\", \"TB\", and \"PB\".",
            )
        })?;
        if known.bits > 0 {
            size = mul(&(1i64 << known.bits).into(), &size)?;
        }
    }
    size.to_integer("bigint")
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("pg_size_pretty", f!(|size: i64| pretty(size))),
        ("pg_size_pretty_numeric", f!(|size: Numeric| pretty_numeric(size)?)),
        ("pg_size_bytes", f!(|text: &str| bytes_of(text)?)),
    ]);
}
