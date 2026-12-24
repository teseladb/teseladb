//! Floating point numbers from their text, as `strtod` reads it, and to it: the shortest one that gives the same number
//! or `%g` with a number of digits.

use teseladb_rel_core::{SqlError, SqlResult, states};

use crate::numutils::skip_spaces;
use crate::support::bad_syntax;

/// How long the decimal number at the start of a text is.
fn decimal_length(text: &[u8]) -> usize {
    let digits = |from: usize| text[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let whole = digits(0);
    let mut length = whole;
    if text.get(length) == Some(&b'.') {
        let decimals = digits(length + 1);
        if whole + decimals == 0 {
            return 0;
        }
        length += 1 + decimals;
    }
    if length > 0 && matches!(text.get(length), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(text.get(length + 1), Some(b'+' | b'-')));
        let exponent = digits(length + 1 + sign);
        if exponent > 0 {
            length += 1 + sign + exponent;
        }
    }
    length
}

/// A hexadecimal number after its `0x`, with the bytes it takes.
fn hexadecimal(text: &[u8]) -> Option<(f64, usize)> {
    let (mut mantissa, mut exponent, mut at) = (0u64, 0i32, 0);
    let (mut any, mut point, mut lost) = (false, false, false);
    loop {
        match text.get(at) {
            Some(b'.') if !point => point = true,
            Some(b) => {
                let Some(d) = (*b as char).to_digit(16) else { break };
                any = true;
                if mantissa >> 59 == 0 {
                    mantissa = mantissa << 4 | u64::from(d);
                    exponent -= if point { 4 } else { 0 };
                } else {
                    lost |= d != 0;
                    exponent += if point { 0 } else { 4 };
                }
            }
            None => break,
        }
        at += 1;
    }
    if !any {
        return None;
    }
    if matches!(text.get(at), Some(b'p' | b'P')) {
        let negative = text.get(at + 1) == Some(&b'-');
        let from = at + 1 + usize::from(matches!(text.get(at + 1), Some(b'+' | b'-')));
        let digits = text[from..].iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 {
            let value = text[from..from + digits]
                .iter()
                .fold(0i32, |n, b| n.saturating_mul(10).saturating_add(i32::from(b - b'0')));
            exponent = exponent.saturating_add(if negative { -value } else { value });
            at = from + digits;
        }
    }
    Some((scale(mantissa | u64::from(lost), exponent), at))
}

/// `mantissa * 2 ^ exponent`, rounded once.
fn scale(mantissa: u64, exponent: i32) -> f64 {
    let top = 64 - mantissa.leading_zeros() as i32;
    // Below this exponent the number has fewer bits than the others.
    let spare = (-1074 - exponent).max(top - 53);
    if mantissa == 0 || spare <= 0 {
        return times_power(mantissa as f64, exponent);
    }
    if spare > 64 {
        return 0.0;
    }
    let wide = u128::from(mantissa);
    let (kept, half) = (wide >> spare, 1u128 << (spare - 1));
    let rest = wide - (kept << spare);
    let kept = kept + u128::from(rest > half || (rest == half && kept & 1 == 1));
    times_power(kept as f64, exponent + spare)
}

/// `value * 2 ^ exponent` in two steps, as the power can be out of range with a result that is not.
fn times_power(value: f64, exponent: i32) -> f64 {
    let step = exponent.clamp(-1000, 1000);
    value * 2f64.powi(step) * 2f64.powi((exponent - step).clamp(-1000, 1000))
}

