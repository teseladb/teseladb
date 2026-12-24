//! The numbers and the parameters of a text.

use teseladb_rel_core::SqlResult;

use super::{Lexeme, Scanner, Token};
use crate::grammar::generated::tables::token;

/// The bytes of the digits of a base that start some bytes, with a `_` between two of them.
fn digits(text: &[u8], radix: u32) -> usize {
    let digit = |i: usize| text.get(i).is_some_and(|c| (*c as char).is_digit(radix));
    if !digit(0) {
        return 0;
    }
    let mut len = 1;
    loop {
        if digit(len) {
            len += 1;
        } else if text.get(len) == Some(&b'_') && digit(len + 1) {
            len += 2;
        } else {
            return len;
        }
    }
}

/// The value of an integer literal, if it fits.
fn integer(text: &str) -> Option<i32> {
    let text = text.replace('_', "").to_ascii_lowercase();
    let (radix, digits) = match text.get(..2) {
        Some("0x") => (16, &text[2..]),
        Some("0o") => (8, &text[2..]),
        Some("0b") => (2, &text[2..]),
        _ => (10, text.as_str()),
    };
    i32::from_str_radix(digits, radix).ok()
}

impl Scanner<'_> {
    pub(super) fn parameter(&mut self) -> SqlResult<Token> {
        let start = self.pos;
        let rest = &self.rest().as_bytes()[1..];
        let len = 1 + rest.iter().position(|c| !c.is_ascii_digit()).unwrap_or(rest.len());
        let junk = self.name_length(len);
        let text = self.advance(len + junk);
        if junk > 0 {
            return self.fail("trailing junk after parameter");
        }
        match text[1..].parse() {
            Ok(number) => self.token(token::PARAM, Lexeme::Int(number), start),
            Err(_) => self.fail("parameter number too large"),
        }
    }

    /// A number: the longest of what its rules read.
    pub(super) fn number(&mut self) -> SqlResult<Token> {
        let start = self.pos;
        let text = self.rest().as_bytes();
        let base = match text.get(1).map(u8::to_ascii_lowercase) {
            Some(b'x') if text[0] == b'0' => Some((16, "invalid hexadecimal integer")),
            Some(b'o') if text[0] == b'0' => Some((8, "invalid octal integer")),
            Some(b'b') if text[0] == b'0' => Some((2, "invalid binary integer")),
            _ => None,
        };
        if let Some((radix, message)) = base {
            let mark = usize::from(text.get(2) == Some(&b'_'));
            let len = digits(&text[2 + mark..], radix);
            // `0x` and what follows is also a zero with a name after it, which is longer when it is not a number.
            let name = 1 + self.name_length(1);
            let length = if len > 0 { 2 + mark + len } else { 2 + mark };
            self.advance(length.max(name));
            return match (len > 0, name > length) {
                (_, true) => self.fail("trailing junk after numeric literal"),
                (false, _) => self.fail(message),
                (true, _) => self.integer(start),
            };
        }
        let whole = digits(text, 10);
        let mut len = whole;
        let mut real = false;
        if text.get(whole) == Some(&b'.') {
            if whole > 0 && text.get(whole + 1) == Some(&b'.') {
                // `1..2` is a range: the points are of the next token.
                self.advance(whole);
                return self.integer(start);
            }
            len = whole + 1 + digits(&text[whole + 1..], 10);
            real = true;
        }
        if matches!(text.get(len), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(text.get(len + 1), Some(b'+' | b'-')));
            let exponent = digits(&text[len + 1 + sign..], 10);
            if exponent > 0 {
                len += 1 + sign + exponent;
                real = true;
            } else if sign > 0 {
                self.advance(len + 2);
                return self.fail("trailing junk after numeric literal");
            }
        }
        let junk = self.name_length(len);
        let text = self.advance(len + junk);
        if junk > 0 {
            return self.fail("trailing junk after numeric literal");
        }
        if real {
            return self.token(token::FCONST, Lexeme::Str(text.to_owned()), start);
        }
        self.integer(start)
    }

    fn integer(&self, start: usize) -> SqlResult<Token> {
        let text = self.text.get(start..self.pos).unwrap_or_default();
        match integer(text) {
            Some(number) => self.token(token::ICONST, Lexeme::Int(number), start),
            None => self.token(token::FCONST, Lexeme::Str(text.to_owned()), start),
        }
    }
}
