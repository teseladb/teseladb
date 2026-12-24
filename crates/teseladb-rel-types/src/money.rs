//! Translated from utils/adt/cash.c of the reference (see NOTICE): `money` (029 FR-008, FR-012). It has the marks and the
//! two decimals of the only locale there is.

use teseladb_rel_core::{FnTable, SqlResult};

use crate::float;
use crate::numeric::{self, Numeric};
use crate::numutils::is_space;
use crate::support::{
    bad_syntax, compare, division_by_zero, f, out_of_range, soft, text_out_of_range,
};
use crate::wire::binary;

const DECIMALS: i32 = 2;
/// What a unit has.
const UNIT: i64 = 100;
const SYMBOL: char = '$';

fn skip_spaces(text: &str) -> &str {
    text.trim_start_matches(|c| u8::try_from(c).is_ok_and(is_space))
}

fn skip_symbol(text: &str) -> &str {
    let text = skip_spaces(text);
    skip_spaces(text.strip_prefix(SYMBOL).unwrap_or(text))
}

/// Reads the text of a value.
pub fn parse(text: &str) -> SqlResult<i64> {
    let range = || text_out_of_range("money", text);
    let mut rest = skip_symbol(text);
    let mut is_negative = rest.starts_with(['-', '(']);
    rest = skip_symbol(rest.strip_prefix(['-', '(', '+']).unwrap_or(rest));
    // The value goes below zero, where there is one more.
    let (mut value, mut decimals) = (0i64, None);
    while let Some(next) = rest.chars().next() {
        match (next, decimals) {
            ('0'..='9', None | Some(..DECIMALS)) => {
                let digit = i64::from(next as u8 - b'0');
                value =
                    value.checked_mul(10).and_then(|v| v.checked_sub(digit)).ok_or_else(range)?;
                decimals = decimals.map(|d| d + 1);
            }
            ('.', None) => decimals = Some(0),
            (',', _) => {}
            _ => break,
        }
        rest = &rest[1..];
    }
    if rest.starts_with(|c| ('5'..='9').contains(&c)) {
        value = value.checked_sub(1).ok_or_else(range)?;
    }
    for _ in decimals.unwrap_or(0)..DECIMALS {
        value = value.checked_mul(10).ok_or_else(range)?;
    }
    for c in rest.trim_start_matches(|c: char| c.is_ascii_digit()).chars() {
        match c {
            '-' => is_negative = true,
            ')' | '+' | SYMBOL => {}
            c if u8::try_from(c).is_ok_and(is_space) => {}
            _ => return Err(bad_syntax("money", text)),
        }
    }
    if is_negative { Ok(value) } else { value.checked_neg().ok_or_else(range) }
}

/// The text of a value.
pub fn to_text(value: i64) -> String {
    let (units, cents) = (value.unsigned_abs() / 100, value.unsigned_abs() % 100);
    let digits = units.to_string();
    let mut out = String::from(if value < 0 { "-$" } else { "$" });
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    format!("{out}.{cents:02}")
}

fn money(value: Option<i64>) -> SqlResult<i64> {
    value.ok_or_else(|| out_of_range("money"))
}

fn from_float(value: f64) -> SqlResult<i64> {
    let value = value.round_ties_even();
    let limit = -(i64::MIN as f64);
    money((-limit..limit).contains(&value).then_some(value as i64))
}

fn multiply(value: i64, by: f64) -> SqlResult<i64> {
    from_float(float::mul(value as f64, by)?)
}

fn divide(value: i64, by: f64) -> SqlResult<i64> {
    from_float(float::div(value as f64, by)?)
}

fn divide_integer(value: i64, by: i64) -> SqlResult<i64> {
    if by == 0 { Err(division_by_zero()) } else { money(value.checked_div(by)) }
}

fn ratio(a: i64, b: i64) -> SqlResult<f64> {
    if b == 0 { Err(division_by_zero()) } else { Ok(a as f64 / b as f64) }
}

fn from_integer(value: i64) -> SqlResult<i64> {
    value.checked_mul(UNIT).ok_or_else(|| out_of_range("bigint"))
}

fn from_numeric(value: &Numeric) -> SqlResult<i64> {
    numeric::mul(value, &UNIT.into())?.to_integer("bigint")
}