/// What `strtod` read: the number, whether it is out of range and the bytes it took.
fn read(text: &[u8], single: bool) -> Option<(f64, bool, usize)> {
    let (negative, sign) = match text.first() {
        Some(b'-') => (true, 1),
        Some(b'+') => (false, 1),
        _ => (false, 0),
    };
    let rest = &text[sign..];
    let word = |w: &str| rest.get(..w.len()).is_some_and(|t| t.eq_ignore_ascii_case(w.as_bytes()));
    let signed = |v: f64| if negative { -v } else { v };
    for (name, value) in [("nan", f64::NAN), ("infinity", f64::INFINITY), ("inf", f64::INFINITY)] {
        if word(name) {
            let payload = if value.is_nan() { payload_length(&rest[name.len()..]) } else { 0 };
            return Some((signed(value), false, sign + name.len() + payload));
        }
    }
    if let [b'0', b'x' | b'X', digits @ ..] = rest
        && let Some((value, length)) = hexadecimal(digits)
    {
        let value = if single { f64::from(value as f32) } else { value };
        let zeros = digits[..length].iter().take_while(|b| !matches!(b, b'p' | b'P'));
        let zero = zeros.clone().all(|b| matches!(b, b'0' | b'.'));
        let bad = value.is_infinite() || (value == 0.0 && !zero);
        return Some((signed(value), bad, sign + 2 + length));
    }
    let length = decimal_length(rest);
    let number = std::str::from_utf8(rest.get(..length)?).ok().filter(|t| !t.is_empty())?;
    let value: f64 =
        if single { number.parse::<f32>().ok()?.into() } else { number.parse().ok()? };
    let mantissa = number.split(['e', 'E']).next().unwrap_or_default();
    let zero = mantissa.bytes().all(|b| matches!(b, b'0' | b'.'));
    Some((signed(value), value.is_infinite() || (value == 0.0 && !zero), sign + length))
}

/// A number at the start of a text and what follows it and its spaces. The error names the whole text.
fn prefix<'a>(
    text: &'a str,
    single: bool,
    type_name: &str,
    whole: &str,
) -> SqlResult<(f64, &'a str)> {
    let text = &text[text.len() - skip_spaces(text.as_bytes()).len()..];
    let Some((value, out_of_range, length)) = read(text.as_bytes(), single) else {
        return Err(bad_syntax(type_name, whole));
    };
    if out_of_range {
        let of = if single { "real" } else { "double precision" };
        let message = format!("\"{}\" is out of range for type {of}", &text[..length]);
        return Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message));
    }
    let rest = &text[length..];
    Ok((value, &rest[rest.len() - skip_spaces(rest.as_bytes()).len()..]))
}

/// A number of eight bytes at the start of a value of another type.
pub fn parse_f64_prefix<'a>(
    text: &'a str,
    type_name: &str,
    whole: &str,
) -> SqlResult<(f64, &'a str)> {
    prefix(text, false, type_name, whole)
}

/// The number at the start of a text and what follows it. One that does not fit is none.
pub fn read_double(text: &str) -> Option<(f64, &str)> {
    let (value, is_out_of_range, length) = read(text.as_bytes(), false)?;
    (!is_out_of_range).then(|| (value, &text[length..]))
}

/// The `real` at the start of a text, what follows it and whether it is out of range, in which case it is zero or infinite.
pub fn read_real(text: &str) -> Option<(f32, &str, bool)> {
    let (value, is_out_of_range, length) = read(text.as_bytes(), true)?;
    Some((value as f32, &text[length..], is_out_of_range))
}

/// `%g` of any number, with six significant digits and at least two characters.
pub(crate) fn short(value: f64) -> String {
    match special(value) {
        Some(name) => name.into(),
        None => format!("{:0>2}", percent_g(value, 6)),
    }
}

/// `double precision` from its text.
pub fn parse_f64(text: &str) -> SqlResult<f64> {
    match prefix(text, false, "double precision", text)? {
        (value, "") => Ok(value),
        _ => Err(bad_syntax("double precision", text)),
    }
}

/// `real` from its text.
pub fn parse_f32(text: &str) -> SqlResult<f32> {
    match prefix(text, true, "real", text)? {
        (value, "") => Ok(value as f32),
        _ => Err(bad_syntax("real", text)),
    }
}

/// `%g` of a finite number with this many significant digits.
pub fn percent_g(value: f64, digits: usize) -> String {
    let digits = digits.max(1);
    let text = format!("{:.*e}", digits - 1, value);
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if exponent < -4 || exponent >= digits as i32 {
        let mantissa = if mantissa.contains('.') {
            mantissa.trim_end_matches('0').trim_end_matches('.')
        } else {
            mantissa
        };
        return format!("{mantissa}e{exponent:+03}");
    }
    let text = format!("{:.*}", (digits as i32 - 1 - exponent) as usize, value);
    if text.contains('.') {
        return text.trim_end_matches('0').trim_end_matches('.').into();
    }
    text
}

