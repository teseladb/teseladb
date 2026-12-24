//! Shows the parts of a text that match a query. Translated from tsearch/ts_parse.c and tsearch/wparser.c of the reference (see
//! NOTICE).

mod choose;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_ts_parser;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use super::config::{Config, config, current, each_word, parser};
use super::dict::{ADDPOS, with_context};
use super::options::{DictOption, deserialize};
use super::query::{Item, Query};
use super::vector::limited;
use crate::json::values::{change_json, change_jsonb};

/// A word of the text.
#[derive(Clone, Debug, Default)]
pub struct Word {
    /// Its text.
    pub text: String,
    /// Its kind.
    pub kind: i32,
    /// The place of its lexeme.
    pub at: u16,
    /// The item of the query that it matches.
    pub item: Option<usize>,
    /// It is the word before it again, for another item.
    pub repeated: bool,
    /// It is marked.
    pub selected: bool,
    /// It is shown.
    pub inside: bool,
    /// A space is shown instead.
    pub replaced: bool,
    /// It is left out of what is shown.
    pub skipped: bool,
}

/// A text and what of it is shown.
#[derive(Clone, Debug, Default)]
pub struct Headline {
    /// Its words.
    pub words: Vec<Word>,
    /// The place of the last lexeme.
    at: i32,
    /// What goes before a marked word.
    pub start: String,
    /// What goes after it.
    pub stop: String,
    /// What goes between two parts of the text.
    pub delimiter: String,
}

/// The context of the function `prsheadline` of a parser, which chooses the words that are shown.
pub struct HeadlineCall {
    /// The text.
    pub headline: RefCell<Headline>,
    /// The options.
    pub options: Vec<DictOption>,
    /// The query.
    pub query: Datum,
}

impl Headline {
    /// Says which items of the query the last word matches.
    fn find_items(&mut self, query: &Query<'_>, at: i32, lexeme: &[u8]) {
        let Some(last) = self.words.len().checked_sub(1) else { return };
        self.words[last].at = limited(at);
        for (n, item) in query.items().enumerate() {
            let Item::Operand(word) = item else { continue };
            let same = word.word == lexeme || word.prefix && lexeme.starts_with(word.word);
            if !same {
                continue;
            }
            if self.words[last].item.is_none() {
                self.words[last].item = Some(n);
            } else {
                let again = Word { item: Some(n), repeated: true, ..self.words[last].clone() };
                self.words.push(again);
            }
        }
    }

    /// Reads the words of a text.
    fn read(
        &mut self,
        s: &mut Session,
        config: &Config,
        query: &Query<'_>,
        text: &Rc<str>,
    ) -> SqlResult<()> {
        each_word(s, config, text, &mut |_, lexemes, words| {
            self.at += i32::from(lexemes.is_some());
            let lexemes = lexemes.unwrap_or_default();
            for word in words {
                if word.kind > 0 {
                    let text = text[word.at.clone()].to_owned();
                    self.words.push(Word { text, kind: word.kind, ..Word::default() });
                }
                let mut at = self.at;
                for lexeme in &lexemes {
                    at += i32::from(lexeme.flags & ADDPOS != 0);
                    self.find_items(query, at, lexeme.text.as_bytes());
                }
            }
            self.at += lexemes.iter().filter(|l| l.flags & ADDPOS != 0).count() as i32;
        })
    }

    /// The text that is shown.
    fn text(&self) -> String {
        let mut out = String::new();
        let (mut parts, mut in_part) = (0, false);
        for word in self.words.iter().filter(|w| !w.repeated) {
            if !word.inside {
                in_part = false;
                continue;
            }
            if !in_part {
                in_part = true;
                parts += 1;
                if parts > 1 {
                    out.push_str(&self.delimiter);
                }
            }
            if word.replaced {
                out.push(' ');
            } else if !word.skipped {
                let (start, stop) =
                    if word.selected { (&*self.start, &*self.stop) } else { ("", "") };
                out.extend([start, &word.text, stop]);
            }
        }
        out
    }
}

