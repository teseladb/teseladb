//! `ltree`: paths in a tree of labels, patterns and conditions on them, and the classes of operators that find them.

mod array_gist;
mod gist;
mod label;
mod lquery;
mod ltxtquery;
mod path;

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::index_support::PLACEHOLDER;
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{
    Datum, Extension, FnCall, PgFn, Session, SqlError, SqlResult, functions, states,
};
use teseladb_rel_types::collation::Locale;
use teseladb_rel_types::hash::{hash_bytes, hash_bytes_extended};
use teseladb_rel_types::wire::Message;

use crate::condition::Condition;
use crate::signature;
use crate::support::{built_in, database_locale};
use label::Wanted;
use lquery::Pattern;
use path::levels;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "ltree",
    control: include_str!("../../sql/ltree/ltree.control"),
    scripts: &[
        ("1.1", include_str!("../../sql/ltree/ltree--1.1.sql")),
        ("1.0--1.1", include_str!("../../sql/ltree/ltree--1.0--1.1.sql")),
        ("1.1--1.2", include_str!("../../sql/ltree/ltree--1.1--1.2.sql")),
        ("1.2--1.3", include_str!("../../sql/ltree/ltree--1.2--1.3.sql")),
    ],
    library: "ltree",
    functions: FUNCTIONS,
    settings: &[],
};

