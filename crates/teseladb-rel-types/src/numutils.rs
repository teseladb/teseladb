//! Translated from utils/adt/numutils.c of the reference (see NOTICE): text to integers.

use teseladb_rel_core::SqlResult;

use crate::support::{bad_syntax, text_out_of_range};

/// Whether C takes the byte as a space.
pub fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// The text without the spaces C skips before it.
pub fn skip_spaces(text: &[u8]) -> &[u8] {
    let start = text.iter().position(|b| !is_space(*b)).unwrap_or(text.len());
    &text[start..]
}

/// The base a text starts to be written in, `0x`, `0o` or `0b`, and the rest.
fn base(text: &[u8]) -> (u32, &[u8]) {
    match text {
        [b'0', b'x' | b'X', rest @ ..] => (16, rest),
        [b'0', b'o' | b'O', rest @ ..] => (8, rest),
        [b'0', b'b' | b'B', rest @ ..] => (2, rest),
        _ => (10, text),
    }
}

/// An integer between `-min` and `max`, with a sign, a base and underscores between its digits.
fn parse(text: &str, type_name: &str, min: u64, max: u64) -> SqlResult<i64> {
    let bytes = skip_spaces(text.as_bytes());
    let (negative, bytes) = match bytes {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, bytes),
    };
    let (radix, digits) = base(bytes);
    let (mut value, mut at) = (0u64, 0);
    let digit = |at: usize| digits.get(at).and_then(|b| (*b as char).to_digit(radix));
    loop {
        if let Some(d) = digit(at) {
            // What the reference checks before each digit: that the value so far can be multiplied.
            if value > min / u64::from(radix) {
                return Err(text_out_of_range(type_name, text));
            }
            value = value * u64::from(radix) + u64::from(d);
            at += 1;
        } else if digits.get(at) == Some(&b'_') && (at > 0 || radix != 10) {
            at += 1;
            if digit(at).is_none() {
                return Err(bad_syntax(type_name, text));
            }
        } else {
            break;
        }
    }
    if at == 0 || !skip_spaces(&digits[at..]).is_empty() {
        return Err(bad_syntax(type_name, text));
    }
    if value > if negative { min } else { max } {
        return Err(text_out_of_range(type_name, text));
    }
    Ok(if negative { (value as i64).wrapping_neg() } else { value as i64 })
}

/// `smallint` from its text.
pub fn parse_i16(text: &str) -> SqlResult<i16> {
    parse(text, "smallint", 1 << 15, i16::MAX as u64).map(|v| v as i16)
}

/// `integer` from its text.
pub fn parse_i32(text: &str) -> SqlResult<i32> {
    parse(text, "integer", 1 << 31, i32::MAX as u64).map(|v| v as i32)
}

/// `bigint` from its text.
pub fn parse_i64(text: &str) -> SqlResult<i64> {
    parse(text, "bigint", 1 << 63, i64::MAX as u64)
}

/// What `strtoul` reads at the start of a text: the value, `None` when it does not fit, and the bytes it took. No digits
/// is no bytes.
pub fn strtou64(text: &[u8], radix: u32) -> (Option<u64>, usize) {
    let start = text.len() - skip_spaces(text).len();
    let (negative, mut at) = match text.get(start) {
        Some(b'-') => (true, start + 1),
        Some(b'+') => (false, start + 1),
        _ => (false, start),
    };
    let digit = |at: usize, radix: u32| text.get(at).and_then(|b| (*b as char).to_digit(radix));
    let hex = text.get(at) == Some(&b'0')
        && matches!(text.get(at + 1), Some(b'x' | b'X'))
        && digit(at + 2, 16).is_some();
    let radix = match radix {
        0 if hex => 16,
        0 if text.get(at) == Some(&b'0') => 8,
        0 => 10,
        r => r,
    };
    if radix == 16 && hex {
        at += 2;
    }
    let first = at;
    let mut value = Some(0u64);
    while let Some(d) = digit(at, radix) {
        value = value.and_then(|v| v.checked_mul(radix.into())?.checked_add(d.into()));
        at += 1;
    }
    if at == first {
        return (Some(0), 0);
    }
    (value.map(|v| if negative { v.wrapping_neg() } else { v }), at)
}

