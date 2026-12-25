//! The configurations, which say what dictionaries each kind of word goes through. Translated from utils/cache/ts_cache.c and
//! tsearch/ts_parse.c of the reference (see NOTICE).

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::functions::F_REGCONFIGIN;
use teseladb_rel_core::ids::{pg_ts_config, pg_ts_config_map, pg_ts_parser};
use teseladb_rel_core::{CacheId, HashMap, Oid, Row, Session, SqlError, SqlResult, states};

use super::dict::{self, ADDPOS, FILTER, Lexeme, PREFIX, SubState, with_context};
use super::parser::{ParserCall, Token, Tokens};
use super::vector::{MAX_WORD, limited};

/// The highest number of a kind of word.
const MAX_KIND: i32 = 255;
/// The most dictionaries of a kind of word.
const MAX_DICTIONARIES: usize = 100;
/// What `default_text_search_config` says before anybody sets it, when the session has no value for it.
const INITIAL: &str = "pg_catalog.simple";

/// A configuration.
#[derive(Debug, Default)]
pub struct Config {
    /// Its parser.
    pub parser: Oid,
    /// The dictionaries of each kind of word.
    maps: Vec<Vec<Oid>>,
}

#[derive(Default)]
struct Cache {
    version: u64,
    entries: HashMap<Oid, Rc<Config>>,
}

/// The configuration with an identifier.
pub fn config(s: &mut Session, oid: Oid) -> SqlResult<Rc<Config>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<Cache>();
    if cache.version != version {
        *cache = Cache { version, entries: HashMap::default() };
    }
    if let Some(config) = cache.entries.get(&oid) {
        return Ok(config.clone());
    }
    let row = s.lookup(CacheId::Tsconfigoid, &[oid.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for text search configuration {oid}"))
    })?;
    let parser = row.oid(pg_ts_config::CFGPARSER)?;
    if !parser.is_valid() {
        let message = format!("text search configuration {oid} has no parser");
        return Err(SqlError::internal(message));
    }
    let config = Rc::new(Config { parser, maps: maps(s, oid)? });
    s.slot::<Cache>().entries.insert(oid, config.clone());
    Ok(config)
}

fn maps(s: &mut Session, oid: Oid) -> SqlResult<Vec<Vec<Oid>>> {
    let key = [(pg_ts_config_map::MAPCFG, oid.into())];
    let catalog = s.catalog();
    let mut found = Vec::new();
    for row in catalog.scan(s, pg_ts_config_map::TSCONFIG_MAP_RELATION_ID, &key)? {
        let kind = row.need(pg_ts_config_map::MAPTOKENTYPE)?.as_i32()?;
        if !(1..=MAX_KIND).contains(&kind) {
            let message = format!("maptokentype value {kind} is out of range");
            return Err(SqlError::internal(message));
        }
        let place = row.need(pg_ts_config_map::MAPSEQNO)?.as_i32()?;
        found.push((kind as usize, place, row.oid(pg_ts_config_map::MAPDICT)?));
    }
    found.sort_unstable();
    let mut maps = vec![Vec::new(); found.last().map_or(0, |last| last.0 + 1)];
    for (kind, _, dictionary) in found {
        if maps[kind].len() >= MAX_DICTIONARIES {
            let message = "too many pg_ts_config_map entries for one token type";
            return Err(SqlError::internal(message));
        }
        maps[kind].push(dictionary);
    }
    Ok(maps)
}

/// The configuration that `default_text_search_config` names.
pub fn current(s: &mut Session) -> SqlResult<Oid> {
    let name = s.guc.get("default_text_search_config").unwrap_or(INITIAL).to_owned();
    if name.is_empty() {
        return Err(SqlError::internal("text search configuration isn't set"));
    }
    let oid = s.call(F_REGCONFIGIN, Oid::INVALID, &[Some(name.into())])?;
    oid.map_or(Ok(Oid::INVALID), |oid| oid.as_oid())
}

/// The row of a parser.
pub fn parser(s: &mut Session, oid: Oid) -> SqlResult<Rc<Row>> {
    let row = s.lookup(CacheId::Tsparseroid, &[oid.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for text search parser {oid}"))
    })?;
    let needed = [
        (pg_ts_parser::PRSSTART, "prsstart"),
        (pg_ts_parser::PRSTOKEN, "prstoken"),
        (pg_ts_parser::PRSEND, "prsend"),
    ];
    for (column, name) in needed {
        if !row.oid(column)?.is_valid() {
            let message = format!("text search parser {oid} has no {name} method");
            return Err(SqlError::internal(message));
        }
    }
    Ok(row)
}

