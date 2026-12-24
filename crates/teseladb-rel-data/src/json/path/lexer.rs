//! The words of a path. Translated from utils/adt/jsonpath_scan.l of the reference (see NOTICE): of the rules that match
//! at a place, the longest one wins, and then the first one.

use teseladb_rel_core::{SqlError, states};

use super::kind::Kind;
use crate::support::{Fail, Read, soft};

/// A word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub(super) enum Token {
    End,
    Char(u8),
    And,
    Or,
    Not,
    Any,
    /// `==`, `!=`, `<`, `<=`, `>` or `>=`.
    Compare(Kind),
    Ident,
    String,
    Variable,
    Numeric,
    Int,
    To,
    Null,
    True,
    False,
    Is,
    Unknown,
    Exists,
    Strict,
    Lax,
    Last,
    Starts,
    With,
    LikeRegex,
    Flag,
    /// The name of a method.
    Method(Kind),
}

/// A word with its text, without quotes or escapes.
#[derive(Clone, Debug)]
pub(super) struct Lexeme {
    pub token: Token,
    pub text: Vec<u8>,
}

/// The words with a meaning, and whether they have to be in lower case.
const KEYWORDS: &[(&str, bool, Token)] = &[
    ("is", false, Token::Is),
    ("to", false, Token::To),
    ("abs", false, Token::Method(Kind::Abs)),
    ("lax", false, Token::Lax),
    ("date", false, Token::Method(Kind::Date)),
    ("flag", false, Token::Flag),
    ("last", false, Token::Last),
    ("null", true, Token::Null),
    ("size", false, Token::Method(Kind::Size)),
    ("time", false, Token::Method(Kind::Time)),
    ("true", true, Token::True),
    ("type", false, Token::Method(Kind::Type)),
    ("with", false, Token::With),
    ("btrim", false, Token::Method(Kind::Btrim)),
    ("false", true, Token::False),
    ("floor", false, Token::Method(Kind::Floor)),
    ("lower", false, Token::Method(Kind::Lower)),
    ("ltrim", false, Token::Method(Kind::Ltrim)),
    ("rtrim", false, Token::Method(Kind::Rtrim)),
    ("upper", false, Token::Method(Kind::Upper)),
    ("bigint", false, Token::Method(Kind::Bigint)),
    ("double", false, Token::Method(Kind::Double)),
    ("exists", false, Token::Exists),
    ("number", false, Token::Method(Kind::Number)),
    ("starts", false, Token::Starts),
    ("strict", false, Token::Strict),
    ("string", false, Token::Method(Kind::StringFunc)),
    ("boolean", false, Token::Method(Kind::Boolean)),
    ("ceiling", false, Token::Method(Kind::Ceiling)),
    ("decimal", false, Token::Method(Kind::Decimal)),
    ("initcap", false, Token::Method(Kind::Initcap)),
    ("integer", false, Token::Method(Kind::Integer)),
    ("replace", false, Token::Method(Kind::Replace)),
    ("time_tz", false, Token::Method(Kind::TimeTz)),
    ("unknown", false, Token::Unknown),
    ("datetime", false, Token::Method(Kind::Datetime)),
    ("keyvalue", false, Token::Method(Kind::KeyValue)),
    ("timestamp", false, Token::Method(Kind::Timestamp)),
    ("like_regex", false, Token::LikeRegex),
    ("split_part", false, Token::Method(Kind::SplitPart)),
    ("timestamp_tz", false, Token::Method(Kind::TimestampTz)),
];

fn is_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

fn is_special(b: u8) -> bool {
    b"?%$.[]{}()|&!=<>@#,*:-+/".contains(&b)
}

/// What a word without quotes is made of.
fn is_other(b: u8) -> bool {
    !is_blank(b) && !is_special(b) && !matches!(b, b'\\' | b'"')
}

fn run(text: &[u8], of: impl Fn(u8) -> bool) -> usize {
    text.iter().take_while(|b| of(**b)).count()
}

