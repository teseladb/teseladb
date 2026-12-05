//! The column type of each type of a document (025 FR-020, contracts/schema-catalog.md).
//!
//! The numbers of 32 and 64 bits are `Int64`, a double `Float64`, a decimal `Utf8` (or `Decimal128` when the schema
//! declares its scale), a date a timestamp in milliseconds in UTC, an ObjectId its twelve bytes, binary data
//! `Binary`. A subdocument is a `Struct` and an array a `List`, whose fields and elements follow the same table. The
//! other types have no column: they are read through `_doc`.
//!
//! A field of BSON vectors (binary subtype 9) or of arrays of numbers of one length is `VECTOR(n)`, a fixed-size list
//! of Float32, when its vector index or `sqlSetSchema` gives `n` (026 FR-050); the three encodings of a BSON vector
//! read as Float32 ([`read_vector`]).

use teseladb_bson::RawValue;
use teseladb_bson::types as bson;
use teseladb_columns::datatypes::{DataType, TimeUnit};
pub use teseladb_sqlfn::scalar::vector::{
    VECTOR_TYPE_NAME, variable_vector_type, vector_dimensions, vector_type,
};

/// The binary subtype of a BSON vector.
pub const VECTOR_SUBTYPE: u8 = 9;
/// The first byte of a BSON vector of float32 components.
pub const VECTOR_FLOAT32: u8 = 0x27;
/// The first byte of a BSON vector of int8 components.
pub const VECTOR_INT8: u8 = 0x03;
/// The first byte of a BSON vector of single bits, eight in a byte from its highest bit.
pub const VECTOR_PACKED_BIT: u8 = 0x10;

/// The encoding, the component bytes and the number of components of a BSON vector. `None` for bytes that are not a
/// vector.
fn bson_vector(bytes: &[u8]) -> Option<(u8, &[u8], usize)> {
    let [dtype, padding, rest @ ..] = bytes else { return None };
    let components = match (*dtype, *padding) {
        (VECTOR_FLOAT32, 0) if rest.len() % 4 == 0 => rest.len() / 4,
        (VECTOR_INT8, 0) => rest.len(),
        (VECTOR_PACKED_BIT, padding) if padding < 8 && (padding == 0 || !rest.is_empty()) => {
            rest.len() * 8 - usize::from(padding)
        }
        _ => return None,
    };
    Some((*dtype, rest, components))
}

/// The number of components of a value that is a vector: a BSON vector or an array of numbers. `None` for any other
/// value.
pub fn vector_len(value: &RawValue<'_>) -> Option<usize> {
    match value {
        RawValue::Binary { subtype: VECTOR_SUBTYPE, bytes } => {
            bson_vector(bytes).map(|(_, _, n)| n)
        }
        RawValue::Array(array) => {
            let mut n = 0;
            for element in array.iter() {
                number_of(&element)?;
                n += 1;
            }
            Some(n)
        }
        _ => None,
    }
}

/// A number of an array as a component of a vector.
fn number_of(value: &RawValue<'_>) -> Option<f32> {
    match value {
        RawValue::Double(v) => Some(*v as f32),
        RawValue::Int32(v) => Some(*v as f32),
        RawValue::Int64(v) => Some(*v as f32),
        _ => None,
    }
}

/// Writes the components of `value` into `out`, as Float32, when it is a vector of exactly `out.len()` components: a
/// BSON vector of float32, int8 or bits (each 0 or 1), or an array of numbers. False, with `out` left in any state,
/// for a value of another length or of another type, whose row is NULL.
pub fn read_vector(value: &RawValue<'_>, out: &mut [f32]) -> bool {
    match value {
        RawValue::Binary { subtype: VECTOR_SUBTYPE, bytes } => {
            let Some((dtype, rest, n)) = bson_vector(bytes) else { return false };
            if n != out.len() {
                return false;
            }
            match dtype {
                VECTOR_FLOAT32 => {
                    let (chunks, _) = rest.as_chunks::<4>();
                    out.iter_mut().zip(chunks).for_each(|(o, c)| *o = f32::from_le_bytes(*c));
                }
                VECTOR_INT8 => {
                    out.iter_mut().zip(rest).for_each(|(o, b)| *o = f32::from(*b as i8));
                }
                _ => {
                    for (i, o) in out.iter_mut().enumerate() {
                        *o = f32::from((rest[i / 8] >> (7 - i % 8)) & 1);
                    }
                }
            }
            true
        }
        RawValue::Array(array) => {
            let mut elements = array.iter();
            for o in out.iter_mut() {
                match elements.next().as_ref().and_then(number_of) {
                    Some(v) => *o = v,
                    None => return false,
                }
            }
            elements.next().is_none()
        }
        _ => false,
    }
}

/// The zone of the timestamps a date becomes.
pub const DATE_ZONE: &str = "UTC";

/// The precision of a `Decimal128` whose schema declares its scale.
pub const DECIMAL_PRECISION: u8 = 38;

