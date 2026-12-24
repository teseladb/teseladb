//! The numbers of the paths: how they are read and written.

/// The digits after the point that count, without the zeros they start with.
const DIGITS: u32 = 20;

/// The most an exponent grows while it is read.
const LARGEST_EXPONENT: i32 = 1_000_000;

/// The number a text starts with and how many bytes it has.
pub(super) fn scan(text: &str) -> Option<(f64, usize)> {
    let bytes = text.as_bytes();
    let digit = |at: usize| bytes.get(at).filter(|b| b.is_ascii_digit()).map(|b| b - b'0');
    let mut at = 0;
    let mut value = 0.0;
    while let Some(d) = digit(at) {
        value = value * 10.0 + f64::from(d);
        at += 1;
    }
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        if at == 1 && digit(at).is_none() {
            return None;
        }
        let mut places = 0;
        while digit(at) == Some(0) {
            places += 1;
            at += 1;
        }
        let last = places + DIGITS;
        let mut fraction = 0.0;
        while let Some(d) = digit(at).filter(|_| places < last) {
            fraction = fraction * 10.0 + f64::from(d);
            places += 1;
            at += 1;
        }
        value += fraction / 10_f64.powf(f64::from(places));
        while digit(at).is_some() {
            at += 1;
        }
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        at += 1;
        let is_negative = bytes.get(at) == Some(&b'-');
        if matches!(bytes.get(at), Some(b'-' | b'+')) {
            at += 1;
        }
        let mut exponent = 0;
        while let Some(d) = digit(at) {
            if exponent < LARGEST_EXPONENT {
                exponent = exponent * 10 + i32::from(d);
            }
            at += 1;
        }
        value *= 10_f64.powf(f64::from(if is_negative { -exponent } else { exponent }));
    }
    Some((value, at))
}

/// The number a whole text is; NaN if it is none.
pub(super) fn of_text(text: &str) -> f64 {
    let blanks = [' ', '\t', '\n', '\r'];
    let text = text.trim_matches(blanks);
    let (is_negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None if text.starts_with(|c: char| c.is_ascii_digit() || c == '.') => (false, text),
        None => return f64::NAN,
    };
    match scan(digits) {
        Some((value, length)) if length == digits.len() => {
            if is_negative {
                -value
            } else {
                value
            }
        }
        _ => f64::NAN,
    }
}

/// The text of a number: up to 15 digits, and with an exponent if it is very big or very small.
pub(in crate::xml) fn to_text(value: f64) -> String {
    const LARGEST: f64 = 1e9;
    const SMALLEST: f64 = 1e-5;
    const PRECISION: usize = 15;
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    if value > f64::from(i32::MIN) && value < f64::from(i32::MAX) && value == value.trunc() {
        return (value as i32).to_string();
    }
    let size = value.abs();
    if !(SMALLEST..=LARGEST).contains(&size) {
        let text = format!("{value:.*e}", PRECISION - 1);
        let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let (sign, exponent) = match exponent.strip_prefix('-') {
            Some(exponent) => ('-', exponent),
            None => ('+', exponent),
        };
        return format!("{}e{sign}{exponent:0>2}", without_zeros(digits));
    }
    // The digits before the point, less one.
    let whole = size.log10() as i32;
    let places = if whole > 0 {
        PRECISION - 1 - whole as usize
    } else {
        PRECISION + whole.unsigned_abs() as usize
    };
    without_zeros(&format!("{value:.places$}")).to_owned()
}

fn without_zeros(text: &str) -> &str {
    text.trim_end_matches('0').trim_end_matches('.')
}
