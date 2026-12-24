//! Translated from src/backend/parser/scan.l of the reference (see NOTICE): the tokens of SQL as the procedural language
//! reads them.

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};

use super::{Span, Tok};

/// The longest name, in bytes.
const NAME_LIMIT: usize = 63;

/// The words that are never a name.
const RESERVED: &[&str] = &[
    "all", "begin", "by", "case", "declare", "else", "end", "for", "foreach", "from", "if", "in",
    "into", "loop", "not", "null", "or", "then", "to", "using", "when", "while",
];

/// Reads the text token by token.
pub(super) struct Core<'a> {
    pub text: &'a str,
    pub at: usize,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b)
}

fn starts_name(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn in_name(b: u8) -> bool {
    starts_name(b) || b.is_ascii_digit() || b == b'$'
}

fn is_operator(b: u8) -> bool {
    b"~!@#^&|`?+-*/%<>=".contains(&b)
}

/// The error of a place of the text, whose position is that of the function's text.
pub fn error_at(text: &str, near: &str, start: usize, message: &str) -> SqlError {
    let message = if near.is_empty() {
        format!("{message} at end of input")
    } else {
        format!("{message} at or near \"{near}\"")
    };
    positioned(text, start, SqlError::new(states::SYNTAX_ERROR, message))
}

/// Gives an error its place in the text of the function.
pub fn positioned(text: &str, start: usize, mut error: SqlError) -> SqlError {
    let chars = text.char_indices().take_while(|(i, _)| *i < start).count();
    error.fields.internal_position = u32::try_from(chars + 1).ok();
    error.fields.internal_query = Some(text.to_owned());
    error
}

/// A name cut to its limit, with a notice when it was longer.
fn cut_name(s: &Session, name: String) -> String {
    if name.len() <= NAME_LIMIT {
        return name;
    }
    let end = (0..=NAME_LIMIT).rev().find(|i| name.is_char_boundary(*i)).unwrap_or(0);
    let cut = name[..end].to_owned();
    let message = format!("identifier \"{name}\" will be truncated to \"{cut}\"");
    s.notice(SqlError::message(Severity::Notice, states::NAME_TOO_LONG, message));
    cut
}

/// The base of a number, the error of one without digits and which bytes are its digits.
type Radix = (u32, &'static str, fn(u8) -> bool);

impl Core<'_> {
    fn byte(&self, i: usize) -> u8 {
        self.text.as_bytes().get(i).copied().unwrap_or(0)
    }

    fn fail<T>(&self, start: usize, end: usize, message: &str) -> SqlResult<T> {
        Err(error_at(self.text, &self.text[start..end], start, message))
    }

    /// Passes over the spaces and the comments.
    fn skip_spaces(&mut self) -> SqlResult<()> {
        loop {
            let rest = &self.text.as_bytes()[self.at..];
            match rest {
                [b, ..] if is_space(*b) => self.at += 1,
                [b'-', b'-', ..] => {
                    self.at +=
                        rest.iter().position(|b| matches!(b, b'\n' | b'\r')).unwrap_or(rest.len());
                }
                [b'/', b'*', ..] => self.skip_comment()?,
                _ => return Ok(()),
            }
        }
    }

    fn skip_comment(&mut self) -> SqlResult<()> {
        let start = self.at;
        let mut depth = 0;
        loop {
            match &self.text.as_bytes()[self.at..] {
                [b'/', b'*', ..] => (depth, self.at) = (depth + 1, self.at + 2),
                [b'*', b'/', ..] => (depth, self.at) = (depth - 1, self.at + 2),
                [] => return self.fail(start, self.at, "unterminated /* comment"),
                _ => self.at += 1,
            }
            if depth == 0 {
                return Ok(());
            }
        }
    }

    /// The next token.
    pub fn next(&mut self, s: &Session) -> SqlResult<(Tok, Span)> {
        self.skip_spaces()?;
        let start = self.at;
        let tok = self.token(s, start)?;
        Ok((tok, Span { start, end: self.at }))
    }

    fn token(&mut self, s: &Session, start: usize) -> SqlResult<Tok> {
        if start >= self.text.len() {
            return Ok(Tok::End);
        }
        let (b, after) = (self.byte(start), self.byte(start + 1));
        match b {
            b'\'' => return Ok(Tok::Text(self.quoted(start, start + 1, false)?)),
            b'e' | b'E' if after == b'\'' => {
                return Ok(Tok::Text(self.quoted(start, start + 2, true)?));
            }
            b'n' | b'N' if after == b'\'' => {
                // A national character literal is a name and a text.
                self.at += 1;
                return Ok(Tok::Ident { name: "nchar".into(), quoted: false });
            }
            b'b' | b'B' if after == b'\'' => {
                return self.other_quoted(start, 2, "unterminated bit string literal");
            }
            b'x' | b'X' if after == b'\'' => {
                return self.other_quoted(start, 2, "unterminated hexadecimal string literal");
            }
            b'u' | b'U' if after == b'&' && self.byte(start + 2) == b'\'' => {
                return self.other_quoted(start, 3, "unterminated quoted string");
            }
            b'u' | b'U' if after == b'&' && self.byte(start + 2) == b'"' => {
                self.quoted_name(start, start + 3)?;
                return Ok(Tok::Other);
            }
            b'"' => {
                let name = self.quoted_name(start, start + 1)?;
                return Ok(Tok::Ident { name: cut_name(s, name), quoted: true });
            }
            b'$' => {
                if let Some(tok) = self.dollar(start)? {
                    return Ok(tok);
                }
            }
            b'0'..=b'9' => return self.number(start),
            b'.' if after.is_ascii_digit() => return self.number(start),
            b'.' if after == b'.' => return Ok(self.take(2, Tok::DotDot)),
            b':' if after == b':' => return Ok(self.take(2, Tok::TypeCast)),
            b':' if after == b'=' => return Ok(self.take(2, Tok::ColonEquals)),
            _ if starts_name(b) => return Ok(self.name(s, start)),
            _ if is_operator(b) => return Ok(self.operator(start)),
            _ => {}
        }
        Ok(self.take(1, Tok::Char(b as char)))
    }

    fn take(&mut self, bytes: usize, tok: Tok) -> Tok {
        self.at += bytes;
        tok
    }

    fn name_end(&self, mut at: usize) -> usize {
        while in_name(self.byte(at)) {
            at += 1;
        }
        at
    }

    fn name(&mut self, s: &Session, start: usize) -> Tok {
        self.at = self.name_end(start);
        let name = self.text[start..self.at].to_ascii_lowercase();
        match RESERVED.binary_search(&&*name) {
            Ok(i) => Tok::Kw(RESERVED[i]),
            Err(_) => Tok::Ident { name: cut_name(s, name), quoted: false },
        }
    }

    fn operator(&mut self, start: usize) -> Tok {
        let bytes = self.text.as_bytes();
        let mut end = start;
        while end < bytes.len() && is_operator(bytes[end]) {
            if end > start && matches!(&bytes[end..], [b'-', b'-', ..] | [b'/', b'*', ..]) {
                break;
            }
            end += 1;
        }
        // An operator does not end in a sign unless it has a character that those of the standard do not have.
        while end > start + 1
            && matches!(bytes[end - 1], b'+' | b'-')
            && !bytes[start..end - 1].iter().any(|b| b"~!@#^&|`?%".contains(b))
        {
            end -= 1;
        }
        self.at = end;
        match &self.text[start..end] {
            "=>" => Tok::EqualsGreater,
            "<<" => Tok::LessLess,
            ">>" => Tok::GreaterGreater,
            "#" => Tok::Char('#'),
            one if one.len() == 1 && b"+-*/%^<>=".contains(&bytes[start]) => {
                Tok::Char(bytes[start] as char)
            }
            _ => Tok::Other,
        }
    }

    fn digits(&self, mut at: usize, valid: impl Fn(u8) -> bool) -> usize {
        loop {
            if valid(self.byte(at)) {
                at += 1;
            } else if self.byte(at) == b'_' && valid(self.byte(at + 1)) {
                at += 2;
            } else {
                return at;
            }
        }
    }

    fn number(&mut self, start: usize) -> SqlResult<Tok> {
        let decimal = |b: u8| b.is_ascii_digit();
        let radix: Option<Radix> = match self.byte(start + 1) {
            _ if self.byte(start) != b'0' => None,
            b'x' | b'X' => Some((16, "invalid hexadecimal integer", |b: u8| b.is_ascii_hexdigit())),
            b'o' | b'O' => Some((8, "invalid octal integer", |b: u8| matches!(b, b'0'..=b'7'))),
            b'b' | b'B' => Some((2, "invalid binary integer", |b: u8| matches!(b, b'0' | b'1'))),
            _ => None,
        };
        let (mut whole, mut end) = (true, start);
        if let Some((_, message, valid)) = radix {
            end = self.digits(start + 2, valid);
            if end == start + 2 {
                return self.fail(start, end, message);
            }
        } else {
            end = self.digits(end, decimal);
            if self.byte(end) == b'.' && self.byte(end + 1) != b'.' {
                whole = false;
                end = self.digits(end + 1, decimal);
            }
            if matches!(self.byte(end), b'e' | b'E') {
                let from = end + 1 + usize::from(matches!(self.byte(end + 1), b'+' | b'-'));
                let stop = self.digits(from, decimal);
                if stop > from {
                    (whole, end) = (false, stop);
                }
            }
        }
        if starts_name(self.byte(end)) {
            let stop = self.name_end(end);
            return self.fail(start, stop, "trailing junk after numeric literal");
        }
        self.at = end;
        let (base, from) = radix.map_or((10, start), |(base, ..)| (base, start + 2));
        let digits = self.text[from..end].replace('_', "");
        Ok(match i32::from_str_radix(&digits, base) {
            Ok(value) if whole => Tok::Int(value),
            _ => Tok::Other,
        })
    }

    /// A parameter or a text between dollars; `None` for a dollar alone.
    fn dollar(&mut self, start: usize) -> SqlResult<Option<Tok>> {
        if self.byte(start + 1).is_ascii_digit() {
            let end = self.digits(start + 1, |b| b.is_ascii_digit());
            if starts_name(self.byte(end)) {
                let stop = self.name_end(end);
                return self.fail(start, stop, "trailing junk after parameter");
            }
            if self.text[start + 1..end].replace('_', "").parse::<i32>().is_err() {
                return self.fail(start, end, "parameter number too large");
            }
            self.at = end;
            return Ok(Some(Tok::Param(self.text[start..end].to_owned())));
        }
        let mut end = start + 1;
        if starts_name(self.byte(end)) {
            while in_name(self.byte(end)) && self.byte(end) != b'$' {
                end += 1;
            }
        }
        if self.byte(end) != b'$' {
            return Ok(None);
        }
        let tag = &self.text[start..=end];
        let body = end + 1;
        let Some(length) = self.text[body..].find(tag) else {
            return self.fail(start, self.text.len(), "unterminated dollar-quoted string");
        };
        self.at = body + length + tag.len();
        Ok(Some(Tok::Text(self.text[body..body + length].to_owned())))
    }

    /// A literal whose value the language does not need.
    fn other_quoted(&mut self, start: usize, prefix: usize, unclosed: &str) -> SqlResult<Tok> {
        match self.text[start + prefix..].find('\'') {
            Some(n) => {
                self.at = start + prefix + n + 1;
                Ok(Tok::Other)
            }
            None => self.fail(start, self.text.len(), unclosed),
        }
    }

    fn quoted_name(&mut self, start: usize, from: usize) -> SqlResult<String> {
        let mut name = String::new();
        let mut at = from;
        loop {
            let Some(n) = self.text[at..].find('"') else {
                return self.fail(start, self.text.len(), "unterminated quoted identifier");
            };
            name += &self.text[at..at + n];
            at += n + 1;
            if self.byte(at) != b'"' {
                break;
            }
            name.push('"');
            at += 1;
        }
        self.at = at;
        if name.is_empty() {
            return self.fail(start, at, "zero-length delimited identifier");
        }
        Ok(name)
    }

    /// Where the text goes on when after its quote there is a line end and another quote.
    fn continued(&self, mut at: usize) -> Option<usize> {
        let mut line = false;
        loop {
            match self.byte(at) {
                b'\n' | b'\r' => (line, at) = (true, at + 1),
                b'\'' if line => return Some(at + 1),
                b'-' if line && self.byte(at + 1) == b'-' => {
                    at += self.text[at..].find(['\n', '\r'])?;
                }
                b if is_space(b) => at += 1,
                _ => return None,
            }
        }
    }

    fn quoted(&mut self, start: usize, from: usize, escapes: bool) -> SqlResult<String> {
        let mut out: Vec<u8> = Vec::new();
        let mut at = from;
        loop {
            if at >= self.text.len() {
                return self.fail(start, self.text.len(), "unterminated quoted string");
            }
            match self.byte(at) {
                b'\'' if self.byte(at + 1) == b'\'' => {
                    out.push(b'\'');
                    at += 2;
                }
                b'\'' => match self.continued(at + 1) {
                    Some(next) => at = next,
                    None => break,
                },
                b'\\' if escapes && at + 1 < self.text.len() => {
                    at = self.escape(start, at, &mut out)?;
                }
                b => {
                    out.push(b);
                    at += 1;
                }
            }
        }
        self.at = at + 1;
        String::from_utf8(out).map_err(|_| {
            SqlError::new(
                states::CHARACTER_NOT_IN_REPERTOIRE,
                "invalid byte sequence for encoding \"UTF8\"",
            )
        })
    }

    fn radix(&self, from: usize, most: usize, base: u32) -> (usize, u32) {
        let valid = |i: &usize| (self.byte(from + i) as char).is_digit(base);
        let n = (0..most).take_while(valid).count();
        (n, u32::from_str_radix(&self.text[from..from + n], base).unwrap_or(0))
    }

    fn escape(&self, start: usize, at: usize, out: &mut Vec<u8>) -> SqlResult<usize> {
        let b = self.byte(at + 1);
        match b {
            b'b' => out.push(8),
            b'f' => out.push(12),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'0'..=b'7' => {
                let (n, value) = self.radix(at + 1, 3, 8);
                out.push(value as u8);
                return Ok(at + 1 + n);
            }
            b'x' if self.byte(at + 2).is_ascii_hexdigit() => {
                let (n, value) = self.radix(at + 2, 2, 16);
                out.push(value as u8);
                return Ok(at + 2 + n);
            }
            b'u' | b'U' => return self.unicode(start, at, if b == b'u' { 4 } else { 8 }, out),
            _ => {
                let c = self.text[at + 1..].chars().next().unwrap_or('\\');
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                return Ok(at + 1 + c.len_utf8());
            }
        }
        Ok(at + 2)
    }

    fn unicode(
        &self,
        start: usize,
        at: usize,
        digits: usize,
        out: &mut Vec<u8>,
    ) -> SqlResult<usize> {
        const PAIR: &str = "invalid Unicode surrogate pair";
        let (n, first) = self.radix(at + 2, digits, 16);
        if n < digits {
            let e = SqlError::new(states::INVALID_ESCAPE_SEQUENCE, "invalid Unicode escape")
                .hint("Unicode escapes must be \\uXXXX or \\UXXXXXXXX.");
            return Err(positioned(self.text, at, e));
        }
        let (mut end, mut value) = (at + 2 + n, first);
        if (0xd800..0xdc00).contains(&first) {
            let (n, low) = match (self.byte(end), self.byte(end + 1)) {
                (b'\\', b'u') => self.radix(end + 2, 4, 16),
                _ => (0, 0),
            };
            if n < 4 || !(0xdc00..0xe000).contains(&low) {
                return self.fail(start, end, PAIR);
            }
            value = 0x10000 + ((first - 0xd800) << 10) + (low - 0xdc00);
            end += 6;
        }
        let Some(c) = char::from_u32(value).filter(|c| *c != '\0') else {
            let low = (0xdc00..0xe000).contains(&value);
            return self.fail(start, end, if low { PAIR } else { "invalid Unicode escape value" });
        };
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        Ok(end)
    }
}