/// How long the letters and digits in parentheses that can follow a NaN are. They mean nothing.
fn payload_length(text: &[u8]) -> usize {
    let [b'(', inside @ ..] = text else { return 0 };
    let is_part = |b: &&u8| b.is_ascii_alphanumeric() || **b == b'_';
    let length = inside.iter().take_while(is_part).count();
    if inside.get(length) == Some(&b')') { length + 2 } else { 0 }
}

/// The names of the numbers that are not finite.
fn special(value: f64) -> Option<&'static str> {
    if value.is_nan() {
        return Some("NaN");
    }
    value.is_infinite().then_some(if value < 0.0 { "-Infinity" } else { "Infinity" })
}

/// Whether `digits * 10 ^ exponent` is half way between a number and one of its neighbours, `odd * 2 ^ power`, in which
/// case the reference takes more digits.
fn is_half_way(digits: u64, exponent: i32, odd: u64, power: i32) -> bool {
    let twos = digits.trailing_zeros();
    let fives = |n: u32| 5u128.checked_pow(n);
    if twos as i32 + exponent != power {
        return false;
    }
    let digits = u128::from(digits >> twos);
    let (left, right) = if exponent >= 0 {
        (fives(exponent as u32).and_then(|f| f.checked_mul(digits)), Some(u128::from(odd)))
    } else {
        (Some(digits), fives(exponent.unsigned_abs()).and_then(|f| f.checked_mul(odd.into())))
    };
    left.is_some() && left == right
}