/// A number below a thousand in words.
fn small_words(number: usize) -> String {
    const SMALL: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 10] =
        ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    let rest = number % 100;
    let below = match rest {
        ..20 => SMALL[rest].to_owned(),
        _ if rest.is_multiple_of(10) => TENS[rest / 10].to_owned(),
        _ => format!("{} {}", TENS[rest / 10], SMALL[rest % 10]),
    };
    match (number / 100, rest) {
        (0, _) => below,
        (hundreds, 0) => format!("{} hundred", SMALL[hundreds]),
        (hundreds, 1..20) => format!("{} hundred and {below}", SMALL[hundreds]),
        (hundreds, _) => format!("{} hundred {below}", SMALL[hundreds]),
    }
}

/// A value in words.
fn words(value: i64) -> String {
    const NAMES: [(u64, &str); 6] = [
        (1_000_000_000_000_000, "quadrillion"),
        (1_000_000_000_000, "trillion"),
        (1_000_000_000, "billion"),
        (1_000_000, "million"),
        (1000, "thousand"),
        (1, ""),
    ];
    let (units, cents) = (value.unsigned_abs() / 100, value.unsigned_abs() % 100);
    let mut out = String::from(if value < 0 { "minus " } else { "" });
    for (size, name) in NAMES {
        let part = (units / size % 1000) as usize;
        if part > 0 {
            out.push_str(&small_words(part));
            if !name.is_empty() {
                out.push_str(&format!(" {name} "));
            }
        }
    }
    if units == 0 {
        out.push_str("zero");
    }
    out.push_str(if units == 1 { " dollar and " } else { " dollars and " });
    out.push_str(&small_words(cents as usize));
    out.push_str(if cents == 1 { " cent" } else { " cents" });
    out[..1].make_ascii_uppercase();
    out
}

pub(crate) fn register(table: &mut FnTable) {
    fn cmp(a: i64, b: i64) -> std::cmp::Ordering {
        a.cmp(&b)
    }
    table.add(&compare!(
        i64,
        cmp,
        ["cash_eq", "cash_ne", "cash_lt", "cash_le", "cash_gt", "cash_ge"]
    ));
    table.add(&binary!(i64, i64, "cash_recv", "cash_send"));
    table.add(&[
        ("cash_in", soft!(|t: &str| parse(t))),
        ("cash_out", f!(|v: i64| to_text(v))),
        ("cash_cmp", f!(|a: i64, b: i64| cmp(a, b) as i32)),
        ("cash_pl", f!(|a: i64, b: i64| money(a.checked_add(b))?)),
        ("cash_mi", f!(|a: i64, b: i64| money(a.checked_sub(b))?)),
        ("cash_div_cash", f!(|a: i64, b: i64| ratio(a, b)?)),
        ("cash_mul_flt8", f!(|v: i64, n: f64| multiply(v, n)?)),
        ("flt8_mul_cash", f!(|n: f64, v: i64| multiply(v, n)?)),
        ("cash_div_flt8", f!(|v: i64, n: f64| divide(v, n)?)),
        ("cash_mul_flt4", f!(|v: i64, n: f32| multiply(v, n.into())?)),
        ("flt4_mul_cash", f!(|n: f32, v: i64| multiply(v, n.into())?)),
        ("cash_div_flt4", f!(|v: i64, n: f32| divide(v, n.into())?)),
        ("cash_mul_int8", f!(|v: i64, n: i64| money(v.checked_mul(n))?)),
        ("int8_mul_cash", f!(|n: i64, v: i64| money(v.checked_mul(n))?)),
        ("cash_div_int8", f!(|v: i64, n: i64| divide_integer(v, n)?)),
        ("cash_mul_int4", f!(|v: i64, n: i32| money(v.checked_mul(n.into()))?)),
        ("int4_mul_cash", f!(|n: i32, v: i64| money(v.checked_mul(n.into()))?)),
        ("cash_div_int4", f!(|v: i64, n: i32| divide_integer(v, n.into())?)),
        ("cash_mul_int2", f!(|v: i64, n: i16| money(v.checked_mul(n.into()))?)),
        ("int2_mul_cash", f!(|n: i16, v: i64| money(v.checked_mul(n.into()))?)),
        ("cash_div_int2", f!(|v: i64, n: i16| divide_integer(v, n.into())?)),
        ("cashlarger", f!(|a: i64, b: i64| a.max(b))),
        ("cashsmaller", f!(|a: i64, b: i64| a.min(b))),
        ("cash_words", f!(|v: i64| words(v))),
        ("cash_numeric", f!(|v: i64| numeric::scaled(v.into(), DECIMALS))),
        ("numeric_cash", soft!(|v: Numeric| from_numeric(&v))),
        ("int4_cash", soft!(|v: i32| from_integer(v.into()))),
        ("int8_cash", soft!(|v: i64| from_integer(v))),
    ]);
}
