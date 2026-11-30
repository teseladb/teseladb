//! Random arrays and batches of a given shape, for the tests of the adapters to the columns.
//!
//! Each array has the field's type; a nullable field gets nulls with the asked density, a boolean is true with
//! the asked density, and every list holds zero to four values.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BooleanArray, Int32Array, Int64Array, LargeListArray, ListArray, MapArray,
    RecordBatch, StringArray, StructArray,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::schema::{ArrowError, DataType, Field, SchemaRef};
use teseladb_sqltest::rand::StdRng;

use super::rand_gen::rng;

/// The most values a list of a random array holds.
const MAX_LIST_LEN: usize = 4;

/// A batch of `len` rows of `schema`, each column made by [`create_random_array`].
pub fn create_random_batch(
    schema: SchemaRef,
    len: usize,
    null_density: f32,
    true_density: f32,
) -> Result<RecordBatch, ArrowError> {
    let columns = schema
        .fields()
        .iter()
        .map(|field| create_random_array(field, len, null_density, true_density))
        .collect::<Result<Vec<_>, _>>()?;
    RecordBatch::try_new(schema, columns)
}

/// An array of `len` random values of the type of `field`.
pub fn create_random_array(
    field: &Field,
    len: usize,
    null_density: f32,
    true_density: f32,
) -> Result<ArrayRef, ArrowError> {
    random_array(&mut rng(), field, len, null_density, true_density)
}

fn nulls(r: &mut StdRng, field: &Field, len: usize, null_density: f32) -> Option<NullBuffer> {
    if !field.is_nullable() || null_density <= 0.0 {
        return None;
    }
    let valid: Vec<bool> = (0..len).map(|_| !r.random_bool(f64::from(null_density))).collect();
    Some(NullBuffer::from(valid))
}

fn lengths(r: &mut StdRng, len: usize) -> Vec<usize> {
    (0..len).map(|_| r.random_range(0..=MAX_LIST_LEN)).collect()
}

fn random_array(
    r: &mut StdRng,
    field: &Field,
    len: usize,
    null_density: f32,
    true_density: f32,
) -> Result<ArrayRef, ArrowError> {
    let nulls = nulls(r, field, len, null_density);
    let array: ArrayRef = match field.data_type() {
        DataType::Boolean => {
            let values: Vec<bool> =
                (0..len).map(|_| r.random_bool(f64::from(true_density))).collect();
            Rc::new(BooleanArray::new(values.into(), nulls))
        }
        DataType::Int32 => {
            let values: Vec<i32> = (0..len).map(|_| r.random()).collect();
            Rc::new(Int32Array::try_new(values.into(), nulls)?)
        }
        DataType::Int64 => {
            let values: Vec<i64> = (0..len).map(|_| r.random()).collect();
            Rc::new(Int64Array::try_new(values.into(), nulls)?)
        }
        DataType::Utf8 => {
            let values: Vec<String> = (0..len)
                .map(|_| {
                    let n = r.random_range(0..16usize);
                    (0..n).map(|_| char::from(r.alphanumeric())).collect()
                })
                .collect();
            let valid = |i: usize| nulls.as_ref().is_none_or(|n| n.is_valid(i));
            Rc::new(StringArray::from_iter(
                values.iter().enumerate().map(|(i, v)| valid(i).then_some(v.as_str())),
            ))
        }
        DataType::List(child) => {
            let lengths = lengths(r, len);
            let total = lengths.iter().sum();
            let values = random_array(r, child, total, null_density, true_density)?;
            Rc::new(ListArray::try_new(
                child.clone(),
                OffsetBuffer::from_lengths(lengths),
                values,
                nulls,
            )?)
        }
        DataType::LargeList(child) => {
            let lengths = lengths(r, len);
            let total = lengths.iter().sum();
            let values = random_array(r, child, total, null_density, true_density)?;
            Rc::new(LargeListArray::try_new(
                child.clone(),
                OffsetBuffer::from_lengths(lengths),
                values,
                nulls,
            )?)
        }
        DataType::Struct(fields) => {
            let children = fields
                .iter()
                .map(|child| random_array(r, child, len, null_density, true_density))
                .collect::<Result<Vec<_>, _>>()?;
            Rc::new(StructArray::try_new(fields.clone(), children, nulls)?)
        }
        DataType::Map(entries, ordered) => {
            let DataType::Struct(fields) = entries.data_type() else {
                return Err(ArrowError::InvalidArgumentError(
                    "map entries are not a struct".into(),
                ));
            };
            let lengths = lengths(r, len);
            let total = lengths.iter().sum();
            let children = fields
                .iter()
                .map(|child| random_array(r, child, total, null_density, true_density))
                .collect::<Result<Vec<_>, _>>()?;
            let entries_array = StructArray::try_new(fields.clone(), children, None)?;
            Rc::new(MapArray::try_new(
                entries.clone(),
                OffsetBuffer::from_lengths(lengths),
                entries_array,
                nulls,
                *ordered,
            )?)
        }
        other => {
            return Err(ArrowError::NotYetImplemented(format!("random arrays of {other}")));
        }
    };
    debug_assert_eq!(array.len(), len);
    Ok(array)
}
