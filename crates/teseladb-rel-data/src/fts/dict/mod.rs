//! The dictionaries, which turn a word into lexemes. Translated from utils/cache/ts_cache.c and tsearch/dict.c of the
//! reference (see NOTICE).
//!
//! A dictionary is made by the function `tmplinit` of its template, which finds its options in `FnState::context` as
//! `DictOptions` and leaves an `Rc<dyn Dictionary>` in `FnState::extra`. A template without that function has `tmpllexize`
//! called for each word, with a `LexizeCall` in `FnState::context`; it leaves an `Option<Vec<Lexeme>>` in `FnState::extra`.

pub mod files;
mod ispell;
mod simple;
pub mod snowball;
mod synonym;
mod thesaurus;

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_ts_dict, pg_ts_template};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnState, FnTable, HashMap, Oid, Row, Session, SqlError, SqlResult,
};

use super::options::{DictOptions, deserialize};
use crate::array::text_array;

/// The lexeme goes in the position after the one before it.
pub const ADDPOS: u16 = 0x01;
/// The lexeme stands for all the words that start with it.
pub const PREFIX: u16 = 0x02;
/// The dictionary changed the word, and those after it have to see it.
pub const FILTER: u16 = 0x04;

/// A lexeme of a word.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lexeme {
    /// The lexemes with the same number are the parts of one way to read the word.
    pub variant: u16,
    /// `ADDPOS`, `PREFIX` and `FILTER`.
    pub flags: u16,
    /// Its text.
    pub text: String,
}

impl Lexeme {
    /// A lexeme that is all of the word.
    pub fn new(text: impl Into<String>) -> Lexeme {
        Lexeme { text: text.into(), ..Lexeme::default() }
    }
}

/// What a dictionary of phrases keeps from one word to the next.
#[derive(Default)]
pub struct SubState {
    /// There are no more words.
    pub is_end: bool,
    /// The dictionary wants the next word.
    pub get_next: bool,
    /// What it keeps.
    pub private: Option<Box<dyn Any>>,
}

/// `None` is a word the dictionary does not know, and no lexemes are a stop word.
pub type Lexized = Option<Vec<Lexeme>>;

/// A dictionary.
pub trait Dictionary {
    /// The lexemes of a word. A dictionary that uses this one gives no state.
    fn lexize(
        &self,
        s: &mut Session,
        word: &str,
        state: Option<&mut SubState>,
    ) -> SqlResult<Lexized>;
}

/// The call of a `tmpllexize`.
pub struct LexizeCall {
    /// The dictionary, if the template has a function that makes it.
    pub dictionary: Option<Rc<dyn Dictionary>>,
    /// The word.
    pub word: String,
    /// What it keeps, if whoever calls keeps it.
    pub state: Option<RefCell<SubState>>,
}

/// A dictionary whose template only has a function for the words.
struct Called(Oid);

impl Dictionary for Called {
    fn lexize(
        &self,
        s: &mut Session,
        word: &str,
        state: Option<&mut SubState>,
    ) -> SqlResult<Lexized> {
        let kept = state.as_ref().map(|state| {
            RefCell::new(SubState { is_end: state.is_end, get_next: state.get_next, private: None })
        });
        let mut state = state;
        if let (Some(kept), Some(state)) = (&kept, &mut state) {
            kept.borrow_mut().private = state.private.take();
        }
        let context = Rc::new(LexizeCall { dictionary: None, word: word.to_owned(), state: kept });
        let given = with_context(s, self.0, context.clone())?;
        if let (Some(kept), Some(state)) = (&context.state, state) {
            *state = kept.take();
        }
        match given.map(|g| g.downcast::<Lexized>()) {
            Some(Ok(lexemes)) => Ok(*lexemes),
            _ => Ok(None),
        }
    }
}

/// Calls a function of a template or of a parser with something in its context, and gives what it left.
pub fn with_context(
    s: &mut Session,
    function: Oid,
    context: Rc<dyn Any>,
) -> SqlResult<Option<Box<dyn Any>>> {
    let info = s.function(function)?;
    // The arguments are of the type `internal`, and what they are is in the context.
    let args = vec![Some(Datum::Bool(true)); info.arg_types.len()];
    let mut state = FnState { context: Some(context), ..FnState::default() };
    s.invoke(&mut FnCall { args: &args, collation: Oid::INVALID, info: &info, state: &mut state })?;
    Ok(state.extra)
}

/// Makes a dictionary with the function of its template, or fails if the options are not right.
pub fn make(s: &mut Session, init: Oid, options: DictOptions) -> SqlResult<Rc<dyn Dictionary>> {
    let made = with_context(s, init, Rc::new(options))?;
    match made.map(|made| made.downcast::<Rc<dyn Dictionary>>()) {
        Some(Ok(dictionary)) => Ok(*dictionary),
        _ => Err(SqlError::internal(format!("function {init} did not make a dictionary"))),
    }
}

