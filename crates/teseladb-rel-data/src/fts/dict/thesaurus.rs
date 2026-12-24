//! The dictionary that changes a phrase for another. Translated from tsearch/dict_thesaurus.c of the reference (see
//! NOTICE).

use teseladb_rel_core::functions::F_REGDICTIONARYIN;
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult};

use super::files::{ConfigFile, broken, missing, repeated, space, unknown};
use super::{ADDPOS, Dictionary, Lexeme, Lexized, SubState, dictionary, give, options_of};

/// Where a word is in the phrases: the order they are in is that of the fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    /// The phrase.
    phrase: usize,
    /// The place in it.
    position: u16,
    /// How many lexemes the word gave in the same variant.
    lexemes: u16,
}

/// A word of a phrase as it was written.
struct Sample {
    word: String,
    phrase: usize,
    position: u16,
}

/// A word that takes the place of a phrase.
struct Written {
    word: String,
    variant: u16,
    as_is: bool,
}

#[derive(Default)]
struct Substitute {
    /// The place of the last word of the phrase.
    last: u16,
    written: Vec<Written>,
    lexemes: Vec<Lexeme>,
}

struct Thesaurus {
    dictionary: Oid,
    /// The lexemes in their order, the stop word last, and where they are in the phrases.
    words: Vec<(Option<String>, Vec<Place>)>,
    substitutes: Vec<Substitute>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    WaitWord,
    Word,
    WaitSubstitute,
    Substitute,
}

#[derive(Default)]
struct Reader {
    samples: Vec<Sample>,
    substitutes: Vec<Substitute>,
}

impl Reader {
    fn line(&mut self, line: &str) -> SqlResult<()> {
        let first = line.trim_start_matches(space);
        if first.is_empty() || first.starts_with('#') {
            return Ok(());
        }
        let phrase = self.substitutes.len();
        let mut substitute = Substitute::default();
        let (mut state, mut start, mut as_is) = (State::WaitWord, 0, false);
        let (mut position, mut variant) = (0u32, 0u32);
        let mut end_of_substitute = |start: usize, end: usize, position: u32, as_is: bool| {
            if start == end {
                return Err(broken("unexpected end of line or lexeme"));
            }
            substitute.last = (position as u16).wrapping_sub(1);
            let word = line[start..end].to_owned();
            substitute.written.push(Written { word, variant: variant as u16, as_is });
            variant += 1;
            Ok(())
        };
        for (at, c) in line.char_indices().skip_while(|(_, c)| space(*c)) {
            match state {
                State::WaitWord if c == ':' => {
                    if position == 0 {
                        return Err(broken("unexpected delimiter"));
                    }
                    state = State::WaitSubstitute;
                }
                State::WaitWord if !space(c) => (state, start) = (State::Word, at),
                State::Word if c == ':' || space(c) => {
                    let word = line[start..at].to_owned();
                    self.samples.push(Sample { word, phrase, position: position as u16 });
                    position += 1;
                    state = if c == ':' { State::WaitSubstitute } else { State::WaitWord };
                }
                State::WaitSubstitute if c == '*' || c == '\\' => {
                    (as_is, state, start) = (c == '*', State::Substitute, at + 1);
                }
                State::WaitSubstitute if !space(c) => {
                    (as_is, state, start) = (false, State::Substitute, at);
                }
                State::Substitute if space(c) => {
                    end_of_substitute(start, at, position, as_is)?;
                    state = State::WaitSubstitute;
                }
                _ => {}
            }
        }
        if state == State::Substitute {
            end_of_substitute(start, line.len(), position, as_is)?;
        }
        if variant == 0 || position == 0 {
            return Err(broken("unexpected end of line"));
        }
        if variant > u32::from(u16::MAX) || position > u32::from(u16::MAX) {
            return Err(broken("too many lexemes in thesaurus entry"));
        }
        self.substitutes.push(substitute);
        Ok(())
    }
}

/// The lexemes of the words of the phrases, in the order they are searched in.
fn compile_words(
    s: &mut Session,
    samples: Vec<Sample>,
    dictionary: &dyn Dictionary,
) -> SqlResult<Vec<(Option<String>, Vec<Place>)>> {
    let mut found = Vec::new();
    for Sample { word, phrase, position } in samples {
        let place = |lexemes| Place { phrase, position, lexemes };
        // The mark of a stop word.
        if word == "?" {
            found.push((None, place(1)));
            continue;
        }
        let rule = phrase + 1;
        let Some(lexemes) = dictionary.lexize(s, &word, None)? else {
            return Err(broken(format!(
                "thesaurus sample word \"{word}\" isn't recognized by subdictionary (rule {rule})"
            )));
        };
        if lexemes.is_empty() {
            let message = format!("thesaurus sample word \"{word}\" is a stop word (rule {rule})");
            return Err(
                broken(message).hint("Use \"?\" to represent a stop word within a sample phrase.")
            );
        }
        for variant in lexemes.chunk_by(|a, b| a.variant == b.variant) {
            let place = place(variant.len() as u16);
            found.extend(variant.iter().map(|l| (Some(l.text.clone()), place)));
        }
    }
    found.sort_by(|(a, x), (b, y)| {
        a.is_none().cmp(&b.is_none()).then_with(|| a.cmp(b)).then_with(|| x.cmp(y))
    });
    found.dedup();
    let mut words: Vec<(Option<String>, Vec<Place>)> = Vec::new();
    for (word, place) in found {
        match words.last_mut() {
            Some((last, places)) if *last == word => places.push(place),
            _ => words.push((word, vec![place])),
        }
    }
    Ok(words)
}

