//! The trigrams of a text, and of what a pattern of `LIKE` requires.

use std::cmp::Ordering;
use std::fmt;
use std::ops::Range;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_types::collation::Locale;

use crate::support::{database_locale, is_word, legacy_crc32};

/// Three characters, or three bytes of their digest when one of them takes more than a byte. Their bytes compare with a
/// sign, as in the machines the reference is used on most: the order is seen in `show_trgm`, and every node must have the
/// same one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Trigram([i8; 3]);

impl Trigram {
    pub fn from_bytes([a, b, c]: [u8; 3]) -> Trigram {
        Trigram([a as i8, b as i8, c as i8])
    }

    pub fn bytes(self) -> [u8; 3] {
        self.0.map(|b| b as u8)
    }

    /// The trigram of three characters.
    pub fn of(characters: &[u8]) -> Trigram {
        if let Ok(bytes) = characters.try_into() {
            return Trigram::from_bytes(bytes);
        }
        let [a, b, c, _] = legacy_crc32(characters.iter().copied()).to_le_bytes();
        Trigram::from_bytes([a, b, c])
    }

    /// The key it has in a GIN index.
    pub fn key(self) -> i32 {
        let [a, b, c] = self.bytes();
        i32::from_be_bytes([0, a, b, c])
    }
}

impl fmt::Display for Trigram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = self.bytes();
        if bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b' ') {
            bytes.iter().try_for_each(|b| write!(f, "{}", *b as char))
        } else {
            write!(f, "0x{:06x}", self.key())
        }
    }
}

/// Adds the trigrams of a word that has its spaces already.
fn add(trigrams: &mut Vec<Trigram>, word: &str) {
    let mut starts = word.char_indices().map(|(i, _)| i).chain([word.len()]);
    let (Some(mut a), Some(mut b), Some(mut c)) = (starts.next(), starts.next(), starts.next())
    else {
        return;
    };
    for end in starts {
        trigrams.push(Trigram::of(&word.as_bytes()[a..end]));
        (a, b, c) = (b, c, end);
    }
}

/// The trigrams of a text in their order, repeated ones too, and what each word takes of them. Every word has two spaces
/// before it and one after.
pub(super) fn in_order(locale: &Locale, text: &str) -> (Vec<Trigram>, Vec<Range<usize>>) {
    let (mut trigrams, mut words) = (Vec::with_capacity(text.len() + 1), Vec::new());
    for word in text.split(|c| !is_word(locale, c)).filter(|w| !w.is_empty()) {
        let start = trigrams.len();
        add(&mut trigrams, &format!("  {} ", locale.lower(word)));
        words.push(start..trigrams.len());
    }
    (trigrams, words)
}

fn sorted(mut trigrams: Vec<Trigram>) -> Vec<Trigram> {
    trigrams.sort_unstable();
    trigrams.dedup();
    trigrams
}

/// The different trigrams of a text, sorted.
pub(super) fn generate(s: &mut Session, text: &str) -> SqlResult<Vec<Trigram>> {
    let locale = database_locale(s)?;
    Ok(sorted(in_order(&locale, text).0))
}

/// The trigrams that a text has to have to match a pattern of `LIKE`: those of `a%bcd%` are `  a` and `bcd`.
pub(super) fn of_pattern(s: &mut Session, pattern: &str) -> SqlResult<Vec<Trigram>> {
    let locale = database_locale(s)?;
    let mut trigrams = Vec::new();
    let mut rest = pattern;
    while let Some((part, after)) = next_part(&locale, rest) {
        add(&mut trigrams, &locale.lower(&part));
        rest = after;
    }
    Ok(sorted(trigrams))
}

/// The next part of a pattern without wildcards: what is between them, characters that are not of a word and the ends. It
/// has spaces at the sides that are not next to a wildcard.
fn next_part<'a>(locale: &Locale, pattern: &'a str) -> Option<(String, &'a str)> {
    let (mut escaped, mut after_wildcard) = (false, false);
    let mut start = None;
    // An escape before the first character of the word is still in force after the loop.
    for (i, c) in pattern.char_indices() {
        if is_word(locale, c) {
            start = Some(i);
            break;
        }
        match (escaped, c) {
            (true, _) => (escaped, after_wildcard) = (false, false),
            (false, '\\') => escaped = true,
            (false, '_' | '%') => after_wildcard = true,
            (false, _) => after_wildcard = false,
        }
    }
    let word = &pattern[start?..];
    let mut part = String::from(if after_wildcard { "" } else { "  " });
    let (mut end, mut before_wildcard) = (word.len(), false);
    for (i, c) in word.char_indices() {
        if is_word(locale, c) {
            part.push(c);
            escaped = false;
        } else if escaped {
            // The next part starts again from the escape, which takes a byte.
            end = i - 1;
            break;
        } else if c == '\\' {
            escaped = true;
        } else {
            before_wildcard = matches!(c, '_' | '%');
            end = i;
            break;
        }
    }
    if !before_wildcard {
        part.push(' ');
    }
    Some((part, &word[end..]))
}

/// How alike two texts are: the trigrams they share of all those they have. When `inexact`, those of the second are not
/// all known and those they share are taken for them.
pub(super) fn similarity(a: &[Trigram], b: &[Trigram], inexact: bool) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut shared) = (0, 0, 0);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        let order = x.cmp(y);
        i += usize::from(order.is_le());
        j += usize::from(order.is_ge());
        shared += usize::from(order == Ordering::Equal);
    }
    ratio(shared, a.len(), if inexact { shared } else { b.len() })
}

/// The part that `shared` is of what two sets have.
pub(super) fn ratio(shared: usize, a: usize, b: usize) -> f32 {
    shared as f32 / (a + b - shared) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_testkit::Kit;

    #[test]
    fn a_pattern_gives_the_trigrams_that_it_requires() {
        let mut kit = Kit::new(&[]);
        for (pattern, expected) in [
            ("a%bcd%", &["  a", "bcd"][..]),
            ("%wor%", &["wor"]),
            ("wor", &["  w", " wo", "or ", "wor"]),
            ("%Word one%", &["  o", " on", "one", "ord", "rd ", "wor"]),
            ("%a_b%", &[]),
            ("", &[]),
            // An escaped wildcard ends a word, and an escaped letter is the letter.
            (r"%ab\%cd%", &["  c", " cd", "ab "]),
            (r"%a\bc%", &["abc"]),
            (r"%\abc%", &["abc"]),
            ("% ab", &["  a", " ab", "ab "]),
        ] {
            let mut expected = expected.to_vec();
            expected.sort_unstable();
            let mut given: Vec<String> = of_pattern(&mut kit.session, pattern)
                .unwrap()
                .iter()
                .map(|t| t.to_string())
                .collect();
            given.sort_unstable();
            assert_eq!(given, expected, "{pattern}");
        }
    }
}
