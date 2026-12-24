//! Translated from regex/ of the reference (see NOTICE): regular expressions, that are built as an automaton of colors of
//! characters and matched with a deterministic one made as it goes.
//!
//! An expression is compiled with [`compile`] and matched with [`Regex::find`]. The automaton that looks for a match can be
//! read with [`Regex::search_states`] and what is beside it, for the indexes that take their keys from an expression.

mod class;
mod color;
mod compact;
mod dfa;
mod exec;
mod export;
mod lex;
mod nfa;
mod optimize;
mod parse;
mod quantify;
#[cfg(test)]
mod tests;
mod tree;

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError};

use self::color::ColorMap;
pub use self::color::{Color, RAINBOW};
use self::compact::Compact;
pub use self::exec::{Inside, Span};
pub use self::export::Prefix;
use self::parse::{Lacon, Parser};
use self::tree::Node;
use crate::collation::Locale;

/// How an expression is read.
pub mod flags {
    /// An extended expression.
    pub const EXTENDED: u32 = 0o1;
    /// What advanced expressions add to extended ones.
    pub const ADVANCED_FEATURES: u32 = 0o2;
    /// An advanced expression.
    pub const ADVANCED: u32 = 0o3;
    /// A text without special characters.
    pub const QUOTE: u32 = 0o4;
    /// Letters match in either case.
    pub const NO_CASE: u32 = 0o10;
    /// Where the groups match does not matter.
    pub const NO_GROUPS: u32 = 0o20;
    /// Spaces and comments do not count.
    pub const EXPANDED: u32 = 0o40;
    /// A dot or a set that excludes does not take a new line.
    pub const NEWLINE_STOPS: u32 = 0o100;
    /// `^` and `$` are also at the ends of a line.
    pub const NEWLINE_ANCHORS: u32 = 0o200;
    /// New lines end lines.
    pub const NEWLINE: u32 = 0o300;
}

/// The most times that a quantifier can name.
const MAX_REPEAT: i32 = 255;
/// Any number of times.
const INFINITE: i32 = MAX_REPEAT + 1;

/// Why an expression cannot be compiled or matched.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Code {
    BadPattern,
    Collate,
    Ctype,
    Escape,
    SubReference,
    Bracket,
    Paren,
    Brace,
    BadBraces,
    Range,
    BadRepeat,
    Assert,
    BadOption,
    TooBig,
    BadArgument,
    Colors,
}

impl Code {
    fn message(self) -> &'static str {
        match self {
            Code::BadPattern => "invalid regexp (reg version 0.8)",
            Code::Collate => "invalid collating element",
            Code::Ctype => "invalid character class",
            Code::Escape => "invalid escape \\ sequence",
            Code::SubReference => "invalid backreference number",
            Code::Bracket => "brackets [] not balanced",
            Code::Paren => "parentheses () not balanced",
            Code::Brace => "braces {} not balanced",
            Code::BadBraces => "invalid repetition count(s)",
            Code::Range => "invalid character range",
            Code::BadRepeat => "quantifier operand invalid",
            Code::Assert => "\"cannot happen\" -- you found a bug",
            Code::BadOption => "invalid embedded option",
            Code::TooBig => "regular expression is too complex",
            Code::BadArgument => "invalid argument to regex function",
            Code::Colors => "too many colors",
        }
    }
}

/// An error of an expression, or one of the statement that uses it.
#[derive(Debug)]
pub enum RegexError {
    /// What is wrong with the expression.
    Expression(&'static str),
    /// The statement was cancelled, for example.
    Statement(Box<SqlError>),
}

impl From<Code> for RegexError {
    fn from(code: Code) -> RegexError {
        RegexError::Expression(code.message())
    }
}

impl From<SqlError> for RegexError {
    fn from(error: SqlError) -> RegexError {
        RegexError::Statement(Box::new(error))
    }
}

/// What a step of compiling or matching gives.
pub(crate) type Re<T> = Result<T, RegexError>;

/// A compiled expression.
#[derive(Debug)]
pub struct Regex {
    has_back_reference: bool,
    /// Whether nothing matches it.
    is_impossible: bool,
    flags: u32,
    groups: usize,
    nodes: Vec<Node>,
    root: u32,
    lacons: Vec<Lacon>,
    search: Compact,
    map: ColorMap,
    locale: Rc<Locale>,
}

/// Compiles an expression, given as its characters, with the [`flags`] and the letters of a collation.
pub fn compile(
    session: &Session,
    expression: &[u32],
    flags: u32,
    locale: Rc<Locale>,
) -> Result<Regex, RegexError> {
    let is_quoted = flags & flags::QUOTE != 0;
    let is_invalid = if flags & flags::EXTENDED != 0 {
        is_quoted
    } else {
        flags & flags::ADVANCED_FEATURES != 0
            || is_quoted && flags & (flags::EXPANDED | flags::NEWLINE) != 0
    };
    if is_invalid {
        return Err(Code::BadArgument.into());
    }
    Parser::new(session, expression, flags, locale)?.compile()
}

impl Regex {
    /// How many groups it has.
    pub fn groups(&self) -> usize {
        self.groups
    }
}

/// The characters of a text.
pub fn characters(text: &str) -> Vec<u32> {
    text.chars().map(u32::from).collect()
}
