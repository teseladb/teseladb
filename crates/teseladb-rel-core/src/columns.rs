//! The rows of a table by columns, for the operators that work on batches of them (035 FR-009, 032 FR-013).

use std::rc::Rc;

use teseladb_columns::array::builder::{
    BinaryBuilder, BinaryViewBuilder, BooleanBuilder, PrimitiveBuilder,
};
use teseladb_columns::array::{Array, ArrayRef, AsArray};
use teseladb_columns::datatypes::{
    DataType, Float32Type, Float64Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt32Type,
};
use teseladb_columns::datatypes::{Field, Schema};
pub use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::record_batch::RecordBatchOptions;

use crate::relation::Storage;
use crate::{Datum, Oid, Session, SqlError, SqlResult};

/// The most rows of a batch.
pub const BATCH_ROWS: usize = 8192;

/// A scan that gives the rows of a table in batches.
pub trait ColumnScan {
    /// The next batch, of at most [`BATCH_ROWS`] rows and with the columns that were asked for, in their order. Each one is
    /// of the type [`data_type`] says; one of bytes can come as `BinaryView` too.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<RecordBatch>>;
    /// See [`crate::services::RowScan::given_again`].
    fn given_again(&mut self, _starts: i64, _rows: i64) {}
}

/// The type of the column of a batch for the values a [`Datum`] holds so.
pub fn data_type(storage: Storage) -> DataType {
    match storage {
        Storage::Bool => DataType::Boolean,
        Storage::Char => DataType::UInt8,
        Storage::Int2 => DataType::Int16,
        Storage::Int4 => DataType::Int32,
        Storage::Int8 => DataType::Int64,
        Storage::Oid => DataType::UInt32,
        Storage::Float4 => DataType::Float32,
        Storage::Float8 => DataType::Float64,
        Storage::Name | Storage::Bytes => DataType::Binary,
    }
}

/// A column that is made value by value.
pub enum ColumnBuilder {
    #[allow(missing_docs)]
    Bool(BooleanBuilder),
    #[allow(missing_docs)]
    Char(PrimitiveBuilder<UInt8Type>),
    #[allow(missing_docs)]
    Int2(PrimitiveBuilder<Int16Type>),
    #[allow(missing_docs)]
    Int4(PrimitiveBuilder<Int32Type>),
    #[allow(missing_docs)]
    Int8(PrimitiveBuilder<Int64Type>),
    #[allow(missing_docs)]
    Oid(PrimitiveBuilder<UInt32Type>),
    #[allow(missing_docs)]
    Float4(PrimitiveBuilder<Float32Type>),
    #[allow(missing_docs)]
    Float8(PrimitiveBuilder<Float64Type>),
    #[allow(missing_docs)]
    Bytes(BinaryBuilder),
    /// Bytes as `BinaryView`.
    Views(BinaryViewBuilder),
}

impl ColumnBuilder {
    /// A column without values yet. `views` says whether one of bytes is made as `BinaryView`.
    pub fn new(storage: Storage, views: bool) -> ColumnBuilder {
        match storage {
            Storage::Bool => ColumnBuilder::Bool(BooleanBuilder::new()),
            Storage::Char => ColumnBuilder::Char(PrimitiveBuilder::new()),
            Storage::Int2 => ColumnBuilder::Int2(PrimitiveBuilder::new()),
            Storage::Int4 => ColumnBuilder::Int4(PrimitiveBuilder::new()),
            Storage::Int8 => ColumnBuilder::Int8(PrimitiveBuilder::new()),
            Storage::Oid => ColumnBuilder::Oid(PrimitiveBuilder::new()),
            Storage::Float4 => ColumnBuilder::Float4(PrimitiveBuilder::new()),
            Storage::Float8 => ColumnBuilder::Float8(PrimitiveBuilder::new()),
            Storage::Name | Storage::Bytes if views => {
                ColumnBuilder::Views(BinaryViewBuilder::new())
            }
            Storage::Name | Storage::Bytes => ColumnBuilder::Bytes(BinaryBuilder::new()),
        }
    }

    /// Adds a value.
    pub fn push(&mut self, value: Option<&Datum>) -> SqlResult<()> {
        match self {
            ColumnBuilder::Bool(b) => b.append_option(value.map(Datum::as_bool).transpose()?),
            ColumnBuilder::Char(b) => b.append_option(value.map(Datum::as_char).transpose()?),
            ColumnBuilder::Int2(b) => b.append_option(value.map(Datum::as_i16).transpose()?),
            ColumnBuilder::Int4(b) => b.append_option(value.map(Datum::as_i32).transpose()?),
            ColumnBuilder::Int8(b) => b.append_option(value.map(Datum::as_i64).transpose()?),
            ColumnBuilder::Oid(b) => {
                b.append_option(value.map(Datum::as_oid).transpose()?.map(|v| v.0));
            }
            ColumnBuilder::Float4(b) => b.append_option(value.map(Datum::as_f32).transpose()?),
            ColumnBuilder::Float8(b) => b.append_option(value.map(Datum::as_f64).transpose()?),
            ColumnBuilder::Bytes(b) => b.append_option(value.map(Datum::as_bytes).transpose()?),
            ColumnBuilder::Views(b) => b.append_option(value.map(Datum::as_bytes).transpose()?),
        }
        Ok(())
    }

    /// The column, and this one is left without values.
    pub fn finish(&mut self) -> ArrayRef {
        match self {
            ColumnBuilder::Bool(b) => Rc::new(b.finish()),
            ColumnBuilder::Char(b) => Rc::new(b.finish()),
            ColumnBuilder::Int2(b) => Rc::new(b.finish()),
            ColumnBuilder::Int4(b) => Rc::new(b.finish()),
            ColumnBuilder::Int8(b) => Rc::new(b.finish()),
            ColumnBuilder::Oid(b) => Rc::new(b.finish()),
            ColumnBuilder::Float4(b) => Rc::new(b.finish()),
            ColumnBuilder::Float8(b) => Rc::new(b.finish()),
            ColumnBuilder::Bytes(b) => Rc::new(b.finish()),
            ColumnBuilder::Views(b) => Rc::new(b.finish()),
        }
    }
}

