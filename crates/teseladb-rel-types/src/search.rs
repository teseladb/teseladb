//! Translated from utils/adt/varlena.c of the reference (see NOTICE): texts found in others, and texts split and joined
//! again (029 FR-004).

use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use crate::collation::{Locale, needed};
use crate::support::{Ret, append, bad_parameter, collated, f, get, get_opt, next_of_set, ok};
use crate::text::length;
use crate::vector;

/// The places of a text where another one is, from the first and without two that share characters.
pub struct Matches<'a> {
    locale: &'a Locale,
    text: &'a str,
    needle: &'a str,
    key: Vec<u8>,
    at: usize,
    /// Whether a match takes as many characters as it can, which matters if texts can be equal without being the same.
    greedy: bool,
}

impl<'a> Matches<'a> {
    /// Looks for `needle`, which is not empty.
    pub fn new(locale: &'a Locale, text: &'a str, needle: &'a str, greedy: bool) -> Matches<'a> {
        let key = if locale.deterministic { vec![] } else { locale.sort_key(needle.as_bytes()) };
        Matches { locale, text, needle, key, at: 0, greedy }
    }

    fn is_needle(&self, start: usize, end: usize) -> bool {
        self.locale.sort_key(&self.text.as_bytes()[start..end]) == self.key
    }

    fn equal_text(&self) -> Option<(usize, usize)> {
        let rest = &self.text[self.at..];
        for (start, _) in rest.char_indices().map(|(at, c)| (self.at + at, c)) {
            let same = start + self.needle.len();
            if !self.greedy && same <= self.text.len() && self.is_needle(start, same) {
                return Some((start, same));
            }
            let mut found = None;
            for end in self.text[start..].char_indices().map(|(at, c)| start + at + c.len_utf8()) {
                if self.is_needle(start, end) {
                    found = Some((start, end));
                    if !self.greedy {
                        break;
                    }
                }
            }
            if found.is_some() {
                return found;
            }
        }
        None
    }
}

impl Iterator for Matches<'_> {
    type Item = (usize, usize);

    fn next(&mut self) -> Option<(usize, usize)> {
        let found = if self.locale.deterministic {
            let start = self.at + self.text[self.at..].find(self.needle)?;
            (start, start + self.needle.len())
        } else {
            self.equal_text()?
        };
        self.at = found.1;
        Some(found)
    }
}

fn position(locale: &Locale, text: &str, needle: &str) -> i32 {
    if needle.is_empty() {
        return 1;
    }
    let found = Matches::new(locale, text, needle, false).next();
    found.map_or(0, |(start, _)| {
        length(&String::from_utf8_lossy(&text.as_bytes()[..start])) as i32 + 1
    })
}

fn replace(s: &Session, locale: &Locale, text: &str, from: &str, to: &str) -> SqlResult<Vec<u8>> {
    let (mut out, mut last) = (Vec::with_capacity(text.len()), 0);
    if !text.is_empty() && !from.is_empty() {
        for (start, end) in Matches::new(locale, text, from, true) {
            s.check()?;
            append(&mut out, &text.as_bytes()[last..start])?;
            append(&mut out, to.as_bytes())?;
            last = end;
        }
    }
    append(&mut out, &text.as_bytes()[last..])?;
    Ok(out)
}

/// The fields of a text. Without a separator, its characters; with an empty one, the whole text.
fn fields<'a>(locale: &Locale, text: &'a str, separator: Option<&str>) -> Vec<&'a str> {
    match separator {
        _ if text.is_empty() => vec![],
        None => text.char_indices().map(|(at, c)| &text[at..at + c.len_utf8()]).collect(),
        Some("") => vec![text],
        Some(separator) => {
            let (mut out, mut last) = (Vec::new(), 0);
            for (start, end) in Matches::new(locale, text, separator, true) {
                out.push(&text[last..start]);
                last = end;
            }
            out.push(&text[last..]);
            out
        }
    }
}

fn split_part(locale: &Locale, text: &str, separator: &str, n: i32) -> SqlResult<String> {
    if n == 0 {
        return Err(bad_parameter("field position must not be zero"));
    }
    let fields = fields(locale, text, Some(separator));
    let at =
        if n > 0 { n as usize - 1 } else { fields.len().wrapping_sub(n.unsigned_abs() as usize) };
    Ok(fields.get(at).copied().unwrap_or_default().to_owned())
}

