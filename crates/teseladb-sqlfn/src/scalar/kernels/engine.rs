//! The regular expressions of the SQL functions over the node's engine (025 FR-012): the engine of `teseladb-mql`,
//! with the calls the brought code makes of a compiled expression.
//!
//! The engine has the syntax of PCRE2 in UTF mode. Flags are given as its options (`i`, `m`, `s`, `x` and `u`); a
//! group of flags at the start of the pattern, `(?i)`, is the engine's syntax too. A match that passes the engine's
//! limit of steps is an error, so every search answers a `Result`.
//!
//! A replacement names a group as `$1`, `${1}`, `$name` or `${name}`, and `$$` is a dollar sign.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use teseladb_mql::regex::Regex as Engine;

/// Why a pattern did not compile, or a search did not end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<Error> for teseladb_columns::error::ArrowError {
    fn from(error: Error) -> Self {
        Self::ComputeError(error.0)
    }
}

impl From<Error> for teseladb_sqlplan::common::SqlError {
    fn from(error: Error) -> Self {
        Self::Execution(error.0)
    }
}

impl From<teseladb_mql::MqlError> for Error {
    fn from(error: teseladb_mql::MqlError) -> Self {
        Self(error.message)
    }
}

/// The long names of the Unicode general categories (UAX #44, PropertyValueAliases) with their short ones. The
/// engine knows only the short names; the original's functions take both, as `\p{Letter}` or `\p{L}`.
const CATEGORY_NAMES: [(&str, &str); 39] = [
    ("other", "C"),
    ("control", "Cc"),
    ("format", "Cf"),
    ("unassigned", "Cn"),
    ("privateuse", "Co"),
    ("surrogate", "Cs"),
    ("letter", "L"),
    ("casedletter", "LC"),
    ("lowercaseletter", "Ll"),
    ("modifierletter", "Lm"),
    ("otherletter", "Lo"),
    ("titlecaseletter", "Lt"),
    ("uppercaseletter", "Lu"),
    ("mark", "M"),
    ("combiningmark", "M"),
    ("spacingmark", "Mc"),
    ("enclosingmark", "Me"),
    ("nonspacingmark", "Mn"),
    ("number", "N"),
    ("decimalnumber", "Nd"),
    ("letternumber", "Nl"),
    ("othernumber", "No"),
    ("punctuation", "P"),
    ("connectorpunctuation", "Pc"),
    ("dashpunctuation", "Pd"),
    ("closepunctuation", "Pe"),
    ("finalpunctuation", "Pf"),
    ("initialpunctuation", "Pi"),
    ("otherpunctuation", "Po"),
    ("openpunctuation", "Ps"),
    ("symbol", "S"),
    ("currencysymbol", "Sc"),
    ("modifiersymbol", "Sk"),
    ("mathsymbol", "Sm"),
    ("othersymbol", "So"),
    ("separator", "Z"),
    ("lineseparator", "Zl"),
    ("paragraphseparator", "Zp"),
    ("spaceseparator", "Zs"),
];

/// The short name of the general category whose long name is `name`, matched loosely (case, spaces, `-` and `_`
/// ignored, UAX #44 LM3).
fn short_category_name(name: &str) -> Option<&'static str> {
    let loose: String = name
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect();
    CATEGORY_NAMES.iter().find(|(long, _)| *long == loose).map(|(_, short)| *short)
}

