//! Translated from regex/regc_lex.c of the reference (see NOTICE): the parts that an expression is read in.

use super::class::CharClass;
use super::{Code, Re, flags};
use crate::collation::{Class, Locale};

/// A part of an expression.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Token {
    /// Before the first one.
    Start,
    /// After the last one.
    Eos,
    /// A character, in `value`.
    Plain,
    /// A digit of a bound, in `value`.
    Digit,
    /// A reference to the group in `value`.
    BackReference,
    /// `[.`
    Element,
    /// `[=`
    Equivalence,
    /// `[:`
    ClassName,
    /// The end of the last three.
    EndName,
    /// `\d` and the like.
    Class(CharClass),
    /// `\D` and the like.
    NotClass(CharClass),
    /// The hyphen between two characters.
    Range,
    /// The start of a lookaround constraint.
    Lacon(Look),
    WordEdge,
    NotWordEdge,
    TextStart,
    TextEnd,
    LineStart,
    LineEnd,
    WordStart,
    WordEnd,
    /// A quantifier; `value` is 1 if it prefers more.
    Star,
    Plus,
    Question,
    OpenBound,
    /// `value` is 1 if it prefers more.
    CloseBound,
    Comma,
    Or,
    /// `value` is 1 if the group counts.
    Open,
    Close,
    /// `value` is 0 if it excludes.
    OpenSet,
    CloseSet,
    Any,
}

/// What a lookaround constraint asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Look {
    pub is_ahead: bool,
    pub is_positive: bool,
}

/// Where the lexer is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Context {
    Extended,
    Basic,
    Quoted,
    ExtendedBound,
    BasicBound,
    Set,
    Name(char),
}

/// Reads the parts of an expression.
pub struct Lexer<'a> {
    text: &'a [u32],
    pub now: usize,
    pub flags: u32,
    /// The part before the one read.
    last: Token,
    /// The part read.
    pub token: Token,
    pub value: u32,
    context: Context,
    /// Whether it refers to a group.
    pub has_back_reference: bool,
    /// The groups opened.
    pub groups: usize,
}

fn is_class(locale: &Locale, c: u32, class: Class) -> bool {
    locale.is(c, class)
}

impl<'a> Lexer<'a> {
    pub fn new(text: &'a [u32], flags: u32, locale: &Locale) -> Re<Lexer<'a>> {
        let mut lexer = Lexer {
            text,
            now: 0,
            flags,
            last: Token::Start,
            token: Token::Start,
            value: 0,
            context: Context::Basic,
            has_back_reference: false,
            groups: 0,
        };
        lexer.prefixes(locale)?;
        if lexer.has(flags::QUOTE) {
            lexer.context = Context::Quoted;
        } else if lexer.has(flags::EXTENDED) {
            lexer.context = Context::Extended;
        }
        lexer.next(locale)?;
        Ok(lexer)
    }

    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    pub fn text(&self, from: usize, to: usize) -> &'a [u32] {
        &self.text[from..to]
    }

    fn peek(&self) -> Option<u32> {
        self.text.get(self.now).copied()
    }

    /// Whether these characters are the next ones.
    fn sees(&self, next: &str) -> bool {
        let rest = &self.text[self.now..];
        next.len() <= rest.len()
            && next.bytes().map(u32::from).eq(rest[..next.len()].iter().copied())
    }

    fn eat(&mut self, next: &str) -> bool {
        let sees = self.sees(next);
        if sees {
            self.now += next.len();
        }
        sees
    }

    fn set(&mut self, token: Token, value: u32) -> Re<()> {
        self.token = token;
        self.value = value;
        Ok(())
    }

