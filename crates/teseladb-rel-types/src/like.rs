//! Translated from utils/adt/like.c and utils/adt/like_match.c of the reference (see NOTICE): `LIKE` (029 FR-004).

use teseladb_rel_core::{FnCall, FnTable, Session, SqlError, SqlResult, states};

use crate::collation::{Locale, needed};
use crate::support::{Ret, f, get, ok};

#[cold]
fn ends_in_escape() -> SqlError {
    SqlError::new(
        states::INVALID_ESCAPE_SEQUENCE,
        "LIKE pattern must not end with escape character",
    )
}

/// The byte after a character, or after a byte if they do not make characters.
fn after(text: &[u8], at: usize, characters: bool) -> usize {
    let mut at = at + 1;
    while characters && text.get(at).is_some_and(|b| b & 0xc0 == 0x80) {
        at += 1;
    }
    at
}

/// Whether bytes match a pattern. What goes after a `%` is tried from each place until it matches, and only the last `%`
/// has to be tried again: if the end does not match from one place, what goes before cannot help.
fn matches(text: &[u8], pattern: &[u8], characters: bool) -> SqlResult<bool> {
    // After a `%`: what to match, the byte it starts with and where it was tried last.
    struct Tail {
        pattern: usize,
        first: u8,
        text: usize,
    }
    let seek =
        |from: usize, first: u8| text[from..].iter().position(|b| *b == first).map(|n| from + n);
    let (mut t, mut p) = (0, 0);
    let mut tail: Option<Tail> = None;
    loop {
        if t == text.len() {
            return Ok(pattern[p..].iter().all(|b| *b == b'%'));
        }
        let same = match pattern.get(p) {
            None => false,
            Some(b'%') => {
                while let Some(wildcard @ (b'%' | b'_')) = pattern.get(p) {
                    if *wildcard == b'_' {
                        if t == text.len() {
                            return Ok(false);
                        }
                        t = after(text, t, characters);
                    }
                    p += 1;
                }
                let first = match pattern.get(p) {
                    None => return Ok(true),
                    Some(b'\\') => *pattern.get(p + 1).ok_or_else(ends_in_escape)?,
                    Some(first) => *first,
                };
                let Some(found) = seek(t, first) else { return Ok(false) };
                tail = Some(Tail { pattern: p, first, text: found });
                t = found;
                continue;
            }
            Some(b'_') => {
                (t, p) = (after(text, t, characters), p + 1);
                continue;
            }
            Some(b'\\') => {
                p += 1;
                pattern.get(p).ok_or_else(ends_in_escape)? == &text[t]
            }
            Some(byte) => *byte == text[t],
        };
        if same {
            (t, p) = (t + 1, p + 1);
            continue;
        }
        let Some(tail) = &mut tail else { return Ok(false) };
        let next = after(text, tail.text, characters);
        let Some(found) = seek(next, tail.first) else { return Ok(false) };
        tail.text = found;
        (t, p) = (found, tail.pattern);
    }
}

#[derive(PartialEq)]
enum Match {
    Yes,
    No,
    /// Not from here nor from any place after.
    Never,
}

/// The same with a collation where different texts can be equal: what goes between wildcards is compared as a whole with
/// each part of the text.
fn matches_equal(s: &Session, text: &str, pattern: &str, locale: &Locale) -> SqlResult<Match> {
    s.check_stack()?;
    let (mut text, mut pattern) = (text, pattern);
    let skip = |text: &str| text.chars().next().map_or(0, char::len_utf8);
    while !text.is_empty() && !pattern.is_empty() {
        if pattern.starts_with('%') {
            while let Some(wildcard @ (b'%' | b'_')) = pattern.as_bytes().first() {
                if *wildcard == b'_' {
                    if text.is_empty() {
                        return Ok(Match::Never);
                    }
                    text = &text[skip(text)..];
                }
                pattern = &pattern[1..];
            }
            match pattern {
                "" => return Ok(Match::Yes),
                "\\" => return Err(ends_in_escape()),
                _ => {}
            }
            while !text.is_empty() {
                let matched = matches_equal(s, text, pattern, locale)?;
                if matched != Match::No {
                    return Ok(matched);
                }
                text = &text[skip(text)..];
            }
            return Ok(Match::Never);
        }
        if let Some(rest) = pattern.strip_prefix('_') {
            (text, pattern) = (&text[skip(text)..], rest);
            continue;
        }
        let (literal, rest) = literal(pattern)?;
        let same = |part: &str| locale.compare(literal.as_bytes(), part.as_bytes()).is_eq();
        if rest.is_empty() {
            return Ok(if same(text) { Match::Yes } else { Match::No });
        }
        for end in text.char_indices().map(|(at, _)| at).chain([text.len()]) {
            s.check()?;
            if same(&text[..end]) && matches_equal(s, &text[end..], rest, locale)? == Match::Yes {
                return Ok(Match::Yes);
            }
        }
        return Ok(Match::No);
    }
    if !text.is_empty() {
        return Ok(Match::No);
    }
    let over = pattern.trim_start_matches('%').is_empty();
    Ok(if over { Match::Yes } else { Match::Never })
}

