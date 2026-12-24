//! Goes through a text with the rules of the states. Translated from tsearch/wparser_def.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_types::collation::{Class, Locale};

use super::table::{NO_WIDTH, RULES, SPACING_MARKS, State};
use super::{Token, Tokens, kind};

/// The character goes in the word.
pub const NEXT: u8 = 0;
/// The word ends before the character.
pub const BINGO: u8 = 1;
/// Goes back to where the last `PUSH` was, to go on with the rule after it.
pub const POP: u8 = 2;
/// Keeps the place, in case what follows is not what it looks like.
pub const PUSH: u8 = 4;
/// Looks at the character again in the new state.
pub const RERUN: u8 = 8;
/// Forgets the last place it kept.
pub const CLEAR: u8 = 16;
/// Forgets the last place it kept but not its rule.
pub const MERGE: u8 = 32;
/// Forgets every place it kept.
pub const CLRALL: u8 = 64;

/// What a rule asks of the character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Test {
    /// Nothing.
    Any,
    /// The text has ended.
    End,
    /// It is in what goes with a script or a style.
    Ignored,
    /// It is this one.
    Is(u8),
    AsciiLetter,
    Alpha,
    Alnum,
    NotAlnum,
    Digit,
    HexDigit,
    Space,
    /// It is a mark that goes with a letter.
    Mark,
    /// It can be in a URL.
    UrlChar,
    /// The name of a host is wanted.
    HostWanted,
    /// The name of a host starts there; it goes in the word.
    Host,
    /// The path of a URL starts there; it goes in the word.
    UrlPath,
}

/// What is done besides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    /// Looks at which tag it is.
    Tags,
    /// Goes back to the start of the URL to read its host.
    FullUrl,
    /// Goes back to the start of the word to read its parts.
    Hyphen,
    /// Goes back to the start of the number.
    Version,
}

/// What is done in a state when a test passes.
#[derive(Clone, Copy, Debug)]
pub struct Rule {
    test: Test,
    flags: u8,
    /// The new state; `None` is the same one.
    to: Option<State>,
    kind: u8,
    special: Option<Special>,
}

/// A rule.
pub const fn rule(
    test: Test,
    flags: u8,
    to: Option<State>,
    kind: u8,
    special: Option<Special>,
) -> Rule {
    Rule { test, flags, to, kind, special }
}

#[derive(Clone, Copy)]
struct Position {
    /// Where the next character is.
    at: usize,
    /// The bytes of that character; 0 at the end.
    char_len: usize,
    /// The bytes and the characters of the word so far.
    bytes: usize,
    chars: usize,
    state: State,
    /// The rule that kept this place.
    pushed: Option<usize>,
}

impl Position {
    fn new(at: usize, state: State) -> Position {
        Position { at, char_len: 0, bytes: 0, chars: 0, state, pushed: None }
    }

    fn go_back(&mut self) {
        self.at -= self.bytes;
    }
}

struct Found {
    kind: u8,
    start: usize,
    bytes: usize,
    chars: usize,
}

/// The parser of `pg_catalog.default`.
pub struct Machine {
    text: Rc<str>,
    locale: Rc<Locale>,
    now: Position,
    kept: Vec<Position>,
    ignore: bool,
    want_host: bool,
}

impl Machine {
    /// A parser at the start of a text.
    pub fn new(text: Rc<str>, locale: Rc<Locale>) -> Machine {
        let now = Position::new(0, State::Base);
        Machine { text, locale, now, kept: Vec::new(), ignore: false, want_host: false }
    }

    fn char(&self) -> Option<char> {
        self.text[self.now.at..].chars().next()
    }

    fn is(&self, class: Class) -> bool {
        let Some(c) = self.char() else { return false };
        // Only a locale without letters of its own does not know this one, and there every such character is a letter.
        if !c.is_ascii() && !self.locale.is(u32::from('é'), Class::Alpha) {
            return matches!(class, Class::Alnum | Class::Alpha);
        }
        self.locale.is(c as u32, class)
    }

    fn is_mark(&self) -> bool {
        let Some(c) = self.char() else { return false };
        let c = c as u32;
        let after = NO_WIDTH.partition_point(|(first, _)| *first <= c);
        after > 0 && c <= NO_WIDTH[after - 1].1 || SPACING_MARKS.binary_search(&c).is_ok()
    }