    /// The kind of expression and the options at its start.
    fn prefixes(&mut self, locale: &Locale) -> Re<()> {
        const FEATURES: u32 = flags::ADVANCED_FEATURES;
        if self.has(flags::QUOTE) {
            return Ok(());
        }
        if self.text.len() >= 4 && self.eat("***") {
            if self.eat("?") {
                return Err(Code::BadPattern.into());
            }
            if self.eat("=") {
                self.flags |= flags::QUOTE;
                self.flags &= !(flags::ADVANCED | flags::EXPANDED | flags::NEWLINE);
                return Ok(());
            }
            if !self.eat(":") {
                return Err(Code::BadRepeat.into());
            }
            self.flags |= flags::ADVANCED;
        }
        let is_letter = |c: u32| is_class(locale, c, Class::Alpha);
        let has_options = self.flags & flags::ADVANCED == flags::ADVANCED
            && self.sees("(?")
            && self.text.get(self.now + 2).is_some_and(|c| is_letter(*c));
        if !has_options {
            return Ok(());
        }
        self.now += 2;
        while let Some(c) = self.peek().filter(|c| is_letter(*c)) {
            let (on, off) = match char::from_u32(c) {
                Some('b') => (0, flags::ADVANCED | flags::QUOTE),
                Some('c') => (0, flags::NO_CASE),
                Some('e') => (flags::EXTENDED, FEATURES | flags::QUOTE),
                Some('i') => (flags::NO_CASE, 0),
                Some('m' | 'n') => (flags::NEWLINE, 0),
                Some('p') => (flags::NEWLINE_STOPS, flags::NEWLINE_ANCHORS),
                Some('q') => (flags::QUOTE, flags::ADVANCED),
                Some('s') => (0, flags::NEWLINE),
                Some('t') => (0, flags::EXPANDED),
                Some('w') => (flags::NEWLINE_ANCHORS, flags::NEWLINE_STOPS),
                Some('x') => (flags::EXPANDED, 0),
                _ => return Err(Code::BadOption.into()),
            };
            self.flags = (self.flags | on) & !off;
            self.now += 1;
        }
        if !self.eat(")") {
            return Err(Code::BadOption.into());
        }
        if self.has(flags::QUOTE) {
            self.flags &= !(flags::EXPANDED | flags::NEWLINE);
        }
        Ok(())
    }

    /// Reads the next part.
    pub fn next(&mut self, locale: &Locale) -> Re<()> {
        self.last = self.token;
        loop {
            let has_spaces = matches!(
                self.context,
                Context::Extended | Context::Basic | Context::ExtendedBound | Context::BasicBound
            );
            if self.has(flags::EXPANDED) && has_spaces {
                self.skip(locale);
            }
            let Some(c) = self.peek() else {
                return match self.context {
                    Context::Extended | Context::Basic | Context::Quoted => self.set(Token::Eos, 0),
                    Context::ExtendedBound | Context::BasicBound => Err(Code::Brace.into()),
                    Context::Set | Context::Name(_) => Err(Code::Bracket.into()),
                };
            };
            self.now += 1;
            return match self.context {
                Context::Basic => self.basic(c, locale),
                Context::Quoted => self.set(Token::Plain, c),
                Context::ExtendedBound | Context::BasicBound => self.bound(c),
                Context::Set => self.in_set(c),
                Context::Name(end) => {
                    if c == u32::from(end) && self.eat("]") {
                        self.context = Context::Set;
                        self.set(Token::EndName, 0)
                    } else {
                        self.set(Token::Plain, c)
                    }
                }
                Context::Extended => {
                    if c == u32::from('(') && self.has(flags::ADVANCED_FEATURES) && self.eat("?#") {
                        // A comment.
                        let rest = &self.text[self.now..];
                        let end = rest.iter().position(|c| *c == u32::from(')'));
                        self.now += end.map_or(rest.len(), |n| n + 1);
                        continue;
                    }
                    self.extended(c, locale)
                }
            };
        }
    }

    fn bound(&mut self, c: u32) -> Re<()> {
        match char::from_u32(c) {
            Some(c @ '0'..='9') => self.set(Token::Digit, u32::from(c) - u32::from('0')),
            Some(',') => self.set(Token::Comma, self.value),
            Some('}') if self.context == Context::ExtendedBound => {
                self.context = Context::Extended;
                let prefers_more = self.prefers_more();
                self.set(Token::CloseBound, prefers_more)
            }
            Some('\\') if self.context == Context::BasicBound && self.eat("}") => {
                self.context = Context::Basic;
                self.set(Token::CloseBound, 1)
            }
            _ => Err(Code::BadBraces.into()),
        }
    }

