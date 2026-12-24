//! `unaccent`: the dictionary for text search that takes the accents out of a word. Translated from
//! contrib/unaccent/unaccent.c of the reference (see NOTICE).

use teseladb_rel_core::ids::{pg_proc, pg_ts_dict};
use teseladb_rel_core::{
    CacheId, Datum, Extension, FnCall, HashMap, Oid, PgFn, Session, Severity, SqlError, SqlResult,
    states,
};
use teseladb_rel_data::fts::dict::files::{ConfigFile, missing, repeated, unknown};
use teseladb_rel_data::fts::dict::{
    Dictionary, FILTER, Lexeme, Lexized, SubState, dictionary, give, lexize_function, options_of,
};

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "unaccent",
    control: include_str!("../sql/unaccent/unaccent.control"),
    scripts: &[
        ("1.1", include_str!("../sql/unaccent/unaccent--1.1.sql")),
        ("1.0--1.1", include_str!("../sql/unaccent/unaccent--1.0--1.1.sql")),
    ],
    library: "unaccent",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] =
    &[("unaccent_init", init), ("unaccent_lexize", lexize_function), ("unaccent_dict", unaccent)];

/// What is put in the place of each text.
#[derive(Debug, Default)]
pub struct Rules {
    /// By the first character of the text, the rest of it and what is put in its place, the longest ones first.
    by_first: HashMap<char, Vec<(Box<str>, Box<str>)>>,
}

/// Reads a line, which has a text and what is put in its place, which can go between quotes and is nothing if it is not
/// there. An empty line gives none, and one that is wrong, what is wrong with it.
pub fn rule(line: &str) -> Result<Option<(&str, String)>, &'static str> {
    let is_space = |c: char| c.is_ascii_whitespace() || c == '\x0b';
    let line = line.trim_matches(is_space);
    let (source, rest) = line.split_once(is_space).unwrap_or((line, ""));
    if source.is_empty() {
        return Ok(None);
    }
    let more = Err("invalid syntax: more than two strings in unaccent rule");
    let rest = rest.trim_start_matches(is_space);
    let Some(mut quoted) = rest.strip_prefix('"') else {
        return if rest.contains(is_space) { more } else { Ok(Some((source, rest.to_owned()))) };
    };
    let mut target = String::new();
    loop {
        let Some((text, rest)) = quoted.split_once('"') else {
            return Err("invalid syntax: unfinished quoted string in unaccent rule");
        };
        target.push_str(text);
        // Two quotes are one.
        match rest.strip_prefix('"') {
            Some(rest) => {
                target.push('"');
                quoted = rest;
            }
            None if rest.is_empty() => return Ok(Some((source, target))),
            None => return more,
        }
    }
}

impl Rules {
    /// Reads the file with this name.
    fn read(s: &mut Session, name: &str) -> SqlResult<Rules> {
        let file = ConfigFile::open(s, name, "rules", "unaccent")?;
        let mut rules = Rules::default();
        file.lines(|line| {
            let wrong = match rule(line) {
                Ok(None) => return Ok(true),
                Ok(Some((source, target))) if rules.add(source, &target) => return Ok(true),
                Ok(Some(_)) => "duplicate source strings, first one will be used",
                Err(wrong) => wrong,
            };
            s.notice(SqlError::message(Severity::Warning, states::CONFIG_FILE_ERROR, wrong));
            Ok(true)
        })?;
        Ok(rules)
    }

    /// Adds a rule, unless there is one for the same text.
    pub fn add(&mut self, source: &str, target: &str) -> bool {
        let mut rest = source.chars();
        let Some(first) = rest.next() else { return false };
        let rest = rest.as_str();
        let rules = self.by_first.entry(first).or_default();
        if rules.iter().any(|(known, _)| **known == *rest) {
            return false;
        }
        let place = rules.partition_point(|(known, _)| known.len() >= rest.len());
        rules.insert(place, (rest.into(), target.into()));
        true
    }

    /// The text after the rules, or none if there is nothing to change.
    pub fn apply(&self, text: &str) -> Option<String> {
        let mut changed: Option<String> = None;
        let mut left = text;
        while let Some(first) = left.chars().next() {
            let after = &left[first.len_utf8()..];
            let rules = self.by_first.get(&first).into_iter().flatten();
            let found = rules.into_iter().find(|(rest, _)| after.starts_with(&**rest));
            if let Some((rest, target)) = found {
                let done = text.len() - left.len();
                changed.get_or_insert_with(|| text[..done].to_owned()).push_str(target);
                left = &after[rest.len()..];
            } else {
                if let Some(changed) = &mut changed {
                    changed.push(first);
                }
                left = after;
            }
        }
        changed
    }
}

impl Dictionary for Rules {
    fn lexize(&self, _: &mut Session, word: &str, _: Option<&mut SubState>) -> SqlResult<Lexized> {
        let changed = self.apply(word);
        Ok(changed.map(|text| vec![Lexeme { flags: FILTER, ..Lexeme::new(text) }]))
    }
}

fn init(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut rules = None;
    for option in &options_of(c)?.0 {
        match option.name.as_str() {
            "rules" if rules.is_some() => return Err(repeated("Rules")),
            "rules" => rules = Some(Rules::read(s, &option.text())?),
            other => return Err(unknown("Unaccent", other)),
        }
    }
    Ok(give(c, rules.ok_or_else(|| missing("Rules"))?))
}

/// The dictionary `unaccent` of the schema that a function is in.
fn beside(s: &mut Session, function: Oid) -> SqlResult<Oid> {
    const NAME: &str = "unaccent";
    let missing = |what| SqlError::internal(format!("cache lookup failed for {what}"));
    let row = s.lookup(CacheId::Procoid, &[function.into()])?;
    let schema =
        row.ok_or_else(|| missing(format!("function {function}")))?.oid(pg_proc::PRONAMESPACE)?;
    if let Some(row) = s.lookup(CacheId::Tsdictnamensp, &[Datum::text(NAME), schema.into()])? {
        return row.oid(pg_ts_dict::OID);
    }
    let row = s.lookup(CacheId::Namespaceoid, &[schema.into()])?;
    let row = row.ok_or_else(|| missing(format!("namespace {schema}")))?;
    let schema = row.str(teseladb_rel_core::ids::pg_namespace::NSPNAME)?;
    let message = format!("text search dictionary \"{schema}.{NAME}\" does not exist");
    Err(SqlError::new(states::UNDEFINED_OBJECT, message))
}

/// The text after a dictionary, or as it is if the dictionary does not know it.
fn unaccent(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (oid, text) = match c.args.len() {
        1 => (beside(s, c.info.oid)?, c.arg(0)?),
        _ => (c.arg_oid(0)?, c.arg(1)?),
    };
    let lexemes = dictionary(s, oid)?.lexize(s, text.as_str()?, None)?;
    let first = lexemes.and_then(|lexemes| lexemes.into_iter().next());
    Ok(Some(first.map_or_else(|| text.clone(), |lexeme| Datum::text(&lexeme.text))))
}
