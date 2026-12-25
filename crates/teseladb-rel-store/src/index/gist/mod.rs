//! GiST: a balanced tree whose keys say what is below them in the terms of each class of operators.

pub mod boxes;
pub mod build;
pub mod network;
pub mod scan;
#[cfg(test)]
pub(crate) mod tests;

use teseladb_keys::rel::row::Head;
use teseladb_keys::rel::{put_varint, tag, take_varint};
use teseladb_rel_core::index_support::{GistEntry, PLACEHOLDER};
use teseladb_rel_core::{Datum, Row, Session, SqlResult};

use super::class::ClassColumn;
use super::size;
use crate::key::corrupted;
use crate::row::RowFormat;
use crate::table::Index;

/// The support functions.
mod function {
    pub const CONSISTENT: usize = 1;
    pub const UNION: usize = 2;
    pub const COMPRESS: usize = 3;
    pub const DECOMPRESS: usize = 4;
    pub const PENALTY: usize = 5;
    pub const PICK_SPLIT: usize = 6;
    pub const SAME: usize = 7;
    pub const DISTANCE: usize = 8;
}

/// What an entry of a node is of.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    /// A row and its hidden number.
    Row(Vec<u8>, u64),
    /// A node.
    Node(u64),
}

/// An entry as it is kept.
struct Kept {
    target: Target,
    keys: Vec<Option<Datum>>,
}

/// Changes a key by the function that takes it to the index or back, if the class has it.
fn change(
    s: &mut Session,
    class: &ClassColumn,
    number: usize,
    key: Datum,
    leaf: bool,
) -> SqlResult<Datum> {
    if !class.has(number) {
        return Ok(key);
    }
    Ok(class.call(s, number, &[Some(PLACEHOLDER)], GistEntry { key, leaf })?.1.key)
}

/// The keys of the entry of a row, as `gistFormTuple` makes it for a leaf. It fails if a class does not take its value or if
/// the entry is too large. `values` are those of all the columns of the index.
pub(super) fn leaf_keys(
    s: &mut Session,
    index: &Index,
    mut values: Vec<Option<Datum>>,
) -> SqlResult<Vec<Option<Datum>>> {
    for (class, value) in index.classes.iter().zip(&mut values) {
        *value = value.take().map(|v| change(s, class, function::COMPRESS, v, true)).transpose()?;
    }
    size::check_gist(s, index, &values)?;
    values.truncate(index.classes.len());
    Ok(values)
}

/// The bytes of an entry.
fn write_entry(s: &mut Session, format: &RowFormat, entry: Kept) -> SqlResult<Vec<u8>> {
    let mut out = Vec::new();
    match entry.target {
        Target::Row(suffix, number) => {
            put_varint(suffix.len() as u64, &mut out);
            out.extend(suffix);
            put_varint(number, &mut out);
        }
        Target::Node(node) => put_varint(node, &mut out),
    }
    let mut number = |_: &mut Session| Err(corrupted("a tree of an index"));
    let keys = format.encode(s, Head::default(), &Row(entry.keys), &mut number)?.bytes;
    put_varint(keys.len() as u64, &mut out);
    out.extend(keys);
    Ok(out)
}

/// The bytes of a node.
fn write_node(leaf: bool, entries: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![tag::NODE, u8::from(leaf)];
    put_varint(entries.len() as u64, &mut out);
    entries.iter().for_each(|e| out.extend(e));
    out
}

fn take<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let length = usize::try_from(take_varint(bytes)?).ok()?;
    let (taken, rest) = bytes.split_at_checked(length)?;
    *bytes = rest;
    Some(taken)
}

/// The entries of a node and whether they are of rows.
fn read_node(s: &mut Session, format: &RowFormat, bytes: &[u8]) -> SqlResult<(bool, Vec<Kept>)> {
    let bad = || corrupted("a tree of an index");
    let [tag::NODE, leaf, rest @ ..] = bytes else { return Err(bad()) };
    let (leaf, mut rest) = (*leaf != 0, rest);
    let count = take_varint(&mut rest).ok_or_else(bad)?;
    let mut out = Vec::new();
    for _ in 0..count {
        let target = if leaf {
            let suffix = take(&mut rest).ok_or_else(bad)?.to_vec();
            Target::Row(suffix, take_varint(&mut rest).ok_or_else(bad)?)
        } else {
            Target::Node(take_varint(&mut rest).ok_or_else(bad)?)
        };
        let keys = take(&mut rest).ok_or_else(bad)?;
        let (_, keys) = format.decode(s, keys, &|_| true, &mut |_, _| Err(bad()))?;
        out.push(Kept { target, keys: keys.0 });
    }
    Ok((leaf, out))
}
