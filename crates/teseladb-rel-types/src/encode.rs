//! Translated from utils/adt/encode.c of the reference (see NOTICE): bytes as text in hexadecimal, base 64, base 32 and with
//! escapes (029 FR-004).

use teseladb_rel_core::{FnTable, SqlError, SqlResult, states};

use crate::support::{bad_parameter, f};

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const BASE32: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
/// The characters of a line of base 64.
const LINE: usize = 76;

/// Bytes in hexadecimal.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// What is left of a text without the spaces, which every form ignores.
fn symbols(text: &str) -> impl Iterator<Item = char> {
    text.chars().filter(|c| !matches!(c, ' ' | '\n' | '\t' | '\r'))
}

/// Bytes from hexadecimal. Spaces can only go between bytes.
pub fn from_hex(text: &str) -> SqlResult<Vec<u8>> {
    let digit = |c: char| {
        c.to_digit(16)
            .map(|d| d as u8)
            .ok_or_else(|| bad_parameter(format!("invalid hexadecimal digit: \"{c}\"")))
    };
    let mut out = Vec::with_capacity(text.len() / 2);
    let mut chars = text.chars();
    while let Some(first) = chars.next() {
        if matches!(first, ' ' | '\n' | '\t' | '\r') {
            continue;
        }
        let high = digit(first)?;
        let second = chars
            .next()
            .ok_or_else(|| bad_parameter("invalid hexadecimal data: odd number of digits"))?;
        out.push(high << 4 | digit(second)?);
    }
    Ok(out)
}

fn to_base64(bytes: &[u8], url: bool) -> String {
    let alphabet = if url { BASE64_URL } else { BASE64 };
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    let mut line = 0;
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(alphabet[(bits >> (18 - 6 * i) & 0x3f) as usize] as char);
            } else if !url {
                out.push('=');
            }
        }
        line += 4;
        if !url && chunk.len() == 3 && line == LINE {
            out.push('\n');
            line = 0;
        }
    }
    out
}

#[cold]
fn bad_symbol(c: char, name: &str) -> SqlError {
    bad_parameter(format!("invalid symbol \"{c}\" found while decoding {name} sequence"))
}

#[cold]
fn bad_padding(name: &str) -> SqlError {
    bad_parameter(format!("unexpected \"=\" while decoding {name} sequence"))
}

fn from_base64(text: &str, url: bool) -> SqlResult<Vec<u8>> {
    let name = if url { "base64url" } else { "base64" };
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    // The bits of the group, how many symbols it has and how many bytes it gives once a `=` has been seen.
    let (mut bits, mut count, mut kept) = (0u32, 0, 3);
    for c in symbols(text) {
        let value = if c == '=' {
            if kept == 3 {
                kept = match count {
                    2 => 1,
                    3 => 2,
                    _ => return Err(bad_padding(name)),
                };
            }
            0
        } else {
            let standard = match c {
                '-' if url => '+',
                '_' if url => '/',
                c => c,
            };
            let at = BASE64.iter().position(|b| char::from(*b) == standard);
            at.ok_or_else(|| bad_symbol(c, name))? as u32
        };
        bits = bits << 6 | value;
        count += 1;
        if count == 4 {
            out.extend_from_slice(&bits.to_be_bytes()[1..1 + kept]);
            (bits, count) = (0, 0);
        }
    }
    match count {
        0 => {}
        2 if url => out.push((bits >> 4) as u8),
        3 if url => out.extend_from_slice(&(bits >> 2).to_be_bytes()[2..]),
        _ => {
            return Err(bad_parameter(format!("invalid {name} end sequence"))
                .hint("Input data is missing padding, is truncated, or is otherwise corrupted."));
        }
    }
    Ok(out)
}

fn to_base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    for chunk in bytes.chunks(5) {
        let mut group = [0; 8];
        group[3..3 + chunk.len()].copy_from_slice(chunk);
        let bits = u64::from_be_bytes(group);
        let used = (chunk.len() * 8).div_ceil(5);
        for i in 0..8 {
            let symbol = BASE32[(bits >> (35 - 5 * i) & 0x1f) as usize];
            out.push(if i < used { symbol as char } else { '=' });
        }
    }
    out
}

fn from_base32(text: &str) -> SqlResult<Vec<u8>> {
    const NAME: &str = "base32hex";
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let (mut bits, mut have, mut count, mut end) = (0u32, 0, 0, false);
    for c in symbols(text) {
        if c == '=' {
            if !end && !matches!(count, 2 | 4 | 5 | 7) {
                return Err(bad_padding(NAME));
            }
            end = true;
            continue;
        }
        let value = c.to_digit(32).filter(|_| !end).ok_or_else(|| bad_symbol(c, NAME))?;
        bits = bits << 5 | value;
        have += 5;
        count = (count + 1) % 8;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
            bits &= (1 << have) - 1;
        }
    }
    Ok(out)
}

fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for b in bytes {
        match b {
            0 | 0x80.. => out.push_str(&format!("\\{b:03o}")),
            b'\\' => out.push_str(r"\\"),
            _ => out.push(*b as char),
        }
    }
    out
}

/// Bytes from a text with a backslash before another or before three octal digits.
pub fn unescape(text: &[u8]) -> SqlResult<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let [first, after @ ..] = rest {
        rest = match rest {
            [b'\\', a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', after @ ..] => {
                out.push((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0'));
                after
            }
            [b'\\', b'\\', after @ ..] => {
                out.push(b'\\');
                after
            }
            [b'\\', ..] => {
                return Err(SqlError::new(
                    states::INVALID_TEXT_REPRESENTATION,
                    "invalid input syntax for type bytea",
                ));
            }
            _ => {
                out.push(*first);
                after
            }
        };
    }
    Ok(out)
}

#[cold]
fn unknown(name: &str) -> SqlError {
    bad_parameter(format!("unrecognized encoding: \"{name}\"")).hint(
        "Valid encodings are \"base32hex\", \"base64\", \"base64url\", \"escape\", and \"hex\".",
    )
}

/// Bytes as text in one of the forms.
pub fn encode(bytes: &[u8], form: &str) -> SqlResult<String> {
    Ok(match form.to_ascii_lowercase().as_str() {
        "hex" => to_hex(bytes),
        "base64" => to_base64(bytes, false),
        "base64url" => to_base64(bytes, true),
        "base32hex" => to_base32(bytes),
        "escape" => escape(bytes),
        _ => return Err(unknown(form)),
    })
}

/// The bytes of a text in one of the forms.
pub fn decode(text: &str, form: &str) -> SqlResult<Vec<u8>> {
    match form.to_ascii_lowercase().as_str() {
        "hex" => from_hex(text),
        "base64" => from_base64(text, false),
        "base64url" => from_base64(text, true),
        "base32hex" => from_base32(text),
        "escape" => unescape(text.as_bytes()),
        _ => Err(unknown(form)),
    }
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("binary_encode", f!(|v: &[u8], form: &str| encode(v, form)?)),
        ("binary_decode", f!(|v: &str, form: &str| decode(v, form)?)),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_gives_its_bytes_back() {
        let bytes: Vec<u8> = (0..=255).rev().collect();
        for form in ["hex", "BASE64", "base64url", "base32hex", "escape"] {
            for n in [0, 1, 2, 3, 4, 5, 57, 58, 114, 256] {
                let text = encode(&bytes[..n], form).unwrap();
                assert_eq!(decode(&text, form).unwrap(), bytes[..n], "{form} {n} {text}");
            }
        }
        assert!(decode("a", "base16").is_err());
        assert!(decode("AA", "base64").is_err() && decode("AA=A=", "base64").is_err());
    }
}
