//! The two classes of operators of `jsonb` for GIN. Translated from utils/adt/jsonb_gin.c of the reference (see NOTICE).
//!
//! `jsonb_ops` keeps a text for each key and another for each value. `jsonb_path_ops` keeps a hash of each value with the
//! keys that lead to it, which answers less questions with less rows to look at.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::index_support::{
    Extra, GinConsistent, GinQuery, GinSearchMode, GinValue, PLACEHOLDER, Ternary, context,
};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};
use teseladb_rel_types::hash::hash_bytes;

use super::jsonb::{Container, Item, Token, Walk, hash_item};
use super::path::{Kind, Node, open};

const CONTAINS: i16 = 7;
const EXISTS: i16 = 9;
const EXISTS_ANY: i16 = 10;
const EXISTS_ALL: i16 = 11;
const PATH_EXISTS: i16 = 15;
const PATH_PREDICATE: i16 = 16;

/// The first byte of an entry of `jsonb_ops`.
const KEY: u8 = 1;
const NULL: u8 = 2;
const BOOL: u8 = 3;
const NUMBER: u8 = 4;
const STRING: u8 = 5;
/// Added to it when the text was so long that its hash is there instead.
const HASHED: u8 = 0x10;
const MAX_LENGTH: usize = 125;

fn unknown(strategy: i16) -> SqlError {
    SqlError::internal(format!("unrecognized strategy number: {strategy}"))
}

fn text_entry(flag: u8, text: &[u8]) -> Datum {
    if text.len() <= MAX_LENGTH {
        return [&[flag], text].concat().into();
    }
    let hash = format!("{:08x}", hash_bytes(text));
    [&[flag | HASHED], hash.as_bytes()].concat().into()
}

fn scalar_entry(item: &Item<'_>, is_key: bool) -> SqlResult<Datum> {
    Ok(match item {
        Item::Null => text_entry(NULL, b""),
        Item::Bool(value) => text_entry(BOOL, if *value { b"t" } else { b"f" }),
        // The same number has the same text whatever its zeros.
        Item::Numeric(_) => text_entry(NUMBER, item.numeric()?.to_short_text().as_bytes()),
        Item::String(text) => text_entry(if is_key { KEY } else { STRING }, text),
        Item::Container(_) => return Err(SqlError::internal("unrecognized jsonb scalar type")),
    })
}

fn hash_entry(hash: u32) -> Datum {
    (hash as i32).into()
}

/// The entries of a document in `jsonb_ops`.
fn entries(document: &Datum) -> SqlResult<Vec<Datum>> {
    let mut walk = Walk::new(Container::new(document)?);
    let mut entries = Vec::new();
    while let Some(token) = walk.next(false) {
        match token {
            Token::Key(key) => entries.push(text_entry(KEY, key)),
            Token::Item(item) => {
                // A string in an array is like a key, so that `?` finds it.
                let in_array = walk.container().is_some_and(|c| c.is_array());
                entries.push(scalar_entry(&item, in_array)?);
            }
            _ => {}
        }
    }
    Ok(entries)
}

/// The entries of a document in `jsonb_path_ops`.
fn path_entries(document: &Datum) -> SqlResult<Vec<Datum>> {
    let mut walk = Walk::new(Container::new(document)?);
    let mut entries = Vec::new();
    // The hash of the keys down to each level.
    let mut levels = vec![0_u32];
    while let Some(token) = walk.next(false) {
        let level = levels.len() - 1;
        let outer = if level == 0 { 0 } else { levels[level - 1] };
        match token {
            Token::ArrayStart(..) | Token::ObjectStart(_) => levels.push(levels[level]),
            Token::ArrayEnd | Token::ObjectEnd => {
                levels.pop();
                let level = levels.len() - 1;
                levels[level] = if level == 0 { 0 } else { levels[level - 1] };
            }
            Token::Key(key) => levels[level] = hash_item(&Item::String(key), levels[level])?,
            Token::Item(item) => {
                entries.push(hash_entry(hash_item(&item, levels[level])?));
                levels[level] = outer;
            }
        }
    }
    Ok(entries)
}

/// What a row has to have to match a path.
#[derive(Debug)]
enum Condition {
    Any(Vec<Condition>),
    All(Vec<Condition>),
    /// The place of an entry of the query.
    Entry(usize),
}

