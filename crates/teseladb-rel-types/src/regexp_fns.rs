//! Translated from utils/adt/regexp.c and `replace_text_regexp` of utils/adt/varlena.c of the reference (see NOTICE): the
//! functions and operators of regular expressions (029 FR-007).

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};

use crate::collation::{self, Locale};
use crate::encoding::{names, verify};
use crate::regex::{self, Prefix, Regex, RegexError, Span, flags};
use crate::support::{Ret, append, bad_parameter, get, get_opt, next_of_set, ok};
use crate::text::sound;
use crate::vector;

/// The error of an expression that is not right, or the one that stopped the statement. `what` goes before it.
pub fn invalid(what: &str, error: RegexError) -> SqlError {
    match error {
        RegexError::Statement(error) => *error,
        RegexError::Expression(message) => {
            SqlError::new(states::INVALID_REGULAR_EXPRESSION, format!("{what}: {message}"))
        }
    }
}

struct Compiled {
    pattern: String,
    flags: u32,
    collation: Oid,
    locale: Rc<Locale>,
    regex: Rc<Regex>,
}

/// The last expressions of a session, the most recent first.
#[derive(Default)]
struct Cache(Vec<Compiled>);

/// The collation of an expression.
fn locale(s: &mut Session, collation: Oid) -> SqlResult<Rc<Locale>> {
    let locale = collation::needed(s, collation, "regular expression")?;
    if locale.deterministic {
        return Ok(locale);
    }
    Err(SqlError::unsupported(
        "nondeterministic collations are not supported for regular expressions",
    ))
}

/// The compiled form of an expression, from the cache of the session if it is there.
pub fn compile(s: &mut Session, pattern: &str, flags: u32, collation: Oid) -> SqlResult<Rc<Regex>> {
    const MOST: usize = 32;
    let locale = locale(s, collation)?;
    let cache = &mut s.slot::<Cache>().0;
    let is_it = |c: &Compiled| {
        c.flags == flags
            && c.collation == collation
            && Rc::ptr_eq(&c.locale, &locale)
            && c.pattern == pattern
    };
    if let Some(at) = cache.iter().position(is_it) {
        cache[..=at].rotate_right(1);
        return Ok(cache[0].regex.clone());
    }
    let regex = regex::compile(s, &regex::characters(pattern), flags, locale.clone())
        .map_err(|e| invalid("invalid regular expression", e))?;
    let regex = Rc::new(regex);
    let new =
        Compiled { pattern: pattern.to_owned(), flags, collation, locale, regex: regex.clone() };
    let cache = &mut s.slot::<Cache>().0;
    cache.truncate(MOST - 1);
    cache.insert(0, new);
    Ok(regex)
}

/// Where an expression first matches in the characters of a text from one of them, with as many places as asked for.
pub fn find(
    s: &Session,
    regex: &Regex,
    text: &[u32],
    from: usize,
    wanted: usize,
) -> SqlResult<Option<Vec<Option<Span>>>> {
    regex.find(s, text, from, wanted).map_err(|e| invalid("regular expression failed", e))
}

/// Whether an expression matches a text.
pub fn matches(
    s: &mut Session,
    text: &str,
    pattern: &str,
    flags: u32,
    collation: Oid,
) -> SqlResult<bool> {
    let regex = compile(s, pattern, flags | flags::NO_GROUPS, collation)?;
    Ok(find(s, &regex, &regex::characters(text), 0, 0)?.is_some())
}

/// The text that every match of an expression starts with, and whether it is the whole match.
pub fn fixed_prefix(
    s: &mut Session,
    pattern: &str,
    ignores_case: bool,
    collation: Oid,
) -> SqlResult<Option<(String, bool)>> {
    let flags = flags::ADVANCED | if ignores_case { flags::NO_CASE } else { 0 };
    let regex = compile(s, pattern, flags | flags::NO_GROUPS, collation)?;
    let prefix = regex.prefix().map_err(|e| invalid("regular expression failed", e))?;
    let text = |c: &[u32]| c.iter().copied().filter_map(char::from_u32).collect();
    Ok(match prefix {
        Prefix::None => None,
        Prefix::Partial(characters) => Some((text(&characters), false)),
        Prefix::Exact(characters) => Some((text(&characters), true)),
    })
}