/// What makes a headline of each text of a call.
struct Maker {
    config: Rc<Config>,
    function: Oid,
    call: Rc<HeadlineCall>,
}

impl Maker {
    fn new(s: &mut Session, config_oid: Oid, query: &Datum) -> SqlResult<Maker> {
        let config = config(s, config_oid)?;
        let function = parser(s, config.parser)?.oid(pg_ts_parser::PRSHEADLINE)?;
        if !function.is_valid() {
            let message = "text search parser does not support headline creation";
            return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
        }
        let headline = RefCell::default();
        let call = Rc::new(HeadlineCall { headline, options: Vec::new(), query: query.clone() });
        Ok(Maker { config, function, call })
    }

    fn with_options(self, options: Option<&str>) -> SqlResult<Maker> {
        let Some(options) = options else { return Ok(self) };
        let headline = RefCell::new(self.call.headline.take());
        let query = self.call.query.clone();
        let call = Rc::new(HeadlineCall { headline, options: deserialize(options)?, query });
        Ok(Maker { call, ..self })
    }

    fn read(&self, s: &mut Session, text: &str) -> SqlResult<()> {
        let query = Query::new(&self.call.query)?;
        let mut headline = self.call.headline.borrow_mut();
        headline.words.clear();
        headline.read(s, &self.config, &query, &Rc::from(text))
    }

    fn show(&self, s: &mut Session) -> SqlResult<String> {
        with_context(s, self.function, self.call.clone())?;
        Ok(self.call.headline.borrow().text())
    }
}

#[derive(Clone, Copy)]
enum Source {
    Text,
    Json,
    Jsonb,
}

/// `given` says that the first argument is the configuration.
fn headline(
    s: &mut Session,
    call: &mut FnCall<'_>,
    given: bool,
    source: Source,
) -> SqlResult<Option<Datum>> {
    let n = usize::from(given);
    let config = if given { call.arg_oid(0)? } else { current(s)? };
    let (value, query) = (call.arg(n)?, call.arg(n + 1)?);
    let options = if call.args.len() > n + 2 { Some(call.arg_str(n + 2)?) } else { None };
    let maker = Maker::new(s, config, query)?;
    if let Source::Text = source {
        maker.read(s, value.as_str()?)?;
        return Ok(Some(maker.with_options(options)?.show(s)?.into()));
    }
    let maker = maker.with_options(options)?;
    let mut change = |s: &mut Session, text: &[u8]| {
        maker.read(s, &String::from_utf8_lossy(text))?;
        Ok(maker.show(s)?.into_bytes())
    };
    let changed = match source {
        Source::Jsonb => change_jsonb(s, value, &mut change)?,
        _ => change_json(s, value.as_bytes()?, &mut change)?,
    };
    Ok(Some(changed))
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("ts_headline_byid_opt", |s, c| headline(s, c, true, Source::Text)),
        ("ts_headline_byid", |s, c| headline(s, c, true, Source::Text)),
        ("ts_headline_opt", |s, c| headline(s, c, false, Source::Text)),
        ("ts_headline", |s, c| headline(s, c, false, Source::Text)),
        ("ts_headline_jsonb_byid_opt", |s, c| headline(s, c, true, Source::Jsonb)),
        ("ts_headline_jsonb_byid", |s, c| headline(s, c, true, Source::Jsonb)),
        ("ts_headline_jsonb_opt", |s, c| headline(s, c, false, Source::Jsonb)),
        ("ts_headline_jsonb", |s, c| headline(s, c, false, Source::Jsonb)),
        ("ts_headline_json_byid_opt", |s, c| headline(s, c, true, Source::Json)),
        ("ts_headline_json_byid", |s, c| headline(s, c, true, Source::Json)),
        ("ts_headline_json_opt", |s, c| headline(s, c, false, Source::Json)),
        ("ts_headline_json", |s, c| headline(s, c, false, Source::Json)),
        ("prsd_headline", choose::prsd_headline),
    ]);
}