/// What a pattern has before its first wildcard, without escapes, and the rest.
fn literal(pattern: &str) -> SqlResult<(String, &str)> {
    let mut out = String::new();
    let mut chars = pattern.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => out.push(chars.next().ok_or_else(ends_in_escape)?.1),
            '%' | '_' => return Ok((out, &pattern[at..])),
            _ => out.push(c),
        }
    }
    Ok((out, ""))
}

/// Whether a text matches a pattern with a collation.
pub fn like(s: &Session, text: &str, pattern: &str, locale: &Locale) -> SqlResult<bool> {
    if locale.deterministic {
        return matches(text.as_bytes(), pattern.as_bytes(), true);
    }
    if pattern == "%" {
        return Ok(true);
    }
    Ok(matches_equal(s, text, pattern, locale)? == Match::Yes)
}

fn text_like(s: &mut Session, c: &FnCall<'_>) -> SqlResult<bool> {
    let locale = needed(s, c.collation, "LIKE")?;
    like(s, get(c.args, 0)?, get(c.args, 1)?, &locale)
}

fn text_ilike(s: &mut Session, c: &FnCall<'_>) -> SqlResult<bool> {
    let locale = needed(s, c.collation, "ILIKE")?;
    if !locale.deterministic {
        return Err(SqlError::unsupported(
            "nondeterministic collations are not supported for ILIKE",
        ));
    }
    let (text, pattern) = (locale.lower(get(c.args, 0)?), locale.lower(get(c.args, 1)?));
    matches(text.as_bytes(), pattern.as_bytes(), true)
}

/// A pattern with another escape character turned into one with a backslash.
fn escape(pattern: &[u8], escape: &[u8], characters: bool) -> SqlResult<Vec<u8>> {
    if !escape.is_empty() && after(escape, 0, characters) < escape.len() {
        return Err(SqlError::new(states::INVALID_ESCAPE_SEQUENCE, "invalid escape string")
            .hint("Escape string must be empty or one character."));
    }
    if escape == b"\\" {
        return Ok(pattern.to_vec());
    }
    let (mut out, mut at, mut escaped) = (Vec::with_capacity(pattern.len()), 0, false);
    while at < pattern.len() {
        let next = after(pattern, at, characters).min(pattern.len());
        let character = &pattern[at..next];
        at = next;
        if character == escape && !escaped {
            out.push(b'\\');
            escaped = true;
            continue;
        }
        if character == b"\\" && !escaped {
            out.push(b'\\');
        }
        out.extend_from_slice(character);
        escaped = false;
    }
    Ok(out)
}

pub(crate) fn register(table: &mut FnTable) {
    fn yes(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
        ok(text_like(s, c)?)
    }
    fn no(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
        ok(!text_like(s, c)?)
    }
    fn any_case(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
        ok(text_ilike(s, c)?)
    }
    fn not_any_case(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
        ok(!text_ilike(s, c)?)
    }
    table.add(&[
        ("textlike", yes),
        ("textnlike", no),
        ("namelike", yes),
        ("namenlike", no),
        ("texticlike", any_case),
        ("texticnlike", not_any_case),
        ("nameiclike", any_case),
        ("nameicnlike", not_any_case),
        ("bytealike", f!(|v: &[u8], pattern: &[u8]| matches(v, pattern, false)?)),
        ("byteanlike", f!(|v: &[u8], pattern: &[u8]| !matches(v, pattern, false)?)),
        ("like_escape", f!(|pattern: &[u8], by: &[u8]| escape(pattern, by, true)?)),
        ("like_escape_bytea", f!(|pattern: &[u8], by: &[u8]| escape(pattern, by, false)?)),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_take_characters() {
        let like = |text: &str, pattern: &str| matches(text.as_bytes(), pattern.as_bytes(), true);
        for (text, pattern, answer) in [
            ("ñandú", "_and_", true),
            ("ñandú", "%an%ú", true),
            ("abab", "%ab", true),
            ("aab", "%_ab", true),
            ("a%b", r"a\%b", true),
            ("axb", r"a\%b", false),
            ("", "%", true),
            ("", "_", false),
            ("abc", "ab", false),
            ("mississippi", "%ss%ip%", true),
            ("mississippi", "%sip%iss%", false),
        ] {
            assert_eq!(like(text, pattern).unwrap(), answer, "{text} {pattern}");
        }
        assert!(like("ab", "a\\").is_err() && !like("b", "a\\").unwrap());
        assert!(like("a", "%_\\").is_err());
        assert_eq!(escape(b"a#%#\\", b"#", true).unwrap(), br"a\%\\");
    }

    #[test]
    fn a_collation_that_ignores_the_case_matches_either() {
        let kit = teseladb_rel_testkit::Kit::new(&[]);
        let locale = crate::collation::without_case();
        let like = |text, pattern| like(&kit.session, text, pattern, &locale).unwrap();
        assert!(like("fooBAR", "FOO%") && like("fooBAR", "_OO%r") && like("a%B", r"A\%b"));
        assert!(!like("fooBAR", "FOO_") && !like("axB", r"A\%b") && !like("", "a%"));
    }
}