/// The options of a function: the flags of the expression, and whether it is for every match.
#[derive(Clone, Copy)]
struct Options {
    flags: u32,
    is_global: bool,
}

fn bad_option(options: &str) -> SqlError {
    let first: String = options.chars().take(1).collect();
    bad_parameter(format!("invalid regular expression option: \"{first}\""))
}

fn options(options: Option<&str>) -> SqlResult<Options> {
    let mut read = Options { flags: flags::ADVANCED, is_global: false };
    let options = options.unwrap_or("");
    for (at, c) in options.char_indices() {
        let (on, off) = match c {
            'g' => {
                read.is_global = true;
                continue;
            }
            // The second is for an extended expression, but the reference reads it as a basic one.
            'b' | 'e' => (0, flags::ADVANCED | flags::QUOTE),
            'c' => (0, flags::NO_CASE),
            'i' => (flags::NO_CASE, 0),
            'm' | 'n' => (flags::NEWLINE, 0),
            'p' => (flags::NEWLINE_STOPS, flags::NEWLINE_ANCHORS),
            'q' => (flags::QUOTE, flags::ADVANCED),
            's' => (0, flags::NEWLINE),
            't' => (0, flags::EXPANDED),
            'w' => (flags::NEWLINE_ANCHORS, flags::NEWLINE_STOPS),
            'x' => (flags::EXPANDED, 0),
            _ => return Err(bad_option(&options[at..])),
        };
        read.flags = (read.flags & !off) | on;
    }
    Ok(read)
}

/// The options of a function that is always for one match, or always for all.
fn options_of(given: Option<&str>, function: &str) -> SqlResult<u32> {
    let read = options(given)?;
    if read.is_global {
        return Err(no_global(function));
    }
    Ok(read.flags)
}

fn no_global(function: &str) -> SqlError {
    bad_parameter(format!("{function} does not support the \"global\" option"))
}

/// An integer argument, that has to be at least some value; that one is also the default unless another is given.
fn number(
    args: &[Option<Datum>],
    n: usize,
    name: &str,
    (least, default): (i32, i32),
) -> SqlResult<usize> {
    let value = if n < args.len() { get(args, n)? } else { default };
    if value < least {
        return Err(bad_parameter(format!("invalid value for parameter \"{name}\": {value}")));
    }
    Ok(value as usize)
}

/// The matches of an expression in a text.
struct Found {
    text: Vec<u32>,
    /// The places of each match: its groups if they were asked for and it has some, or else the whole match.
    matches: Vec<Vec<Option<Span>>>,
    /// How many places each match has.
    places: usize,
}

/// What to look for.
#[derive(Clone, Copy)]
struct Search {
    flags: u32,
    is_global: bool,
    from: usize,
    with_groups: bool,
    /// Leaves out the empty matches at the ends or beside another match.
    skips_empty: bool,
}

fn find_all(
    s: &mut Session,
    (text, pattern): (&str, &str),
    collation: Oid,
    search: Search,
) -> SqlResult<Found> {
    let text = regex::characters(text);
    let no_groups = if search.with_groups { 0 } else { flags::NO_GROUPS };
    let regex = compile(s, pattern, search.flags | no_groups, collation)?;
    let groups = if search.with_groups { regex.groups() } else { 0 };
    let mut found = Found { matches: vec![], places: groups.max(1), text };
    let (mut from, mut last_end) = (search.from, 0);
    while let Some(mut places) = find(s, &regex, &found.text, from, groups + 1)? {
        let (start, end) = whole(&places)?;
        if !search.skips_empty || (start < found.text.len() && end > last_end) {
            if groups > 0 {
                places.remove(0);
            }
            found.matches.push(places);
        }
        last_end = end;
        if !search.is_global {
            break;
        }
        from = if start == end { end + 1 } else { end };
        if from > found.text.len() {
            break;
        }
    }
    Ok(found)
}

/// The place of a whole match.
fn whole(places: &[Option<Span>]) -> SqlResult<Span> {
    let place = places.first().copied().flatten();
    place.ok_or_else(|| SqlError::internal("a match has no place"))
}

impl Found {
    fn part(&self, (from, to): Span) -> Datum {
        let text: String = self.text[from..to].iter().copied().filter_map(char::from_u32).collect();
        text.into()
    }

