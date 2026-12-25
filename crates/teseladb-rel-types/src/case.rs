//! Translated from utils/adt/oracle_compat.c of the reference (see NOTICE): the case of texts, and texts filled, trimmed,
//! translated and repeated (029 FR-004).

use teseladb_rel_core::{FnTable, SqlError, SqlResult, states};

use crate::encoding::{names, verify};
use crate::support::{MAX_ALLOC, bad_parameter, collated, f};
use crate::text::{length, offset};

#[cold]
fn too_large() -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "requested length too large")
}

/// Fails if some bytes and their length do not fit in a value.
fn check_size(bytes: Option<usize>) -> SqlResult<()> {
    bytes.filter(|n| *n <= MAX_ALLOC - 4).map(|_| ()).ok_or_else(too_large)
}

/// A text cut or filled to `length` characters with those of `fill`, at its left or at its right.
fn pad(text: &str, wanted: i32, fill: &str, at_left: bool) -> SqlResult<String> {
    let wanted = wanted.max(0) as usize;
    let have = length(text).min(wanted);
    let wanted = if fill.is_empty() { have } else { wanted };
    check_size(wanted.checked_mul(4))?;
    let kept = &text[..offset(text, have)];
    let filling: String = fill.chars().cycle().take(wanted - have).collect();
    Ok(if at_left { filling + kept } else { kept.to_owned() + &filling })
}

fn trim<'a>(text: &'a str, set: &str, left: bool, right: bool) -> &'a str {
    let text = if left { text.trim_start_matches(|c| set.contains(c)) } else { text };
    if right { text.trim_end_matches(|c| set.contains(c)) } else { text }
}

fn trim_bytes(bytes: &[u8], set: &[u8], left: bool, right: bool) -> Vec<u8> {
    let kept = |b: &u8| !set.contains(b);
    let start = if left { bytes.iter().position(kept).unwrap_or(bytes.len()) } else { 0 };
    let end =
        if right { bytes.iter().rposition(kept).map_or(start, |n| n + 1) } else { bytes.len() };
    bytes[start..end.max(start)].to_vec()
}

fn translate(text: &str, from: &str, to: &str) -> SqlResult<String> {
    check_size(text.len().checked_mul(4))?;
    let change = |c: char| match from.chars().position(|f| f == c) {
        None => Some(c),
        Some(n) => to.chars().nth(n),
    };
    Ok(text.chars().filter_map(change).collect())
}

fn chr(code: i32) -> SqlResult<String> {
    let large = |message: String| SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message);
    match code {
        ..0 => Err(bad_parameter("character number must be positive")),
        0 => Err(large("null character not permitted".into())),
        0x11_0000.. => Err(large(format!("requested character too large for encoding: {code}"))),
        _ => char::from_u32(code as u32)
            .map(String::from)
            .ok_or_else(|| large(format!("requested character not valid for encoding: {code}"))),
    }
}

fn repeat(text: &str, count: i32) -> SqlResult<String> {
    let count = count.max(0) as usize;
    check_size(text.len().checked_mul(count))?;
    Ok(text.repeat(count))
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("lower", collated!("lower() function", |l, v: &str| l.lower(v))),
        ("upper", collated!("upper() function", |l, v: &str| l.upper(v))),
        ("initcap", collated!("initcap() function", |l, v: &str| l.title(v))),
        ("casefold", collated!("casefold() function", |l, v: &str| l.fold(v))),
        ("lpad", f!(|v: &str, n: i32, fill: &str| pad(v, n, fill, true)?)),
        ("rpad", f!(|v: &str, n: i32, fill: &str| pad(v, n, fill, false)?)),
        ("btrim", f!(|v: &str, set: &str| trim(v, set, true, true))),
        ("ltrim", f!(|v: &str, set: &str| trim(v, set, true, false))),
        ("rtrim", f!(|v: &str, set: &str| trim(v, set, false, true))),
        ("btrim1", f!(|v: &str| trim(v, " ", true, true))),
        ("ltrim1", f!(|v: &str| trim(v, " ", true, false))),
        ("rtrim1", f!(|v: &str| trim(v, " ", false, true))),
        ("byteatrim", f!(|v: &[u8], set: &[u8]| trim_bytes(v, set, true, true))),
        ("bytealtrim", f!(|v: &[u8], set: &[u8]| trim_bytes(v, set, true, false))),
        ("byteartrim", f!(|v: &[u8], set: &[u8]| trim_bytes(v, set, false, true))),
        ("translate", f!(|v: &str, from: &str, to: &str| translate(v, from, to)?)),
        ("ascii", f!(|v: &[u8]| first_code(v)?)),
        ("chr", f!(|code: i32| chr(code)?)),
        ("repeat", f!(|v: &str, count: i32| repeat(v, count)?)),
    ]);
}

/// The code of the first character, which is the only one that is looked at.
fn first_code(bytes: &[u8]) -> SqlResult<i32> {
    let Some(length) = verify::char_length(names::UTF8, bytes) else { return Ok(0) };
    let first = bytes.get(..length).and_then(|first| std::str::from_utf8(first).ok());
    let code = first.and_then(|first| first.chars().next()).map(|c| c as i32);
    code.ok_or_else(|| {
        let message = "invalid byte sequence for encoding \"UTF8\"";
        SqlError::new(states::CHARACTER_NOT_IN_REPERTOIRE, message)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values of the test `encoding` of the reference.
    #[test]
    fn the_code_of_a_damaged_character_is_an_error_without_its_bytes() {
        for (text, code) in [(&b""[..], 0), (b"a\xff", 97), ("é\u{1f600}".as_bytes(), 0xe9)] {
            assert_eq!(first_code(text).unwrap(), code);
        }
        let cut = [&b"\xc3"[..], b"\xe2", b"\xe2\x82", b"\xf0", b"\xf0\x9f", b"\xf0\x9f\x98"];
        for text in cut.into_iter().chain([&b"\xc3\xff"[..], b"\x80"]) {
            let refused = first_code(text).unwrap_err();
            assert_eq!(refused.message, "invalid byte sequence for encoding \"UTF8\"");
        }
    }

    #[test]
    fn a_text_is_filled_and_trimmed_by_characters() {
        assert_eq!(pad("hi", 5, "ñu", true).unwrap(), "ñuñhi");
        assert_eq!(pad("ñandú", 2, "x", false).unwrap(), "ña");
        assert_eq!(pad("hi", 5, "", true).unwrap(), "hi");
        assert!(pad("hi", i32::MAX, "x", true).is_err());
        assert_eq!(trim("ññaññ", "ñ", true, false), "aññ");
        assert_eq!(trim_bytes(b"\0\0", b"\0", true, true), b"");
        assert_eq!(translate("12345", "143", "ax").unwrap(), "a2x5");
        assert!(chr(0xd800).is_err() && chr(0).is_err());
    }
}
