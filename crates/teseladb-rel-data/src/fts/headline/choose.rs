//! Chooses the words of a headline. Translated from the last part of tsearch/wparser_def.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::functions::F_INT4IN;
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult, states};

use super::{Headline, HeadlineCall, Word};
use crate::fts::options::DictOption;
use crate::fts::parser::kind;
use crate::fts::query::execute::{Check, Flags, Places, Ternary};
use crate::fts::query::{Operand, Query};

/// The longest text around a word or between parts, in bytes.
const MAX_AROUND: usize = i16::MAX as usize;

struct Options {
    min_words: i32,
    max_words: i32,
    short_word: i32,
    max_fragments: i32,
    all: bool,
}

/// Whether a kind of word is not counted among the words of the headline.
fn is_no_word(word: &Word) -> bool {
    matches!(word.kind as u8, kind::SPACE | kind::TAG) || is_skipped(word)
}

/// Whether the parts of the word come after it, so that it is not shown.
fn is_skipped(word: &Word) -> bool {
    let kinds = [kind::URL, kind::NUM_HYPHENATED, kind::ASCII_HYPHENATED, kind::HYPHENATED];
    kinds.contains(&(word.kind as u8))
}

/// Whether it is a word of the query.
fn is_wanted(word: &Word) -> bool {
    word.item.is_some() && !word.repeated
}

impl Options {
    fn read(s: &mut Session, headline: &mut Headline, given: &[DictOption]) -> SqlResult<Options> {
        let mut options =
            Options { min_words: 15, max_words: 35, short_word: 3, max_fragments: 0, all: false };
        headline.start = "<b>".into();
        headline.stop = "</b>".into();
        headline.delimiter = " ... ".into();
        for option in given {
            let text = option.text();
            let mut number = || -> SqlResult<i32> {
                let value = s.call(F_INT4IN, Oid::INVALID, &[Some(text.as_str().into())])?;
                value.map_or(Ok(0), |v| v.as_i32())
            };
            match option.name.to_ascii_lowercase().as_str() {
                "maxwords" => options.max_words = number()?,
                "minwords" => options.min_words = number()?,
                "shortword" => options.short_word = number()?,
                "maxfragments" => options.max_fragments = number()?,
                "startsel" => headline.start = text,
                "stopsel" => headline.stop = text,
                "fragmentdelimiter" => headline.delimiter = text,
                "highlightall" => {
                    let yes = ["1", "on", "true", "t", "y", "yes"];
                    options.all = yes.contains(&text.to_ascii_lowercase().as_str());
                }
                _ => {
                    let message = format!("unrecognized headline parameter: \"{}\"", option.name);
                    return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
                }
            }
        }
        options.check()?;
        Ok(options)
    }

    fn check(&self) -> SqlResult<()> {
        let wrong = [
            (self.min_words >= self.max_words, "MinWords must be less than MaxWords"),
            (self.min_words <= 0, "MinWords must be positive"),
            (self.short_word < 0, "ShortWord must be >= 0"),
            (self.max_fragments < 0, "MaxFragments must be >= 0"),
        ];
        match wrong.iter().find(|w| w.0) {
            Some((_, message)) if !self.all => {
                Err(SqlError::new(states::INVALID_PARAMETER_VALUE, *message))
            }
            _ => Ok(()),
        }
    }

    /// Whether a headline should not end at a word.
    fn is_bad_end(&self, word: &Word) -> bool {
        let no_end = is_no_word(word)
            || matches!(
                word.kind as u8,
                kind::SCIENTIFIC
                    | kind::VERSION
                    | kind::DECIMAL
                    | kind::SIGNED
                    | kind::UNSIGNED
                    | kind::PROTOCOL
                    | kind::ENTITY
            );
        (no_end || word.text.len() as i32 <= self.short_word) && !is_wanted(word)
    }
}

/// Looks for the words of the query in some words of the text.
struct Among<'a>(&'a [Word]);

impl Check for Among<'_> {
    fn check(
        &mut self,
        _: &mut Session,
        n: usize,
        _: &Operand<&[u8]>,
        places: Option<&mut Places>,
    ) -> SqlResult<Ternary> {
        let mut found = self.0.iter().filter(|w| w.item == Some(n)).peekable();
        if found.peek().is_none() {
            return Ok(Ternary::No);
        }
        if let Some(places) = places {
            for word in found {
                if places.at.last().is_none_or(|last| *last < word.at) {
                    places.at.push(word.at);
                }
            }
        }
        Ok(Ternary::Yes)
    }
}

/// Finds the parts of the text that match the query.
struct Covers<'a> {
    query: Query<'a>,
    locations: Vec<Places>,
    /// The place to look from.
    from: i32,
}

