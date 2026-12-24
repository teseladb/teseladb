//! The escapes of a character by its number: `\u` in a literal with escapes, and those of `U&`.

use teseladb_rel_core::{SqlError, SqlResult, states};

use super::{Scanner, location};

const FIRST: std::ops::Range<u32> = 0xd800..0xdc00;
const SECOND: std::ops::Range<u32> = 0xdc00..0xe000;
const BAD_PAIR: &str = "invalid Unicode surrogate pair";
const BAD_VALUE: &str = "invalid Unicode escape value";

fn join(first: u32, second: u32) -> u32 {
    ((first & 0x3ff) << 10) + 0x10000 + (second & 0x3ff)
}

/// The character of a number, which is not 0.
fn character(code: u32) -> Option<char> {
    char::from_u32(code).filter(|c| *c != '\0')
}

impl Scanner<'_> {
    /// Reads `\uXXXX` or `\UXXXXXXXX`: the number and how long it is, or `None` if it has fewer digits.
    fn unicode_number(&self) -> Option<(u32, usize)> {
        let size = match (self.byte(0)?, self.byte(1)?) {
            (b'\\', b'u') => 4,
            (b'\\', b'U') => 8,
            _ => return None,
        };
        let digits = self.rest().get(2..2 + size)?;
        let valid = digits.bytes().all(|c| c.is_ascii_hexdigit());
        Some((u32::from_str_radix(digits, 16).ok().filter(|_| valid)?, 2 + size))
    }

    /// Goes over an escape that has too few digits, and its error.
    fn short_escape(&mut self) -> SqlError {
        self.start = self.pos;
        SqlError::new(states::INVALID_ESCAPE_SEQUENCE, "invalid Unicode escape")
            .hint("Unicode escapes must be \\uXXXX or \\UXXXXXXXX.")
            .at(self.text, location(self.start))
    }

    pub(super) fn unicode_escape(&mut self, out: &mut Vec<u8>) -> SqlResult<()> {
        let token = self.start;
        self.start = self.pos;
        let Some((mut code, len)) = self.unicode_number() else { return Err(self.short_escape()) };
        self.advance(len);
        if SECOND.contains(&code) {
            return self.fail(BAD_PAIR);
        }
        if FIRST.contains(&code) {
            self.start = self.pos;
            let second = match self.unicode_number() {
                Some(second) => second,
                None if matches!(
                    (self.byte(0), self.byte(1)),
                    (Some(b'\\'), Some(b'u' | b'U'))
                ) =>
                {
                    return Err(self.short_escape());
                }
                None => {
                    self.advance(1);
                    return self.fail(BAD_PAIR);
                }
            };
            self.advance(second.1);
            if !SECOND.contains(&second.0) {
                return self.fail(BAD_PAIR);
            }
            code = join(code, second.0);
        }
        let Some(c) = character(code) else { return self.fail(BAD_VALUE) };
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        self.start = token;
        Ok(())
    }
}

/// Whether a character can be the escape of `UESCAPE`.
pub(super) fn can_escape(c: u8) -> bool {
    !(c.is_ascii_hexdigit() || matches!(c, b'+' | b'\'' | b'"') || super::is_space(c))
}

/// The text of a `U&` token that starts at a byte of the statement, with its escapes solved.
pub(super) fn unescape(
    text: &str,
    escape: char,
    statement: &str,
    start: usize,
) -> SqlResult<String> {
    // Three for `U&"`.
    let fail = |message: &str, at: usize| {
        SqlError::new(states::SYNTAX_ERROR, message).at(statement, location(at + start + 3))
    };
    let mut out = String::with_capacity(text.len());
    let mut first = None;
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at + c.len_utf8()..];
        if c != escape || rest.starts_with(escape) {
            if first.is_some() {
                return Err(fail(BAD_PAIR, at));
            }
            out.push(c);
            at += c.len_utf8() * if c == escape { 2 } else { 1 };
            continue;
        }
        let digits = |from: usize, size: usize| {
            let digits = rest.get(from..from + size)?;
            let valid = digits.bytes().all(|c| c.is_ascii_hexdigit());
            u32::from_str_radix(digits, 16).ok().filter(|_| valid).map(|n| (n, from + size))
        };
        let long = || rest.strip_prefix('+').and_then(|_| digits(1, 6));
        let Some((mut code, len)) = digits(0, 4).or_else(long) else {
            return Err(fail("invalid Unicode escape", at)
                .hint("Unicode escapes must be \\XXXX or \\+XXXXXX."));
        };
        if code == 0 || code > 0x10_ffff {
            return Err(fail(BAD_VALUE, at));
        }
        match first.take() {
            Some(half) if SECOND.contains(&code) => code = join(half, code),
            Some(_) => return Err(fail(BAD_PAIR, at)),
            None if SECOND.contains(&code) => return Err(fail(BAD_PAIR, at)),
            None => {}
        }
        if FIRST.contains(&code) {
            first = Some(code);
        } else {
            out.push(character(code).ok_or_else(|| fail(BAD_VALUE, at))?);
        }
        at += c.len_utf8() + len;
    }
    if first.is_some() {
        return Err(fail(BAD_PAIR, at));
    }
    Ok(out)
}
