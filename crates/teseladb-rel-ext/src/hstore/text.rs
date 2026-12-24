//! The text of a `hstore`, such as `a=>1, "b c"=>NULL`: how it is read and written.

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::value::Pair;

/// A key and its value, as they were read.
pub(super) type Read = (Vec<u8>, Option<Vec<u8>>);

/// Which of the two words of a pair is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Word {
    Key,
    Value,
}

impl Word {
    /// The character that ends the word when it goes without quotes.
    fn end(self) -> u8 {
        match self {
            Word::Key => b'=',
            Word::Value => b',',
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

/// The spaces between words.
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

fn unexpected_end() -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, "syntax error in hstore: unexpected end of string")
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_spaces(&mut self) -> Option<u8> {
        while self.peek().is_some_and(is_space) {
            self.at += 1;
        }
        self.peek()
    }

    fn wrong(&self) -> SqlError {
        let near: String =
            self.text.get(self.at..).into_iter().flat_map(str::chars).take(1).collect();
        let message = format!("syntax error in hstore, near \"{near}\" at position {}", self.at);
        SqlError::new(states::SYNTAX_ERROR, message)
    }

    /// Goes over a character that has to be there.
    fn expect(&mut self, byte: u8) -> SqlResult<()> {
        match self.peek() {
            Some(found) if found == byte => {
                self.at += 1;
                Ok(())
            }
            Some(_) => Err(self.wrong()),
            None => Err(unexpected_end()),
        }
    }

    /// The character after a `\`.
    fn escaped(&mut self) -> SqlResult<u8> {
        self.at += 1;
        self.peek().ok_or_else(unexpected_end)
    }

    /// A word and whether it has quotes, or `None` at the end of the text.
    fn word(&mut self, which: Word) -> SqlResult<Option<(Vec<u8>, bool)>> {
        let Some(first) = self.skip_spaces() else { return Ok(None) };
        let mut word = Vec::new();
        if first == b'"' {
            loop {
                self.at += 1;
                match self.peek().ok_or_else(unexpected_end)? {
                    b'"' => break,
                    b'\\' => word.push(self.escaped()?),
                    byte => word.push(byte),
                }
            }
            self.at += 1;
            return Ok(Some((word, true)));
        }
        if first == b'=' && which == Word::Key {
            return Err(self.wrong());
        }
        // The first character is of the word whatever it is.
        let start = self.at;
        while let Some(byte) = self.peek() {
            if self.at > start && (is_space(byte) || byte == which.end()) {
                break;
            }
            word.push(if byte == b'\\' { self.escaped()? } else { byte });
            self.at += 1;
        }
        Ok(Some((word, false)))
    }
}

/// Reads the pairs of a text, in its order.
pub(super) fn parse(text: &str) -> SqlResult<Vec<Read>> {
    let mut parser = Parser { text, at: 0 };
    let mut pairs = Vec::new();
    while let Some((key, _)) = parser.word(Word::Key)? {
        parser.skip_spaces();
        parser.expect(b'=')?;
        parser.expect(b'>')?;
        let (value, quoted) = parser.word(Word::Value)?.ok_or_else(unexpected_end)?;
        let null = !quoted && value.eq_ignore_ascii_case(b"null");
        pairs.push((key, (!null).then_some(value)));
        if parser.skip_spaces().is_none() {
            break;
        }
        parser.expect(b',')?;
    }
    Ok(pairs)
}

fn quote(word: &[u8], out: &mut Vec<u8>) {
    out.push(b'"');
    for byte in word {
        if matches!(byte, b'"' | b'\\') {
            out.push(b'\\');
        }
        out.push(*byte);
    }
    out.push(b'"');
}

/// Writes some pairs.
pub(super) fn write<'a>(pairs: impl Iterator<Item = Pair<'a>>) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, (key, value)) in pairs.enumerate() {
        if i > 0 {
            out.extend_from_slice(b", ");
        }
        quote(key, &mut out);
        out.extend_from_slice(b"=>");
        match value {
            Some(value) => quote(value, &mut out),
            None => out.extend_from_slice(b"NULL"),
        }
    }
    out
}
