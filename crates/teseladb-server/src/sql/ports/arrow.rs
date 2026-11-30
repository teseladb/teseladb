//! The rows of a reply as Arrow batches: the Arrow type of each column ([`arrow_type`]), the schema of the columns
//! and the batch of the BSON rows ([`arrow_batch`]).

use super::bi::{json, unscaled};
use super::*;

/// The Arrow type a port sends a column of type `ty` as: the type of the column for the scalar types of
/// `schema-catalog.md`, and relaxed Extended JSON as text for the nested ones and intervals, which reach the ports as
/// BSON documents.
#[must_use]
pub fn arrow_type(ty: &DataType) -> DataType {
    match ty {
        DataType::Boolean => DataType::Boolean,
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64 => DataType::Int64,
        DataType::Float32 | DataType::Float64 => DataType::Float64,
        DataType::Decimal128(p, s) => DataType::Decimal128(*p, *s),
        DataType::Decimal32(_, s) | DataType::Decimal64(_, s) | DataType::Decimal256(_, s) => {
            DataType::Decimal128(38, *s)
        }
        DataType::Timestamp(..) => {
            DataType::Timestamp(TimeUnit::Microsecond, Some(Rc::from("UTC")))
        }
        DataType::Date32 | DataType::Date64 => DataType::Date32,
        DataType::FixedSizeBinary(12) => DataType::FixedSizeBinary(12),
        DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView
        | DataType::FixedSizeBinary(_) => DataType::Binary,
        _ => DataType::Utf8,
    }
}

/// The Arrow schema a port sends the rows of `columns` with ([`arrow_type`]).
#[must_use]
pub fn columns_schema(columns: &[Column]) -> SchemaRef {
    let fields: Vec<Field> =
        columns.iter().map(|c| Field::new(&c.name, arrow_type(&c.data_type()), true)).collect();
    Rc::new(Schema::new(fields))
}

/// The rows of `columns` as one Arrow batch of [`columns_schema`].
///
/// # Errors
///
/// The error of the batch when a column does not make an array of its type.
pub fn arrow_batch(
    columns: &[Column],
    rows: &[Document],
) -> Result<RecordBatch, teseladb_columns::error::ArrowError> {
    let schema = columns_schema(columns);
    let mut arrays: Vec<ArrayRef> = Vec::with_capacity(columns.len());
    for (field, column) in schema.fields().iter().zip(columns) {
        let values: Vec<&Value> =
            rows.iter().map(|r| r.get(&column.name).unwrap_or(&Value::Null)).collect();
        arrays.push(column_array(field.data_type(), &values)?);
    }
    // A statement may give rows without columns: the batch keeps them by their count.
    let options = RecordBatchOptions::new().with_row_count(Some(rows.len()));
    RecordBatch::try_new_with_options(schema, arrays, &options)
}

fn present(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Undefined)
}

/// The values of a column as an array of `ty` (one of [`arrow_type`]'s).
fn column_array(
    ty: &DataType,
    values: &[&Value],
) -> Result<ArrayRef, teseladb_columns::error::ArrowError> {
    Ok(match ty {
        DataType::Boolean => Rc::new(BooleanArray::from(
            values
                .iter()
                .map(|v| match v {
                    Value::Boolean(b) => Some(*b),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
        DataType::Int64 => Rc::new(Int64Array::from(
            values
                .iter()
                .map(|v| match v {
                    Value::Int32(n) => Some(i64::from(*n)),
                    Value::Int64(n) => Some(*n),
                    Value::Double(x) => Some(*x as i64),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
        DataType::Float64 => Rc::new(Float64Array::from(
            values
                .iter()
                .map(|v| match v {
                    Value::Int32(n) => Some(f64::from(*n)),
                    Value::Int64(n) => Some(*n as f64),
                    Value::Double(x) => Some(*x),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
        DataType::Decimal128(p, s) => {
            let scale = u8::try_from(*s).unwrap_or(0);
            let digits: Vec<Option<i128>> = values
                .iter()
                .map(|v| match v {
                    Value::Decimal128(d) => unscaled(*d, scale),
                    _ => None,
                })
                .collect();
            Rc::new(Decimal128Array::from(digits).with_precision_and_scale(*p, *s)?)
        }
        DataType::Timestamp(..) => Rc::new(
            TimestampMicrosecondArray::from(
                values
                    .iter()
                    .map(|v| match v {
                        Value::DateTime(ms) => Some(ms.saturating_mul(1_000)),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )
            .with_timezone("UTC"),
        ),
        DataType::Date32 => Rc::new(Date32Array::from(
            values
                .iter()
                .map(|v| match v {
                    Value::DateTime(ms) => i32::try_from(ms.div_euclid(MS_PER_DAY)).ok(),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
        DataType::FixedSizeBinary(12) => {
            let ids = values.iter().map(|v| match v {
                Value::ObjectId(id) => Some(id.to_vec()),
                _ => None,
            });
            Rc::new(FixedSizeBinaryArray::try_from_sparse_iter_with_size(ids, 12)?)
        }
        DataType::Binary => Rc::new(BinaryArray::from_opt_vec(
            values
                .iter()
                .map(|v| match v {
                    Value::Binary { bytes, .. } => Some(bytes.as_slice()),
                    _ => None,
                })
                .collect(),
        )),
        _ => Rc::new(StringArray::from(
            values
                .iter()
                .map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    other if present(other) => Some(json(other)),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )),
    })
}