    fn in_set(&mut self, c: u32) -> Re<()> {
        let is_first = self.last == Token::OpenSet;
        match char::from_u32(c) {
            Some(']') if !is_first => {
                self.context =
                    if self.has(flags::EXTENDED) { Context::Extended } else { Context::Basic };
                self.set(Token::CloseSet, 0)
            }
            Some('\\') if self.has(flags::ADVANCED_FEATURES) => {
                if self.peek().is_none() {
                    return Err(Code::Escape.into());
                }
                self.escape()?;
                match self.token {
                    Token::Plain | Token::Class(_) | Token::NotClass(_) => Ok(()),
                    _ => Err(Code::Escape.into()),
                }
            }
            Some('-') if !is_first && !self.sees("]") => self.set(Token::Range, c),
            Some('[') => {
                let (token, end) = match self.peek().map(char::from_u32) {
                    None => return Err(Code::Bracket.into()),
                    Some(Some('.')) => (Token::Element, '.'),
                    Some(Some('=')) => (Token::Equivalence, '='),
                    Some(Some(':')) => (Token::ClassName, ':'),
                    _ => return self.set(Token::Plain, c),
                };
                self.now += 1;
                self.context = Context::Name(end);
                self.set(token, 0)
            }
            _ => self.set(Token::Plain, c),
        }
    }

    /// 0 if a question mark after a quantifier makes it prefer less.
    fn prefers_more(&mut self) -> u32 {
        u32::from(!(self.has(flags::ADVANCED_FEATURES) && self.eat("?")))
    }

    /// `[[:<:]]` and `[[:>:]]`, and the start of the other sets.
    fn open_set(&mut self) -> Re<()> {
        if self.eat("[:<:]]") {
            return self.set(Token::WordStart, 0);
        }
        if self.eat("[:>:]]") {
            return self.set(Token::WordEnd, 0);
        }
        self.context = Context::Set;
        let excludes = self.eat("^");
        self.set(Token::OpenSet, u32::from(!excludes))
    }

    fn extended(&mut self, c: u32, locale: &Locale) -> Re<()> {
        match char::from_u32(c) {
            Some('|') => self.set(Token::Or, 0),
            Some(quantifier @ ('*' | '+' | '?')) => {
                let token = match quantifier {
                    '*' => Token::Star,
                    '+' => Token::Plus,
                    _ => Token::Question,
                };
                let prefers_more = self.prefers_more();
                self.set(token, prefers_more)
            }
            Some('{') => {
                if self.has(flags::EXPANDED) {
                    self.skip(locale);
                }
                if self.peek().is_some_and(|c| is_class(locale, c, Class::Digit)) {
                    self.context = Context::ExtendedBound;
                    self.set(Token::OpenBound, 0)
                } else {
                    self.set(Token::Plain, c)
                }
            }
            Some('(') if self.has(flags::ADVANCED_FEATURES) && self.eat("?") => {
                let look = |is_ahead, is_positive| Token::Lacon(Look { is_ahead, is_positive });
                let token = if self.eat(":") {
                    Token::Open
                } else if self.eat("=") {
                    look(true, true)
                } else if self.eat("!") {
                    look(true, false)
                } else if self.eat("<=") {
                    look(false, true)
                } else if self.eat("<!") {
                    look(false, false)
                } else {
                    return Err(Code::BadRepeat.into());
                };
                self.set(token, 0)
            }
            Some('(') => self.set(Token::Open, 1),
            Some(')') => self.set(Token::Close, c),
            Some('[') => self.open_set(),
            Some('.') => self.set(Token::Any, 0),
            Some('^') => self.set(Token::LineStart, 0),
            Some('$') => self.set(Token::LineEnd, 0),
            Some('\\') => {
                let Some(c) = self.peek() else { return Err(Code::Escape.into()) };
                if self.has(flags::ADVANCED_FEATURES) {
                    return self.escape();
                }
                self.now += 1;
                self.set(Token::Plain, c)
            }
            _ => self.set(Token::Plain, c),
        }
    }

