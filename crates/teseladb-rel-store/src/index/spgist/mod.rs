//! SP-GiST: a tree that splits the space of the values, whose shape is what its class of operators makes of it. Here is
//! how it is kept: an inner tuple with what is below it, as far as it fits in a node.

pub mod boxes;
pub mod build;
pub mod network;
pub mod points;
pub mod scan;
#[cfg(test)]
mod tests;
pub mod text;

use teseladb_keys::rel::row::Head;
use teseladb_keys::rel::{put_varint, take_varint};
use teseladb_rel_core::ids::pg_type::VOIDOID;
use teseladb_rel_core::index_support::{PLACEHOLDER, SpgConfig};
use teseladb_rel_core::{Datum, FnTable, Oid, Row, Session, SqlResult};

use super::class::ClassColumn;
use crate::key::corrupted;
use crate::row::{Column, RowFormat};

/// The support functions.
mod function {
    pub const CONFIG: usize = 1;
    pub const CHOOSE: usize = 2;
    pub const PICK_SPLIT: usize = 3;
    pub const INNER_CONSISTENT: usize = 4;
    pub const LEAF_CONSISTENT: usize = 5;
    pub const COMPRESS: usize = 6;
}

/// What a tuple of a node is.
mod kind {
    /// Nothing.
    pub const EMPTY: u8 = 0;
    /// Rows with what is left of their values.
    pub const LEAF: u8 = 1;
    /// An inner tuple, with the tuples below it.
    pub const INNER: u8 = 2;
    /// The number of the node that has the tuple.
    pub const ELSEWHERE: u8 = 3;
    /// Rows whose value is null.
    pub const NULLS: u8 = 4;
    /// The top of a tree: the nodes with the nulls and the first tuple.
    pub const TOP: u8 = 5;
}

/// The arguments of the functions of two structs.
const TWO: [Option<Datum>; 2] = [const { Some(PLACEHOLDER) }; 2];

/// What a class says of its trees.
struct Shape {
    leaf: RowFormat,
    prefix: RowFormat,
    label: RowFormat,
    /// Whether the nodes of the inner tuples have labels.
    labelled: bool,
}

impl Shape {
    fn new(s: &mut Session, class: &ClassColumn) -> SqlResult<Shape> {
        let asked = SpgConfig { attribute: class.input, ..SpgConfig::default() };
        let config = class.call(s, function::CONFIG, &TWO, asked)?.1;
        let mut format = |oid: Oid| -> SqlResult<RowFormat> {
            let mut format = RowFormat::new(vec![Column::of(s.type_info(oid)?.layout)]);
            format.whole = true;
            Ok(format)
        };
        let labelled = config.label != VOIDOID;
        Ok(Shape {
            leaf: format(if config.leaf.is_valid() { config.leaf } else { class.stored })?,
            prefix: format(config.prefix)?,
            label: format(if labelled { config.label } else { config.prefix })?,
            labelled,
        })
    }
}

/// Writes a value after its length.
fn put(
    s: &mut Session,
    format: &RowFormat,
    value: Option<Datum>,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    let mut number = |_: &mut Session| Err(corrupted("a tree of an index"));
    let bytes = format.encode(s, Head::default(), &Row(vec![value]), &mut number)?.bytes;
    put_varint(bytes.len() as u64, out);
    out.extend(bytes);
    Ok(())
}

/// The bytes that come after their length.
fn take<'a>(bytes: &mut &'a [u8]) -> SqlResult<&'a [u8]> {
    let length = take_varint(bytes).and_then(|l| usize::try_from(l).ok());
    let parts = length.and_then(|l| bytes.split_at_checked(l));
    let (taken, rest) = parts.ok_or_else(|| corrupted("a tree of an index"))?;
    *bytes = rest;
    Ok(taken)
}

fn number(bytes: &mut &[u8]) -> SqlResult<u64> {
    take_varint(bytes).ok_or_else(|| corrupted("a tree of an index"))
}

fn take_value(s: &mut Session, format: &RowFormat, bytes: &mut &[u8]) -> SqlResult<Option<Datum>> {
    let value = take(bytes)?;
    let bad = || corrupted("a tree of an index");
    let (_, row) = format.decode(s, value, &|_| true, &mut |_, _| Err(bad()))?;
    row.0.into_iter().next().ok_or_else(bad)
}

/// Registers the functions of the classes.
pub fn register(table: &mut FnTable) {
    text::register(table);
    points::register(table);
    network::register(table);
    boxes::register(table);
}