/// Digits with single underscores between them.
fn digits(text: &[u8], of: impl Fn(u8) -> bool) -> usize {
    let mut len = 0;
    if !text.first().is_some_and(|b| of(*b)) {
        return 0;
    }
    loop {
        len += run(&text[len..], &of);
        match text.get(len..) {
            Some([b'_', next, ..]) if of(*next) => len += 1,
            _ => return len,
        }
    }
}

fn decimal_digits(text: &[u8]) -> usize {
    digits(text, |b| b.is_ascii_digit())
}

/// What a number, or what is almost one, is.
enum Number {
    Token(Token),
    BadExponent,
    Junk,
}

/// The longest rule for a number at the start of the text.
fn number(text: &[u8]) -> Option<(usize, Number)> {
    let mut best: Option<(usize, Number)> = None;
    let mut offer = |len: usize, what: Number| {
        if len > best.as_ref().map_or(0, |b| b.0) {
            best = Some((len, what));
        }
    };
    let integer = if text.first() == Some(&b'0') { 1 } else { decimal_digits(text) };
    let fraction = match text.get(integer) {
        Some(b'.') => decimal_digits(&text[integer + 1..]),
        _ => 0,
    };
    let point = text.get(integer) == Some(&b'.') && integer + fraction > 0;
    let decimal = if point { integer + 1 + fraction } else { 0 };
    let mantissa = decimal.max(integer);
    let mut real = 0;
    let mut sign = 0;
    if mantissa > 0 && matches!(text.get(mantissa), Some(b'e' | b'E')) {
        sign = usize::from(matches!(text.get(mantissa + 1), Some(b'+' | b'-')));
        let exponent = decimal_digits(&text[mantissa + 1 + sign..]);
        real = if exponent > 0 { mantissa + 1 + sign + exponent } else { 0 };
    }
    offer(real, Number::Token(Token::Numeric));
    offer(decimal, Number::Token(Token::Numeric));
    offer(integer, Number::Token(Token::Int));
    let radix = |b: u8| match text.get(1) {
        Some(b'x' | b'X') => b.is_ascii_hexdigit(),
        Some(b'o' | b'O') => (b'0'..=b'7').contains(&b),
        Some(b'b' | b'B') => matches!(b, b'0' | b'1'),
        _ => false,
    };
    if text.first() == Some(&b'0') {
        let places = digits(text.get(2..).unwrap_or_default(), radix);
        offer(if places > 0 { 2 + places } else { 0 }, Number::Token(Token::Int));
    }
    if sign > 0 {
        offer(mantissa + 2, Number::BadExponent);
    }
    for part in [integer, decimal, real] {
        if part > 0 && text.get(part).is_some_and(|b| is_other(*b)) {
            offer(part + 1, Number::Junk);
        }
    }
    best
}

/// Reads the words of a path.
pub(super) struct Lexer<'a> {
    text: &'a [u8],
    at: usize,
    /// What the last rule matched, for the errors.
    matched: &'a [u8],
    /// Whether an error is left for the caller.
    soft: bool,
}

impl<'a> Lexer<'a> {
    pub fn new(text: &'a [u8], soft: bool) -> Lexer<'a> {
        Lexer { text, at: 0, matched: b"", soft }
    }

    fn rest(&self) -> &'a [u8] {
        &self.text[self.at..]
    }