/// The fields of the text of a call, the ones equal to its third argument as nulls. `None` if the text is null.
fn split(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Option<Vec<Option<Datum>>>> {
    let Some(text) = get_opt::<&str>(c.args, 0)? else { return Ok(None) };
    let (separator, null) = (get_opt::<&str>(c.args, 1)?, get_opt::<&str>(c.args, 2)?);
    let searches = !text.is_empty() && separator.is_some_and(|s| !s.is_empty());
    let compares = !text.is_empty() && null.is_some();
    let locale = if searches || compares {
        needed(s, c.collation, "string comparison")?
    } else {
        Locale::C.into()
    };
    let is_null = |field: &str| {
        null.is_some_and(|null| locale.compare(field.as_bytes(), null.as_bytes()).is_eq())
    };
    let fields = fields(&locale, text, separator);
    Ok(Some(fields.into_iter().map(|f| (!is_null(f)).then(|| f.into())).collect()))
}

fn to_array(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    split(s, c)?.map(|fields| vector::nullable(TEXTOID, fields)).transpose()
}

fn to_table(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let fields = if c.state.extra.is_none() { split(s, c)?.unwrap_or_default() } else { vec![] };
    next_of_set(c, || Ok(fields.into_iter()))
}

fn starts_with(locale: &Locale, text: &[u8], prefix: &[u8]) -> SqlResult<bool> {
    if !locale.deterministic {
        return Err(SqlError::unsupported(
            "nondeterministic collations are not supported for substring searches",
        ));
    }
    Ok(text.starts_with(prefix))
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        (
            "textpos",
            collated!("string comparison", |l, text: &str, needle: &str| {
                position(&l, text, needle)
            }),
        ),
        ("replace_text", |s, c| {
            let (text, from, to): (&str, &str, &str) =
                (get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
            if text.is_empty() || from.is_empty() {
                return Ok(c.args[0].clone());
            }
            let locale = needed(s, c.collation, "string comparison")?;
            ok(replace(s, &locale, text, from, to)?)
        }),
        (
            "split_part",
            collated!("string comparison", |l, text: &str, by: &str, n: i32| {
                split_part(&l, text, by, n)?
            }),
        ),
        (
            "text_starts_with",
            collated!("string comparison", |l, text: &[u8], prefix: &[u8]| {
                starts_with(&l, text, prefix)?
            }),
        ),
        ("text_to_array", to_array),
        ("text_to_array_null", to_array),
        ("text_to_table", to_table),
        ("text_to_table_null", to_table),
        (
            "byteapos",
            f!(|v: &[u8], part: &[u8]| {
                let found = part.is_empty().then_some(0);
                found
                    .or_else(|| v.windows(part.len()).position(|w| w == part))
                    .map_or(0, |at| at as i32 + 1)
            }),
        ),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_counted_from_either_end() {
        let part = |n| split_part(&Locale::C, "joe,,adam", ",", n).unwrap();
        assert_eq!([1, 2, 3, 4, -1, -3, -4].map(part), ["joe", "", "adam", "", "adam", "joe", ""]);
        assert_eq!(split_part(&Locale::C, "joe", "", -1).unwrap(), "joe");
        assert!(split_part(&Locale::C, "joe", ",", 0).is_err());
        assert_eq!(fields(&Locale::C, "año", None), ["a", "ñ", "o"]);
    }

    #[test]
    fn a_place_is_counted_in_characters() {
        assert_eq!(position(&Locale::C, "ñandú", "ú"), 5);
        assert_eq!((position(&Locale::C, "a", ""), position(&Locale::C, "", "a")), (1, 0));
    }

    #[test]
    fn a_collation_that_ignores_the_case_finds_either() {
        let locale = crate::collation::without_case();
        assert_eq!(position(&locale, "fooBAR", "bar"), 4);
        assert_eq!(fields(&locale, "aXbxc", Some("x")), ["a", "b", "c"]);
        assert_eq!(split_part(&locale, "aXbxc", "x", 2).unwrap(), "b");
        assert!(starts_with(&locale, b"abc", b"a").is_err());
    }
}