fn unsigned<'a>(text: &'a str, type_name: &str) -> SqlResult<(u64, &'a str)> {
    let (value, length) = strtou64(text.as_bytes(), 0);
    if length == 0 {
        return Err(bad_syntax(type_name, text));
    }
    let value = value.ok_or_else(|| text_out_of_range(type_name, text))?;
    Ok((value, &text[length..]))
}

fn only_spaces(text: &str, rest: &str, type_name: &str) -> SqlResult<()> {
    if skip_spaces(rest.as_bytes()).is_empty() {
        return Ok(());
    }
    Err(bad_syntax(type_name, text))
}

/// An identifier at the start of a text and what follows it.
pub fn parse_u32_prefix<'a>(text: &'a str, type_name: &str) -> SqlResult<(u32, &'a str)> {
    let (value, rest) = unsigned(text, type_name)?;
    // A negative number is taken as the same four bytes without a sign.
    if value > u64::from(u32::MAX) && value as i64 != i64::from(value as i32) {
        return Err(text_out_of_range(type_name, text));
    }
    Ok((value as u32, rest))
}

/// An identifier of four bytes from its text.
pub fn parse_u32(text: &str, type_name: &str) -> SqlResult<u32> {
    let (value, rest) = unsigned(text, type_name)?;
    only_spaces(text, rest, type_name)?;
    if value > u64::from(u32::MAX) && value as i64 != i64::from(value as i32) {
        return Err(text_out_of_range(type_name, text));
    }
    Ok(value as u32)
}

/// An identifier of eight bytes from its text.
pub fn parse_u64(text: &str, type_name: &str) -> SqlResult<u64> {
    let (value, rest) = unsigned(text, type_name)?;
    only_spaces(text, rest, type_name)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::states;

    #[test]
    fn integers_take_bases_signs_and_underscores() {
        assert_eq!(parse_i32(" -0x7fff_ffff ").unwrap(), -0x7fff_ffff);
        assert_eq!(parse_i32("0b100101").unwrap(), 37);
        assert_eq!(parse_i32("0o273").unwrap(), 187);
        assert_eq!(parse_i32("0x_42F").unwrap(), 0x42f);
        assert_eq!(parse_i64("-9223372036854775808").unwrap(), i64::MIN);
        assert_eq!(parse_i16("-0b1000000000000000").unwrap(), i16::MIN);
        for bad in ["", "  ", "0x", "0b2", "1 2", "_1", "1__2", "1_", "- 1", "34.5"] {
            assert_eq!(parse_i32(bad).unwrap_err().code, states::INVALID_TEXT_REPRESENTATION);
        }
        for big in ["2147483648", "-2147483649", "0x80000000", "99999999999999999999999x"] {
            assert_eq!(parse_i32(big).unwrap_err().code, states::NUMERIC_VALUE_OUT_OF_RANGE);
        }
    }

    #[test]
    fn identifiers_wrap_as_the_c_library_does() {
        assert_eq!(parse_u32(" -1040 ", "oid").unwrap(), 4_294_966_256);
        assert_eq!(parse_u32("010", "oid").unwrap(), 8);
        assert_eq!(parse_u32("0xffffffff", "xid").unwrap(), u32::MAX);
        assert!(parse_u32("-23582358720398502385", "oid").is_err());
        assert!(parse_u32("    - 500", "oid").is_err());
        assert!(parse_u32("32958209582039852935", "oid").is_err());
        assert_eq!(parse_u64("-1", "xid8").unwrap(), u64::MAX);
    }
}