    /// Goes over what a rule matches.
    fn take(&mut self, len: usize) -> &'a [u8] {
        self.matched = &self.rest()[..len];
        self.at += len;
        self.matched
    }

    /// An error of the syntax at the last word.
    pub fn error(&self, message: &str) -> Fail {
        let message = if self.matched.is_empty() {
            format!("{message} at end of jsonpath input")
        } else {
            let near = String::from_utf8_lossy(self.matched);
            format!("{message} at or near \"{near}\" of jsonpath input")
        };
        Fail::Soft(SqlError::new(states::SYNTAX_ERROR, message))
    }

    pub fn next(&mut self) -> Read<Lexeme> {
        loop {
            let rest = self.rest();
            let Some(&first) = rest.first() else {
                self.take(0);
                return Ok(Lexeme { token: Token::End, text: Vec::new() });
            };
            let plain = |token| Ok(Lexeme { token, text: Vec::new() });
            if is_blank(first) {
                self.take(run(rest, is_blank));
                continue;
            }
            if rest.starts_with(b"/*") {
                self.take(2);
                self.comment()?;
                continue;
            }
            match first {
                b'"' => {
                    self.take(1);
                    return self.quoted(Token::String);
                }
                b'$' if rest.get(1) == Some(&b'"') => {
                    self.take(2);
                    return self.quoted(Token::Variable);
                }
                b'$' if rest.get(1).is_some_and(|b| is_other(*b)) => {
                    let text = self.take(1 + run(&rest[1..], is_other))[1..].to_vec();
                    return Ok(Lexeme { token: Token::Variable, text });
                }
                b'\\' => {
                    self.take(0);
                    if let Some(word) = self.word(Vec::new())? {
                        return Ok(word);
                    }
                    continue;
                }
                _ => {}
            }
            let other = run(rest, is_other);
            if let Some((len, what)) = number(rest).filter(|(len, _)| *len >= other) {
                let text = self.take(len).to_vec();
                return match what {
                    Number::Token(token) => Ok(Lexeme { token, text }),
                    Number::BadExponent => Err(self.error("invalid numeric literal")),
                    Number::Junk => Err(self.error("trailing junk after numeric literal")),
                };
            }
            if other > 0 {
                let start = self.take(other).to_vec();
                match self.word(start)? {
                    Some(word) => return Ok(word),
                    None => continue,
                }
            }
            let (len, token) = match (first, rest.get(1)) {
                (b'&', Some(b'&')) => (2, Token::And),
                (b'|', Some(b'|')) => (2, Token::Or),
                (b'*', Some(b'*')) => (2, Token::Any),
                (b'=', Some(b'=')) => (2, Token::Compare(Kind::Equal)),
                (b'<', Some(b'>')) | (b'!', Some(b'=')) => (2, Token::Compare(Kind::NotEqual)),
                (b'<', Some(b'=')) => (2, Token::Compare(Kind::LessOrEqual)),
                (b'>', Some(b'=')) => (2, Token::Compare(Kind::GreaterOrEqual)),
                (b'<', _) => (1, Token::Compare(Kind::Less)),
                (b'>', _) => (1, Token::Compare(Kind::Greater)),
                (b'!', _) => (1, Token::Not),
                _ => (1, Token::Char(first)),
            };
            self.take(len);
            return plain(token);
        }
    }

    fn comment(&mut self) -> Read<()> {
        match self.rest().windows(2).position(|w| w == b"*/") {
            Some(n) => {
                self.at += n;
                self.take(2);
                Ok(())
            }
            None => {
                self.at = self.text.len();
                self.take(0);
                Err(self.error("unexpected end of comment"))
            }
        }
    }

    fn quoted(&mut self, token: Token) -> Read<Lexeme> {
        let mut text = Vec::new();
        loop {
            let rest = self.rest();
            match rest.first() {
                None => {
                    self.take(0);
                    return Err(self.error("unterminated quoted string"));
                }
                Some(b'"') => {
                    self.take(1);
                    return Ok(Lexeme { token, text });
                }
                Some(b'\\') => self.escape(&mut text)?,
                Some(_) => {
                    let len = run(rest, |b| !matches!(b, b'\\' | b'"'));
                    text.extend_from_slice(self.take(len));
                }
            }
        }
    }

    /// The rest of a word without quotes. A comment right after a word leaves it out, as in the reference.
    fn word(&mut self, mut text: Vec<u8>) -> Read<Option<Lexeme>> {
        loop {
            let rest = self.rest();
            match rest.first() {
                Some(b'\\') => self.escape(&mut text)?,
                Some(b'/') if rest.starts_with(b"/*") => {
                    self.take(2);
                    self.comment()?;
                    return Ok(None);
                }
                Some(b) if is_other(*b) => text.extend_from_slice(self.take(run(rest, is_other))),
                next => {
                    self.take(if next.is_some_and(|b| is_blank(*b)) {
                        run(rest, is_blank)
                    } else {
                        0
                    });
                    return Ok(Some(Lexeme { token: keyword(&text), text }));
                }
            }
        }
    }

    /// What goes after a backslash.
    fn escape(&mut self, out: &mut Vec<u8>) -> Read<()> {
        let rest = self.rest();
        let simple = match rest.get(1) {
            // The rule for any other character does not take the end of a line.
            None | Some(b'\n') => {
                self.take(1);
                return Err(self.error("unexpected end after backslash"));
            }
            Some(b'b') => 0x08,
            Some(b'f') => 0x0c,
            Some(b'n') => b'\n',
            Some(b'r') => b'\r',
            Some(b't') => b'\t',
            Some(b'v') => 0x0b,
            Some(b'u') => return self.unicode(out),
            Some(b'x') => {
                let hex = run(&rest[2..], |b| b.is_ascii_hexdigit()).min(2);
                let digits = &self.take(2 + hex)[2..];
                if hex < 2 {
                    return Err(self.error("invalid hexadecimal character sequence"));
                }
                return self.add_character(hex_value(digits), out);
            }
            Some(other) => *other,
        };
        self.take(2);
        out.push(simple);
        Ok(())
    }

    /// A run of `\uXXXX` and `\u{X...}`.
    fn unicode(&mut self, out: &mut Vec<u8>) -> Read<()> {
        let rest = self.rest();
        let mut len = 0;
        let mut codes = Vec::new();
        while rest[len..].starts_with(b"\\u") {
            let braces = rest.get(len + 2) == Some(&b'{');
            let start = len + 2 + usize::from(braces);
            let most = if braces { 6 } else { 4 };
            let hex = run(&rest[start..], |b| b.is_ascii_hexdigit()).min(most);
            let end = start + hex;
            let whole = if braces { hex > 0 && rest.get(end) == Some(&b'}') } else { hex == 4 };
            if !whole {
                self.take(end);
                return Err(self.error("invalid Unicode escape sequence"));
            }
            codes.push(hex_value(&rest[start..end]));
            len = end + usize::from(braces);
        }
        self.take(len);
        let mut high = None;
        for code in codes {
            let code = match (code, high.take()) {
                (0xd800..=0xdbff, Some(_)) => {
                    return surrogate("Unicode high surrogate must not follow a high surrogate.");
                }
                (0xd800..=0xdbff, None) => {
                    high = Some(code);
                    continue;
                }
                (0xdc00..=0xdfff, Some(high)) => 0x10000 + ((high & 0x3ff) << 10) + (code & 0x3ff),
                (0xdc00..=0xdfff, None) | (_, Some(_)) => return surrogate(LONE_LOW),
                (_, None) => code,
            };
            self.add_character(code, out)?;
        }
        if high.is_some() { surrogate(LONE_LOW) } else { Ok(()) }
    }

    fn add_character(&self, code: u32, out: &mut Vec<u8>) -> Read<()> {
        if code == 0 {
            return soft(
                SqlError::new(
                    states::UNTRANSLATABLE_CHARACTER,
                    "unsupported Unicode escape sequence",
                )
                .detail("\\u0000 cannot be converted to text."),
            );
        }
        let Some(c) = char::from_u32(code) else {
            let message = if self.soft {
                "could not convert Unicode to server encoding"
            } else {
                "invalid Unicode code point"
            };
            return soft(SqlError::new(states::SYNTAX_ERROR, message));
        };
        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        Ok(())
    }
}

const LONE_LOW: &str = "Unicode low surrogate must follow a high surrogate.";

fn surrogate<T>(detail: &str) -> Read<T> {
    soft(super::invalid_syntax(states::INVALID_TEXT_REPRESENTATION).detail(detail))
}

fn hex_value(digits: &[u8]) -> u32 {
    digits.iter().fold(0, |n, b| (n << 4) | char::from(*b).to_digit(16).unwrap_or(0))
}

fn keyword(text: &[u8]) -> Token {
    let found = KEYWORDS.iter().find(|(word, lower, _)| {
        if *lower { word.as_bytes() == text } else { word.as_bytes().eq_ignore_ascii_case(text) }
    });
    found.map_or(Token::Ident, |(_, _, token)| *token)
}
