//! The tokens of a JSON text, and the errors of a text that is not one.

use std::borrow::Cow;

use teseladb_rel_core::{SqlError, states};

use crate::support::Fail;

/// The kind of a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    /// Nothing was read yet, or it is not known.
    Invalid,
    /// A string.
    String,
    /// A number.
    Number,
    /// `{`
    ObjectStart,
    /// `}`
    ObjectEnd,
    /// `[`
    ArrayStart,
    /// `]`
    ArrayEnd,
    /// `,`
    Comma,
    /// `:`
    Colon,
    /// `true`
    True,
    /// `false`
    False,
    /// `null`
    Null,
    /// The end of the text.
    End,
}

/// What is wrong in a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrong {
    /// `\x` with a letter that is not of an escape.
    EscapingInvalid,
    /// A control character in a string.
    EscapingRequired,
    /// Something after the document.
    ExpectedEnd,
    /// Neither an element nor `]`.
    ExpectedArrayFirst,
    /// Neither `,` nor `]`.
    ExpectedArrayNext,
    /// No `:` after a key.
    ExpectedColon,
    /// Not a value.
    ExpectedJson,
    /// The text ended.
    ExpectedMore,
    /// Neither a key nor `}`.
    ExpectedObjectFirst,
    /// Neither `,` nor `}`.
    ExpectedObjectNext,
    /// Not a key.
    ExpectedString,
    /// Not a token.
    InvalidToken,
    /// `\u0000`.
    UnicodeZero,
    /// `\u` without its four digits.
    UnicodeFormat,
    /// Two high surrogates together.
    HighSurrogate,
    /// A surrogate without its other half.
    LowSurrogate,
}

