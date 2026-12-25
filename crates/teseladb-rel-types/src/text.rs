//! Translated from utils/adt/varlena.c of the reference (see NOTICE): `text` (029 FR-004, FR-012). The searches are in
//! `search`, and what makes a text of several values in `format`.

use std::rc::Rc;

use teseladb_rel_core::{Datum, FnTable, SqlError, SqlResult, states};

use crate::collation::{Locale, needed};
use crate::encoding;
use crate::support::{clip, collated, f, ok, out_of_range};

/// The most bytes of a name.
pub const NAME_LENGTH: usize = 63;

/// `negative substring length not allowed`.
#[cold]
pub fn negative_length() -> SqlError {
    SqlError::new(states::SUBSTRING_ERROR, "negative substring length not allowed")
}

/// Where a substring starts and ends, from 0; without an end it is everything left. Places before the first count for the
/// length.
pub fn span(start: i32, length: Option<i32>) -> SqlResult<(usize, Option<usize>)> {
    let from = start.max(1) as usize - 1;
    let end = match length {
        None => None,
        Some(length) if length < 0 => return Err(negative_length()),
        Some(length) => start.checked_add(length).map(|end| (end.max(1) as usize - 1).max(from)),
    };
    Ok((from, end))
}

/// The byte where the character `n` starts, or the end of the text.
pub fn offset(text: &str, n: usize) -> usize {
    text.char_indices().nth(n).map_or(text.len(), |(at, _)| at)
}

/// The number of characters.
pub fn length(text: &str) -> usize {
    text.chars().count()
}

/// A part of a text, from the character `start`.
pub fn substring(text: &str, start: i32, length: Option<i32>) -> SqlResult<&str> {
    let (from, end) = span(start, length)?;
    let text = &text[offset(text, from)..];
    Ok(end.map_or(text, |end| &text[..offset(text, end - from)]))
}

/// The characters of bytes that can be damaged, each as long as its first byte says. One that does not end is an error, and
/// only for who gets to it.
fn characters(mut bytes: &[u8]) -> impl Iterator<Item = SqlResult<&[u8]>> {
    std::iter::from_fn(move || {
        let length = encoding::verify::char_length(encoding::names::UTF8, bytes)?;
        let Some((first, rest)) = bytes.split_at_checked(length) else {
            let left = std::mem::take(&mut bytes);
            return Some(Err(encoding::invalid_bytes(encoding::names::UTF8, left)));
        };
        bytes = rest;
        Some(Ok(first))
    })
}

/// [`characters`] up to a zero that stands for one, which only a damaged text has.
fn characters_to_zero(bytes: &[u8]) -> impl Iterator<Item = SqlResult<&[u8]>> {
    characters(bytes).take_while(|c| !matches!(c, Ok([0])))
}

/// The bytes as text, unless they are damaged.
pub fn sound(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok().filter(|_| !bytes.contains(&0))
}

/// [`length`] of bytes that can be damaged.
fn length_of(bytes: &[u8]) -> SqlResult<i32> {
    match sound(bytes) {
        Some(text) => Ok(length(text) as i32),
        None => characters_to_zero(bytes).try_fold(0, |n, c| c.map(|_| n + 1)),
    }
}

/// [`substring`] of bytes that can be damaged: what is after its end is not looked at.
fn part_of(bytes: &[u8], start: i32, length: Option<i32>) -> SqlResult<Vec<u8>> {
    if let Some(text) = sound(bytes) {
        return substring(text, start, length).map(|part| part.as_bytes().to_vec());
    }
    let (from, end) = span(start, length)?;
    let read = characters_to_zero(bytes).take(end.unwrap_or(usize::MAX));
    let read = read.collect::<SqlResult<Vec<_>>>()?;
    Ok(read.get(from..).unwrap_or_default().concat())
}

/// The characters of bytes that can be damaged, from the last to the first.
fn reversed(bytes: &[u8]) -> SqlResult<Vec<u8>> {
    let mut read = characters(bytes).collect::<SqlResult<Vec<_>>>()?;
    read.reverse();
    Ok(read.concat())
}