impl Covers<'_> {
    /// The places of the next part that has each thing the query asks for.
    fn places(&self) -> Option<(i32, i32)> {
        let mut last = None;
        for location in &self.locations {
            let first = location.at.iter().map(|p| i32::from(*p)).find(|p| *p >= self.from)?;
            last = last.max(Some(first));
        }
        let last = last?;
        let start = |location: &Places| {
            let starts = location.at.iter().rev().map(|p| i32::from(*p) - location.width);
            starts.into_iter().find(|p| *p <= last).unwrap_or(-1)
        };
        let first = self.locations.iter().map(start).min()?;
        // A phrase can start before the place to look from.
        Some((first.max(self.from), last))
    }

    /// The first and the last word of the next part.
    fn next(&mut self, s: &mut Session, words: &[Word]) -> SqlResult<Option<(usize, usize)>> {
        while let Some((first, last)) = self.places() {
            self.from = first + 1;
            let wanted = words.iter().enumerate().filter(|(_, w)| w.item.is_some());
            let upto = wanted.take_while(|(_, w)| i32::from(w.at) <= last);
            let (mut begin, mut end) = (None, None);
            for (n, word) in upto {
                if begin.is_none() && i32::from(word.at) >= first {
                    begin = Some(n);
                }
                end = Some(n);
            }
            // The locations do not say all that the query does, so the part is looked at again.
            if let (true, Some(begin), Some(end)) = (first <= last, begin, end) {
                let mut among = Among(&words[begin..=end]);
                if self.query.execute(s, Flags::default(), &mut among)? != Ternary::No {
                    return Ok(Some((begin, end)));
                }
            }
        }
        Ok(None)
    }
}

/// Shows the words from one to another, that one included.
fn show(words: &mut [Word], all: bool, from: i32, to: i32) {
    for n in from..=to {
        let word = &mut words[n as usize];
        word.selected |= word.item.is_some();
        word.replaced |= !all && word.kind as u8 == kind::TAG;
        word.skipped |= is_skipped(word);
        word.inside = !word.repeated;
    }
}

/// How many words of the text, up to some of them, are counted: the place of the last one.
fn first_words(words: &[Word], count: i32) -> i32 {
    let (mut found, mut last) = (0, -1);
    for (n, word) in words.iter().enumerate() {
        if found >= count {
            break;
        }
        found += i32::from(!is_no_word(word));
        last = n as i32;
    }
    last
}

#[derive(Clone, Copy, Debug)]
struct Fragment {
    first: i32,
    last: i32,
    wanted: i32,
    len: i32,
    chosen: bool,
    excluded: bool,
}

/// The first part of a cover that has no more words than the limit and starts and ends at words of the query.
fn next_fragment(words: &[Word], mut first: i32, mut last: i32, max_words: i32) -> Fragment {
    let word = |n: i32| &words[n as usize];
    while first < last && !is_wanted(word(first)) {
        first += 1;
    }
    let (mut len, mut wanted, mut n) = (0, 0, first);
    while n <= last && len < max_words {
        len += i32::from(!is_no_word(word(n)));
        wanted += i32::from(is_wanted(word(n)));
        n += 1;
    }
    if last > n {
        last = n;
        while n >= first {
            last = n;
            if is_wanted(word(n)) {
                break;
            }
            len -= i32::from(!is_no_word(word(n)));
            n -= 1;
        }
    }
    Fragment { first, last, wanted, len, chosen: false, excluded: false }
}

/// Makes a fragment longer at both sides, up to a good place to end.
fn stretch(words: &[Word], options: &Options, fragment: &mut Fragment) {
    let word = |n: i32| &words[n as usize];
    let counts = |n: i32| i32::from(!is_no_word(word(n)));
    let limit = (options.max_words - fragment.len) / 2;
    let (mut n, mut added, mut edge) = (fragment.first - 1, 0, fragment.first);
    while n >= 0 && added < limit && !word(n).inside {
        fragment.len += counts(n);
        added += counts(n);
        edge = n;
        n -= 1;
    }
    while edge < fragment.first && options.is_bad_end(word(edge)) {
        fragment.len -= counts(edge);
        edge += 1;
    }
    fragment.first = edge;
    (n, edge) = (fragment.last + 1, fragment.last);
    while n < words.len() as i32 && fragment.len < options.max_words && !word(n).inside {
        fragment.len += counts(n);
        edge = n;
        n += 1;
    }
    while edge > fragment.last && options.is_bad_end(word(edge)) {
        fragment.len -= counts(edge);
        edge -= 1;
    }
    fragment.last = edge;
}