/// `pattern` with each `\p{…}` or `\P{…}` that names a general category by its long name written with its short
/// name, which is the one the engine reads. An escaped backslash is passed over, so `\\p{Letter}` stays as it is.
fn short_category_names(pattern: &str) -> Cow<'_, str> {
    if !pattern.contains("\\p{") && !pattern.contains("\\P{") {
        return Cow::Borrowed(pattern);
    }
    let mut out = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let escape = &rest[at..];
        let braced = escape.get(1..3).filter(|s| *s == "p{" || *s == "P{");
        let replaced = braced.and_then(|letter| {
            let body = &escape[3..];
            let close = body.find('}')?;
            let (negated, name) = match body[..close].strip_prefix('^') {
                Some(name) => ("^", name),
                None => ("", &body[..close]),
            };
            let short = short_category_name(name)?;
            Some((format!("\\{}{{{negated}{short}}}", &letter[..1]), 3 + close + 1))
        });
        match replaced {
            Some((text, length)) => {
                out.push_str(&text);
                rest = &escape[length..];
            }
            None => {
                // The backslash and the character it escapes, whole.
                let length = escape[1..].chars().next().map_or(1, |c| 1 + c.len_utf8());
                out.push_str(&escape[..length]);
                rest = &escape[length..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// A compiled regular expression. Copies share the compiled program.
#[derive(Debug, Clone)]
pub struct Regex {
    engine: Rc<Engine>,
    /// The pattern as it was written, before its general categories took their short names.
    pattern: Rc<str>,
    /// The byte ranges of the last search, reused from search to search.
    slots: Rc<RefCell<Vec<Option<(usize, usize)>>>>,
}

/// A match: where it is in the text it was found in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match<'t> {
    text: &'t str,
    start: usize,
    end: usize,
}

impl<'t> Match<'t> {
    /// The byte where it starts.
    pub fn start(&self) -> usize {
        self.start
    }

    /// The byte after its end.
    pub fn end(&self) -> usize {
        self.end
    }

    /// The text it matched.
    pub fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }

    /// Whether it matched nothing.
    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }

    /// Its byte range.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start..self.end
    }
}

/// The groups of a match: the whole match first, then each group, `None` for one that took no part.
#[derive(Debug, Clone)]
pub struct Captures<'t> {
    text: &'t str,
    groups: Vec<Option<(usize, usize)>>,
    names: Rc<Engine>,
}

impl<'t> Captures<'t> {
    /// The group `index`, the whole match being 0.
    pub fn get(&self, index: usize) -> Option<Match<'t>> {
        let (start, end) = (*self.groups.get(index)?)?;
        Some(Match { text: self.text, start, end })
    }

    /// The group named `name`.
    pub fn name(&self, name: &str) -> Option<Match<'t>> {
        let index = self.names.names().iter().find(|(group, _)| group == name)?.1;
        self.get(index)
    }

    /// The number of groups, the whole match among them.
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Whether there are no groups: never, the whole match is one.
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The groups in order, the whole match first.
    pub fn iter(&self) -> impl Iterator<Item = Option<Match<'t>>> + '_ {
        (0..self.groups.len()).map(|index| self.get(index))
    }
}

/// Where the groups of the last match of [`Regex::captures_read`] are.
#[derive(Debug, Clone, Default)]
pub struct CaptureLocations {
    groups: Vec<Option<(usize, usize)>>,
}

impl CaptureLocations {
    /// The byte range of the group `index`, the whole match being 0.
    pub fn get(&self, index: usize) -> Option<(usize, usize)> {
        *self.groups.get(index)?
    }

    /// The number of groups, the whole match among them.
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Whether there are no groups.
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
}

impl Regex {
    /// Compiles `pattern`.
    pub fn new(pattern: &str) -> Result<Self, Error> {
        Self::with_flags(pattern, "")
    }

    /// Compiles `pattern` with `flags`, any of `i` (letters in either case), `m` (`^` and `$` at each line),
    /// `s` (`.` matches a line break), `x` (blanks and comments in the pattern are ignored) and `u` (UTF mode,
    /// always on).
    pub fn with_flags(pattern: &str, flags: &str) -> Result<Self, Error> {
        let engine = Engine::new(&short_category_names(pattern), flags)?;
        Ok(Self {
            engine: Rc::new(engine),
            pattern: Rc::from(pattern),
            slots: Rc::new(RefCell::new(Vec::new())),
        })
    }

    /// The pattern, as it was written.
    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    /// The number of groups, the whole match among them.
    pub fn captures_len(&self) -> usize {
        self.engine.groups() + 1
    }

