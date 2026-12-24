//! The flags of `like_regex`, and what they are for the regular expressions of the server.

use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};

use crate::support::{Read, soft};

/// The letters of the flags, in the order they are written and with their bit.
const LETTERS: [(char, u32); 5] =
    [('i', IGNORE_CASE), ('s', DOT_ALL), ('m', LINES), ('x', SPACES), ('q', QUOTE)];
const IGNORE_CASE: u32 = 0x01;
const DOT_ALL: u32 = 0x02;
const LINES: u32 = 0x04;
const SPACES: u32 = 0x08;
const QUOTE: u32 = 0x10;

/// The flags of an expression.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::json) struct Flags(pub u32);

impl Flags {
    /// Adds the flag of a letter. It says whether there is one.
    pub fn add(&mut self, letter: char) -> bool {
        let found = LETTERS.iter().find(|(c, _)| *c == letter);
        self.0 |= found.map_or(0, |(_, bit)| *bit);
        found.is_some()
    }

    fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    pub fn letters(self) -> impl Iterator<Item = char> {
        LETTERS.into_iter().filter(move |(_, bit)| self.has(*bit)).map(|(c, _)| c)
    }
}

/// The options of the regular expression functions that do what the flags say. The dot takes the end of a line, and `^`
/// and `$` are only at the ends of the text, when there is no option. With `q` the others say nothing.
pub(super) fn options(flags: Flags) -> Read<String> {
    let mut options = String::new();
    if flags.has(QUOTE) {
        options.push('q');
    } else {
        options.push(match (flags.has(DOT_ALL), flags.has(LINES)) {
            (true, true) => 'w',
            (true, false) => 's',
            (false, true) => 'n',
            (false, false) => 'p',
        });
        if flags.has(SPACES) {
            return soft(SqlError::new(
                states::FEATURE_NOT_SUPPORTED,
                "XQuery \"x\" flag (expanded regular expressions) is not implemented",
            ));
        }
    }
    if flags.has(IGNORE_CASE) {
        options.push('i');
    }
    Ok(options)
}

/// Whether a text matches.
pub(super) fn matches(
    s: &mut Session,
    text: Datum,
    pattern: Datum,
    flags: Flags,
) -> SqlResult<bool> {
    let options = options(flags).map_err(SqlError::from)?;
    let args = [Some(text), Some(pattern), Some(options.into())];
    let found = s.call(f::F_REGEXP_LIKE_TEXT_TEXT_TEXT, DEFAULT_COLLATION_OID, &args)?;
    found.map_or(Ok(false), |v| v.as_bool())
}