/// The batch of some columns, named by their place.
pub fn batch(columns: Vec<ArrayRef>, rows: usize) -> SqlResult<RecordBatch> {
    let field = |(i, c): (usize, &ArrayRef)| Field::new(i.to_string(), c.data_type().clone(), true);
    let schema = Schema::new(columns.iter().enumerate().map(field).collect::<Vec<_>>());
    let options = RecordBatchOptions::new().with_row_count(Some(rows));
    RecordBatch::try_new_with_options(Rc::new(schema), columns, &options)
        .map_err(|e| SqlError::internal(e.to_string()))
}

/// The value of a row of a column.
pub fn value(column: &dyn Array, row: usize) -> SqlResult<Option<Datum>> {
    if column.is_null(row) {
        return Ok(None);
    }
    Ok(Some(match column.data_type() {
        DataType::Boolean => Datum::Bool(column.as_boolean().value(row)),
        DataType::UInt8 => Datum::Char(column.as_primitive::<UInt8Type>().value(row)),
        DataType::Int16 => Datum::Int2(column.as_primitive::<Int16Type>().value(row)),
        DataType::Int32 => Datum::Int4(column.as_primitive::<Int32Type>().value(row)),
        DataType::Int64 => Datum::Int8(column.as_primitive::<Int64Type>().value(row)),
        DataType::UInt32 => Datum::Oid(Oid(column.as_primitive::<UInt32Type>().value(row))),
        DataType::Float32 => Datum::Float4(column.as_primitive::<Float32Type>().value(row)),
        DataType::Float64 => Datum::Float8(column.as_primitive::<Float64Type>().value(row)),
        DataType::Binary => Datum::bytes(column.as_binary::<i32>().value(row)),
        DataType::BinaryView => Datum::bytes(column.as_binary_view().value(row)),
        other => {
            return Err(SqlError::internal(format!("a batch has a column of type {other}")));
        }
    }))
}

/// Puts the value of a row of a column where another one was, whose bytes it takes when nobody else has them.
pub fn put_value(column: &dyn Array, row: usize, out: &mut Option<Datum>) -> SqlResult<()> {
    if let Some(Datum::Bytes(old)) = out
        && !column.is_null(row)
        && let Some(old) = Rc::get_mut(old)
    {
        let new = match column.data_type() {
            DataType::Binary => Some(column.as_binary::<i32>().value(row)),
            DataType::BinaryView => Some(column.as_binary_view().value(row)),
            _ => None,
        };
        if let Some(new) = new.filter(|new| new.len() == old.len()) {
            old.copy_from_slice(new);
            return Ok(());
        }
    }
    *out = value(column, row)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_takes_the_place_of_another_only_when_it_is_of_nobody_else() {
        let of = |value: Option<&Datum>, views| {
            let mut builder = ColumnBuilder::new(Storage::Bytes, views);
            builder.push(value).unwrap();
            builder.finish()
        };
        for views in [false, true] {
            let new = of(Some(&Datum::bytes(b"new")), views);
            let mut out = Some(Datum::bytes(b"old"));
            let place = out.as_ref().unwrap().as_bytes().unwrap().as_ptr();
            put_value(&new, 0, &mut out).unwrap();
            assert_eq!(out, Some(Datum::bytes(b"new")));
            assert_eq!(out.as_ref().unwrap().as_bytes().unwrap().as_ptr(), place);
            // Somebody has it.
            let held = out.clone();
            put_value(&of(Some(&Datum::bytes(b"two")), views), 0, &mut out).unwrap();
            assert_eq!((held, &out), (Some(Datum::bytes(b"new")), &Some(Datum::bytes(b"two"))));
            // Of another length, and a null.
            put_value(&of(Some(&Datum::bytes(b"longer")), views), 0, &mut out).unwrap();
            assert_eq!(out, Some(Datum::bytes(b"longer")));
            put_value(&of(None, views), 0, &mut out).unwrap();
            assert_eq!(out, None);
        }
    }

    #[test]
    fn a_column_gives_back_the_values_it_was_made_of() {
        let all = [
            (Storage::Bool, Datum::Bool(true)),
            (Storage::Char, Datum::Char(200)),
            (Storage::Int2, Datum::Int2(-2)),
            (Storage::Int4, Datum::Int4(i32::MIN)),
            (Storage::Int8, Datum::Int8(i64::MAX)),
            (Storage::Oid, Datum::Oid(Oid(u32::MAX))),
            (Storage::Float4, Datum::Float4(1.5)),
            (Storage::Float8, Datum::Float8(-0.0)),
            (Storage::Bytes, Datum::bytes([0, 255])),
            (Storage::Name, Datum::text("a name")),
        ];
        for (storage, datum) in all {
            for views in [false, true] {
                let mut builder = ColumnBuilder::new(storage, views);
                builder.push(Some(&datum)).unwrap();
                builder.push(None).unwrap();
                let column = builder.finish();
                if !views {
                    assert_eq!(column.data_type(), &data_type(storage));
                }
                let first = value(&column, 0).unwrap();
                assert_eq!(format!("{first:?}"), format!("{:?}", Some(&datum)));
                assert!(value(&column, 1).unwrap().is_none());
            }
        }
        assert!(ColumnBuilder::new(Storage::Int4, false).push(Some(&Datum::Bool(true))).is_err());
    }
}
