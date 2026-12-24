//! Labels: what characters they have, and the words with which a query asks for them.

use teseladb_hash::crc32;
use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_types::collation::Locale;

use crate::support::is_word;

/// The most characters of a label.
const MAX_CHARS: usize = 1000;

/// Whether a label can have a character.
pub(super) fn is_part(locale: &Locale, c: char) -> bool {
    c == '_' || c == '-' || is_word(locale, c)
}

pub(super) fn check_length(chars: usize, position: usize) -> SqlResult<()> {
    if chars <= MAX_CHARS {
        return Ok(());
    }
    let detail =
        format!("Label length is {chars}, must be at most {MAX_CHARS}, at character {position}.");
    Err(SqlError::new(states::NAME_TOO_LONG, "label string is too long").detail(detail))
}

/// The number whose bit a label sets in a signature, the same one for any case.
pub(super) fn hash(locale: &Locale, label: &str) -> u32 {
    crc32(locale.fold(label).as_bytes())
}

/// How a label can differ from the one asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Modifiers {
    /// `*`: it can go on.
    pub prefix: bool,
    /// `@`: its letters can be of another case.
    pub any_case: bool,
    /// `%`: it can have more words, which `_` keeps apart, and in another order.
    pub words: bool,
}

impl Modifiers {
    /// Adds the one of a symbol, or says that there is none.
    pub(super) fn add(&mut self, symbol: char) -> bool {
        match symbol {
            '*' => self.prefix = true,
            '@' => self.any_case = true,
            '%' => self.words = true,
            _ => return false,
        }
        true
    }
}

/// A label that a query asks for.
#[derive(Debug, PartialEq)]
pub(super) struct Wanted {
    pub text: String,
    /// What is compared: the text, or the same without differences of case.
    compared: String,
    pub modifiers: Modifiers,
}

/// The words of a label.
fn words(label: &str) -> impl Iterator<Item = &str> {
    label.split('_').filter(|word| !word.is_empty())
}

impl Wanted {
    pub(super) fn new(locale: &Locale, text: &str, modifiers: Modifiers) -> Wanted {
        let compared = if modifiers.any_case { locale.fold(text) } else { text.to_owned() };
        Wanted { text: text.to_owned(), compared, modifiers }
    }

    /// Whether a label is one of those asked for.
    pub(super) fn matches(&self, locale: &Locale, label: &str) -> bool {
        if self.modifiers.any_case {
            self.matches_compared(&locale.fold(label))
        } else {
            self.matches_compared(label)
        }
    }

    fn matches_compared(&self, label: &str) -> bool {
        let same = |wanted: &str, label: &str| {
            if self.modifiers.prefix { label.starts_with(wanted) } else { label == wanted }
        };
        if self.modifiers.words {
            words(&self.compared).all(|wanted| words(label).any(|word| same(wanted, word)))
        } else {
            same(&self.compared, label)
        }
    }

    /// The number of the labels asked for, when all of them have the same one.
    pub(super) fn hash(&self, locale: &Locale) -> Option<u32> {
        let Modifiers { prefix, words, .. } = self.modifiers;
        (!prefix && !words).then(|| hash(locale, &self.text))
    }
}

impl std::fmt::Display for Wanted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Modifiers { prefix, any_case, words } = self.modifiers;
        let mark = |has: bool, symbol: &'static str| if has { symbol } else { "" };
        write!(f, "{}{}{}{}", self.text, mark(words, "%"), mark(any_case, "@"), mark(prefix, "*"))
    }
}