/// Puts `new` where `length` characters were from `start`.
fn overlay(text: &str, new: &str, start: i32, length: i32) -> SqlResult<String> {
    if start <= 0 {
        return Err(negative_length());
    }
    let end = start.checked_add(length).ok_or_else(|| out_of_range("integer"))?;
    Ok([substring(text, 1, Some(start - 1))?, new, substring(text, end, None)?].concat())
}

fn left(text: &str, n: i32) -> SqlResult<&str> {
    if n >= 0 {
        return substring(text, 1, Some(n));
    }
    let keep = length(text).saturating_sub(n.unsigned_abs() as usize);
    Ok(&text[..offset(text, keep)])
}

fn right(text: &str, n: i32) -> &str {
    let skip =
        if n < 0 { n.unsigned_abs() as usize } else { length(text).saturating_sub(n as usize) };
    &text[offset(text, skip)..]
}

fn compare(table: &mut FnTable) {
    fn cmp(l: &Rc<Locale>, a: &[u8], b: &[u8]) -> std::cmp::Ordering {
        l.compare(a, b)
    }
    macro_rules! collated_cmp {
        ($($name:literal: $method:ident),*) => {
            table.add(&[$(($name, collated!("string comparison", |l, a: &[u8], b: &[u8]| cmp(&l, a, b).$method()))),*])
        };
    }
    collated_cmp!("texteq": is_eq, "textne": is_ne, "text_lt": is_lt, "text_le": is_le, "text_gt": is_gt,
        "text_ge": is_ge, "nameeqtext": is_eq, "namenetext": is_ne, "namelttext": is_lt, "nameletext": is_le,
        "namegttext": is_gt, "namegetext": is_ge, "texteqname": is_eq, "textnename": is_ne, "textltname": is_lt,
        "textlename": is_le, "textgtname": is_gt, "textgename": is_ge, "nameeq": is_eq, "namene": is_ne,
        "namelt": is_lt, "namele": is_le, "namegt": is_gt, "namege": is_ge);
    let order = collated!("string comparison", |l, a: &[u8], b: &[u8]| l.compare(a, b) as i32);
    let bytes = f!(|a: &[u8], b: &[u8]| a.cmp(b) as i32);
    table.add(&[
        ("bttextcmp", order),
        ("btnametextcmp", order),
        ("bttextnamecmp", order),
        ("btnamecmp", order),
        (
            "text_larger",
            collated!("string comparison", |l, a: &Datum, b: &Datum| {
                if l.compare(a.as_bytes()?, b.as_bytes()?).is_gt() { a } else { b }.clone()
            }),
        ),
        (
            "text_smaller",
            collated!("string comparison", |l, a: &Datum, b: &Datum| {
                if l.compare(a.as_bytes()?, b.as_bytes()?).is_lt() { a } else { b }.clone()
            }),
        ),
        // Whether two equal texts are the same bytes, so that an index can keep one of them.
        ("btequalimage", |_, _| ok(true)),
        ("btvarstrequalimage", |s, c| {
            ok(needed(s, c.collation, "string comparison")?.deterministic)
        }),
        ("text_pattern_lt", f!(|a: &[u8], b: &[u8]| a < b)),
        ("text_pattern_le", f!(|a: &[u8], b: &[u8]| a <= b)),
        ("text_pattern_gt", f!(|a: &[u8], b: &[u8]| a > b)),
        ("text_pattern_ge", f!(|a: &[u8], b: &[u8]| a >= b)),
        ("bttext_pattern_cmp", bytes),
    ]);
}