/// The only version of the binary format of the three types: this byte and the text.
const FORMAT: u8 = 1;

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("ltree_in", |s, c| read(s, c, parse_path)),
    ("ltree_out", |_, c| text(c)),
    ("ltree_recv", |s, c| receive(s, c, "ltree", parse_path)),
    ("ltree_send", |_, c| send(c)),
    ("lquery_in", |s, c| read(s, c, parse_pattern)),
    ("lquery_out", |_, c| text(c)),
    ("lquery_recv", |s, c| receive(s, c, "lquery", parse_pattern)),
    ("lquery_send", |_, c| send(c)),
    ("ltxtq_in", |s, c| read(s, c, parse_text_query)),
    ("ltxtq_out", |_, c| text(c)),
    ("ltxtq_recv", |s, c| receive(s, c, "ltxtquery", parse_text_query)),
    ("ltxtq_send", |_, c| send(c)),
    ("ltree2text", |_, c| text(c)),
    ("text2ltree", |s, c| parse_path(&*database_locale(s)?, c.arg_str(0)?).map(some)),
    ("ltree_cmp", |_, c| Ok(Some(compare(c)?.into()))),
    ("ltree_lt", |_, c| Ok(Some((compare(c)? < 0).into()))),
    ("ltree_le", |_, c| Ok(Some((compare(c)? <= 0).into()))),
    ("ltree_eq", |_, c| Ok(Some((compare(c)? == 0).into()))),
    ("ltree_ne", |_, c| Ok(Some((compare(c)? != 0).into()))),
    ("ltree_ge", |_, c| Ok(Some((compare(c)? >= 0).into()))),
    ("ltree_gt", |_, c| Ok(Some((compare(c)? > 0).into()))),
    ("hash_ltree", |_, c| {
        let add = |all: u32, l: &str| all.wrapping_mul(31).wrapping_add(hash_bytes(l.as_bytes()));
        Ok(Some((levels(c.arg_str(0)?).fold(1, add) as i32).into()))
    }),
    ("hash_ltree_extended", |_, c| {
        let (path, seed) = (c.arg_str(0)?, c.arg_i64(1)? as u64);
        let add = |all: u64, l: &str| {
            all.wrapping_mul(31).wrapping_add(hash_bytes_extended(l.as_bytes(), seed))
        };
        let hash = if path.is_empty() { seed.wrapping_add(1) } else { levels(path).fold(1, add) };
        Ok(Some((hash as i64).into()))
    }),
    ("nlevel", |_, c| Ok(Some((path::count(c.arg_str(0)?) as i32).into()))),
    ("subltree", |_, c| path::part(c.arg_str(0)?, c.arg_i32(1)?, c.arg_i32(2)?).map(some)),
    ("subpath", part),
    ("ltree_index", |_, c| {
        let start = if c.args.len() == 3 { c.arg_i32(2)? } else { 0 };
        Ok(Some(path::index(c.arg_str(0)?, c.arg_str(1)?, start).into()))
    }),
    ("ltree_addltree", |_, c| path::concat(c.arg_str(0)?, c.arg_str(1)?).map(some)),
    ("ltree_addtext", |s, c| {
        let added = c.arg_str(1)?;
        path::concat(c.arg_str(0)?, path::parse(&*database_locale(s)?, added)?).map(some)
    }),
    ("ltree_textadd", |s, c| {
        let added = c.arg_str(0)?;
        path::concat(path::parse(&*database_locale(s)?, added)?, c.arg_str(1)?).map(some)
    }),
    ("lca", |_, c| {
        let paths = (0..c.args.len()).map(|i| c.arg_str(i)).collect::<SqlResult<Vec<_>>>()?;
        Ok(path::common_ancestor(paths).and_then(some))
    }),
    ("_lca", |_, c| {
        let paths = elements(c.arg(0)?)?;
        let paths = paths.iter().map(Datum::as_str).collect::<SqlResult<Vec<_>>>()?;
        Ok(path::common_ancestor(paths).and_then(some))
    }),
    // The scripts have left it since the version 1.2 for this one of the server, that only differs in what it takes for the
    // part of the rows when there are no statistics.
    ("ltreeparentsel", |s, c| built_in(s, c, functions::F_MATCHINGSEL, None)),
    ("ltree_isparent", |s, c| one(s, c, Test::Ancestor, [0, 1])),
    ("ltree_risparent", |s, c| one(s, c, Test::Descendant, [0, 1])),
    ("ltq_regex", |s, c| one(s, c, Test::Pattern, [0, 1])),
    ("ltq_rregex", |s, c| one(s, c, Test::Pattern, [1, 0])),
    ("lt_q_regex", |s, c| one(s, c, Test::AnyPattern, [0, 1])),
    ("lt_q_rregex", |s, c| one(s, c, Test::AnyPattern, [1, 0])),
    ("ltxtq_exec", |s, c| one(s, c, Test::Text, [0, 1])),
    ("ltxtq_rexec", |s, c| one(s, c, Test::Text, [1, 0])),
    ("_ltree_isparent", |s, c| any(s, c, Test::Ancestor, [0, 1])),
    ("_ltree_r_isparent", |s, c| any(s, c, Test::Ancestor, [1, 0])),
    ("_ltree_risparent", |s, c| any(s, c, Test::Descendant, [0, 1])),
    ("_ltree_r_risparent", |s, c| any(s, c, Test::Descendant, [1, 0])),
    ("_ltq_regex", |s, c| any(s, c, Test::Pattern, [0, 1])),
    ("_ltq_rregex", |s, c| any(s, c, Test::Pattern, [1, 0])),
    ("_lt_q_regex", |s, c| any(s, c, Test::AnyPattern, [0, 1])),
    ("_lt_q_rregex", |s, c| any(s, c, Test::AnyPattern, [1, 0])),
    ("_ltxtq_exec", |s, c| any(s, c, Test::Text, [0, 1])),
    ("_ltxtq_rexec", |s, c| any(s, c, Test::Text, [1, 0])),
    ("_ltree_extract_isparent", |s, c| first(s, c, Test::Ancestor, [0, 1])),
    ("_ltree_extract_risparent", |s, c| first(s, c, Test::Descendant, [0, 1])),
    ("_ltq_extract_regex", |s, c| first(s, c, Test::Pattern, [0, 1])),
    ("_ltxtq_extract_exec", |s, c| first(s, c, Test::Text, [0, 1])),
    ("ltree_gist_in", |_, _| {
        Err(SqlError::unsupported("cannot accept a value of type ltree_gist"))
    }),
    ("ltree_gist_out", |_, _| {
        Err(SqlError::unsupported("cannot display a value of type ltree_gist"))
    }),
    ("ltree_consistent", gist::consistent),
    ("ltree_compress", gist::compress),
    ("ltree_decompress", |_, _| Ok(Some(PLACEHOLDER))),
    ("ltree_penalty", gist::penalty),
    ("ltree_picksplit", gist::pick_split),
    ("ltree_union", gist::union),
    ("ltree_same", |_, c| signature::same(c)),
    ("ltree_gist_options", gist::options),
    ("_ltree_consistent", array_gist::consistent),
    ("_ltree_compress", array_gist::compress),
    ("_ltree_penalty", |_, c| array_gist::CLASS.penalty(c)),
    ("_ltree_picksplit", |_, c| array_gist::CLASS.pick_split(c)),
    ("_ltree_union", |_, c| array_gist::CLASS.union(c)),
    ("_ltree_same", |_, c| signature::same(c)),
    ("_ltree_gist_options", |_, c| array_gist::CLASS.options(c)),
];

