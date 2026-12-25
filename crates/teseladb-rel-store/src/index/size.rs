//! The most an entry of an index can have. The limits are of the pages of the reference, and a client expects their errors.

use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult, states};

use crate::build::of_constraint;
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
/// `INDEX_SIZE_MASK`: the most bytes the header of an entry can say.
const ENTRY_MOST: usize = 0x1FFF;
/// `GiSTPageSize`.
const GIST_PAGE: usize = 8152;
/// `SPGIST_PAGE_CAPACITY`.
const SPGIST_PAGE: usize = 8160;
/// `sizeof(ItemIdData)`: what a page has for each entry besides it.
const ITEM: usize = 4;
/// `SGLTHDRSZ`.
const SPGIST_HEAD: usize = 16;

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
    let (size, nulls) = data_size(Some(method), head, values);
    align(if nulls { 16 } else { 8 } + size, 8)
}

/// `heap_compute_data_size` after `head` bytes, with the long values compressed if there is a method, and whether there is
/// any null.
fn data_size<'a>(
    method: Option<Method>,
    head: usize,
    values: impl Iterator<Item = (Option<&'a Datum>, ElementLayout)>,
) -> (usize, bool) {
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
                let smaller = method.and_then(|m| compress(m, &image(value))).map(|c| c.len());
                align(size, 4) + 4 + smaller.map_or(bytes, |c| c.min(bytes))
            }
            (Storage::Bytes, -1) if bytes <= SHORT => size + 1 + bytes,
            (Storage::Bytes, -1) => align(size, 4) + 4 + bytes,
            (Storage::Bytes, _) => align(size, 4) + bytes,
            _ => align(size, bytes.clamp(1, 8)) + bytes,
        };
    }
    (size, nulls)
}

/// Whether the values of an entry of a tree have to be measured.
pub fn is_large(values: &[Option<Datum>]) -> bool {
    values.iter().flatten().map(|v| image(v).len()).sum::<usize>() > SMALL
}

fn too_large(size: usize, most: usize, index: &Index) -> SqlError {
    let name = &index.rel.name;
    let message = format!("index row size {size} exceeds maximum {most} for index \"{name}\"");
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message)
}

/// The layouts of the columns of an entry, whose key has those given.
fn layouts(s: &mut Session, index: &Index, key: &[ElementLayout]) -> SqlResult<Vec<ElementLayout>> {
    let mut out = key.to_vec();
    for column in index.rel.desc.attributes.iter().skip(key.len()) {
        out.push(s.type_info(column.type_oid)?.layout);
    }
    Ok(out)
}

/// Fails when an entry of a row would not go in a page of a GiST index: `index_form_tuple`, and `gistSplit` with one entry.
/// `values` are those of its leaf.
pub fn check_gist(s: &mut Session, index: &Index, values: &[Option<Datum>]) -> SqlResult<()> {
    if !is_large(values) {
        return Ok(());
    }
    let key: Vec<_> = index.classes.iter().map(|c| c.layout).collect();
    let layouts = layouts(s, index, &key)?;
    let size = of_values(s, 0, values.iter().map(Option::as_ref).zip(layouts));
    if size > ENTRY_MOST {
        let message = format!("index row requires {size} bytes, maximum size is {ENTRY_MOST}");
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
    }
    if size + ITEM > GIST_PAGE { Err(too_large(size, GIST_PAGE, index)) } else { Ok(()) }
}

/// The same in an SP-GiST index, whose entries are not compressed: `spgdoinsert`. `leaf` is the layout of its key.
pub fn check_spgist(
    s: &mut Session,
    index: &Index,
    leaf: ElementLayout,
    values: &[Option<Datum>],
) -> SqlResult<()> {
    let layouts = layouts(s, index, &[leaf])?;
    let (size, _) = data_size(None, 0, values.iter().map(Option::as_ref).zip(layouts));
    let size = align(SPGIST_HEAD + size, 8);
    if size + ITEM <= SPGIST_PAGE {
        return Ok(());
    }
    let hint = "Values larger than a buffer page cannot be indexed.";
    Err(too_large(size, SPGIST_PAGE - ITEM, index).hint(hint))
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
    let (name, of) = (&index.rel.name, &table.rel.name);
    let error = SqlError::new(
        states::PROGRAM_LIMIT_EXCEEDED,
        format!(
            "index row size {size} exceeds btree version {BTREE_VERSION} maximum {BTREE_MOST} for index \"{name}\""
        ),
    )
    .detail(format!("Index row references tuple ({block},{offset}) in relation \"{of}\"."))
    .hint(
        "Values larger than 1/3 of a buffer page cannot be indexed.\nConsider a function index of an MD5 hash of the \
         value, or use full text indexing.",
    );
    Err(of_constraint(s, table, name, error))
}