pub(crate) fn register(table: &mut FnTable) {
    compare(table);
    let same = f!(|v: &Datum| v.clone());
    table.add(&[
        ("textin", same),
        ("textout", same),
        ("unknownin", same),
        ("unknownout", same),
        ("name_text", same),
        ("cstring_in", same),
        ("cstring_out", same),
        ("pg_node_tree_out", same),
        ("textrecv", encoding::receive),
        ("textsend", encoding::send),
        ("unknownrecv", encoding::receive),
        ("unknownsend", encoding::send),
        ("cstring_recv", encoding::receive),
        ("cstring_send", encoding::send),
        ("pg_node_tree_send", encoding::send),
        ("text_name", f!(|v: &str| clip(v, NAME_LENGTH))),
        ("textlen", f!(|v: &[u8]| length_of(v)?)),
        ("textoctetlen", f!(|v: &[u8]| v.len() as i32)),
        ("textcat", f!(|a: &[u8], b: &[u8]| [a, b].concat())),
        ("text_substr", f!(|v: &[u8], from: i32, n: i32| part_of(v, from, Some(n))?)),
        ("text_substr_no_len", f!(|v: &[u8], from: i32| part_of(v, from, None)?)),
        ("textoverlay", f!(|v: &str, new: &str, from: i32, n: i32| overlay(v, new, from, n)?)),
        (
            "textoverlay_no_len",
            f!(|v: &str, new: &str, from: i32| overlay(v, new, from, length(new) as i32)?),
        ),
        ("text_left", f!(|v: &str, n: i32| left(v, n)?)),
        ("text_right", f!(|v: &str, n: i32| right(v, n))),
        ("text_reverse", f!(|v: &[u8]| reversed(v)?)),
        ("to_bin32", f!(|v: i32| format!("{v:b}"))),
        ("to_bin64", f!(|v: i64| format!("{v:b}"))),
        ("to_oct32", f!(|v: i32| format!("{v:o}"))),
        ("to_oct64", f!(|v: i64| format!("{v:o}"))),
        ("to_hex32", f!(|v: i32| format!("{v:x}"))),
        ("to_hex64", f!(|v: i64| format!("{v:x}"))),
        // Values are not compressed nor moved out of their row in this server, so none has a method or an identifier.
        ("pg_column_compression", |_, _| Ok(None)),
        ("pg_column_toast_chunk_id", |_, _| Ok(None)),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values of the test `encoding` of the reference.
    #[test]
    fn a_damaged_character_is_an_error_where_it_is_read() {
        let short = |e: SqlError| e.message.rsplit(": ").next().unwrap().to_owned();
        let cut = b"caf\xc3";
        assert_eq!(length_of(cut).map_err(short), Err("0xc3".to_owned()));
        assert_eq!(part_of(cut, 1, Some(3)).unwrap(), b"caf");
        assert_eq!(part_of(cut, 1, Some(4)).map_err(short), Err("0xc3".to_owned()));
        assert_eq!(part_of(cut, 2, None).map_err(short), Err("0xc3".to_owned()));
        assert_eq!(reversed(cut).map_err(short), Err("0xc3".to_owned()));
        // A zero in the place of the rest of a character is part of it.
        let whole = b"caf\xc3\0dcba";
        assert_eq!(length_of(whole).unwrap(), 8);
        for (from, part) in [(3, &b"f"[..]), (4, b"\xc3\0"), (5, b"d"), (9, b"")] {
            assert_eq!(part_of(whole, from, Some(1)).unwrap(), part, "{from}");
        }
        assert_eq!(reversed(whole).unwrap(), b"abcd\xc3\0fac");
        assert_eq!(reversed("año".as_bytes()).unwrap(), "oña".as_bytes());
        // One in the place of a character ends the text, except to reverse it.
        let ended = "café\0dcba".as_bytes();
        assert_eq!(length_of(ended).unwrap(), 4);
        for (from, part) in [(3, "f"), (4, "é"), (5, "")] {
            assert_eq!(part_of(ended, from, Some(1)).unwrap(), part.as_bytes(), "{from}");
        }
        assert_eq!(part_of(ended, 1, None).unwrap(), "café".as_bytes());
        assert_eq!(reversed(ended).unwrap(), "abcd\0éfac".as_bytes());
    }

    #[test]
    fn a_substring_counts_the_places_before_the_first() {
        for (from, n, part) in [
            (1, Some(2), "añ"),
            (0, Some(2), "a"),
            (-5, Some(3), ""),
            (2, None, "ño"),
            (2, Some(i32::MAX), "ño"),
            (9, Some(1), ""),
        ] {
            assert_eq!(substring("año", from, n).unwrap(), part, "{from} {n:?}");
        }
        assert!(substring("año", 1, Some(-1)).is_err());
        assert_eq!(overlay("Txxxxas", "hom", 2, 4).unwrap(), "Thomas");
        assert_eq!(
            (left("año", -1).unwrap(), right("año", -1), right("año", 5)),
            ("añ", "ño", "año")
        );
    }
}