fn some(text: String) -> Option<Datum> {
    Some(text.into())
}

/// Checks a text of one of the types and gives it as it is kept.
type Parse = fn(&Locale, &str) -> SqlResult<String>;

fn parse_path(locale: &Locale, text: &str) -> SqlResult<String> {
    path::parse(locale, text).map(str::to_owned)
}

fn parse_pattern(locale: &Locale, text: &str) -> SqlResult<String> {
    Pattern::parse(locale, text).map(|p| p.to_string())
}

fn parse_text_query(locale: &Locale, text: &str) -> SqlResult<String> {
    ltxtquery::parse(locale, text).map(|q| q.to_string())
}

fn read(s: &mut Session, c: &mut FnCall<'_>, parse: Parse) -> SqlResult<Option<Datum>> {
    let locale = database_locale(s)?;
    match parse(&locale, c.arg_str(0)?) {
        Ok(text) => Ok(some(text)),
        Err(error) => c.soft_fail(error),
    }
}

fn receive(s: &mut Session, c: &FnCall<'_>, name: &str, parse: Parse) -> SqlResult<Option<Datum>> {
    let mut message = Message::new(c.arg_bytes(0)?);
    let version = message.u8()?;
    if version != FORMAT {
        let message = format!("unsupported {name} version number {version}");
        return Err(SqlError::internal(message));
    }
    let text = Datum::bytes(message.rest());
    parse(&*database_locale(s)?, text.as_str()?).map(some)
}

fn text(c: &FnCall<'_>) -> SqlResult<Option<Datum>> {
    c.arg(0).cloned().map(Some)
}

fn send(c: &FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some([&[FORMAT], c.arg_bytes(0)?].concat().into()))
}

fn compare(c: &FnCall<'_>) -> SqlResult<i32> {
    Ok(path::compare(levels(c.arg_str(0)?), levels(c.arg_str(1)?)))
}

/// Some labels from a place, which counts from the end when it is negative, as the length does.
fn part(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (path, start) = (c.arg_str(0)?, c.arg_i32(1)?);
    let count = path::count(path) as i32;
    let start = if start < 0 { count + start } else { start };
    let end = match c.arg_opt(2).map(Datum::as_i32).transpose()? {
        None => count.max(start),
        Some(length @ ..0) => count + length,
        Some(length) => start.wrapping_add(length),
    };
    path::part(path, start, end).map(some)
}

/// What is asked of a path, in the order of the numbers of the operators of the class for GiST.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Test {
    /// `@>`: it is above the one given, or is the same.
    Ancestor,
    /// `<@`: it is under the one given, or is the same.
    Descendant,
    /// `~`.
    Pattern,
    /// `@`.
    Text,
    /// `?`.
    AnyPattern,
}

impl Test {
    fn of(number: i16) -> SqlResult<Test> {
        Ok(match number {
            10 => Test::Ancestor,
            11 => Test::Descendant,
            12 | 13 => Test::Pattern,
            14 | 15 => Test::Text,
            16 | 17 => Test::AnyPattern,
            _ => {
                let message = format!("unrecognized StrategyNumber: {number}");
                return Err(SqlError::internal(message));
            }
        })
    }

