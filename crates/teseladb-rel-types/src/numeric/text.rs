//! Translated from utils/adt/numeric.c of the reference (see NOTICE): numbers from their text and to it, and the
//! precision and scale of a column.

use std::fmt::Write;

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::arith::{add_var, div_var, mul_var};
use super::math::power_of_ten;
use super::var::{DEC_DIGITS, Kind, Numeric, WEIGHT_MAX, overflow};
use super::{MAX_PRECISION, MAX_SCALE, MIN_SCALE};
use crate::numutils::skip_spaces;
use crate::support::{bad_parameter, bad_syntax};

/// A number at the start of a text and the rest, or `None` if it is not one.
type Read<'a> = Option<SqlResult<(Numeric, &'a [u8])>>;

/// Reads digits, with an underscore allowed before each one, and gives those read and the rest.
fn digits(text: &[u8], radix: u32) -> Option<(Vec<u8>, &[u8])> {
    let digit = |at: usize| text.get(at).and_then(|b| (*b as char).to_digit(radix));
    let (mut out, mut at) = (Vec::new(), 0);
    loop {
        if let Some(d) = digit(at) {
            out.push(d as u8);
            at += 1;
        } else if text.get(at) == Some(&b'_') {
            at += 1;
            digit(at)?;
        } else {
            return Some((out, &text[at..]));
        }
    }
}

/// The exponent of a decimal number, after its `e`. An overflow is told before an error in what follows it.
fn exponent(text: &[u8]) -> Option<SqlResult<(i32, &[u8])>> {
    let (negative, text) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    };
    let digit = |at: usize| text.get(at).filter(|b| b.is_ascii_digit()).map(|b| b - b'0');
    digit(0)?;
    let (mut value, mut at) = (0i64, 0);
    loop {
        if let Some(d) = digit(at) {
            value = value * 10 + i64::from(d);
            at += 1;
            if value > i64::from(i32::MAX / 2) {
                return Some(Err(overflow()));
            }
        } else if text.get(at) == Some(&b'_') {
            at += 1;
            digit(at)?;
        } else {
            let value = if negative { -value } else { value };
            return Some(Ok((value as i32, &text[at..])));
        }
    }
}

/// A decimal number at the start of a text, its sign already read.
fn decimal(text: &[u8]) -> Read<'_> {
    if text.first() == Some(&b'_') {
        return None;
    }
    let (mut all, mut rest) = digits(text, 10)?;
    let whole = all.len() as i32;
    if let [b'.', after @ ..] = rest {
        if after.first() == Some(&b'_') {
            return None;
        }
        let (decimals, after) = digits(after, 10)?;
        all.extend(decimals);
        rest = after;
    }
    if all.is_empty() {
        return None;
    }
    // The weight of the first decimal digit plus one, and the decimals.
    let (mut before, mut dscale) = (whole, all.len() as i32 - whole);
    if let [b'e' | b'E', after @ ..] = rest {
        let (exponent, after) = match exponent(after)? {
            Ok(read) => read,
            Err(e) => return Some(Err(e)),
        };
        (before, dscale, rest) = (before + exponent, (dscale - exponent).max(0), after);
    }
    let weight = (before + DEC_DIGITS - 1).div_euclid(DEC_DIGITS) - 1;
    let offset = (weight + 1) * DEC_DIGITS - before;
    let mut padded = vec![0; offset as usize];
    padded.append(&mut all);
    padded.resize(padded.len().next_multiple_of(DEC_DIGITS as usize), 0);
    let group = |d: &[u8]| d.iter().fold(0, |n, d| n * 10 + i16::from(*d));
    let number = padded.chunks(DEC_DIGITS as usize).map(group).collect();
    Some(Ok((Numeric::finite(false, weight, dscale, number), rest)))
}

/// An integer in a base that is a power of two at the start of a text.
fn other_base(text: &[u8], radix: u32) -> Read<'_> {
    let (digits, rest) = digits(text, radix)?;
    if digits.is_empty() {
        return None;
    }
    // As many digits as fit in 60 bits at a time.
    let bits = radix.ilog2() as usize;
    let mut value = Numeric::ZERO;
    for block in digits.chunks(60 / bits) {
        let factor = Numeric::from(1i64 << (block.len() * bits));
        let number = block.iter().fold(0i64, |n, d| (n << bits) | i64::from(*d));
        value = add_var(&mul_var(&value, &factor, 0), &Numeric::from(number));
        if value.weight > WEIGHT_MAX {
            return Some(Err(overflow()));
        }
    }
    Some(Ok((value, rest)))
}

fn starts_with(text: &[u8], word: &str) -> bool {
    text.get(..word.len()).is_some_and(|t| t.eq_ignore_ascii_case(word.as_bytes()))
}

/// A value from its text, in a column of this type modifier, -1 if it has none.
pub fn parse(text: &str, typmod: i32) -> SqlResult<Numeric> {
    let bad = || bad_syntax("numeric", text);
    let bytes = skip_spaces(text.as_bytes());
    let (negative, number) = match bytes {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, bytes),
    };
    let (mut value, rest) = match number {
        [b'0', b'x' | b'X', rest @ ..] => other_base(rest, 16).ok_or_else(bad)??,
        [b'0', b'o' | b'O', rest @ ..] => other_base(rest, 8).ok_or_else(bad)??,
        [b'0', b'b' | b'B', rest @ ..] => other_base(rest, 2).ok_or_else(bad)??,
        [b'0'..=b'9' | b'.', ..] => decimal(number).ok_or_else(bad)??,
        _ if starts_with(bytes, "nan") => (Numeric::NAN, &bytes[3..]),
        _ if starts_with(number, "infinity") => (Numeric::INFINITY, &number[8..]),
        _ if starts_with(number, "inf") => (Numeric::INFINITY, &number[3..]),
        _ => return Err(bad()),
    };
    if !skip_spaces(rest).is_empty() {
        return Err(bad());
    }
    if negative {
        value = value.negated();
    }
    value.to_typmod(typmod)?.fit()
}