/// Shows some parts of the text.
fn choose_fragments(
    s: &mut Session,
    words: &mut [Word],
    covers: &mut Covers<'_>,
    options: &Options,
) -> SqlResult<()> {
    let mut fragments = Vec::new();
    while let Some((first, end)) = covers.next(s, words)? {
        let mut first = first as i32;
        while first <= end as i32 {
            let fragment = next_fragment(words, first, end as i32, options.max_words);
            first = fragment.last + 1;
            fragments.push(fragment);
        }
    }
    let mut shown = false;
    for _ in 0..options.max_fragments {
        // The one with the most words of the query, and of those the shortest.
        let (mut best, mut wanted, mut len) = (None, 0, i32::MAX);
        for (n, f) in fragments.iter().enumerate().filter(|(_, f)| !f.chosen && !f.excluded) {
            if wanted < f.wanted || wanted == f.wanted && len > f.len {
                (best, wanted, len) = (Some(n), f.wanted, f.len);
            }
        }
        let Some(best) = best else { break };
        let chosen = &mut fragments[best];
        chosen.chosen = true;
        if chosen.len < options.max_words {
            stretch(words, options, chosen);
        }
        let Fragment { first, last, .. } = *chosen;
        show(words, options.all, first, last);
        shown = true;
        for (n, f) in fragments.iter_mut().enumerate() {
            f.excluded |= n != best && f.first <= last && f.last >= first;
        }
    }
    if !shown {
        let last = first_words(words, options.min_words);
        show(words, options.all, 0, last);
    }
    Ok(())
}

/// A part of the text that can be the headline.
struct Candidate {
    first: i32,
    last: i32,
    wanted: i32,
    /// Whether it has all of the cover it comes from.
    whole: bool,
}

/// Makes a headline from a cover, longer or shorter than it.
fn candidate(words: &[Word], options: &Options, start: i32, end: i32) -> Candidate {
    let word = |n: i32| &words[n as usize];
    let counts = |n: i32| i32::from(!is_no_word(word(n)));
    let wants = |n: i32| i32::from(is_wanted(word(n)));
    let (mut len, mut wanted) = (0, 0);
    let (mut first, mut last, mut n) = (start, start, start);
    while n <= end && len < options.max_words {
        len += counts(n);
        wanted += wants(n);
        last = n;
        n += 1;
    }
    if len < options.max_words {
        // It goes on from the last word of the cover to a good place to end.
        n -= 1;
        while n < words.len() as i32 && len < options.max_words {
            if n > end {
                len += counts(n);
                wanted += wants(n);
            }
            last = n;
            if !options.is_bad_end(word(n)) && len >= options.min_words {
                break;
            }
            n += 1;
        }
        if len < options.min_words {
            // The text ended, so it goes to the left.
            n = start - 1;
            while n >= 0 {
                len += counts(n);
                wanted += wants(n);
                let good = !options.is_bad_end(word(n)) && len >= options.min_words;
                if len >= options.max_words || good {
                    break;
                }
                n -= 1;
            }
            first = n.max(0);
        }
    } else {
        n = n.min(end);
        while len > options.min_words && options.is_bad_end(word(n)) {
            len -= counts(n);
            wanted -= wants(n);
            last = n - 1;
            n -= 1;
        }
    }
    Candidate { first, last, wanted, whole: first <= start && last >= end }
}

/// Shows one part of the text.
fn choose_words(
    s: &mut Session,
    words: &mut [Word],
    covers: &mut Covers<'_>,
    options: &Options,
) -> SqlResult<()> {
    if options.all {
        show(words, true, 0, words.len() as i32 - 1);
        return Ok(());
    }
    let mut best: Option<Candidate> = None;
    while let Some((first, last)) = covers.next(s, words)? {
        let new = candidate(words, options, first as i32, last as i32);
        let bad_end = |c: &Candidate| options.is_bad_end(&words[c.last as usize]);
        let better = best.as_ref().is_none_or(|old| {
            let order = new.whole.cmp(&old.whole).then(new.wanted.cmp(&old.wanted));
            order.is_gt() || order.is_eq() && !bad_end(&new) && bad_end(old)
        });
        if better {
            best = Some(new);
        }
    }
    let (first, last) = match best {
        Some(best) => (best.first, best.last),
        None => (0, first_words(words, options.min_words)),
    };
    show(words, false, first, last);
    Ok(())
}

/// Chooses the words with the options and the query of the `HeadlineCall` in the context.
pub fn prsd_headline(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let context = call.state.context.clone().and_then(|c| c.downcast::<HeadlineCall>().ok());
    let context: Rc<HeadlineCall> = context.ok_or_else(|| {
        SqlError::internal(format!("function {} was not called for a headline", call.info.name))
    })?;
    let headline = &mut *context.headline.borrow_mut();
    let options = Options::read(s, headline, &context.options)?;
    let query = Query::new(&context.query)?;
    let locations = if query.is_empty() {
        Vec::new()
    } else {
        query.locations(s, &mut Among(&headline.words))?
    };
    let mut covers = Covers { query, locations, from: 0 };
    if options.max_fragments == 0 {
        choose_words(s, &mut headline.words, &mut covers, &options)?;
    } else {
        choose_fragments(s, &mut headline.words, &mut covers, &options)?;
    }
    let around = [
        ("StartSel", &headline.start),
        ("StopSel", &headline.stop),
        ("FragmentDelimiter", &headline.delimiter),
    ];
    if let Some((name, _)) = around.iter().find(|(_, text)| text.len() > MAX_AROUND) {
        let message = format!("value for \"{name}\" is too long");
        return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
    }
    Ok(None)
}