    /// The array with the places of a match.
    fn array(&self, places: &[Option<Span>]) -> SqlResult<Datum> {
        let parts = places.iter().map(|place| place.map(|place| self.part(place)));
        vector::nullable(TEXTOID, parts.collect())
    }

    /// The parts of the text that no match has.
    fn between(&self) -> SqlResult<Vec<Datum>> {
        let mut from = 0;
        let mut parts = Vec::with_capacity(self.matches.len() + 1);
        for places in &self.matches {
            let (start, end) = whole(places)?;
            if start < from {
                return Err(SqlError::internal("invalid match starting position"));
            }
            parts.push(self.part((from, start)));
            from = end;
        }
        parts.push(self.part((from, self.text.len())));
        Ok(parts)
    }

    /// The place of a group of the match `n`, or of the whole match.
    fn place(&self, n: usize, group: usize) -> Option<Span> {
        let places = self.matches.get(n - 1).filter(|_| group <= self.places)?;
        places[group.saturating_sub(1)]
    }
}

/// How the text that replaces a match uses it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Uses {
    Nothing,
    Match,
    Groups,
}

fn uses(replacement: &str) -> Uses {
    let mut uses = Uses::Nothing;
    let mut rest = replacement;
    while let Some(at) = rest.find('\\') {
        let mut after = rest[at + 1..].chars();
        match after.next() {
            Some('1'..='9') => return Uses::Groups,
            Some(_) => uses = Uses::Match,
            None => {}
        }
        rest = after.as_str();
    }
    uses
}

/// Adds the text that replaces a match, with the parts of the match that it names.
fn add_replacement(
    out: &mut Vec<u8>,
    replacement: &str,
    places: &[Option<Span>],
    part: impl Fn(Span) -> std::ops::Range<usize>,
    text: &[u8],
) -> SqlResult<()> {
    let mut rest = replacement;
    while let Some(at) = rest.find('\\') {
        append(out, &rest.as_bytes()[..at])?;
        rest = &rest[at + 1..];
        let group = match rest.as_bytes().first() {
            Some(digit @ b'1'..=b'9') => usize::from(digit - b'0'),
            Some(b'&') => 0,
            Some(b'\\') => {
                append(out, b"\\")?;
                rest = &rest[1..];
                continue;
            }
            _ => {
                append(out, b"\\")?;
                continue;
            }
        };
        rest = &rest[1..];
        if let Some(place) = places.get(group).copied().flatten() {
            append(out, &text[part(place)])?;
        }
    }
    append(out, rest.as_bytes())
}

/// The characters of a text that can be damaged and where each one starts, with the end of the last one: one that is cut
/// is not there, nor what follows a zero that stands for one.
fn read(text: &[u8]) -> (Vec<u32>, Vec<usize>) {
    if let Some(text) = sound(text) {
        let starts = text.char_indices().map(|(at, _)| at).chain([text.len()]);
        return (regex::characters(text), starts.collect());
    }
    let (mut characters, mut starts, mut at) = (vec![], vec![0], 0);
    while let Some(length) = verify::char_length(names::UTF8, &text[at..])
        && let Some(bytes) = text.get(at..at + length)
        && bytes != [0]
    {
        // The bits of the first byte that are not its length, and six of each of the others.
        let first = if length == 1 { bytes[0] } else { bytes[0] & (0x7f >> length) };
        let code = |code: u32, byte: &u8| code << 6 | u32::from(byte & 0x3f);
        characters.push(bytes[1..].iter().fold(u32::from(first), code));
        at += length;
        starts.push(at);
    }
    (characters, starts)
}

