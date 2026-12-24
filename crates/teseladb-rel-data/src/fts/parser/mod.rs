//! What cuts a text into words. Translated from tsearch/wparser_def.c of the reference (see NOTICE).

mod calls;
mod machine;
mod table;

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};
use teseladb_rel_types::collation::locale;

use machine::Machine;

/// The kinds of words and what they are. The number of a kind is its place, from 1.
pub const KINDS: [(&str, &str); 23] = [
    ("asciiword", "Word, all ASCII"),
    ("word", "Word, all letters"),
    ("numword", "Word, letters and digits"),
    ("email", "Email address"),
    ("url", "URL"),
    ("host", "Host"),
    ("sfloat", "Scientific notation"),
    ("version", "Version number"),
    ("hword_numpart", "Hyphenated word part, letters and digits"),
    ("hword_part", "Hyphenated word part, all letters"),
    ("hword_asciipart", "Hyphenated word part, all ASCII"),
    ("blank", "Space symbols"),
    ("tag", "XML tag"),
    ("protocol", "Protocol head"),
    ("numhword", "Hyphenated word, letters and digits"),
    ("asciihword", "Hyphenated word, all ASCII"),
    ("hword", "Hyphenated word, all letters"),
    ("url_path", "URL path"),
    ("file", "File or path name"),
    ("float", "Decimal notation"),
    ("int", "Signed integer"),
    ("uint", "Unsigned integer"),
    ("entity", "XML entity"),
];

/// The number of each kind of word.
#[allow(missing_docs)]
pub mod kind {
    pub const ASCII_WORD: u8 = 1;
    pub const WORD: u8 = 2;
    pub const NUM_WORD: u8 = 3;
    pub const EMAIL: u8 = 4;
    pub const URL: u8 = 5;
    pub const HOST: u8 = 6;
    pub const SCIENTIFIC: u8 = 7;
    pub const VERSION: u8 = 8;
    pub const NUM_PART: u8 = 9;
    pub const PART: u8 = 10;
    pub const ASCII_PART: u8 = 11;
    pub const SPACE: u8 = 12;
    pub const TAG: u8 = 13;
    pub const PROTOCOL: u8 = 14;
    pub const NUM_HYPHENATED: u8 = 15;
    pub const ASCII_HYPHENATED: u8 = 16;
    pub const HYPHENATED: u8 = 17;
    pub const URL_PATH: u8 = 18;
    pub const FILE: u8 = 19;
    pub const DECIMAL: u8 = 20;
    pub const SIGNED: u8 = 21;
    pub const UNSIGNED: u8 = 22;
    pub const ENTITY: u8 = 23;
}

/// A word of a text: its kind and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    /// Its kind, from 1.
    pub kind: i32,
    /// Its bytes in the text.
    pub at: Range<usize>,
}

/// Cuts a text into words.
pub trait Tokens {
    /// The next word, or `None` at the end of the text.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Token>>;
}

/// The context of the functions of a parser of `pg_ts_parser`. `prsstart` finds the text and leaves in `FnState::extra` a
/// `Box<dyn Tokens>`, which gives the words from then on. `prstoken` finds that and leaves an `Option<Token>`.
pub enum ParserCall {
    /// The text to cut.
    Start(Rc<str>),
    /// What is being cut.
    Next(RefCell<Box<dyn Tokens>>),
}

/// The kinds of words of a parser, which its `prslextype` leaves in `FnState::extra`: number, name and description.
pub type Kinds = Vec<(i32, String, String)>;

fn context(call: &FnCall<'_>) -> SqlResult<Rc<ParserCall>> {
    let context = call.state.context.clone().and_then(|c| c.downcast::<ParserCall>().ok());
    context.ok_or_else(|| {
        SqlError::internal(format!("function {} was not called for a parser", call.info.name))
    })
}

fn start(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    if let ParserCall::Start(text) = &*context(call)? {
        let locale = locale(s, DEFAULT_COLLATION_OID)?;
        let tokens: Box<dyn Tokens> = Box::new(Machine::new(text.clone(), locale));
        call.state.extra = Some(Box::new(tokens));
    }
    Ok(None)
}

fn next_token(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut kind = 0;
    if let ParserCall::Next(tokens) = &*context(call)? {
        let token = tokens.borrow_mut().next(s)?;
        kind = token.as_ref().map_or(0, |t| t.kind);
        call.state.extra = Some(Box::new(token));
    }
    Ok(Some(kind.into()))
}

fn lextype(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let kinds = KINDS.iter().zip(1..).map(|((name, what), n)| (n, (*name).into(), (*what).into()));
    let kinds: Kinds = kinds.collect();
    call.state.extra = Some(Box::new(kinds));
    Ok(None)
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    calls::register(table);
    table.add(&[
        ("prsd_start", start),
        ("prsd_nexttoken", next_token),
        // What a text takes goes away with it.
        ("prsd_end", |_, _| Ok(None)),
        ("prsd_lextype", lextype),
    ]);
}