/// The lexemes of the words that take the place of a phrase.
fn compile_substitute(
    s: &mut Session,
    substitute: &mut Substitute,
    rule: usize,
    dictionary: &dyn Dictionary,
) -> SqlResult<()> {
    for Written { word, variant, as_is } in std::mem::take(&mut substitute.written) {
        let lexemes = if as_is {
            Some(vec![Lexeme { variant, ..Lexeme::new(word.as_str()) }])
        } else {
            dictionary.lexize(s, &word, None)?
        };
        let why = match lexemes {
            Some(lexemes) if !lexemes.is_empty() => {
                let first = substitute.lexemes.len();
                substitute.lexemes.extend(lexemes);
                substitute.lexemes[first].flags |= if first > 0 { ADDPOS } else { 0 };
                continue;
            }
            Some(_) => "is a stop word",
            None => "isn't recognized by subdictionary",
        };
        return Err(broken(format!("thesaurus substitute word \"{word}\" {why} (rule {rule})")));
    }
    Ok(())
}

pub fn init(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (mut reader, mut name) = (None, None);
    for option in &options_of(call)?.0 {
        match option.name.as_str() {
            "dictfile" if reader.is_some() => return Err(repeated("DictFile")),
            "dictfile" => {
                let file = ConfigFile::open(s, &option.text(), "ths", "thesaurus")?;
                let mut new = Reader::default();
                file.lines(|line| new.line(line).map(|()| true))?;
                reader = Some(new);
            }
            "dictionary" if name.is_some() => return Err(repeated("Dictionary")),
            "dictionary" => name = Some(option.text()),
            other => return Err(unknown("Thesaurus", other)),
        }
    }
    let Reader { samples, mut substitutes } = reader.ok_or_else(|| missing("DictFile"))?;
    let name = name.ok_or_else(|| missing("Dictionary"))?;
    let oid = s.call(F_REGDICTIONARYIN, Oid::INVALID, &[Some(name.into())])?;
    let oid = oid.map_or(Ok(Oid::INVALID), |oid| oid.as_oid())?;
    let used = dictionary(s, oid)?;
    let words = compile_words(s, samples, &*used)?;
    for (n, substitute) in substitutes.iter_mut().enumerate() {
        compile_substitute(s, substitute, n + 1, &*used)?;
    }
    Ok(give(call, Thesaurus { dictionary: oid, words, substitutes }))
}

/// Whether a phrase goes on from the word before, or there was none.
fn goes_on(before: Option<&[Place]>, phrase: usize) -> bool {
    before.is_none_or(|before| before.iter().any(|p| p.phrase == phrase))
}

/// Adds the phrases that have all the lexemes of a variant in a place, the last one first.
fn find_variant(
    found: &mut Vec<Place>,
    before: Option<&[Place]>,
    position: u16,
    mut lexemes: Vec<&[Place]>,
) {
    let count = lexemes.len();
    loop {
        let Some(mut place) = lexemes[0].first() else { return };
        let mut i = 0;
        while i < count {
            let rest = &mut lexemes[i];
            while rest.first().is_some_and(|p| p.phrase < place.phrase) {
                *rest = &rest[1..];
            }
            while let Some(p) = rest.first()
                && p.phrase == place.phrase
                && !(p.position == position && usize::from(p.lexemes) == count)
            {
                *rest = &rest[1..];
            }
            let Some(p) = rest.first() else { return };
            // A later phrase: the lexemes before this one have to get to it too.
            i = if p.phrase == place.phrase { i + 1 } else { 0 };
            place = p;
        }
        if goes_on(before, place.phrase) && !found.iter().any(|p| p.phrase == place.phrase) {
            found.insert(0, *place);
        }
        for rest in &mut lexemes {
            *rest = &rest[1..];
        }
    }
}

impl Thesaurus {
    fn places(&self, lexeme: Option<&str>) -> Option<&[Place]> {
        let order = |word: &Option<String>| match (word.as_deref(), lexeme) {
            (Some(a), Some(b)) => a.cmp(b),
            (a, b) => a.is_none().cmp(&b.is_none()),
        };
        let at = self.words.binary_search_by(|(word, _)| order(word)).ok()?;
        Some(&self.words[at].1)
    }
}

impl Dictionary for Thesaurus {
    fn lexize(
        &self,
        s: &mut Session,
        word: &str,
        state: Option<&mut SubState>,
    ) -> SqlResult<Lexized> {
        let Some(state) = state else {
            return Err(SqlError::internal("forbidden call of thesaurus or nested call"));
        };
        if state.is_end {
            return Ok(None);
        }
        let before = state.private.take().and_then(|p| p.downcast::<Vec<Place>>().ok());
        let before = before.as_deref().map(Vec::as_slice);
        let position = before.and_then(<[Place]>::first).map_or(0, |p| p.position + 1);
        let used = dictionary(s, self.dictionary)?;
        let mut found = Vec::new();
        match used.lexize(s, word, None)? {
            Some(lexemes) if !lexemes.is_empty() => {
                for variant in lexemes.chunk_by(|a, b| a.variant == b.variant) {
                    let places = variant.iter().map(|l| self.places(Some(&l.text)));
                    if let Some(places) = places.collect() {
                        find_variant(&mut found, before, position, places);
                    }
                }
            }
            Some(_) => {
                if let Some(places) = self.places(None) {
                    find_variant(&mut found, before, position, vec![places]);
                }
            }
            None => {}
        }
        state.get_next = false;
        if found.is_empty() {
            return Ok(None);
        }
        let whole = found.iter().position(|p| self.substitutes[p.phrase].last == position);
        // There may be a longer phrase after this one.
        state.get_next = whole.is_none() || found.len() > 1;
        let lexemes = whole.map(|at| self.substitutes[found[at].phrase].lexemes.clone());
        state.private = Some(Box::new(found));
        Ok(lexemes)
    }
}
