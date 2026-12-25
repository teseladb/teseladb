//! Translated from parser/scan.l and parser/scansup.c of the reference (see NOTICE): the text in tokens. `filter` joins
//! the tokens that need the next one to be known, as parser/parser.c does.

mod filter;
mod number;
mod redact;
mod unicode;

#[cfg(test)]
mod tests;

pub use filter::Filter;
pub use redact::{HIDDEN, without_values};

pub use crate::grammar::generated::tables::token as kind;

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};

use crate::grammar::generated::tables::{KEYWORDS, character, token};

/// The bytes a name can have, with the zero that ends it in the reference.
pub const NAME_SIZE: usize = 64;
/// What `character` gives for one that no rule has; no state reads it.
const UNKNOWN: u16 = u16::MAX;
/// The characters that are a token by themselves.
const SELF: &[u8] = b",()[].;:+-*/%^<>=";
/// The characters of an operator.
const OPERATOR: &[u8] = b"~!@#^&|`?+-*/%<>=";
/// The client encodings where a byte of a character can be a backslash.
const CLIENT_ONLY: [&str; 7] = ["sjis", "big5", "gbk", "uhc", "gb18030", "johab", "shift_jis_2004"];

/// How reserved a word is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// It can be any name.
    Unreserved,
    /// It can be a column, and not a function nor a type.
    ColumnName,
    /// It can be a function or a type.
    TypeOrFunction,
    /// It cannot be a name.
    Reserved,
}

/// A word: its text, its token, its category and whether it is a label without `AS`.
pub type Keyword = (&'static str, u16, Category, bool);

/// The words of SQL, in order.
pub fn keywords() -> &'static [Keyword] {
    &KEYWORDS
}

/// The word of a list in order that a text is, whatever its case.
pub fn keyword(words: &'static [Keyword], text: &str) -> Option<&'static Keyword> {
    let lower = text.bytes().map(|b| b.to_ascii_lowercase());
    let found = words.binary_search_by(|w| w.0.bytes().cmp(lower.clone()));
    found.ok().and_then(|i| words.get(i))
}

/// What a token holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Lexeme {
    /// Nothing.
    #[default]
    Nothing,
    /// A number.
    Int(i32),
    /// A name, a literal or an operator.
    Str(String),
    /// A word.
    Keyword(&'static str),
}

/// A token. The numbers of `kind` are those of `tables::token`; 0 is the end of the text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Token {
    /// Its number.
    pub kind: u16,
    /// What it holds.
    pub value: Lexeme,
    /// The byte where it starts.
    pub start: usize,
    /// The byte after it.
    pub end: usize,
}

/// The literals between quotes.
#[derive(Clone, Copy, PartialEq)]
enum Quoted {
    Bits,
    Hex,
    Plain,
    Escaped,
    Unicode,
}

/// Reads tokens from a text.
pub struct Scanner<'a> {
    text: &'a str,
    words: &'static [Keyword],
    pos: usize,
    /// What an error shows: from the start of the token, or of the escape inside it, to where it was read.
    start: usize,
}

/// Whether the reference takes the character for a space.
pub fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn starts_name(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || !c.is_ascii()
}

fn goes_on_name(c: u8) -> bool {
    starts_name(c) || c.is_ascii_digit() || c == b'$'
}

/// The error of a text that is not of the language, which shows the token between two bytes.
pub fn syntax_error(text: &str, message: &str, start: usize, end: usize) -> SqlError {
    let near = text.get(start..end.max(start)).unwrap_or_default();
    let message = match near {
        _ if start >= text.len() => format!("{message} at end of input"),
        near => format!("{message} at or near \"{near}\""),
    };
    SqlError::new(states::SYNTAX_ERROR, message).at(text, location(start))
}

/// A byte of the text as the trees keep it.
pub fn location(at: usize) -> i32 {
    i32::try_from(at).unwrap_or(-1)
}

/// A name in lower case, cut to the size of a name.
pub fn downcase_truncate(s: &Session, name: &str) -> String {
    truncate_identifier(s, name.to_ascii_lowercase())
}

/// Cuts a name to the size of a name without splitting a character, with a notice.
pub fn truncate_identifier(s: &Session, name: String) -> String {
    if name.len() < NAME_SIZE {
        return name;
    }
    let short = &name[..name.floor_char_boundary(NAME_SIZE - 1)];
    s.notice(SqlError::message(
        Severity::Notice,
        states::NAME_TOO_LONG,
        format!("identifier \"{name}\" will be truncated to \"{short}\""),
    ));
    short.to_owned()
}