impl Condition {
    fn evaluate(&self, check: &[Ternary]) -> Ternary {
        let (parts, decides, other) = match self {
            Condition::Entry(n) => return check.get(*n).copied().unwrap_or_default(),
            Condition::All(parts) => (parts, Ternary::False, Ternary::True),
            Condition::Any(parts) => (parts, Ternary::True, Ternary::False),
        };
        let mut result = other;
        for part in parts {
            match part.evaluate(check) {
                found if found == decides => return decides,
                Ternary::Maybe => result = Ternary::Maybe,
                _ => {}
            }
        }
        result
    }
}

/// The way to an item of a path, as each class keeps it.
#[derive(Clone)]
enum Way {
    /// The kinds of the steps, and the entry of those that are a key.
    Steps(Vec<(Kind, Option<Datum>)>),
    Hash(u32),
}

impl Way {
    /// Adds a step, unless the class knows nothing of its kind.
    fn add(&mut self, step: &Node<'_>) -> SqlResult<bool> {
        match (self, step.kind) {
            (Way::Steps(steps), Kind::Root) => steps.clear(),
            (Way::Steps(steps), Kind::Key) => {
                steps.push((Kind::Key, Some(text_entry(KEY, step.text()?))));
            }
            (Way::Steps(steps), Kind::Any | Kind::AnyKey | Kind::AnyArray | Kind::IndexArray) => {
                steps.push((step.kind, None));
            }
            (Way::Hash(hash), Kind::Root) => *hash = 0,
            (Way::Hash(hash), Kind::Key) => *hash = hash_item(&Item::String(step.text()?), *hash)?,
            (Way::Hash(_), Kind::IndexArray | Kind::AnyArray) => {}
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// Takes the entries out of a path.
struct Taker {
    lax: bool,
    entries: Vec<Datum>,
}

/// A condition whose entries still have no place.
enum Found {
    Any(Vec<Found>),
    All(Vec<Found>),
    Entry(Datum),
}

impl Taker {
    /// The conditions to find a value at the end of a way.
    fn at_end(&self, way: &Way, scalar: &Item<'_>, found: &mut Vec<Found>) -> SqlResult<()> {
        let steps = match way {
            Way::Hash(hash) => {
                found.push(Found::Entry(hash_entry(hash_item(scalar, *hash)?)));
                return Ok(());
            }
            Way::Steps(steps) => steps,
        };
        let keys = steps.iter().rev().filter_map(|(_, key)| key.clone());
        found.extend(keys.map(Found::Entry));
        // A string can be in an array, where it is like a key, or be the value of a key, or both.
        let is_key = match steps.last() {
            _ if !matches!(scalar, Item::String(_)) => Some(false),
            _ if self.lax => None,
            None => Some(true),
            Some((Kind::AnyArray | Kind::IndexArray, _)) => Some(true),
            Some((Kind::Any, _)) => None,
            Some(_) => Some(false),
        };
        found.push(match is_key {
            Some(is_key) => Found::Entry(scalar_entry(scalar, is_key)?),
            None => Found::Any(vec![
                Found::Entry(scalar_entry(scalar, true)?),
                Found::Entry(scalar_entry(scalar, false)?),
            ]),
        });
        Ok(())
    }

    /// What there is to know of a path that has to give the scalar, or just something without it.
    fn path(
        &self,
        s: &mut Session,
        mut way: Way,
        start: Node<'_>,
        scalar: Option<&Item<'_>>,
    ) -> SqlResult<Option<Found>> {
        let mut found = Vec::new();
        let mut step = Some(start);
        let mut whole = true;
        while let Some(node) = step {
            match node.kind {
                Kind::Current => {}
                Kind::Filter => found.extend(self.predicate(s, &way, node.arg()?, false)?),
                _ => {
                    whole = way.add(&node)?;
                    if !whole {
                        break;
                    }
                }
            }
            step = node.next()?;
        }
        if let Some(scalar) = scalar.filter(|_| whole) {
            self.at_end(&way, scalar, &mut found)?;
        }
        let one = if found.len() == 1 { found.pop() } else { None };
        Ok(one.or_else(|| (!found.is_empty()).then_some(Found::All(found))))
    }

    /// What there is to know of a predicate that has to be true, or false with `not`.
    fn predicate(
        &self,
        s: &mut Session,
        way: &Way,
        node: Node<'_>,
        not: bool,
    ) -> SqlResult<Option<Found>> {
        s.check_stack()?;
        match node.kind {
            Kind::And | Kind::Or => {
                let is_and = not != (node.kind == Kind::And);
                let (left, right) = node.args()?;
                let left = self.predicate(s, way, left, not)?;
                let right = self.predicate(s, way, right, not)?;
                Ok(match (left, right) {
                    (Some(left), Some(right)) if is_and => Some(Found::All(vec![left, right])),
                    (Some(left), Some(right)) => Some(Found::Any(vec![left, right])),
                    // Of an `&&` one side is enough, as the rows are looked at again.
                    (left, right) if is_and => left.or(right),
                    _ => None,
                })
            }
            Kind::Not => self.predicate(s, way, node.arg()?, !not),
            Kind::Exists if !not => self.path(s, way.clone(), node.arg()?, None),
            Kind::Equal if !not => {
                let (left, right) = node.args()?;
                let is_scalar = |n: &Node<'_>| {
                    matches!(n.kind, Kind::Null | Kind::Bool | Kind::Numeric | Kind::String)
                        && !n.has_next()
                };
                let (scalar, path) = if is_scalar(&left) {
                    (left, right)
                } else if is_scalar(&right) {
                    (right, left)
                } else {
                    return Ok(None);
                };
                let scalar = match scalar.kind {
                    Kind::Null => Item::Null,
                    Kind::Bool => Item::Bool(scalar.boolean()?),
                    Kind::Numeric => Item::Numeric(scalar.number_bytes()?),
                    _ => Item::String(scalar.text()?),
                };
                self.path(s, way.clone(), path, Some(&scalar))
            }
            _ => Ok(None),
        }
    }

    /// Gives each entry its place.
    fn place(&mut self, found: Found) -> Condition {
        match found {
            Found::Entry(entry) => {
                self.entries.push(entry);
                Condition::Entry(self.entries.len() - 1)
            }
            Found::All(parts) => {
                Condition::All(parts.into_iter().map(|part| self.place(part)).collect())
            }
            Found::Any(parts) => {
                Condition::Any(parts.into_iter().map(|part| self.place(part)).collect())
            }
        }
    }
}

/// The entries of a path. The first one has the condition they make.
fn query_of_path(
    s: &mut Session,
    path: &Datum,
    strategy: i16,
    way: Way,
) -> SqlResult<(Vec<Datum>, Vec<Extra>)> {
    let (lax, root) = open(path.as_bytes()?)?;
    let mut taker = Taker { lax, entries: Vec::new() };
    let found = if strategy == PATH_EXISTS {
        taker.path(s, way, root, None)?
    } else {
        taker.predicate(s, &way, root, false)?
    };
    let Some(found) = found else { return Ok((Vec::new(), Vec::new())) };
    let condition = taker.place(found);
    let mut extra: Vec<Extra> = vec![None; taker.entries.len()];
    if let Some(first) = extra.first_mut() {
        *first = Some(Rc::new(condition));
    }
    Ok((taker.entries, extra))
}

fn compare(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some((call.arg_bytes(0)?.cmp(call.arg_bytes(1)?) as i32).into()))
}

fn leave_value(call: &FnCall<'_>, entries: Vec<Datum>) -> SqlResult<Option<Datum>> {
    context::<GinValue>(call)?.set().keys = entries.into_iter().map(Some).collect();
    Ok(Some(PLACEHOLDER))
}

fn extract(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    leave_value(call, entries(call.arg(0)?)?)
}

fn extract_path(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    leave_value(call, path_entries(call.arg(0)?)?)
}

/// Leaves the entries of a query. `all` is whether every row matches one without entries.
fn leave_query(
    call: &FnCall<'_>,
    entries: Vec<Datum>,
    extra: Vec<Extra>,
    all: bool,
) -> SqlResult<Option<Datum>> {
    let support = context::<GinQuery>(call)?;
    let mut query = support.set();
    if entries.is_empty() && all {
        query.search_mode = GinSearchMode::All;
    }
    query.keys = entries.into_iter().map(Some).collect();
    query.extra = extra;
    Ok(Some(PLACEHOLDER))
}

/// The keys of an array of texts, without the nulls.
fn keys(array: &Datum) -> SqlResult<Vec<Datum>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("text has no layout"))?;
    let array = Array::from_datum(array, layout)?;
    array.values.iter().flatten().map(|key| Ok(text_entry(KEY, key.as_bytes()?))).collect()
}

