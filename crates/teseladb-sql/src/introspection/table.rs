//! A small builder of the read-only tables of the introspection: columns of text, integers, booleans and floats,
//! filled row by row.

use std::rc::Rc;

use teseladb_columns::array::{
    ArrayRef, BooleanArray, Float64Array, Int64Array, ListArray, ListBuilder, RecordBatch,
    RecordBatchOptions, StringArray, StringBuilder,
};
use teseladb_columns::datatypes::{DataType, Field, Int64Type, Schema};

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
    /// A list of integers (the protocol's `int2[]` and `oid[]` columns, such as a key's columns).
    IntList,
    /// A list of texts (the protocol's `text[]`, `char[]` and `aclitem[]` columns).
    TextList,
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
    /// A list of integers.
    IntList(Vec<i64>),
    /// A list of texts.
    TextList(Vec<String>),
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
                    Kind::IntList => DataType::new_list(DataType::Int64, true),
                    Kind::TextList => DataType::new_list(DataType::Utf8, true),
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
                Kind::IntList => Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(
                    cells.map(|c| match c {
                        Cell::IntList(v) => Some(v.iter().map(|n| Some(*n)).collect::<Vec<_>>()),
                        _ => None,
                    }),
                )),
                Kind::TextList => {
                    let mut lists = ListBuilder::new(StringBuilder::new());
                    for cell in cells {
                        match cell {
                            Cell::TextList(values) => {
                                for value in values {
                                    lists.values().append_value(value);
                                }
                                lists.append(true);
                            }
                            _ => lists.append(false),
                        }
                    }
                    Rc::new(lists.finish())
                }
            };
            array
        })
        .collect();
    // The arrays are built from the columns, one per column and as long as the rows: the batch is always valid.
    // A table without columns still has its rows, by their count.
    let options = RecordBatchOptions::new().with_row_count(Some(rows.len()));
    RecordBatch::try_new_with_options(Rc::new(schema(columns)), arrays, &options)
        .unwrap_or_else(|_| RecordBatch::new_empty(Rc::new(schema(columns))))
}
