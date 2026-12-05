//! The vector columns of a batch (026 FR-050): `VECTOR(n)` and `VECTOR`, filled from the documents.
//!
//! Each BSON vector or array of numbers is read straight into its place in the column's buffer of Float32: no value
//! is made for each row. A value of another length (for `VECTOR(n)`) or of another type is NULL. Column blocks keep
//! no vectors, so a scan reads a vector column from the documents ([`super::leaf_paths`]).

use std::rc::Rc;

use teseladb_bson::RawValue;
use teseladb_columns::array::ArrayRef;
use teseladb_columns::array::builder::FixedSizeListBuilder;
use teseladb_columns::array::builder::{Float32Builder, ListBuilder};
use teseladb_columns::datatypes::{DataType, FieldRef};

use crate::types::{read_vector, vector_len};

/// The values of a vector column gathered for a batch.
#[derive(Debug)]
pub(super) enum Vectors {
    /// `VECTOR(n)`: `n` values a row.
    Fixed(FixedSizeListBuilder<Float32Builder>),
    /// `VECTOR`: each row with its length.
    Variable(ListBuilder<Float32Builder>),
}

impl Vectors {
    /// The column of `data_type` when it is a vector type.
    pub(super) fn of(data_type: &DataType) -> Option<Self> {
        match data_type {
            DataType::FixedSizeList(element, n) if element.data_type() == &DataType::Float32 => {
                let builder = FixedSizeListBuilder::new(Float32Builder::new(), *n);
                Some(Self::Fixed(builder.with_field(Rc::clone(element))))
            }
            DataType::List(element) if element.data_type() == &DataType::Float32 => {
                let builder = ListBuilder::new(Float32Builder::new());
                Some(Self::Variable(builder.with_field(Rc::clone(element) as FieldRef)))
            }
            _ => None,
        }
    }

    /// Adds the value of a row; whether it fit. A missing value or a null is NULL.
    pub(super) fn push(&mut self, value: Option<RawValue<'_>>) -> bool {
        match self {
            Self::Fixed(builder) => match value {
                Some(value) => builder.append_with(|row| read_vector(&value, row)),
                None => {
                    builder.append_null_row();
                    false
                }
            },
            Self::Variable(builder) => {
                let Some((value, n)) = value.and_then(|v| vector_len(&v).map(|n| (v, n))) else {
                    builder.append(false);
                    return false;
                };
                let values = builder.values();
                values.append_value_n(0.0, n);
                let all = values.values_slice_mut();
                let start = all.len() - n;
                let fit = read_vector(&value, &mut all[start..]);
                builder.append(fit);
                fit
            }
        }
    }

    /// The array of the rows gathered.
    pub(super) fn finish(&mut self) -> ArrayRef {
        match self {
            Self::Fixed(builder) => Rc::new(builder.finish()),
            Self::Variable(builder) => Rc::new(builder.finish()),
        }
    }
}