/// The type modifier of a precision and a scale.
pub fn make_typmod(precision: i32, scale: i32) -> SqlResult<i32> {
    if !(1..=MAX_PRECISION).contains(&precision) {
        return Err(bad_parameter(format!(
            "NUMERIC precision {precision} must be between 1 and {MAX_PRECISION}"
        )));
    }
    if !(MIN_SCALE..=MAX_SCALE).contains(&scale) {
        return Err(bad_parameter(format!(
            "NUMERIC scale {scale} must be between {MIN_SCALE} and {MAX_SCALE}"
        )));
    }
    Ok(((precision << 16) | (scale & 0x7ff)) + 4)
}

/// The precision and the scale of a type modifier.
pub fn typmod_parts(typmod: i32) -> Option<(i32, i32)> {
    let value = typmod.checked_sub(4).filter(|v| *v >= 0)?;
    Some(((value >> 16) & 0xffff, ((value & 0x7ff) ^ 1024) - 1024))
}

impl Numeric {
    /// The value in a column of this type modifier.
    pub fn to_typmod(mut self, typmod: i32) -> SqlResult<Numeric> {
        let Some((precision, scale)) = typmod_parts(typmod) else { return Ok(self) };
        let error = |detail: String| {
            Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, "numeric field overflow")
                .detail(format!("A field with precision {precision}, scale {scale} {detail}")))
        };
        match self.kind {
            Kind::NaN => return Ok(self),
            Kind::Infinity => return error("cannot hold an infinite value.".into()),
            Kind::Finite => {}
        }
        let most = precision - scale;
        self.round(scale);
        self.dscale = self.dscale.max(0);
        if self.magnitude().is_some_and(|m| m + 1 > most) {
            let limit = if most == 0 { "1".into() } else { format!("10^{most}") };
            return error(format!("must round to an absolute value less than {limit}."));
        }
        Ok(self)
    }

    /// The power of ten of its first decimal digit, none for zero.
    pub(crate) fn magnitude(&self) -> Option<i32> {
        self.digits.first().map(|d| self.weight * DEC_DIGITS + d.unsigned_abs().ilog10() as i32)
    }

    /// Its text.
    pub fn to_text(&self) -> String {
        match self.kind {
            Kind::NaN => return "NaN".into(),
            Kind::Infinity if self.negative => return "-Infinity".into(),
            Kind::Infinity => return "Infinity".into(),
            Kind::Finite => {}
        }
        let mut out = String::from(if self.negative { "-" } else { "" });
        let first = if self.weight < 0 { 0 } else { self.digit(0) };
        // Writing to a string cannot fail.
        let _ = write!(out, "{first}");
        for at in 1..=self.weight {
            let _ = write!(out, "{:04}", self.digit(at));
        }
        if self.dscale > 0 {
            out.push('.');
            let end = out.len() + self.dscale as usize;
            for at in 1..=(self.dscale + DEC_DIGITS - 1) / DEC_DIGITS {
                let _ = write!(out, "{:04}", self.digit(self.weight + at));
            }
            out.truncate(end);
        }
        out
    }

    /// Its text without the zeros at the end of its decimals.
    pub fn to_short_text(&self) -> String {
        let text = self.to_text();
        if !text.contains('.') {
            return text;
        }
        text.trim_end_matches('0').trim_end_matches('.').into()
    }

    /// Its text in scientific notation with these decimals.
    pub fn to_scientific(&self, rscale: i32) -> SqlResult<String> {
        if self.is_special() {
            return Ok(self.to_text());
        }
        let exponent = self.magnitude().unwrap_or(0);
        let digits = div_var(self, &power_of_ten(exponent), rscale.max(0), true)?;
        Ok(format!("{}e{exponent:+03}", digits.to_text()))
    }

    /// The nearest number of eight bytes, infinite if it is too large.
    pub fn to_f64(&self) -> f64 {
        match self.kind {
            Kind::NaN => f64::NAN,
            Kind::Infinity if self.negative => f64::NEG_INFINITY,
            Kind::Infinity => f64::INFINITY,
            Kind::Finite => self.to_text().parse().unwrap_or(f64::NAN),
        }
    }

    /// The value a floating point number writes with these significant digits.
    pub fn from_f64(value: f64, digits: usize) -> SqlResult<Numeric> {
        if value.is_nan() {
            return Ok(Numeric::NAN);
        }
        if value.is_infinite() {
            return Ok(if value < 0.0 { Numeric::NEG_INFINITY } else { Numeric::INFINITY });
        }
        let text = format!("{:.*e}", digits - 1, value);
        let Some((mantissa, exponent)) = text.split_once('e') else {
            return Err(SqlError::internal("a floating point number without an exponent"));
        };
        let mantissa =
            if mantissa.contains('.') { mantissa.trim_end_matches('0') } else { mantissa };
        parse(&format!("{}e{exponent}", mantissa.trim_end_matches('.')), -1)
    }
}