/// Replaces the match `n` of an expression from a character of a text, or all of them if it is 0.
fn replace(
    s: &mut Session,
    (text, pattern, replacement): (&[u8], &str, &str),
    mut flags: u32,
    collation: Oid,
    (mut from, n): (usize, usize),
) -> Ret {
    const PLACES: usize = 10;
    let (characters, starts) = read(text);
    let uses = uses(replacement);
    let mut wanted = PLACES;
    if uses < Uses::Groups {
        flags |= flags::NO_GROUPS;
        wanted = 1;
    }
    let regex = compile(s, pattern, flags, collation)?;
    let part = |(from, to): Span| starts[from]..starts[to];
    let mut out = vec![];
    let (mut done, mut count) = (0, 0);
    while from <= characters.len() {
        s.check()?;
        let Some(places) = find(s, &regex, &characters, from, wanted)? else { break };
        let (start, end) = whole(&places)?;
        from = if start == end { end + 1 } else { end };
        count += 1;
        if n > 0 && count != n {
            continue;
        }
        append(&mut out, &text[part((done, start))])?;
        if uses == Uses::Nothing {
            append(&mut out, replacement.as_bytes())?;
        } else {
            add_replacement(&mut out, replacement, &places, part, text)?;
        }
        done = end;
        if n > 0 {
            break;
        }
    }
    append(&mut out, &text[starts[done]..])?;
    ok(Datum::bytes(out))
}

fn bad_escape(code: teseladb_rel_core::SqlState, message: &str) -> SqlError {
    SqlError::new(code, message)
}

/// Turns the pattern of `SIMILAR TO` or of `SUBSTRING … SIMILAR` into an expression.
fn from_similar(pattern: &str, escape: Option<&str>) -> SqlResult<String> {
    let escape = escape.unwrap_or("\\");
    let mut marks = escape.chars();
    let mark = marks.next();
    if marks.next().is_some() {
        let error = bad_escape(states::INVALID_ESCAPE_SEQUENCE, "invalid escape string");
        return Err(error.hint("Escape string must be empty or one character."));
    }
    // The pattern has to match the whole text. With two separators the part between them is the group.
    let mut out = String::from("^(?:");
    let (mut is_escaped, mut separators) = (false, 0);
    // The depth of the brackets, and how far from the start of one: 1 just after it, 2 after `^`, 3 later.
    let (mut depth, mut place) = (0, 0);
    // A mark of more than a byte makes the others be read alone, without a place in the brackets.
    let is_long = mark.is_some_and(|m| m.len_utf8() > 1);
    for c in pattern.chars() {
        if is_long && c.len_utf8() > 1 {
            if is_escaped {
                out.extend(['\\', c]);
                is_escaped = false;
            } else if mark == Some(c) {
                is_escaped = true;
            } else {
                out.push(c);
            }
        } else if is_escaped {
            is_escaped = false;
            if c == '"' && depth < 1 {
                out.push_str(match separators {
                    0 => "){1,1}?(",
                    1 => "){1,1}(?:",
                    _ => {
                        return Err(bad_escape(
                            states::INVALID_USE_OF_ESCAPE_CHARACTER,
                            "SQL regular expression may not contain more than two escape-double-quote separators",
                        ));
                    }
                });
                separators += 1;
            } else {
                out.extend(['\\', c]);
                place = 3;
            }
        } else if mark == Some(c) {
            is_escaped = true;
        } else if depth > 0 {
            if c == '\\' {
                out.push('\\');
            }
            out.push(c);
            match c {
                ']' if place > 2 => depth -= 1,
                '[' => (depth, place) = (depth + 1, 3),
                '^' => place += 1,
                _ => place = 3,
            }
        } else {
            match c {
                '[' => {
                    out.push(c);
                    (depth, place) = (1, 1);
                }
                '%' => out.push_str(".*"),
                '_' => out.push('.'),
                '(' => out.push_str("(?:"),
                '\\' | '.' | '^' | '$' => out.extend(['\\', c]),
                _ => out.push(c),
            }
        }
    }
    out.push_str(")$");
    Ok(out)
}

fn similar(_: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let Some(pattern) = get_opt::<&str>(c.args, 0)? else { return Ok(None) };
    ok(from_similar(pattern, get_opt(c.args, 1)?)?)
}

fn operator(s: &mut Session, c: &FnCall<'_>, flags: u32) -> SqlResult<bool> {
    matches(s, get(c.args, 0)?, get(c.args, 1)?, flags::ADVANCED | flags, c.collation)
}

fn is_match(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(operator(s, c, 0)?)
}

fn is_no_match(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(!operator(s, c, 0)?)
}

fn is_match_any_case(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(operator(s, c, flags::NO_CASE)?)
}

fn is_no_match_any_case(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    ok(!operator(s, c, flags::NO_CASE)?)
}