fn extract_query(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let query = call.arg(0)?;
    let strategy = call.arg_i16(2)?;
    match strategy {
        CONTAINS => leave_query(call, entries(query)?, Vec::new(), true),
        EXISTS => leave_query(call, vec![text_entry(KEY, query.as_bytes()?)], Vec::new(), false),
        EXISTS_ANY | EXISTS_ALL => {
            leave_query(call, keys(query)?, Vec::new(), strategy == EXISTS_ALL)
        }
        PATH_EXISTS | PATH_PREDICATE => {
            let way = Way::Steps(Vec::new());
            let (entries, extra) = query_of_path(s, query, strategy, way)?;
            leave_query(call, entries, extra, true)
        }
        _ => Err(unknown(strategy)),
    }
}

fn extract_query_path(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let query = call.arg(0)?;
    let strategy = call.arg_i16(2)?;
    match strategy {
        CONTAINS => leave_query(call, path_entries(query)?, Vec::new(), true),
        PATH_EXISTS | PATH_PREDICATE => {
            let (entries, extra) = query_of_path(s, query, strategy, Way::Hash(0))?;
            leave_query(call, entries, extra, true)
        }
        _ => Err(unknown(strategy)),
    }
}

/// Whether a row can match. It never says that it does, as the entries do not tell where they are in the document.
fn answer(call: &FnCall<'_>, by_path: bool) -> SqlResult<Ternary> {
    let strategy = call.arg_i16(1)?;
    let support = context::<GinConsistent>(call)?;
    let mut data = support.set();
    data.recheck = true;
    let missing = |t: &Ternary| *t == Ternary::False;
    let possible = match strategy {
        CONTAINS => !data.check.iter().any(missing),
        EXISTS_ALL if !by_path => !data.check.iter().any(missing),
        EXISTS | EXISTS_ANY if !by_path => !data.check.iter().all(missing),
        PATH_EXISTS | PATH_PREDICATE if data.check.is_empty() => true,
        PATH_EXISTS | PATH_PREDICATE => {
            let condition = data.extra.first().cloned().flatten();
            let condition = condition
                .and_then(|c| c.downcast::<Condition>().ok())
                .ok_or_else(|| SqlError::internal("a query of a path has no condition"))?;
            condition.evaluate(&data.check) != Ternary::False
        }
        _ => return Err(unknown(strategy)),
    };
    Ok(if possible { Ternary::Maybe } else { Ternary::False })
}

fn consistent(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    // Without `ternary` the row has at least one of the entries.
    let possible = answer(call, false)? != Ternary::False;
    Ok(Some((possible || matches!(call.arg_i16(1)?, EXISTS | EXISTS_ANY)).into()))
}

fn consistent_path(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some((answer(call, true)? != Ternary::False).into()))
}

fn leave_answer(call: &FnCall<'_>, by_path: bool) -> SqlResult<Option<Datum>> {
    let answer = answer(call, by_path)?;
    context::<GinConsistent>(call)?.set().answer = answer;
    Ok(Some(PLACEHOLDER))
}

fn ternary(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    leave_answer(call, false)
}

fn ternary_path(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    leave_answer(call, true)
}

/// Adds the functions of both classes.
pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("gin_compare_jsonb", compare),
        ("gin_extract_jsonb", extract),
        ("gin_extract_jsonb_query", extract_query),
        ("gin_consistent_jsonb", consistent),
        ("gin_triconsistent_jsonb", ternary),
        ("gin_extract_jsonb_path", extract_path),
        ("gin_extract_jsonb_query_path", extract_query_path),
        ("gin_consistent_jsonb_path", consistent_path),
        ("gin_triconsistent_jsonb_path", ternary_path),
    ]);
}