    fn meets(self, s: &mut Session, path: &str, query: &Datum) -> SqlResult<bool> {
        let locale = database_locale(s)?;
        let labels = || levels(path).collect::<Vec<_>>();
        Ok(match self {
            Test::Ancestor => path::is_under(query.as_str()?, path),
            Test::Descendant => path::is_under(path, query.as_str()?),
            Test::Pattern => pattern(s, query)?.matches(&locale, &labels()),
            Test::AnyPattern => {
                let labels = labels();
                patterns(s, query)?.iter().any(|p| p.matches(&locale, &labels))
            }
            Test::Text => {
                let has = |wanted: &Wanted| levels(path).any(|l| wanted.matches(&locale, l));
                text_query(s, query)?.matches(has, true)?
            }
        })
    }
}

/// Asks of a path, the first of the arguments whose places are given, with the other.
fn one(
    s: &mut Session,
    c: &FnCall<'_>,
    test: Test,
    [path, query]: [usize; 2],
) -> SqlResult<Option<Datum>> {
    test.meets(s, c.arg_str(path)?, c.arg(query)?).map(|m| Some(m.into()))
}

/// The first path of an array that passes a test.
fn first(
    s: &mut Session,
    c: &FnCall<'_>,
    test: Test,
    [array, query]: [usize; 2],
) -> SqlResult<Option<Datum>> {
    let query = c.arg(query)?;
    for path in elements(c.arg(array)?)? {
        if test.meets(s, path.as_str()?, query)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Whether some path of an array passes a test.
fn any(s: &mut Session, c: &FnCall<'_>, test: Test, args: [usize; 2]) -> SqlResult<Option<Datum>> {
    Ok(Some(first(s, c, test, args)?.is_some().into()))
}

/// The elements of an array of one of the types of the extension, that can have one dimension and no nulls.
fn elements(array: &Datum) -> SqlResult<Vec<Datum>> {
    const LAYOUT: ElementLayout = ElementLayout { length: -1, align: 4, storage: Storage::Bytes };
    let array = Array::from_datum(array, LAYOUT)?;
    if array.lengths.len() > 1 {
        let message = "array must be one-dimensional";
        return Err(SqlError::new(states::ARRAY_SUBSCRIPT_ERROR, message));
    }
    array.values.into_iter().collect::<Option<_>>().ok_or_else(|| {
        SqlError::new(states::NULL_VALUE_NOT_ALLOWED, "array must not contain nulls")
    })
}

/// The last queries taken apart, which a search asks of a row after another.
struct Recent<T> {
    queries: Vec<(Datum, Rc<T>)>,
    /// The place of the next one once there are enough.
    next: usize,
}

/// How many queries of a type are kept.
const KEPT: usize = 16;

impl<T> Default for Recent<T> {
    fn default() -> Self {
        Recent { queries: Vec::new(), next: 0 }
    }
}

fn recent<T: 'static>(
    s: &mut Session,
    query: &Datum,
    parse: fn(&Locale, &str) -> SqlResult<T>,
) -> SqlResult<Rc<T>> {
    let kept = s.slot::<Recent<T>>().queries.iter().find(|(q, _)| q == query);
    if let Some((_, kept)) = kept {
        return Ok(kept.clone());
    }
    let made = Rc::new(parse(&*database_locale(s)?, query.as_str()?)?);
    let recent = s.slot::<Recent<T>>();
    let entry = (query.clone(), made.clone());
    if recent.queries.len() < KEPT {
        recent.queries.push(entry);
    } else {
        recent.queries[recent.next] = entry;
        recent.next = (recent.next + 1) % KEPT;
    }
    Ok(made)
}

fn pattern(s: &mut Session, query: &Datum) -> SqlResult<Rc<Pattern>> {
    recent(s, query, Pattern::parse)
}

fn patterns(s: &mut Session, queries: &Datum) -> SqlResult<Vec<Rc<Pattern>>> {
    elements(queries)?.iter().map(|q| pattern(s, q)).collect()
}

fn text_query(s: &mut Session, query: &Datum) -> SqlResult<Rc<Condition<Wanted>>> {
    recent(s, query, ltxtquery::parse)
}
