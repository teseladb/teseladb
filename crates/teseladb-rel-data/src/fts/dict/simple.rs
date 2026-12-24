//! The dictionary that only knows the stop words. Translated from tsearch/dict_simple.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, FnCall, Session, SqlResult};

use super::files::{StopList, letters, repeated, unknown};
use super::{Dictionary, Lexeme, Lexized, SubState, give, options_of};

struct Simple {
    stop: StopList,
    accept: bool,
}

pub fn init(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (mut stop, mut accept) = (None, None);
    for option in &options_of(call)?.0 {
        match option.name.as_str() {
            "stopwords" if stop.is_some() => return Err(repeated("StopWords")),
            "stopwords" => stop = Some(StopList::read(s, &option.text())?),
            "accept" if accept.is_some() => return Err(repeated("Accept")),
            "accept" => accept = Some(option.boolean()?),
            other => return Err(unknown("simple dictionary", other)),
        }
    }
    let (stop, accept) = (stop.unwrap_or_default(), accept.unwrap_or(true));
    Ok(give(call, Simple { stop, accept }))
}

impl Dictionary for Simple {
    fn lexize(&self, s: &mut Session, word: &str, _: Option<&mut SubState>) -> SqlResult<Lexized> {
        let text = letters(s)?.lower(word);
        if text.is_empty() || self.stop.has(&text) {
            return Ok(Some(Vec::new()));
        }
        Ok(self.accept.then(|| vec![Lexeme::new(text)]))
    }
}
