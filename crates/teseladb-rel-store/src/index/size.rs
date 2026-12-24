//! The most an entry of a B-tree can have. The limit is of the pages of the reference, and a client expects its error.

use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult, states};

use crate::heap::ctid;
use crate::key::image;
use crate::row::compress::{Method, compress};
use crate::table::{Entry, Index, Table};

/// `BTMaxItemSize` with pages of 8 KiB.
const BTREE_MOST: usize = 2704;
/// `BTREE_VERSION`.
const BTREE_VERSION: u32 = 4;
/// A value of variable length with more bytes is compressed first (`TOAST_INDEX_TARGET`).
const COMPRESS_ABOVE: usize = 510;
/// The most bytes with a header of one.
const SHORT: usize = 126;
/// The entries that nobody has to measure.
const SMALL: usize = 1024;

fn align(size: usize, to: usize) -> usize {
    size.next_multiple_of(to)
}

/// The bytes some values would have in a page of the reference, after `head` bytes of other columns.
pub fn of_values<'a>(
    s: &Session,
    head: usize,
    values: impl Iterator<Item = (Option<&'a Datum>, ElementLayout)>,
) -> usize {
    let method = Method::of(0, s.guc.get("default_toast_compression"));
    let (mut size, mut nulls) = (head, false);
    for (value, layout) in values {
        let Some(value) = value else {
            nulls = true;
            continue;
        };
        let bytes = image(value).len();
        size = match (layout.storage, layout.length) {
            (Storage::Name, _) => size + 64,
            (Storage::Bytes, -1) if bytes + 4 > COMPRESS_ABOVE => {
                let smaller = compress(method, &image(value)).map(|c| c.len());
                align(size, 4) + 4 + smaller.map_or(bytes, |c| c.min(bytes))
            }
            (Storage::Bytes, -1) if bytes <= SHORT => size + 1 + bytes,
            (Storage::Bytes, -1) => align(size, 4) + 4 + bytes,
            (Storage::Bytes, _) => align(size, 4) + bytes,
            _ => align(size, bytes.clamp(1, 8)) + bytes,
        };
    }
    align(if nulls { 16 } else { 8 } + size, 8)
}

fn size_of(s: &mut Session, index: &Index, row: &Row) -> SqlResult<usize> {
    let values = index.values(s, row, index.info.columns.len())?;
    let mut layouts = Vec::with_capacity(values.len());
    for column in &index.rel.desc.attributes {
        layouts.push(s.type_info(column.type_oid)?.layout);
    }
    Ok(of_values(s, 0, values.iter().map(Option::as_ref).zip(layouts)))
}

/// Fails when an entry of a row would not go in a page. `number` is the hidden number of the row.
pub fn check(
    s: &mut Session,
    table: &Table,
    index: &Index,
    row: &Row,
    entry: &Entry,
    number: u64,
) -> SqlResult<()> {
    if !entry.ordered || entry.key.len() + entry.value.len() <= SMALL {
        return Ok(());
    }
    let size = size_of(s, index, row)?;
    if size <= BTREE_MOST {
        return Ok(());
    }
    let (block, offset) = ctid(number);
    let (name, table) = (&index.rel.name, &table.rel.name);
    Err(SqlError::new(
        states::PROGRAM_LIMIT_EXCEEDED,
        format!(
            "index row size {size} exceeds btree version {BTREE_VERSION} maximum {BTREE_MOST} for index \"{name}\""
        ),
    )
    .detail(format!("Index row references tuple ({block},{offset}) in relation \"{table}\"."))
    .hint(
        "Values larger than 1/3 of a buffer page cannot be indexed.\nConsider a function index of an MD5 hash of the \
         value, or use full text indexing.",
    )
    .table(&**table)
    .constraint(&**name))
}