    /// A place for the groups of a match, for [`Regex::captures_read`].
    pub fn capture_locations(&self) -> CaptureLocations {
        CaptureLocations { groups: vec![None; self.captures_len()] }
    }

    /// Whether the expression matches somewhere in `text`.
    pub fn is_match(&self, text: &str) -> Result<bool, Error> {
        Ok(self.find_at(text, 0)?.is_some())
    }

    /// The first match at or after the byte `start`.
    pub fn find_at<'t>(&self, text: &'t str, start: usize) -> Result<Option<Match<'t>>, Error> {
        let mut slots = self.slots.borrow_mut();
        if !self.engine.find_at_into(text, start, &mut slots)? {
            return Ok(None);
        }
        let (start, end) = slots[0].expect("a match has its whole range");
        Ok(Some(Match { text, start, end }))
    }

    /// The first match in `text`.
    pub fn find<'t>(&self, text: &'t str) -> Result<Option<Match<'t>>, Error> {
        self.find_at(text, 0)
    }

    /// The groups of the first match at or after the byte `start`.
    pub fn captures_at<'t>(
        &self,
        text: &'t str,
        start: usize,
    ) -> Result<Option<Captures<'t>>, Error> {
        let mut groups = Vec::with_capacity(self.captures_len());
        if !self.engine.find_at_into(text, start, &mut groups)? {
            return Ok(None);
        }
        groups.resize(self.captures_len(), None);
        Ok(Some(Captures { text, groups, names: Rc::clone(&self.engine) }))
    }

    /// The groups of the first match in `text`.
    pub fn captures<'t>(&self, text: &'t str) -> Result<Option<Captures<'t>>, Error> {
        self.captures_at(text, 0)
    }

    /// The groups of the first match in `text`, written into `locations`: the whole match, when there is one.
    pub fn captures_read<'t>(
        &self,
        locations: &mut CaptureLocations,
        text: &'t str,
    ) -> Result<Option<Match<'t>>, Error> {
        if !self.engine.find_at_into(text, 0, &mut locations.groups)? {
            return Ok(None);
        }
        locations.groups.resize(self.captures_len(), None);
        let (start, end) = locations.groups[0].expect("a match has its whole range");
        Ok(Some(Match { text, start, end }))
    }

    /// The matches of `text` that do not overlap, first to last. A match that is empty right where the one before
    /// ended is skipped, and the search goes on from the next character.
    pub fn find_iter<'r, 't>(&'r self, text: &'t str) -> Matches<'r, 't> {
        Matches {
            regex: self,
            text,
            at: 0,
            last_end: None,
            groups: Vec::with_capacity(self.captures_len()),
        }
    }

    /// The groups of each match of [`Regex::find_iter`].
    pub fn captures_iter<'r, 't>(&'r self, text: &'t str) -> CaptureMatches<'r, 't> {
        CaptureMatches { matches: self.find_iter(text) }
    }

    /// `text` with its first match replaced by `replacement`.
    pub fn replace<'t>(&self, text: &'t str, replacement: &str) -> Result<Cow<'t, str>, Error> {
        self.replacen(text, 1, replacement)
    }

    /// `text` with every match replaced by `replacement`.
    pub fn replace_all<'t>(&self, text: &'t str, replacement: &str) -> Result<Cow<'t, str>, Error> {
        self.replacen(text, 0, replacement)
    }

    /// `text` with its first `limit` matches replaced by `replacement`; every match when `limit` is 0.
    pub fn replacen<'t>(
        &self,
        text: &'t str,
        limit: usize,
        replacement: &str,
    ) -> Result<Cow<'t, str>, Error> {
        let mut out = String::new();
        let mut last = 0;
        let mut count = 0;
        let mut matches = self.find_iter(text);
        // One search for each match: the groups it found are expanded where they are.
        while let Some(found) = matches.next_match()? {
            out.push_str(&text[last..found.start()]);
            expand_groups(text, &matches.groups, &self.engine, replacement, &mut out);
            last = found.end();
            count += 1;
            if limit > 0 && count == limit {
                break;
            }
        }
        if count == 0 {
            return Ok(Cow::Borrowed(text));
        }
        out.push_str(&text[last..]);
        Ok(Cow::Owned(out))
    }
}