/// Starts to cut a text with a parser.
pub fn tokens(s: &mut Session, parser_oid: Oid, text: &Rc<str>) -> SqlResult<Box<dyn Tokens>> {
    let start = parser(s, parser_oid)?.oid(pg_ts_parser::PRSSTART)?;
    let made = with_context(s, start, Rc::new(ParserCall::Start(text.clone())))?;
    match made.map(|made| made.downcast::<Box<dyn Tokens>>()) {
        Some(Ok(tokens)) => Ok(*tokens),
        _ => Err(SqlError::internal(format!("function {start} did not start a parser"))),
    }
}

/// Turns the words of a text into lexemes, some words at a time when a dictionary knows phrases.
struct Lexizer<'a> {
    config: &'a Config,
    text: &'a str,
    /// The words that are not lexemes yet, and the number of the first of them in the text.
    work: VecDeque<Token>,
    first: usize,
    /// The words that the last lexemes stand for.
    used: Vec<Token>,
    /// The dictionary that asked for more words, and the next word it has to see.
    asking: Option<Oid>,
    next: Option<usize>,
    state: SubState,
    /// The place of the next dictionary for the first word.
    place: usize,
    /// The last lexemes that the dictionary gave while it asked for more, and the last word of them.
    best: Option<Vec<Lexeme>>,
    best_word: usize,
}

impl<'a> Lexizer<'a> {
    fn new(config: &'a Config, text: &'a str) -> Lexizer<'a> {
        Lexizer {
            config,
            text,
            work: VecDeque::new(),
            first: 0,
            used: Vec::new(),
            asking: None,
            next: None,
            state: SubState::default(),
            place: 0,
            best: None,
            best_word: 0,
        }
    }

    fn add(&mut self, token: Token) {
        self.work.push_back(token);
        self.next = Some(self.first + self.work.len() - 1);
    }

    fn after(&self, word: usize) -> Option<usize> {
        Some(word + 1).filter(|n| *n < self.first + self.work.len())
    }

    fn use_first(&mut self) {
        self.used.extend(self.work.pop_front());
        self.first += 1;
        self.place = 0;
    }

    fn use_until(&mut self, word: Option<usize>) {
        while !self.work.is_empty() {
            let last = word == Some(self.first);
            if last {
                self.next = self.after(self.first);
            }
            self.use_first();
            if last {
                break;
            }
        }
    }

    fn dictionaries(&self, kind: i32) -> &'a [Oid] {
        usize::try_from(kind).ok().and_then(|n| self.config.maps.get(n)).map_or(&[], Vec::as_slice)
    }

    /// The lexemes of the first words that can be read, and those words.
    fn lexize(&mut self, s: &mut Session) -> SqlResult<(Option<Vec<Lexeme>>, Vec<Token>)> {
        loop {
            let found = match self.asking {
                None => self.one_word(s)?,
                Some(dictionary) => self.more_words(s, dictionary)?,
            };
            // A dictionary that starts or stops asking sends the words back to be read again.
            if let Some(lexemes) = found {
                return Ok((lexemes, std::mem::take(&mut self.used)));
            }
        }
    }

    fn one_word(&mut self, s: &mut Session) -> SqlResult<Option<Option<Vec<Lexeme>>>> {
        while let Some(token) = self.work.front() {
            let mut word = Cow::Borrowed(&self.text[token.at.clone()]);
            let dictionaries = self.dictionaries(token.kind);
            for (n, oid) in dictionaries.iter().enumerate().skip(self.place) {
                self.state = SubState::default();
                let lexemes = dict::dictionary(s, *oid)?.lexize(s, &word, Some(&mut self.state))?;
                if self.state.get_next {
                    self.asking = Some(*oid);
                    self.place = n + 1;
                    self.next = self.after(self.first);
                    self.keep(lexemes, self.first);
                    return Ok(None);
                }
                let Some(mut lexemes) = lexemes else { continue };
                if lexemes.first().is_some_and(|l| l.flags & FILTER != 0) {
                    word = Cow::Owned(lexemes.swap_remove(0).text);
                    continue;
                }
                self.use_first();
                return Ok(Some(Some(lexemes)));
            }
            self.use_first();
        }
        Ok(Some(None))
    }

    fn keep(&mut self, lexemes: Option<Vec<Lexeme>>, word: usize) {
        if lexemes.is_some() {
            self.best = lexemes;
            self.best_word = word;
        }
    }

    fn more_words(
        &mut self,
        s: &mut Session,
        dictionary: Oid,
    ) -> SqlResult<Option<Option<Vec<Lexeme>>>> {
        while let Some(n) = self.next {
            let token = self.work[n - self.first].clone();
            if token.kind != 0 {
                let dictionaries = self.dictionaries(token.kind);
                if dictionaries.is_empty() {
                    self.next = self.after(n);
                    continue;
                }
                if !dictionaries.contains(&dictionary) {
                    break;
                }
            }
            self.state.is_end = token.kind == 0;
            self.state.get_next = false;
            let word = &self.text[token.at];
            let lexemes =
                dict::dictionary(s, dictionary)?.lexize(s, word, Some(&mut self.state))?;
            if self.state.get_next {
                self.next = self.after(n);
                self.keep(lexemes, n);
                continue;
            }
            let until = if lexemes.is_some() { Some(n) } else { Some(self.best_word) };
            let Some(lexemes) = lexemes.or_else(|| self.best.take()) else { break };
            self.use_until(until);
            self.asking = None;
            self.place = 0;
            self.best = None;
            return Ok(Some(Some(lexemes)));
        }
        if self.next.is_none() {
            return Ok(Some(None));
        }
        // The other dictionaries see the first word.
        self.asking = None;
        Ok(None)
    }
}