impl<'a> Scanner<'a> {
    /// Reads a text with these words, which are in order.
    pub fn new(text: &'a str, words: &'static [Keyword]) -> Scanner<'a> {
        Scanner { text, words, pos: 0, start: 0 }
    }

    fn byte(&self, ahead: usize) -> Option<u8> {
        self.text.as_bytes().get(self.pos + ahead).copied()
    }

    fn rest(&self) -> &'a str {
        self.text.get(self.pos..).unwrap_or_default()
    }

    /// Goes on `len` characters or bytes that end where a character does.
    fn advance(&mut self, len: usize) -> &'a str {
        let start = self.pos;
        self.pos = self.text.ceil_char_boundary((start + len).min(self.text.len()));
        self.text.get(start..self.pos).unwrap_or_default()
    }

    fn fail<T>(&self, message: &str) -> SqlResult<T> {
        Err(syntax_error(self.text, message, self.start, self.pos))
    }

    fn token(&self, kind: u16, value: Lexeme, start: usize) -> SqlResult<Token> {
        Ok(Token { kind, value, start, end: self.pos })
    }

    /// The bytes of the name that starts some bytes ahead, or 0.
    fn name_length(&self, ahead: usize) -> usize {
        let rest = self.text.as_bytes().get(self.pos + ahead..).unwrap_or_default();
        if !rest.first().is_some_and(|c| starts_name(*c)) {
            return 0;
        }
        rest.iter().position(|c| !goes_on_name(*c)).unwrap_or(rest.len())
    }

    /// Goes over the spaces and the comments of a line; says whether there was a new line.
    fn skip_blank(&mut self) -> bool {
        let mut line = false;
        while let Some(c) = self.byte(0) {
            if is_space(c) {
                line |= matches!(c, b'\n' | b'\r');
                self.pos += 1;
            } else if self.rest().starts_with("--") {
                let rest = self.rest();
                self.pos += rest.find(['\n', '\r']).unwrap_or(rest.len());
            } else {
                break;
            }
        }
        line
    }

    fn comment(&mut self) -> SqlResult<()> {
        self.start = self.pos;
        self.pos += 2;
        let mut depth = 1usize;
        while depth > 0 {
            let rest = self.rest();
            let Some(at) = rest.find(['*', '/']) else {
                self.pos = self.text.len();
                return self.fail("unterminated /* comment");
            };
            self.pos += at;
            if self.rest().starts_with("/*") {
                depth += 1;
                self.pos += 2;
            } else if self.rest().starts_with("*/") {
                depth -= 1;
                self.pos += 2;
            } else {
                self.pos += 1;
            }
        }
        Ok(())
    }

    /// The next token.
    pub fn next(&mut self, s: &Session) -> SqlResult<Token> {
        self.read(Some(s))
    }

    /// The next token of a text that no session runs: nobody is told of the names that are cut, and `\'` is a quote.
    fn next_alone(&mut self) -> SqlResult<Token> {
        self.read(None)
    }

    fn read(&mut self, s: Option<&Session>) -> SqlResult<Token> {
        loop {
            self.skip_blank();
            if !self.rest().starts_with("/*") {
                break;
            }
            self.comment()?;
        }
        self.start = self.pos;
        let start = self.pos;
        let Some(c) = self.byte(0) else { return self.token(0, Lexeme::Nothing, start) };
        let quote = self.byte(1) == Some(b'\'');
        match c {
            b'\'' => self.quoted(s, 1, Quoted::Plain),
            b'b' | b'B' if quote => self.quoted(s, 2, Quoted::Bits),
            b'x' | b'X' if quote => self.quoted(s, 2, Quoted::Hex),
            b'e' | b'E' if quote => self.quoted(s, 2, Quoted::Escaped),
            b'n' | b'N' if quote => {
                self.pos += 1;
                match keyword(self.words, "nchar") {
                    Some(word) => self.token(word.1, Lexeme::Keyword(word.0), start),
                    None => self.token(token::IDENT, Lexeme::Str("n".to_owned()), start),
                }
            }
            b'u' | b'U' if self.byte(1) == Some(b'&') => match self.byte(2) {
                Some(b'\'') => self.quoted(s, 3, Quoted::Unicode),
                Some(b'"') => self.delimited(s, 3, true),
                _ => {
                    self.pos += 1;
                    self.token(token::IDENT, Lexeme::Str("u".to_owned()), start)
                }
            },
            b'"' => self.delimited(s, 1, false),
            b'$' => self.dollar(),
            b'0'..=b'9' => self.number(),
            b'.' if self.byte(1).is_some_and(|c| c.is_ascii_digit()) => self.number(),
            c if starts_name(c) => self.name(s),
            c => self.symbol(c),
        }
    }

    fn name(&mut self, s: Option<&Session>) -> SqlResult<Token> {
        let start = self.pos;
        let text = self.advance(self.name_length(0));
        match keyword(self.words, text) {
            Some(word) => self.token(word.1, Lexeme::Keyword(word.0), start),
            None => self.token(
                token::IDENT,
                Lexeme::Str(s.map_or_else(|| text.to_owned(), |s| downcase_truncate(s, text))),
                start,
            ),
        }
    }

    fn symbol(&mut self, c: u8) -> SqlResult<Token> {
        let start = self.pos;
        for (text, kind) in
            [("::", token::TYPECAST), ("..", token::DOT_DOT), (":=", token::COLON_EQUALS)]
        {
            if self.rest().starts_with(text) {
                self.pos += 2;
                return self.token(kind, Lexeme::Nothing, start);
            }
        }
        if !OPERATOR.contains(&c) {
            self.advance(1);
            return self.token(single(c), Lexeme::Nothing, start);
        }
        let text = self.advance(operator_length(self.rest()));
        let kind = match text {
            "=>" => token::EQUALS_GREATER,
            "<=" => token::LESS_EQUALS,
            ">=" => token::GREATER_EQUALS,
            "<>" | "!=" => token::NOT_EQUALS,
            _ if text.len() == 1 && SELF.contains(&c) => single(c),
            _ if text.len() >= NAME_SIZE => return self.fail("operator too long"),
            _ => return self.token(token::OP, Lexeme::Str(text.to_owned()), start),
        };
        self.token(kind, Lexeme::Nothing, start)
    }

    fn dollar(&mut self) -> SqlResult<Token> {
        let start = self.pos;
        if self.byte(1).is_some_and(|c| c.is_ascii_digit()) {
            return self.parameter();
        }
        let Some(delimiter) = delimiter(self.rest()) else {
            self.pos += 1;
            return self.token(single(b'$'), Lexeme::Nothing, start);
        };
        self.pos += delimiter.len();
        let body = self.pos;
        loop {
            let rest = self.rest();
            let Some(at) = rest.find('$') else {
                self.pos = self.text.len();
                return self.fail("unterminated dollar-quoted string");
            };
            self.pos += at;
            match self::delimiter(self.rest()) {
                Some(found) if found == delimiter => {
                    let text = self.text.get(body..self.pos).unwrap_or_default().to_owned();
                    self.pos += delimiter.len();
                    return self.token(token::SCONST, Lexeme::Str(text), start);
                }
                // Its last character can start the delimiter.
                Some(found) => self.pos += found.len() - 1,
                None => self.pos += 1,
            }
        }
    }

    fn delimited(&mut self, s: Option<&Session>, open: usize, unicode: bool) -> SqlResult<Token> {
        let start = self.pos;
        self.pos += open;
        let mut name = String::new();
        loop {
            let rest = self.rest();
            let Some(at) = rest.find('"') else {
                self.pos = self.text.len();
                return self.fail("unterminated quoted identifier");
            };
            name.push_str(&rest[..at]);
            self.pos += at + 1;
            if self.byte(0) != Some(b'"') {
                break;
            }
            name.push('"');
            self.pos += 1;
        }
        if name.is_empty() {
            // What the reference shows is what its last rule read, from the start of the token.
            return self.fail("zero-length delimited identifier");
        }
        if unicode {
            return self.token(token::UIDENT, Lexeme::Str(name), start);
        }
        let name = match s {
            Some(s) => truncate_identifier(s, name),
            None => name,
        };
        self.token(token::IDENT, Lexeme::Str(name), start)
    }

    fn quoted(&mut self, s: Option<&Session>, open: usize, kind: Quoted) -> SqlResult<Token> {
        let start = self.pos;
        self.pos += open;
        let mut out: Vec<u8> = match kind {
            Quoted::Bits => vec![b'b'],
            Quoted::Hex => vec![b'x'],
            _ => Vec::new(),
        };
        let doubles = !matches!(kind, Quoted::Bits | Quoted::Hex);
        loop {
            let Some(c) = self.byte(0) else {
                return self.fail(match kind {
                    Quoted::Bits => "unterminated bit string literal",
                    Quoted::Hex => "unterminated hexadecimal string literal",
                    _ => "unterminated quoted string",
                });
            };
            match c {
                b'\'' if doubles && self.byte(1) == Some(b'\'') => {
                    out.push(b'\'');
                    self.pos += 2;
                }
                b'\'' => {
                    self.pos += 1;
                    let end = self.pos;
                    // After a new line, another quote goes on with the same literal.
                    if self.skip_blank() && self.byte(0) == Some(b'\'') {
                        self.pos += 1;
                    } else {
                        self.pos = end;
                        break;
                    }
                }
                b'\\' if kind == Quoted::Escaped => self.escape(s, &mut out)?,
                c => {
                    out.push(c);
                    self.pos += 1;
                }
            }
        }
        let token = match kind {
            Quoted::Bits => token::BCONST,
            Quoted::Hex => token::XCONST,
            Quoted::Plain | Quoted::Escaped => token::SCONST,
            Quoted::Unicode => token::USCONST,
        };
        self.token(token, Lexeme::Str(valid_text(out)?), start)
    }

    /// An escape with a backslash inside a literal.
    fn escape(&mut self, s: Option<&Session>, out: &mut Vec<u8>) -> SqlResult<()> {
        let Some(c) = self.byte(1) else {
            out.push(b'\\');
            self.pos += 1;
            return Ok(());
        };
        let digits = |from: usize, most: usize, radix: u32| {
            (0..most)
                .take_while(|i| self.byte(from + i).is_some_and(|c| (c as char).is_digit(radix)))
                .count()
        };
        let (from, len, radix) = match c {
            b'0'..=b'7' => (1, digits(1, 3, 8), 8),
            b'x' => (2, digits(2, 2, 16), 16),
            _ => (0, 0, 0),
        };
        if len > 0 {
            let number = self.rest().get(from..from + len).unwrap_or_default();
            // Three octal digits can pass a byte: the reference keeps the low one.
            out.push((u32::from_str_radix(number, radix).unwrap_or_default() & 0xff) as u8);
            self.pos += from + len;
            return Ok(());
        }
        match c {
            b'u' | b'U' => return self.unicode_escape(out),
            b'\'' if !quote_escape_is_safe(s)? => {
                self.pos += 2;
                return Err(SqlError::new(
                    states::NONSTANDARD_USE_OF_ESCAPE_CHARACTER,
                    "unsafe use of \\' in a string literal",
                )
                .hint(
                    "Use '' to write quotes in strings. \\' is insecure in client-only encodings.",
                )
                .at(self.text, location(self.start)));
            }
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'v' => out.push(0x0b),
            c => out.push(c),
        }
        self.pos += 2;
        Ok(())
    }
}