/// The digits of the shortest text of a number and its decimal exponent.
fn shortest(text: &str) -> (String, i32) {
    let (mantissa, exponent) = text.split_once('e').unwrap_or((text, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    (digits, exponent.parse().unwrap_or(0))
}

macro_rules! shortest_text {
    ($name:ident, $type:ident, $mantissa:literal, $bias:literal, $fixed:literal) => {
        /// The shortest text that gives the same number, never one that is only as near to it as to its neighbour.
        fn $name(value: $type) -> String {
            let sign = if value.is_sign_negative() { "-" } else { "" };
            if value == 0.0 {
                return format!("{sign}0");
            }
            let bits = value.abs().to_bits();
            let fraction = u64::from(bits & ((1 << $mantissa) - 1));
            let biased = (bits >> $mantissa) as i32;
            let whole = fraction | if biased > 0 { 1 << $mantissa } else { 0 };
            let power = biased.max(1) - $bias - $mantissa - 1;
            // Whether some digits are as near to the number as to its neighbour, the one before or the one after. The number
            // before a power of two is nearer than the one after it.
            let is_shared = |number: u64, unit: i32| {
                let below = if fraction == 0 && biased > 1 {
                    is_half_way(number, unit, 4 * whole - 1, power - 1)
                } else {
                    is_half_way(number, unit, 2 * whole - 1, power)
                };
                below || is_half_way(number, unit, 2 * whole + 1, power)
            };
            let mut length = 0;
            let (mut digits, mut exponent) = shortest(&format!("{:e}", value.abs()));
            loop {
                let number: u64 = digits.parse().unwrap_or(0);
                let unit = exponent + 1 - digits.len() as i32;
                if is_shared(number, unit) {
                    length = digits.len().max(length + 1);
                    (digits, exponent) = shortest(&format!("{:.*e}", length, value.abs()));
                    continue;
                }
                // Of two texts that are as near to the number, the one whose last digit is even.
                let zeros = whole.trailing_zeros();
                let is_tie = number % 2 == 1
                    && is_half_way(2 * number - 1, unit, whole >> zeros, power + 2 + zeros as i32);
                let even = number - 1;
                if is_tie
                    && !is_shared(even, unit)
                    && format!("{even}e{unit}").parse() == Ok(value.abs())
                {
                    digits = even.to_string();
                }
                break;
            }
            sign.to_owned() + &place(&digits, exponent, $fixed)
        }
    };
}
shortest_text!(shortest_f32, f32, 23, 127, 6);
shortest_text!(shortest_f64, f64, 52, 1023, 15);

/// Digits with their point, in scientific notation when it is far from them.
fn place(digits: &str, exponent: i32, fixed: i32) -> String {
    let (first, rest) = digits.split_at(1);
    if !(-4..fixed).contains(&exponent) {
        let point = if rest.is_empty() { "" } else { "." };
        return format!("{first}{point}{rest}e{exponent:+03}");
    }
    if exponent < 0 {
        return format!("0.{}{digits}", "0".repeat((-exponent - 1) as usize));
    }
    let whole = exponent as usize + 1;
    if digits.len() <= whole {
        return format!("{digits}{}", "0".repeat(whole - digits.len()));
    }
    format!("{}.{}", &digits[..whole], &digits[whole..])
}

/// The text of a `real` with this setting of `extra_float_digits`.
pub fn format_f32(value: f32, extra: i64) -> String {
    match special(value.into()) {
        Some(name) => name.into(),
        None if extra > 0 => shortest_f32(value),
        None => percent_g(value.into(), (6 + extra).max(1) as usize),
    }
}

/// The text of a `double precision` with this setting of `extra_float_digits`.
pub fn format_f64(value: f64, extra: i64) -> String {
    match special(value) {
        Some(name) => name.into(),
        None if extra > 0 => shortest_f64(value),
        None => percent_g(value, (15 + extra).max(1) as usize),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_the_shortest_that_are_nearest() {
        for (bits, text) in [
            (0x4430_0000_0000_0000u64, "2.9514790517935283e+20"),
            (0x3d30_0000_0000_0000, "5.684341886080802e-14"),
            (0x0000_0000_0000_0001, "5e-324"),
            (0x7fef_ffff_ffff_ffff, "1.7976931348623157e+308"),
            (0x8000_0000_0000_0000, "-0"),
        ] {
            assert_eq!(format_f64(f64::from_bits(bits), 1), text);
        }
        assert_eq!(format_f64(842_521_254_748_338.0 + 0.25, 1), "842521254748338.2");
        assert_eq!(format_f64(924_408_864_755_640.0 + 0.25, 1), "924408864755640.2");
        assert_eq!(format_f64(100_000_000_000_000.0, 1), "100000000000000");
        assert_eq!(format_f64(1e15, 1), "1e+15");
        assert_eq!(format_f64(0.00001, 1), "1e-05");
        assert_eq!(format_f64(-1234.5, 1), "-1234.5");
        assert_eq!(format_f32(1e6, 1), "1e+06");
        assert_eq!(format_f32(123_456.0, 1), "123456");
        assert_eq!(format_f64(1.234_567_890_123_4e200, 0), "1.2345678901234e+200");
        assert_eq!(format_f64(2.0, -15), "2");
    }

    #[test]
    fn numbers_are_read_as_the_c_library_does() {
        assert_eq!(parse_f64(" 0x1.8p1 ").unwrap(), 3.0);
        assert_eq!(parse_f64("0x1p-1074").unwrap(), 5e-324);
        assert_eq!(parse_f64("0x1.fffffffffffff8p0").unwrap(), 2.0);
        assert!(parse_f64("-iNf").unwrap().is_infinite());
        for good in ["  NAN  ", "NaN(1)", "nan(a_9) ", "NaN()"] {
            assert!(parse_f64(good).unwrap().is_nan(), "{good}");
        }
        for bad in ["NaN(", "NaN(-2)", "inf(1)"] {
            assert!(parse_f64(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_f64(".5e1").unwrap(), 5.0);
        for bad in
            ["", "   ", "xyz", "5.0.0", "5 . 0", "    - 3.0", "1e", ".", "N A N", "INFINITY    x"]
        {
            let error = parse_f64(bad).unwrap_err();
            assert_eq!(error.code, states::INVALID_TEXT_REPRESENTATION, "{bad}");
        }
        for bad in ["10e400", "-10e-400", "0x1p2000"] {
            let error = parse_f64(bad).unwrap_err();
            assert_eq!(
                error.message,
                format!("\"{bad}\" is out of range for type double precision")
            );
        }
        assert!(parse_f32("1e39").is_err() && parse_f32("1e-46").is_err());
    }
}
