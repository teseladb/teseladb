//! The dictionary of synonyms. Translated from tsearch/dict_synonym.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, FnCall, Session, SqlResult};

use super::files::{ConfigFile, letters, missing, space, unknown};
use super::{Dictionary, Lexeme, Lexized, PREFIX, SubState, give, options_of};

struct Entry {
    word: String,
    synonym: String,
    flags: u16,
}

struct Synonyms {
    entries: Vec<Entry>,
    case_sensitive: bool,
}

pub fn init(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (mut name, mut case_sensitive) = (None, false);
    for option in &options_of(call)?.0 {
        match option.name.as_str() {
            "synonyms" => name = Some(option.text()),
            "casesensitive" => case_sensitive = option.boolean()?,
            other => return Err(unknown("synonym", other)),
        }
    }
    let name = name.ok_or_else(|| missing("Synonyms"))?;
    let file = ConfigFile::open(s, &name, "syn", "synonym")?;
    let letters = letters(s)?;
    let mut entries = Vec::new();
    file.lines(|line| {
        let mut words = line.split(space).filter(|w| !w.is_empty());
        // A line with one word says nothing.
        let (Some(word), Some(synonym)) = (words.next(), words.next()) else { return Ok(true) };
        let (synonym, flags) = match synonym.strip_suffix('*') {
            Some(start) => (start, PREFIX),
            None => (synonym, 0),
        };
        let cased = |t: &str| if case_sensitive { t.to_owned() } else { letters.lower(t) };
        entries.push(Entry { word: cased(word), synonym: cased(synonym), flags });
        Ok(true)
    })?;
    crate::support::qsort::qsort(&mut entries, &|a: &Entry, b: &Entry| a.word.cmp(&b.word));
    Ok(give(call, Synonyms { entries, case_sensitive }))
}

/// The place the search of the C library finds, which is one of several when a word is repeated.
fn find(entries: &[Entry], word: &str) -> Option<usize> {
    let (mut low, mut high) = (0, entries.len());
    while low < high {
        let middle = (low + high) / 2;
        match word.cmp(&entries[middle].word) {
            std::cmp::Ordering::Equal => return Some(middle),
            std::cmp::Ordering::Less => high = middle,
            std::cmp::Ordering::Greater => low = middle + 1,
        }
    }
    None
}

impl Dictionary for Synonyms {
    fn lexize(&self, s: &mut Session, word: &str, _: Option<&mut SubState>) -> SqlResult<Lexized> {
        if word.is_empty() || self.entries.is_empty() {
            return Ok(None);
        }
        let word = if self.case_sensitive { word.to_owned() } else { letters(s)?.lower(word) };
        Ok(find(&self.entries, &word).map(|at| {
            let entry = &self.entries[at];
            vec![Lexeme { flags: entry.flags, ..Lexeme::new(entry.synonym.as_str()) }]
        }))
    }
}