/// The token of a character by itself.
fn single(c: u8) -> u16 {
    match character(c) {
        0 => UNKNOWN,
        kind => kind,
    }
}

fn quote_escape_is_safe(s: Option<&Session>) -> SqlResult<bool> {
    let Some(s) = s else { return Ok(true) };
    Ok(match s.guc.text("backslash_quote")? {
        "safe_encoding" => {
            let encoding = s.guc.get("client_encoding").unwrap_or("utf8").to_ascii_lowercase();
            !CLIENT_ONLY.contains(&encoding.as_str())
        }
        value => matches!(value, "on" | "true" | "yes" | "1"),
    })
}

/// `$tag$` at the start of a text.
fn delimiter(text: &str) -> Option<&str> {
    let end = text.get(1..)?.find('$')? + 1;
    let tag = text.get(1..end)?.as_bytes();
    let valid = tag.first().is_none_or(|c| starts_name(*c)) && tag.iter().all(|c| goes_on_name(*c));
    valid.then(|| &text[..=end])
}

/// The bytes of the operator that starts a text: no comment starts inside it, and it ends in a sign only if it has a
/// character that is not of the arithmetic of the standard.
fn operator_length(text: &str) -> usize {
    let bytes = text.as_bytes();
    let run = bytes.iter().position(|c| !OPERATOR.contains(c)).unwrap_or(bytes.len());
    let run_text = &text[..run];
    let comment = [run_text.find("/*"), run_text.find("--")].into_iter().flatten().min();
    let len = comment.unwrap_or(run);
    let sign = |c: &u8| matches!(c, b'+' | b'-');
    if len > 1
        && sign(&bytes[len - 1])
        && !bytes[..len - 1].iter().any(|c| b"~!@#^&|`?%".contains(c))
    {
        let signs = bytes[1..len].iter().rev().take_while(|c| sign(c)).count();
        return len - signs;
    }
    len
}

/// The bytes of a literal as text. The escapes can make some that are not.
fn valid_text(bytes: Vec<u8>) -> SqlResult<String> {
    let bad = match std::str::from_utf8(&bytes) {
        Ok(_) => bytes.iter().position(|b| *b == 0),
        Err(e) => {
            let bad = e.valid_up_to();
            Some(bytes[..bad].iter().position(|b| *b == 0).unwrap_or(bad))
        }
    };
    if let Some(at) = bad {
        let size = match bytes[at] {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        };
        let shown: Vec<String> =
            bytes[at..].iter().take(size).map(|b| format!("0x{b:02x}")).collect();
        return Err(SqlError::new(
            states::CHARACTER_NOT_IN_REPERTOIRE,
            format!("invalid byte sequence for encoding \"UTF8\": {}", shown.join(" ")),
        ));
    }
    String::from_utf8(bytes).map_err(|e| SqlError::internal(e.to_string()))
}