/// The options of a call to the function of a template that makes the dictionary.
pub fn options_of(call: &FnCall<'_>) -> SqlResult<Rc<DictOptions>> {
    let options = call.state.context.clone().and_then(|c| c.downcast::<DictOptions>().ok());
    options.ok_or_else(|| {
        SqlError::internal(format!("function {} was not called for a dictionary", call.info.name))
    })
}

/// Leaves the dictionary a function made.
pub fn give(call: &mut FnCall<'_>, dictionary: impl Dictionary + 'static) -> Option<Datum> {
    let dictionary: Rc<dyn Dictionary> = Rc::new(dictionary);
    call.state.extra = Some(Box::new(dictionary));
    None
}

/// The function for the words of the templates whose dictionaries are a `Dictionary`.
pub fn lexize_function(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let context = call.state.context.clone().and_then(|c| c.downcast::<LexizeCall>().ok());
    let found = context.as_ref().and_then(|c| Some((c, c.dictionary.as_ref()?)));
    let Some((context, dictionary)) = found else {
        let message = format!("function {} was called without a dictionary", call.info.name);
        return Err(SqlError::internal(message));
    };
    let mut state = context.state.as_ref().map(RefCell::borrow_mut);
    let lexemes = dictionary.lexize(s, &context.word, state.as_deref_mut())?;
    call.state.extra = Some(Box::new(lexemes));
    Ok(None)
}

struct Entry {
    row: Rc<Row>,
    template: Rc<Row>,
    dictionary: Rc<dyn Dictionary>,
}

#[derive(Default)]
struct Cache {
    version: u64,
    entries: HashMap<Oid, Entry>,
}

/// The dictionary with an identifier.
pub fn dictionary(s: &mut Session, oid: Oid) -> SqlResult<Rc<dyn Dictionary>> {
    let version = s.catalog().version(s);
    let cache = s.slot::<Cache>();
    if cache.version == version
        && let Some(entry) = cache.entries.get(&oid)
    {
        return Ok(entry.dictionary.clone());
    }
    let row = s.lookup(CacheId::Tsdictoid, &[oid.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for text search dictionary {oid}"))
    })?;
    let template_oid = row.oid(pg_ts_dict::DICTTEMPLATE)?;
    if !template_oid.is_valid() {
        let message = format!("text search dictionary {oid} has no template");
        return Err(SqlError::internal(message));
    }
    let template = s.lookup(CacheId::Tstemplateoid, &[template_oid.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for text search template {template_oid}"))
    })?;
    let lexize = template.oid(pg_ts_template::TMPLLEXIZE)?;
    if !lexize.is_valid() {
        let message = format!("text search template {lexize} has no lexize method");
        return Err(SqlError::internal(message));
    }
    // The catalogs changed: only the dictionaries whose rows did are made again.
    let cache = s.slot::<Cache>();
    if cache.version != version {
        let old = std::mem::take(&mut cache.entries);
        cache.version = version;
        let same = |e: &Entry| Rc::ptr_eq(&e.row, &row) && Rc::ptr_eq(&e.template, &template);
        cache.entries.extend(old.into_iter().filter(|(k, e)| *k == oid && same(e)));
        if let Some(entry) = cache.entries.get(&oid) {
            return Ok(entry.dictionary.clone());
        }
    }
    let init = template.oid(pg_ts_template::TMPLINIT)?;
    let dictionary: Rc<dyn Dictionary> = if init.is_valid() {
        let options = match row.get(pg_ts_dict::DICTINITOPTION) {
            Some(text) => deserialize(text.as_str()?)?,
            None => Vec::new(),
        };
        make(s, init, DictOptions(options))?
    } else {
        Rc::new(Called(lexize))
    };
    let entry = Entry { row, template, dictionary: dictionary.clone() };
    s.slot::<Cache>().entries.insert(oid, entry);
    Ok(dictionary)
}

/// `ts_lexize`: a word through one dictionary.
fn ts_lexize(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let dictionary = dictionary(s, call.arg_oid(0)?)?;
    let word = call.arg_str(1)?;
    let mut state = SubState::default();
    let mut lexemes = dictionary.lexize(s, word, Some(&mut state))?;
    if state.get_next {
        state.is_end = true;
        if let Some(more) = dictionary.lexize(s, word, Some(&mut state))? {
            lexemes = Some(more);
        }
    }
    let Some(lexemes) = lexemes else { return Ok(None) };
    Ok(Some(text_array(lexemes.into_iter().map(|l| Some(l.text.into())).collect())?))
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("ts_lexize", ts_lexize),
        ("dsimple_init", simple::init),
        ("dsimple_lexize", lexize_function),
        ("dsynonym_init", synonym::init),
        ("dsynonym_lexize", lexize_function),
        ("dispell_init", ispell::init),
        ("dispell_lexize", lexize_function),
        ("thesaurus_init", thesaurus::init),
        ("thesaurus_lexize", lexize_function),
    ]);
    snowball::register(table);
}

#[cfg(test)]
mod tests;