/// What is done with the lexemes of some words. No lexemes are words that no dictionary knows.
pub type Each<'f> = dyn FnMut(&mut Session, Option<Vec<Lexeme>>, &[Token]) + 'f;

fn long_word(s: &Session) {
    let message = "word is too long to be indexed";
    let notice = SqlError::message(Severity::Notice, states::PROGRAM_LIMIT_EXCEEDED, message);
    s.notice(notice.detail(format!("Words longer than {MAX_WORD} characters are ignored.")));
}

/// Goes over the words of a text.
pub fn each_word(
    s: &mut Session,
    config: &Config,
    text: &Rc<str>,
    each: &mut Each<'_>,
) -> SqlResult<()> {
    let mut tokens = tokens(s, config.parser, text)?;
    let mut lexizer = Lexizer::new(config, text);
    loop {
        let token = tokens.next(s)?;
        let end = token.is_none();
        let nothing: Range<usize> = 0..0;
        let token = token.unwrap_or(Token { kind: 0, at: nothing });
        if token.at.len() > MAX_WORD {
            long_word(s);
            continue;
        }
        lexizer.add(token);
        loop {
            let (lexemes, used) = lexizer.lexize(s)?;
            let more = lexemes.is_some();
            each(s, lexemes, &used);
            if !more {
                break;
            }
        }
        if end {
            return Ok(());
        }
    }
}

/// A lexeme of a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    /// Its text.
    pub text: String,
    /// The lexemes of a place with the same number go together.
    pub variant: u16,
    /// Whether it stands for all that starts with it.
    pub prefix: bool,
    /// Its place.
    pub at: u16,
}

/// The lexemes of a text.
#[derive(Clone, Debug, Default)]
pub struct Parsed {
    /// The lexemes in their order in the text.
    pub words: Vec<Word>,
    /// The place of the last word.
    pub at: i32,
}

/// Adds the lexemes of a text.
pub fn parse_text(
    s: &mut Session,
    config_oid: Oid,
    parsed: &mut Parsed,
    text: &str,
) -> SqlResult<()> {
    let config = config(s, config_oid)?;
    each_word(s, &config, &Rc::from(text), &mut |s, lexemes, _| {
        let Some(lexemes) = lexemes else { return };
        parsed.at += 1;
        for lexeme in lexemes {
            if lexeme.text.len() > MAX_WORD {
                long_word(s);
                continue;
            }
            parsed.at += i32::from(lexeme.flags & ADDPOS != 0);
            parsed.words.push(Word {
                text: lexeme.text,
                variant: lexeme.variant,
                prefix: lexeme.flags & PREFIX != 0,
                at: limited(parsed.at),
            });
        }
    })
}