    /// What a backslash of an advanced expression means.
    fn escape(&mut self) -> Re<()> {
        let c = self.text[self.now];
        self.now += 1;
        let Some(letter) = char::from_u32(c).filter(char::is_ascii_alphanumeric) else {
            return self.set(Token::Plain, c);
        };
        let plain = match letter {
            'a' => 0x07,
            'b' => 0x08,
            'B' => u32::from('\\'),
            'c' => {
                let c = self.peek().ok_or(Code::Escape)?;
                self.now += 1;
                c & 0x1f
            }
            'e' => 0x1b,
            'f' => 0x0c,
            'n' => 0x0a,
            'r' => 0x0d,
            't' => 0x09,
            'v' => 0x0b,
            'u' => self.character(4, 4)?,
            'U' => self.character(8, 8)?,
            'x' => self.character(1, 255)?,
            'A' => return self.set(Token::TextStart, 0),
            'Z' => return self.set(Token::TextEnd, 0),
            'm' => return self.set(Token::WordStart, 0),
            'M' => return self.set(Token::WordEnd, 0),
            'y' => return self.set(Token::WordEdge, 0),
            'Y' => return self.set(Token::NotWordEdge, 0),
            'd' => return self.set(Token::Class(CharClass::Digit), 0),
            'D' => return self.set(Token::NotClass(CharClass::Digit), 0),
            's' => return self.set(Token::Class(CharClass::Space), 0),
            'S' => return self.set(Token::NotClass(CharClass::Space), 0),
            'w' => return self.set(Token::Class(CharClass::Word), 0),
            'W' => return self.set(Token::NotClass(CharClass::Word), 0),
            '0'..='9' => return self.escaped_number(letter),
            _ => return Err(Code::Escape.into()),
        };
        self.set(Token::Plain, plain)
    }

    /// A reference to a group, or a character in octal.
    fn escaped_number(&mut self, first: char) -> Re<()> {
        let save = self.now;
        self.now -= 1;
        if first != '0' {
            let n = self.digits(10, 1, 255)?;
            let is_group = usize::try_from(n as i32).is_ok_and(|n| n > 0 && n <= self.groups);
            if self.now == save || is_group {
                self.has_back_reference = true;
                return self.set(Token::BackReference, n);
            }
            self.now = save - 1;
        }
        let mut c = self.digits(8, 1, 3)?;
        if c > 0xff {
            self.now -= 1;
            c >>= 3;
        }
        self.set(Token::Plain, c)
    }

    /// A character by its number.
    fn character(&mut self, min: usize, max: usize) -> Re<u32> {
        const LAST: u32 = 0x7fff_fffe;
        let c = self.digits(16, min, max)?;
        if c > LAST { Err(Code::Escape.into()) } else { Ok(c) }
    }

    fn digits(&mut self, base: u32, min: usize, max: usize) -> Re<u32> {
        let (mut n, mut len) = (0u32, 0);
        while len < max {
            let digit = self.peek().and_then(char::from_u32).and_then(|c| c.to_digit(base));
            let Some(digit) = digit else { break };
            n = n.wrapping_mul(base).wrapping_add(digit);
            self.now += 1;
            len += 1;
        }
        if len < min { Err(Code::Escape.into()) } else { Ok(n) }
    }

    /// A part of a basic expression.
    fn basic(&mut self, c: u32, locale: &Locale) -> Re<()> {
        match char::from_u32(c) {
            Some('*') if !matches!(self.last, Token::Start | Token::Open | Token::LineStart) => {
                self.set(Token::Star, 1)
            }
            Some('[') => self.open_set(),
            Some('.') => self.set(Token::Any, 0),
            Some('^') if matches!(self.last, Token::Start | Token::Open) => {
                self.set(Token::LineStart, 0)
            }
            Some('$') => {
                if self.has(flags::EXPANDED) {
                    self.skip(locale);
                }
                if self.peek().is_none() || self.sees("\\)") {
                    return self.set(Token::LineEnd, 0);
                }
                self.set(Token::Plain, c)
            }
            Some('\\') => self.basic_escape(),
            _ => self.set(Token::Plain, c),
        }
    }

    fn basic_escape(&mut self) -> Re<()> {
        let c = self.peek().ok_or(Code::Escape)?;
        self.now += 1;
        match char::from_u32(c) {
            Some('{') => {
                self.context = Context::BasicBound;
                self.set(Token::OpenBound, 0)
            }
            Some('(') => self.set(Token::Open, 1),
            Some(')') => self.set(Token::Close, c),
            Some('<') => self.set(Token::WordStart, 0),
            Some('>') => self.set(Token::WordEnd, 0),
            Some(digit @ '1'..='9') => {
                self.has_back_reference = true;
                self.set(Token::BackReference, u32::from(digit) - u32::from('0'))
            }
            _ => self.set(Token::Plain, c),
        }
    }

    /// Passes the spaces and the comments of an expanded expression.
    fn skip(&mut self, locale: &Locale) {
        loop {
            while self.peek().is_some_and(|c| is_class(locale, c, Class::Space)) {
                self.now += 1;
            }
            if !self.sees("#") {
                return;
            }
            while self.peek().is_some_and(|c| c != u32::from('\n')) {
                self.now += 1;
            }
        }
    }
}