/// Writes `replacement` into `out` with the groups it names taken from `captures`.
pub fn expand(captures: &Captures<'_>, replacement: &str, out: &mut String) {
    expand_groups(captures.text, &captures.groups, &captures.names, replacement, out);
}

/// Writes `replacement` into `out` with the groups it names taken from the byte ranges `groups` of `text`, the
/// names of the groups from `names`.
fn expand_groups(
    text: &str,
    groups: &[Option<(usize, usize)>],
    names: &Engine,
    replacement: &str,
    out: &mut String,
) {
    let group_text =
        |index: usize| groups.get(index).copied().flatten().map(|(start, end)| &text[start..end]);
    let bytes = replacement.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let Some(dollar) = replacement[at..].find('$').map(|offset| at + offset) else {
            out.push_str(&replacement[at..]);
            return;
        };
        out.push_str(&replacement[at..dollar]);
        at = dollar + 1;
        if bytes.get(at) == Some(&b'$') {
            out.push('$');
            at += 1;
            continue;
        }
        let (name, next) = if bytes.get(at) == Some(&b'{') {
            match replacement[at + 1..].find('}') {
                Some(close) => (&replacement[at + 1..at + 1 + close], at + close + 2),
                None => {
                    out.push('$');
                    continue;
                }
            }
        } else {
            let length = replacement[at..]
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                .count();
            (&replacement[at..at + length], at + length)
        };
        if name.is_empty() {
            out.push('$');
            continue;
        }
        let group = match name.parse::<usize>() {
            Ok(index) => group_text(index),
            Err(_) => names
                .names()
                .iter()
                .find(|(group, _)| group == name)
                .and_then(|(_, index)| group_text(*index)),
        };
        if let Some(group) = group {
            out.push_str(group);
        }
        at = next;
    }
}

/// The matches of a text that do not overlap.
#[derive(Debug)]
pub struct Matches<'r, 't> {
    regex: &'r Regex,
    text: &'t str,
    at: usize,
    last_end: Option<usize>,
    /// The byte ranges of the groups of the last match, the whole match first.
    groups: Vec<Option<(usize, usize)>>,
}

impl<'t> Matches<'_, 't> {
    /// The next match, or the error of the search. Its groups stay in the iterator until the next search.
    pub fn next_match(&mut self) -> Result<Option<Match<'t>>, Error> {
        loop {
            if self.at > self.text.len() {
                return Ok(None);
            }
            if !self.regex.engine.find_at_into(self.text, self.at, &mut self.groups)? {
                self.at = self.text.len() + 1;
                return Ok(None);
            }
            self.groups.resize(self.regex.captures_len(), None);
            let (start, end) = self.groups[0].expect("a match has its whole range");
            let found = Match { text: self.text, start, end };
            if found.is_empty() && Some(found.end()) == self.last_end {
                // An empty match where the last one ended: search again from the next character.
                self.at = next_char(self.text, found.end());
                continue;
            }
            self.last_end = Some(found.end());
            self.at = found.end();
            return Ok(Some(found));
        }
    }
}

impl<'t> Iterator for Matches<'_, 't> {
    type Item = Result<Match<'t>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_match().transpose()
    }
}

/// The groups of the matches of a text that do not overlap.
#[derive(Debug)]
pub struct CaptureMatches<'r, 't> {
    matches: Matches<'r, 't>,
}

impl<'t> Iterator for CaptureMatches<'_, 't> {
    type Item = Result<Captures<'t>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.matches.next_match() {
            Ok(Some(_)) => Some(Ok(Captures {
                text: self.matches.text,
                groups: self.matches.groups.clone(),
                names: Rc::clone(&self.matches.regex.engine),
            })),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        }
    }
}

/// The byte after the character at `at`, or one past the end.
fn next_char(text: &str, at: usize) -> usize {
    text[at..].chars().next().map_or(text.len() + 1, |c| at + c.len_utf8())
}