/// `substring(text, pattern)`: the first group, or the whole match if there is none.
fn substring(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let (text, pattern) = (get(c.args, 0)?, get(c.args, 1)?);
    let regex = compile(s, pattern, flags::ADVANCED, c.collation)?;
    let text = regex::characters(text);
    let Some(places) = find(s, &regex, &text, 0, 2)? else { return Ok(None) };
    let place = places[usize::from(regex.groups() > 0)];
    let found = Found { text, matches: vec![], places: 1 };
    Ok(place.map(|place| found.part(place)))
}

fn replace_first(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let texts = (get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
    replace(s, texts, flags::ADVANCED, c.collation, (0, 1))
}

fn replace_with_options(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let texts = (get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
    let given: &str = get(c.args, 3)?;
    if given.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(bad_option(given).hint(
            "If you meant to use regexp_replace() with a start parameter, cast the fourth argument to integer explicitly.",
        ));
    }
    let options = options(Some(given))?;
    replace(s, texts, options.flags, c.collation, (0, usize::from(!options.is_global)))
}

fn replace_from(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let texts = (get(c.args, 0)?, get(c.args, 1)?, get(c.args, 2)?);
    let start = number(c.args, 3, "start", (1, 1))?;
    let mut n = number(c.args, 4, "n", (0, 1))?;
    let options = options(get_opt(c.args, 5)?)?;
    if c.args.len() <= 4 {
        n = usize::from(!options.is_global);
    }
    replace(s, texts, options.flags, c.collation, (start - 1, n))
}

fn count(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let texts = (get(c.args, 0)?, get(c.args, 1)?);
    let start = number(c.args, 2, "start", (1, 1))?;
    let flags = options_of(get_opt(c.args, 3)?, "regexp_count()")?;
    let search =
        Search { flags, is_global: true, from: start - 1, with_groups: false, skips_empty: false };
    ok(find_all(s, texts, c.collation, search)?.matches.len() as i32)
}

/// The place of the match, or of the group, that the arguments of `regexp_instr` and `regexp_substr` ask for.
fn nth(
    s: &mut Session,
    c: &FnCall<'_>,
    (start, n, group): (usize, usize, usize),
    flags: u32,
) -> SqlResult<Option<(Found, Span)>> {
    let search = Search {
        flags,
        is_global: true,
        from: start - 1,
        with_groups: group > 0,
        skips_empty: false,
    };
    let found = find_all(s, (get(c.args, 0)?, get(c.args, 1)?), c.collation, search)?;
    let place = found.place(n, group);
    Ok(place.map(|place| (found, place)))
}

fn position(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let start = number(c.args, 2, "start", (1, 1))?;
    let n = number(c.args, 3, "n", (1, 1))?;
    let end_option = get_opt::<i32>(c.args, 4)?.unwrap_or(0);
    if !(0..=1).contains(&end_option) {
        return Err(bad_parameter(format!(
            "invalid value for parameter \"endoption\": {end_option}"
        )));
    }
    let group = number(c.args, 6, "subexpr", (0, 0))?;
    let flags = options_of(get_opt(c.args, 5)?, "regexp_instr()")?;
    let Some((_, (from, to))) = nth(s, c, (start, n, group), flags)? else { return ok(0) };
    ok(if end_option == 1 { to } else { from } as i32 + 1)
}

fn nth_substring(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let start = number(c.args, 2, "start", (1, 1))?;
    let n = number(c.args, 3, "n", (1, 1))?;
    let group = number(c.args, 5, "subexpr", (0, 0))?;
    let flags = options_of(get_opt(c.args, 4)?, "regexp_substr()")?;
    Ok(nth(s, c, (start, n, group), flags)?.map(|(found, place)| found.part(place)))
}

fn like(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let flags = options_of(get_opt(c.args, 2)?, "regexp_like()")?;
    ok(matches(s, get(c.args, 0)?, get(c.args, 1)?, flags, c.collation)?)
}

/// The matches of the first two arguments, with their groups.
fn find_groups(s: &mut Session, c: &FnCall<'_>, options: Options) -> SqlResult<Found> {
    let Options { flags, is_global } = options;
    let search = Search { flags, is_global, from: 0, with_groups: true, skips_empty: false };
    find_all(s, (get(c.args, 0)?, get(c.args, 1)?), c.collation, search)
}

fn first_match(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let options = options(get_opt(c.args, 2)?)?;
    if options.is_global {
        return Err(no_global("regexp_match()").hint("Use the regexp_matches function instead."));
    }
    let found = find_groups(s, c, options)?;
    found.matches.first().map(|places| found.array(places)).transpose()
}

fn all_matches(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let found = if c.state.extra.is_none() {
        let options = options(get_opt(c.args, 2)?)?;
        let found = find_groups(s, c, options)?;
        let arrays = found.matches.iter().map(|places| found.array(places));
        arrays.collect::<SqlResult<Vec<Datum>>>()?
    } else {
        vec![]
    };
    next_of_set(c, || Ok(found.into_iter()))
}

/// The parts of a text between the matches.
fn split(s: &mut Session, c: &FnCall<'_>, function: &str) -> SqlResult<Vec<Datum>> {
    let flags = options_of(get_opt(c.args, 2)?, function)?;
    let search = Search { flags, is_global: true, from: 0, with_groups: false, skips_empty: true };
    find_all(s, (get(c.args, 0)?, get(c.args, 1)?), c.collation, search)?.between()
}

fn split_to_table(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let parts = match c.state.extra {
        None => split(s, c, "regexp_split_to_table()")?,
        Some(_) => vec![],
    };
    next_of_set(c, || Ok(parts.into_iter()))
}

fn split_to_array(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let parts = split(s, c, "regexp_split_to_array()")?;
    Ok(Some(vector::array(TEXTOID, parts)?))
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&[
        ("nameregexeq", is_match),
        ("nameregexne", is_no_match),
        ("nameicregexeq", is_match_any_case),
        ("nameicregexne", is_no_match_any_case),
        ("textregexeq", is_match),
        ("textregexne", is_no_match),
        ("texticregexeq", is_match_any_case),
        ("texticregexne", is_no_match_any_case),
        ("textregexsubstr", substring),
        ("textregexreplace_noopt", replace_first),
        ("textregexreplace", replace_with_options),
        ("textregexreplace_extended", replace_from),
        ("textregexreplace_extended_no_n", replace_from),
        ("textregexreplace_extended_no_flags", replace_from),
        ("similar_to_escape_1", similar),
        ("similar_to_escape_2", similar),
        ("similar_escape", similar),
        ("regexp_count", count),
        ("regexp_count_no_start", count),
        ("regexp_count_no_flags", count),
        ("regexp_instr", position),
        ("regexp_instr_no_start", position),
        ("regexp_instr_no_n", position),
        ("regexp_instr_no_endoption", position),
        ("regexp_instr_no_flags", position),
        ("regexp_instr_no_subexpr", position),
        ("regexp_like", like),
        ("regexp_like_no_flags", like),
        ("regexp_match", first_match),
        ("regexp_match_no_flags", first_match),
        ("regexp_matches", all_matches),
        ("regexp_matches_no_flags", all_matches),
        ("regexp_split_to_table", split_to_table),
        ("regexp_split_to_table_no_flags", split_to_table),
        ("regexp_split_to_array", split_to_array),
        ("regexp_split_to_array_no_flags", split_to_array),
        ("regexp_substr", nth_substring),
        ("regexp_substr_no_start", nth_substring),
        ("regexp_substr_no_n", nth_substring),
        ("regexp_substr_no_flags", nth_substring),
        ("regexp_substr_no_subexpr", nth_substring),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts of the test `encoding` of the reference.
    #[test]
    fn a_damaged_text_is_read_up_to_what_does_not_end() {
        let codes = regex::characters;
        assert_eq!(read("café".as_bytes()), (codes("café"), vec![0, 1, 2, 3, 5]));
        assert_eq!(read(b"caf\xc3"), (codes("caf"), vec![0, 1, 2, 3]));
        assert_eq!(read("é\0d".as_bytes()), (codes("é"), vec![0, 2]));
        assert_eq!(read(b"\xc3\0d"), (vec![0xc0, 0x64], vec![0, 2, 3]));
        assert_eq!(read("€\u{1f600}\0".as_bytes()), (codes("€\u{1f600}"), vec![0, 3, 7]));
        assert_eq!(read(b""), (vec![], vec![0]));
    }
}
