//! Reads the lexemes of the text of a `tsvector` and of a `tsquery`. Translated from utils/adt/tsvector_parser.c of the
//! reference (see NOTICE).

use teseladb_rel_core::{SqlError, states};

use super::{Place, limited};
use crate::support::{Read, is_space, soft};

/// What the lexemes are read for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The text of a vector.
    Vector,
    /// The text of a query, whose operators end a lexeme.
    Query,
    /// What a person writes to search, where a quote does the same.
    Web,
}

/// Whether a character starts an operator of a query.
pub fn is_operator(b: u8) -> bool {
    matches!(b, b'!' | b'&' | b'|' | b'(' | b')' | b'<')
}

/// Reads lexemes.
pub struct Words<'a> {
    text: &'a str,
    /// Where it reads from.
    pub at: usize,
    source: Source,
}

#[derive(Clone, Copy)]
enum State {
    Word,
    EndWord,
    Next { quoted: bool },
    EndQuoted,
    Quote,
    PlaceMark,
    PlaceNumber,
    PlaceEnd,
}

/// The number at the start of a text, as the reference takes it.
fn number(text: &[u8]) -> i32 {
    let digits = text.iter().take_while(|b| b.is_ascii_digit());
    let wide = digits.fold(0_i64, |n, b| n.saturating_mul(10).saturating_add(i64::from(b - b'0')));
    wide as i32
}

impl<'a> Words<'a> {
    /// A reader at the start of a text.
    pub fn new(text: &'a str, source: Source) -> Words<'a> {
        Words { text, at: 0, source }
    }

    fn syntax<T>(&self) -> Read<T> {
        let what = if self.source == Source::Vector { "tsvector" } else { "tsquery" };
        self.wrong(&format!("syntax error in {what}"))
    }

    fn wrong<T>(&self, what: &str) -> Read<T> {
        soft(SqlError::new(states::SYNTAX_ERROR, format!("{what}: \"{}\"", self.text)))
    }

    /// Whether a character ends a word that has no quotes.
    fn ends(&self, b: Option<u8>) -> bool {
        b.is_none_or(|b| {
            is_space(b)
                || self.source != Source::Vector && is_operator(b)
                || self.source == Source::Web && b == b'"'
        })
    }

    /// The next lexeme and its places, or `None` at the end.
    pub fn read(&mut self) -> Read<Option<(Vec<u8>, Vec<Place>)>> {
        let bytes = self.text.as_bytes();
        let (web, vector) = (self.source == Source::Web, self.source == Source::Vector);
        let mut word = Vec::new();
        let mut places: Vec<Place> = Vec::new();
        let mut state = State::Word;
        loop {
            // The continuation of a character is never one of those that matter.
            let next = bytes.get(self.at).copied();
            match (state, next) {
                (State::Word, None) => return Ok(None),
                (State::Word, Some(b'\'')) if !web => state = State::EndQuoted,
                (State::Word, Some(b'\\')) if !web => state = State::Next { quoted: false },
                (State::Word, Some(b)) => {
                    if !vector && is_operator(b) || web && b == b'"' {
                        return self.syntax();
                    }
                    if !is_space(b) {
                        word.push(b);
                        state = State::EndWord;
                    }
                }
                (State::Next { .. }, None) => return self.wrong("there is no escaped character"),
                (State::Next { quoted }, Some(b)) => {
                    word.push(b);
                    state = if quoted { State::EndQuoted } else { State::EndWord };
                }
                (State::EndWord, Some(b'\\')) if !web => state = State::Next { quoted: false },
                (State::EndWord, next) if self.ends(next) => return Ok(Some((word, places))),
                (State::EndWord, Some(b':')) => {
                    if !vector {
                        return Ok(Some((word, places)));
                    }
                    state = State::PlaceNumber;
                }
                (State::EndQuoted, Some(b'\'')) => state = State::Quote,
                (State::EndQuoted, Some(b'\\')) => state = State::Next { quoted: true },
                (State::EndQuoted, None) => return self.syntax(),
                (State::EndWord | State::EndQuoted, Some(b)) => word.push(b),
                (State::Quote, Some(b'\'')) => {
                    word.push(b'\'');
                    state = State::EndQuoted;
                }
                (State::Quote, _) => {
                    if word.is_empty() {
                        return self.syntax();
                    }
                    if !vector {
                        return Ok(Some((word, places)));
                    }
                    state = State::PlaceMark;
                    continue;
                }
                (State::PlaceMark, Some(b':')) => state = State::PlaceNumber,
                (State::PlaceMark, _) => return Ok(Some((word, places))),
                (State::PlaceNumber, Some(b'0'..=b'9')) => {
                    let place = Place::new(limited(number(&bytes[self.at..])), 0);
                    if place.at() == 0 {
                        return self.wrong("wrong position info in tsvector");
                    }
                    places.push(place);
                    state = State::PlaceEnd;
                }
                (State::PlaceEnd, Some(b',')) => state = State::PlaceNumber,
                (State::PlaceEnd, Some(b'0'..=b'9')) => {}
                (State::PlaceEnd, next) if next.is_none_or(is_space) => {
                    return Ok(Some((word, places)));
                }
                (State::PlaceEnd, Some(b)) => {
                    let weight = match b {
                        b'a' | b'A' | b'*' => 3,
                        b'b' | b'B' => 2,
                        b'c' | b'C' => 1,
                        b'd' | b'D' => 0,
                        _ => return self.syntax(),
                    };
                    match places.last_mut() {
                        Some(last) if last.weight() == 0 => *last = last.weighted(weight),
                        _ => return self.syntax(),
                    }
                }
                (State::PlaceNumber | State::EndWord | State::PlaceEnd, _) => return self.syntax(),
            }
            self.at += 1;
        }
    }
}