    /// Reads a word from here with a parser of its own, and takes it if it is of a kind.
    fn takes(&mut self, s: &mut Session, wanted: u8) -> SqlResult<bool> {
        s.check_stack()?;
        let (state, want_host) = match wanted {
            kind::HOST => (State::Base, true),
            _ => (State::InUrlPathFirst, false),
        };
        let mut other = Machine {
            text: self.text.clone(),
            locale: self.locale.clone(),
            now: Position::new(self.now.at, state),
            kept: Vec::new(),
            ignore: false,
            want_host,
        };
        if state != State::Base {
            other.kept.push(Position::new(self.now.at, State::Base));
        }
        let Some(found) = other.get(s)?.filter(|found| found.kind == wanted) else {
            return Ok(false);
        };
        self.now.at += found.bytes;
        self.now.bytes += found.bytes;
        self.now.chars += found.chars;
        self.now.char_len = other.now.char_len;
        Ok(true)
    }

    fn passes(&mut self, s: &mut Session, test: Test) -> SqlResult<bool> {
        let byte = self.text.as_bytes().get(self.now.at).copied();
        let ascii = byte.filter(u8::is_ascii);
        Ok(match test {
            Test::Any => true,
            Test::End => self.now.at == self.text.len(),
            Test::Ignored => self.ignore,
            Test::Is(b) => byte == Some(b),
            Test::AsciiLetter => ascii.is_some() && self.is(Class::Alpha),
            Test::Alpha => self.is(Class::Alpha),
            Test::Alnum => self.is(Class::Alnum),
            Test::NotAlnum => !self.is(Class::Alnum),
            Test::Digit => self.is(Class::Digit),
            Test::HexDigit => ascii.is_some_and(|b| b.is_ascii_hexdigit()),
            Test::Space => self.is(Class::Space),
            Test::Mark => self.is_mark(),
            Test::UrlChar => {
                ascii.is_some_and(|b| b.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&b))
            }
            Test::HostWanted => std::mem::take(&mut self.want_host),
            Test::Host => self.takes(s, kind::HOST)?,
            Test::UrlPath => self.takes(s, kind::URL_PATH)?,
        })
    }

    fn special(&mut self, special: Special, start: usize) {
        match special {
            Special::Tags => {
                let bytes = self.text.as_bytes();
                let word = &bytes[start..bytes.len().min(start + self.now.chars)];
                let is =
                    |tags: &[&str]| tags.iter().any(|t| word.eq_ignore_ascii_case(t.as_bytes()));
                if is(&["<script", "<style"]) {
                    self.ignore = true;
                } else if is(&["</script", "</style"]) {
                    self.ignore = false;
                }
            }
            Special::FullUrl => {
                self.want_host = true;
                self.now.go_back();
            }
            Special::Hyphen => self.now.go_back(),
            Special::Version => {
                self.now.go_back();
                (self.now.bytes, self.now.chars) = (0, 0);
            }
        }
    }

    /// Changes the places it keeps as a rule says.
    fn follow(&mut self, flags: u8, rule: usize) {
        if flags & POP != 0 {
            if let Some(last) = self.kept.pop() {
                self.now = last;
            }
        } else if flags & PUSH != 0 {
            self.now.pushed = Some(rule);
            self.kept.push(self.now);
            self.now.pushed = None;
        } else if flags & CLEAR != 0 {
            self.kept.pop();
        } else if flags & CLRALL != 0 {
            self.kept.clear();
        } else if flags & MERGE != 0
            && let Some(last) = self.kept.pop()
        {
            self.now.state = last.state;
            self.now.pushed = last.pushed;
        }
    }

    fn get(&mut self, s: &mut Session) -> SqlResult<Option<Found>> {
        s.check()?;
        let len = self.text.len();
        if self.now.at >= len {
            return Ok(None);
        }
        let start = self.now.at;
        self.now.pushed = None;
        loop {
            self.now.char_len = self.char().map_or(0, char::len_utf8);
            // After a `POP` it goes on with the rule after the one that kept the place.
            let mut at = self.now.pushed.take().map_or(0, |rule| rule + 1);
            let rules = RULES[self.now.state as usize];
            while !self.passes(s, rules[at].test)? {
                at += 1;
            }
            let rule = rules[at];
            if let Some(special) = rule.special {
                self.special(special, start);
            }
            let mut found = None;
            if rule.flags & BINGO != 0 {
                let (bytes, chars) = (self.now.bytes, self.now.chars);
                found = Some(Found { kind: rule.kind, start, bytes, chars });
                (self.now.bytes, self.now.chars) = (0, 0);
            }
            self.follow(rule.flags, at);
            if let Some(state) = rule.to {
                self.now.state = state;
            }
            if found.is_some() || self.now.at >= len && rule.flags & RERUN == 0 {
                return Ok(found);
            }
            if rule.flags & (RERUN | POP) != 0 {
                continue;
            }
            self.now.at += self.now.char_len;
            self.now.bytes += self.now.char_len;
            self.now.chars += usize::from(self.now.char_len > 0);
        }
    }
}

impl Tokens for Machine {
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Token>> {
        let found = self.get(s)?;
        Ok(found.map(|f| Token { kind: f.kind.into(), at: f.start..f.start + f.bytes }))
    }
}