/// The column type of the BSON type `code` for a value that is neither a subdocument nor an array, or `None` when
/// the type has no column.
pub fn column_type(code: u8) -> Option<DataType> {
    match code {
        bson::INT32 | bson::INT64 => Some(DataType::Int64),
        bson::DOUBLE => Some(DataType::Float64),
        bson::STRING | bson::DECIMAL128 => Some(DataType::Utf8),
        bson::BOOLEAN => Some(DataType::Boolean),
        bson::DATE_TIME => Some(DataType::Timestamp(TimeUnit::Millisecond, Some(DATE_ZONE.into()))),
        bson::OBJECT_ID => Some(DataType::FixedSizeBinary(12)),
        bson::BINARY => Some(DataType::Binary),
        _ => None,
    }
}

/// Whether a column type holds numbers, which a sample of several number types widens to `Float64`.
pub(crate) fn is_number(data_type: &DataType) -> bool {
    matches!(data_type, DataType::Int64 | DataType::Float64)
}

/// The type of a `bsonType` name of a `$jsonSchema`, for a property that is neither an object nor an array.
pub(crate) fn json_schema_type(name: &str, scale: Option<i8>) -> Option<DataType> {
    let code = match name {
        "int" => bson::INT32,
        "long" => bson::INT64,
        "double" | "number" => bson::DOUBLE,
        "string" => bson::STRING,
        "bool" => bson::BOOLEAN,
        "date" => bson::DATE_TIME,
        "objectId" => bson::OBJECT_ID,
        "binData" => bson::BINARY,
        "decimal" => {
            return Some(match scale {
                Some(scale) => DataType::Decimal128(DECIMAL_PRECISION, scale),
                None => DataType::Utf8,
            });
        }
        _ => return None,
    };
    column_type(code)
}

/// The `bsonType` names a schema may hold that have no column: allowed, and read through `_doc`.
pub(crate) fn has_no_column(name: &str) -> bool {
    matches!(
        name,
        "timestamp"
            | "regex"
            | "javascript"
            | "minKey"
            | "maxKey"
            | "javascriptWithScope"
            | "symbol"
            | "dbPointer"
            | "null"
            | "undefined"
    )
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::{Document, RawDoc, Value};

    use super::*;

    /// The value `value` as the scan reads it, from the bytes of a document that holds it.
    fn read(value: Value, dimensions: usize) -> Option<Vec<f32>> {
        let bytes = Document::new().with("v", value).to_bytes().expect("a document");
        let doc = RawDoc::from_bytes(&bytes).expect("BSON");
        let raw = doc.field_at("v").map(|(_, v)| v).expect("the field");
        let mut out = vec![f32::NAN; dimensions];
        read_vector(&raw, &mut out).then_some(out)
    }

    fn binary(bytes: Vec<u8>) -> Value {
        Value::Binary { subtype: VECTOR_SUBTYPE, bytes }
    }

    #[test]
    fn the_three_encodings_of_a_bson_vector_read_as_float32() {
        let mut float32 = vec![VECTOR_FLOAT32, 0];
        [1.5_f32, -2.0, 0.25].iter().for_each(|c| float32.extend_from_slice(&c.to_le_bytes()));
        assert_eq!(read(binary(float32), 3), Some(vec![1.5, -2.0, 0.25]));
        assert_eq!(
            read(binary(vec![VECTOR_INT8, 0, 1, 0xff, 127]), 3),
            Some(vec![1.0, -1.0, 127.0])
        );
        // Bits from the highest of each byte; the padding drops the lowest bits of the last byte.
        let bits = binary(vec![VECTOR_PACKED_BIT, 3, 0b1010_0001, 0b0110_0000]);
        assert_eq!(
            read(bits, 13),
            Some(vec![1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 0.0])
        );
    }

    #[test]
    fn an_array_of_numbers_reads_as_float32() {
        let array = Value::Array(vec![Value::Int32(1), Value::Int64(-2), Value::Double(0.5)]);
        assert_eq!(read(array, 3), Some(vec![1.0, -2.0, 0.5]));
    }

    #[test]
    fn a_value_of_another_length_or_another_type_is_no_vector() {
        let numbers = Value::Array(vec![Value::Int32(1), Value::Int32(2)]);
        assert_eq!(read(numbers, 3), None);
        let mut float32 = vec![VECTOR_FLOAT32, 0];
        float32.extend_from_slice(&1.0_f32.to_le_bytes());
        assert_eq!(read(binary(float32), 2), None);
        for other in [
            Value::String("[1, 2]".into()),
            Value::Array(vec![Value::Int32(1), Value::String("2".into())]),
            Value::Binary { subtype: 0, bytes: vec![VECTOR_INT8, 0, 1, 2] },
            // A float32 vector cut inside a component, a padding on bytes, a padding past seven bits.
            binary(vec![VECTOR_FLOAT32, 0, 0, 0, 0x80, 0x3f, 0]),
            binary(vec![VECTOR_INT8, 1, 1, 2]),
            binary(vec![VECTOR_PACKED_BIT, 8, 0xff]),
            binary(vec![0x99, 0, 1, 2]),
            binary(vec![]),
            Value::Int32(2),
        ] {
            assert_eq!(read(other.clone(), 2), None, "{other:?}");
        }
    }
}
