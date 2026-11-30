//! A small builder of the read-only tables of the introspection: columns of text, integers, booleans and floats,
//! filled row by row.

use std::rc::Rc;

use teseladb_columns::array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray,
};
use teseladb_columns::datatypes::{DataType, Field, Schema};

/// The type of a column of an introspection table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Text.
    Text,
    /// A 64-bit integer (the protocol's `oid`, `int2` and `int4` columns too).
    Int,
    /// A boolean.
    Bool,
    /// A double.
    Float,
}

/// A value of a row.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// A text.
    Text(String),
    /// An integer.
    Int(i64),
    /// A boolean.
    Bool(bool),
    /// A double.
    Float(f64),
    /// NULL.
    Null,
}

impl From<&str> for Cell {
    fn from(value: &str) -> Self {
        Cell::Text(value.to_owned())
    }
}

impl From<String> for Cell {
    fn from(value: String) -> Self {
        Cell::Text(value)
    }
}

impl From<i64> for Cell {
    fn from(value: i64) -> Self {
        Cell::Int(value)
    }
}

impl From<bool> for Cell {
    fn from(value: bool) -> Self {
        Cell::Bool(value)
    }
}

/// The schema of a table with `columns`, every one nullable as the protocol's catalogue reports them.
pub fn schema(columns: &[(&str, Kind)]) -> Schema {
    Schema::new(
        columns
            .iter()
            .map(|(name, kind)| {
                let data_type = match kind {
                    Kind::Text => DataType::Utf8,
                    Kind::Int => DataType::Int64,
                    Kind::Bool => DataType::Boolean,
                    Kind::Float => DataType::Float64,
                };
                Field::new(*name, data_type, true)
            })
            .collect::<Vec<_>>(),
    )
}

/// The batch of `rows` of a table with `columns`; a cell of another kind than its column's is NULL.
pub fn batch(columns: &[(&str, Kind)], rows: &[Vec<Cell>]) -> RecordBatch {
    let arrays: Vec<ArrayRef> = columns
        .iter()
        .enumerate()
        .map(|(at, (_, kind))| {
            let cells = rows.iter().map(|row| row.get(at).unwrap_or(&Cell::Null));
            let array: ArrayRef = match kind {
                Kind::Text => Rc::new(StringArray::from_iter(cells.map(|c| match c {
                    Cell::Text(v) => Some(v.as_str()),
                    _ => None,
                }))),
                Kind::Int => Rc::new(Int64Array::from_iter(cells.map(|c| match c {
                    Cell::Int(v) => Some(*v),
                    _ => None,
                }))),
                Kind::Bool => Rc::new(BooleanArray::from_iter(cells.map(|c| match c {
                    Cell::Bool(v) => Some(*v),
                    _ => None,
                }))),
                Kind::Float => Rc::new(Float64Array::from_iter(cells.map(|c| match c {
                    Cell::Float(v) => Some(*v),
                    _ => None,
                }))),
            };
            array
        })
        .collect();
    // The arrays are built from the columns, one per column and as long as the rows: the batch is always valid.
    RecordBatch::try_new(Rc::new(schema(columns)), arrays)
        .unwrap_or_else(|_| RecordBatch::new_empty(Rc::new(schema(columns))))
}