/// Reads the tokens of a text, one by one.
#[derive(Clone, Debug)]
pub struct Lexer<'a> {
    /// The text.
    pub input: &'a [u8],
    /// Whether the strings are wanted without their escapes, which also checks those of Unicode.
    pub unescape: bool,
    /// Where the token starts.
    pub start: usize,
    /// Where it ends.
    pub end: usize,
    /// Where the one before ended.
    pub previous_end: usize,
    /// Its kind.
    pub token: Token,
    /// How many arrays and objects are open.
    pub level: usize,
    line: usize,
    line_start: usize,
    string: Cow<'a, [u8]>,
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// The length of a character by its first byte.
pub fn char_length(first: u8) -> usize {
    match first {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

/// The characters that go with a longer context than this one are not shown.
const CONTEXT: usize = 50;

impl<'a> Lexer<'a> {
    /// At the start of a text.
    pub fn new(input: &'a [u8], unescape: bool) -> Lexer<'a> {
        Lexer {
            input,
            unescape,
            start: 0,
            end: 0,
            previous_end: 0,
            token: Token::Invalid,
            level: 0,
            line: 1,
            line_start: 0,
            string: Cow::Borrowed(&[]),
        }
    }

    fn at(&self, place: usize) -> Option<u8> {
        self.input.get(place).copied()
    }

    /// The text of the token: that of a string without its quotes and escapes.
    pub fn take_text(&mut self) -> Cow<'a, [u8]> {
        if self.token == Token::String {
            return std::mem::take(&mut self.string);
        }
        Cow::Borrowed(self.input.get(self.start..self.end).unwrap_or_default())
    }

    /// Goes to the next token.
    pub fn advance(&mut self) -> Result<(), Wrong> {
        let mut at = self.end;
        while let Some(b @ (b' ' | b'\t' | b'\n' | b'\r')) = self.at(at) {
            at += 1;
            if b == b'\n' {
                self.line += 1;
                self.line_start = at;
            }
        }
        self.start = at;
        let Some(first) = self.at(at) else {
            return self.found(at, Token::End);
        };
        match first {
            b'{' => self.found(at + 1, Token::ObjectStart),
            b'}' => self.found(at + 1, Token::ObjectEnd),
            b'[' => self.found(at + 1, Token::ArrayStart),
            b']' => self.found(at + 1, Token::ArrayEnd),
            b',' => self.found(at + 1, Token::Comma),
            b':' => self.found(at + 1, Token::Colon),
            b'"' => {
                self.read_string()?;
                self.token = Token::String;
                Ok(())
            }
            b'-' => self.read_number(at + 1),
            b'0'..=b'9' => self.read_number(at),
            _ => {
                let word = self.input[at..].iter().take_while(|b| is_word(**b)).count();
                let token = match &self.input[at..at + word] {
                    b"true" => Token::True,
                    b"false" => Token::False,
                    b"null" => Token::Null,
                    _ => {
                        self.previous_end = self.end;
                        self.end = at + word.max(1);
                        return Err(Wrong::InvalidToken);
                    }
                };
                self.found(at + word, token)
            }
        }
    }

    fn found(&mut self, end: usize, token: Token) -> Result<(), Wrong> {
        self.previous_end = self.end;
        self.end = end;
        self.token = token;
        Ok(())
    }

    fn read_number(&mut self, mut at: usize) -> Result<(), Wrong> {
        let digits = |at: usize| {
            let rest = self.input.get(at..).unwrap_or_default();
            rest.iter().take_while(|b| b.is_ascii_digit()).count()
        };
        let mut wrong = false;
        if self.at(at) == Some(b'0') {
            at += 1;
        } else {
            let n = digits(at);
            wrong |= n == 0;
            at += n;
        }
        if self.at(at) == Some(b'.') {
            let n = digits(at + 1);
            wrong |= n == 0;
            at += 1 + n;
        }
        if let Some(b'e' | b'E') = self.at(at) {
            at += 1;
            if let Some(b'+' | b'-') = self.at(at) {
                at += 1;
            }
            let n = digits(at);
            wrong |= n == 0;
            at += n;
        }
        // What follows without a separator is of the token, to show it whole in the error.
        let rest = self.input.get(at..).unwrap_or_default();
        let more = rest.iter().take_while(|b| is_word(**b)).count();
        let _ = self.found(at + more, if wrong || more > 0 { self.token } else { Token::Number });
        if wrong || more > 0 { Err(Wrong::InvalidToken) } else { Ok(()) }
    }

    fn fail_at(&mut self, end: usize, wrong: Wrong) -> Result<(), Wrong> {
        self.end = end.min(self.input.len());
        Err(wrong)
    }

    /// Fails after the character at a place.
    fn fail_after(&mut self, at: usize, wrong: Wrong) -> Result<(), Wrong> {
        let length = self.at(at).map_or(0, char_length);
        self.fail_at(at + length, wrong)
    }

    fn read_string(&mut self) -> Result<(), Wrong> {
        let input = self.input;
        // The start of what was not copied yet; nothing is copied while there are no escapes.
        let (mut from, mut out) = (self.start + 1, Vec::new());
        let mut copied = false;
        let mut high = None;
        let mut at = self.start + 1;
        loop {
            let Some(b) = self.at(at) else { return self.fail_at(at, Wrong::InvalidToken) };
            match b {
                b'"' => break,
                b'\\' => {}
                _ => {
                    if high.is_some() {
                        return self.fail_after(at, Wrong::LowSurrogate);
                    }
                    let rest = &input[at..];
                    let n = rest.iter().take_while(|b| **b > 31 && !matches!(**b, b'"' | b'\\'));
                    at += n.count();
                    if self.at(at).is_some_and(|b| b <= 31) {
                        return self.fail_at(at, Wrong::EscapingRequired);
                    }
                    continue;
                }
            }
            if self.unescape {
                out.extend_from_slice(&input[from..at]);
                copied = true;
            }
            at += 1;
            let Some(b) = self.at(at) else { return self.fail_at(at, Wrong::InvalidToken) };
            if b == b'u' {
                let mut code = 0;
                for _ in 0..4 {
                    at += 1;
                    let Some(b) = self.at(at) else {
                        return self.fail_at(at, Wrong::InvalidToken);
                    };
                    let Some(digit) = char::from(b).to_digit(16) else {
                        return self.fail_after(at, Wrong::UnicodeFormat);
                    };
                    code = code * 16 + digit;
                }
                if self.unescape {
                    let code = match (high.take(), code) {
                        (Some(_), 0xd800..=0xdbff) => {
                            return self.fail_after(at, Wrong::HighSurrogate);
                        }
                        (None, 0xd800..=0xdbff) => {
                            high = Some(code);
                            None
                        }
                        (Some(first), 0xdc00..=0xdfff) => {
                            Some(0x10000 + ((first & 0x3ff) << 10) + (code & 0x3ff))
                        }
                        (Some(_), _) | (None, 0xdc00..=0xdfff) => {
                            return self.fail_after(at, Wrong::LowSurrogate);
                        }
                        (None, 0) => return self.fail_after(at, Wrong::UnicodeZero),
                        (None, code) => Some(code),
                    };
                    if let Some(c) = code.and_then(char::from_u32) {
                        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                    }
                }
            } else if self.unescape && high.is_some() {
                return self.fail_after(at, Wrong::LowSurrogate);
            } else {
                out.push(match b {
                    b'"' | b'\\' | b'/' => b,
                    b'b' => 8,
                    b'f' => 12,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    _ => {
                        self.start = at;
                        return self.fail_after(at, Wrong::EscapingInvalid);
                    }
                });
            }
            at += 1;
            from = at;
        }
        if high.is_some() {
            return self.fail_at(at + 1, Wrong::LowSurrogate);
        }
        self.string = if copied {
            out.extend_from_slice(&input[from..at]);
            Cow::Owned(out)
        } else {
            Cow::Borrowed(&input[self.start + 1..at])
        };
        self.previous_end = self.end;
        self.end = at + 1;
        Ok(())
    }

    /// The error of a text, with the line where it is.
    #[cold]
    pub fn error(&self, wrong: Wrong) -> Fail {
        let zero = wrong == Wrong::UnicodeZero;
        let (code, message) = if zero {
            (states::UNTRANSLATABLE_CHARACTER, "unsupported Unicode escape sequence")
        } else {
            (states::INVALID_TEXT_REPRESENTATION, "invalid input syntax for type json")
        };
        Fail::Soft(SqlError::new(code, message).detail(self.detail(wrong)).within(self.context()))
    }

    fn detail(&self, wrong: Wrong) -> String {
        let token = self.input.get(self.start..self.end).unwrap_or_default();
        let token = String::from_utf8_lossy(token);
        let expected = |what: &str| format!("Expected {what}, but found \"{token}\".");
        match wrong {
            Wrong::EscapingInvalid => format!("Escape sequence \"\\{token}\" is invalid."),
            Wrong::EscapingRequired => {
                let b = self.at(self.end).unwrap_or(0);
                format!("Character with value 0x{b:02x} must be escaped.")
            }
            Wrong::ExpectedEnd => expected("end of input"),
            Wrong::ExpectedArrayFirst => expected("array element or \"]\""),
            Wrong::ExpectedArrayNext => expected("\",\" or \"]\""),
            Wrong::ExpectedColon => expected("\":\""),
            Wrong::ExpectedJson => expected("JSON value"),
            Wrong::ExpectedMore => "The input string ended unexpectedly.".into(),
            Wrong::ExpectedObjectFirst => expected("string or \"}\""),
            Wrong::ExpectedObjectNext => expected("\",\" or \"}\""),
            Wrong::ExpectedString => expected("string"),
            Wrong::InvalidToken => format!("Token \"{token}\" is invalid."),
            Wrong::UnicodeZero => "\\u0000 cannot be converted to text.".into(),
            Wrong::UnicodeFormat => "\"\\u\" must be followed by four hexadecimal digits.".into(),
            Wrong::HighSurrogate => {
                "Unicode high surrogate must not follow a high surrogate.".into()
            }
            Wrong::LowSurrogate => "Unicode low surrogate must follow a high surrogate.".into(),
        }
    }

    /// The line of the error up to it, or its last characters if it is long.
    fn context(&self) -> String {
        let end = self.end.max(self.line_start);
        let mut start = self.line_start;
        while end - start >= CONTEXT {
            start += char_length(self.input[start]).min(end - start);
        }
        if start - self.line_start <= 3 {
            start = self.line_start;
        }
        let prefix = if start > self.line_start { "..." } else { "" };
        let more =
            self.token != Token::End && self.at(end).is_some_and(|b| !matches!(b, b'\n' | b'\r'));
        let suffix = if more { "..." } else { "" };
        let text = String::from_utf8_lossy(&self.input[start..end]);
        format!("JSON data, line {}: {prefix}{text}{suffix}", self.line)
    }
}
