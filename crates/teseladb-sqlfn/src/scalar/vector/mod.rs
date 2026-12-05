//! The vectors of SQL (026 FR-050, FR-051, contracts/sql-vector.md).
//!
//! `VECTOR(n)` is a fixed-size list of `n` Float32, the type of a field whose vectors have the dimensions of its index
//! or of `sqlSetSchema`. `VECTOR`, without `n`, is a list of Float32 whose rows each have their length: a field of BSON
//! vectors with nothing that gives `n`.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, FieldRef};

/// The name of the vector type in SQL.
pub const VECTOR_TYPE_NAME: &str = "VECTOR";

/// The element of a vector: a Float32 that may be NULL, as the lists of the columns name it.
pub fn vector_element() -> FieldRef {
    Rc::new(Field::new_list_field(DataType::Float32, true))
}

/// `VECTOR(dimensions)`.
pub fn vector_type(dimensions: i32) -> DataType {
    DataType::FixedSizeList(vector_element(), dimensions)
}

/// `VECTOR` without dimensions: each row has its own length.
pub fn variable_vector_type() -> DataType {
    DataType::List(vector_element())
}

/// The dimensions of a vector type: `Some(Some(n))` for `VECTOR(n)`, `Some(None)` for `VECTOR`, `None` for a type
/// that is not a vector.
pub fn vector_dimensions(data_type: &DataType) -> Option<Option<i32>> {
    match data_type {
        DataType::FixedSizeList(element, n) if element.data_type() == &DataType::Float32 => {
            Some(Some(*n))
        }
        DataType::List(element) if element.data_type() == &DataType::Float32 => Some(None),
        _ => None,
    }
}
