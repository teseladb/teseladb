//! Translated from access/gin/ginutil.c and gindatapage.c of the reference (see NOTICE): GIN, whose entries are the
//! elements of each value. An entry has a key of its own for each row that has the element, after the place of the column
//! and the kind of the element, so that the rows of an element are together and in their order.

pub mod arrays;
pub mod query;
#[cfg(test)]
mod tests;

use teseladb_keys::rel::row::Head;
use teseladb_keys::rel::{TableSpace, put_varint, tag};
use teseladb_rel_core::functions as f;
use teseladb_rel_core::index_support::{GinValue, PLACEHOLDER};
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult, states};

use super::class::{ClassColumn, format};
use super::size;
use crate::key::{Codec, KeyColumn, compare_function, corrupted};
use crate::kv::Span;
use crate::row::RowFormat;
use crate::scan::condition;
use crate::table::{Entry, Index, ROW_IN_KEY};

/// The support functions.
pub const COMPARE: usize = 1;
/// `extractValue`.
pub const EXTRACT_VALUE: usize = 2;
/// `extractQuery`.
pub const EXTRACT_QUERY: usize = 3;
/// `consistent`.
pub const CONSISTENT: usize = 4;
/// `comparePartial`.
pub const COMPARE_PARTIAL: usize = 5;
/// `triConsistent`.
pub const TRI_CONSISTENT: usize = 6;

/// `GinMaxItemSize` with pages of 8 KiB.
const MOST: usize = 2712;
/// The bytes of the number of the column, in an index with several.
const NUMBER: usize = 2;

/// The kinds of element, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Category {
    /// A value.
    Normal = 0,
    /// A null inside the value.
    NullKey = 1,
    /// The value has no element.
    EmptyItem = 2,
    /// The value is null.
    NullItem = 3,
}

/// How the elements of a column are ordered.
pub fn order(
    s: &mut Session,
    column: &ClassColumn,
    compare: Option<teseladb_rel_core::Oid>,
) -> SqlResult<KeyColumn> {
    let bytes = compare.is_some_and(|c| c == f::F_GIN_COMPARE_JSONB || c == f::F_GIN_CMP_TSLEXEME);
    let compare = match compare {
        Some(compare) => compare,
        None => compare_function(s, column.stored)?,
    };
    let codec = if bytes {
        Codec::Bytes
    } else {
        crate::key::codec(s, compare, column.stored, column.collation)?
    };
    Ok(KeyColumn {
        codec,
        type_oid: column.stored,
        collation: column.collation,
        compare,
        descending: false,
        nulls_first: false,
        storage: column.layout.storage,
    })
}

/// The prefix of the entries of an element.
pub fn prefix(
    s: &mut Session,
    index: &Index,
    space: TableSpace,
    at: usize,
    element: (Category, Option<&Datum>),
) -> SqlResult<Vec<u8>> {
    let mut key = space.part(index.part);
    key.push(at as u8);
    key.push(element.0 as u8);
    if let Some(value) = element.1 {
        index.keys[at].codec.encode(s, value, &mut key)?;
    }
    Ok(key)
}

/// The entries of the elements of a column that are of some kinds.
pub fn span(index: &Index, space: TableSpace, at: usize, kinds: (Category, Category)) -> Span {
    let mut start = space.part(index.part);
    start.push(at as u8);
    let mut end = start.clone();
    start.push(kinds.0 as u8);
    end.push(kinds.1 as u8 + 1);
    Span { start, end }
}

/// Whether an element comes back from its key.
fn comes_back(column: &KeyColumn) -> bool {
    column.reversible()
}

/// The element of an entry. `key` is what comes after the kind, and `rest` what the value has after the row.
pub fn element(
    s: &mut Session,
    index: &Index,
    at: usize,
    key: &[u8],
    rest: &[u8],
) -> SqlResult<Datum> {
    let bad = || corrupted("an entry of an index");
    let column = &index.keys[at];
    if comes_back(column) {
        let bytes = [&[teseladb_keys::rel::order::VALUE], key].concat();
        return column.decode(&mut bytes.as_slice())?.ok_or_else(bad);
    }
    let format = one(index, at);
    let (_, row) = format.decode(s, rest, &|_| true, &mut |_, _| Err(bad()))?;
    row.0.into_iter().next().flatten().ok_or_else(bad)
}

fn one(index: &Index, at: usize) -> RowFormat {
    format(&index.classes[at..=at])
}

/// `ginExtractEntries`: the elements of a value, each once.
fn elements(
    s: &mut Session,
    index: &Index,
    at: usize,
    value: Option<Datum>,
) -> SqlResult<Vec<(Category, Option<Datum>)>> {
    let Some(value) = value else { return Ok(vec![(Category::NullItem, None)]) };
    let args = [Some(value), Some(PLACEHOLDER), Some(PLACEHOLDER)];
    let class = &index.classes[at];
    let (_, found) = class.call(s, EXTRACT_VALUE, &args, GinValue::default())?;
    if found.keys.is_empty() {
        return Ok(vec![(Category::EmptyItem, None)]);
    }
    let has_null = found.keys.iter().any(Option::is_none);
    let mut out: Vec<_> =
        found.keys.into_iter().flatten().map(|v| (Category::Normal, Some(v))).collect();
    if has_null {
        out.push((Category::NullKey, None));
    }
    Ok(out)
}

/// Fails when an element would not go in a page.
fn check_size(s: &Session, index: &Index, at: usize, value: &Datum) -> SqlResult<()> {
    let head = if index.classes.len() > 1 { NUMBER } else { 0 };
    let layout = index.classes[at].layout;
    let size = size::of_values(s, head, std::iter::once((Some(value), layout)));
    if size <= MOST {
        return Ok(());
    }
    Err(SqlError::new(
        states::PROGRAM_LIMIT_EXCEEDED,
        format!("index row size {size} exceeds maximum {MOST} for index \"{}\"", index.rel.name),
    ))
}

/// The entries of a row.
pub fn entries(
    s: &mut Session,
    index: &Index,
    space: TableSpace,
    row_key: &[u8],
    row: &Row,
) -> SqlResult<Vec<Entry>> {
    let mut out: Vec<Entry> = Vec::new();
    let values = index.values(s, row, index.classes.len())?;
    for (at, value) in values.into_iter().enumerate() {
        for (category, element) in elements(s, index, at, value)? {
            if let Some(element) = &element {
                check_size(s, index, at, element)?;
            }
            let mut key = prefix(s, index, space, at, (category, element.as_ref()))?;
            key.extend_from_slice(row_key);
            let mut value = vec![tag::ENTRY, ROW_IN_KEY];
            put_varint(row_key.len() as u64, &mut value);
            if element.is_some() && !comes_back(&index.keys[at]) {
                let mut number = |_: &mut Session| Err(corrupted("an entry of an index"));
                let row = Row(vec![element]);
                value.extend(one(index, at).encode(s, Head::default(), &row, &mut number)?.bytes);
            }
            out.push(Entry { key, value, unique: false, ordered: false });
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out.dedup_by(|a, b| a.key == b.key);
    Ok(out)
}

/// Compares two elements.
pub fn compare(
    s: &mut Session,
    index: &Index,
    at: usize,
    a: &Datum,
    b: &Datum,
) -> SqlResult<std::cmp::Ordering> {
    condition::compare(s, &index.keys[at], a, b)
}
