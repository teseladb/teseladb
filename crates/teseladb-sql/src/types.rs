//! The column type of each type of a document (025 FR-020, contracts/schema-catalog.md).
//!
//! The numbers of 32 and 64 bits are `Int64`, a double `Float64`, a decimal `Utf8` (or `Decimal128` when the schema
//! declares its scale), a date a timestamp in milliseconds in UTC, an ObjectId its twelve bytes, binary data
//! `Binary`. A subdocument is a `Struct` and an array a `List`, whose fields and elements follow the same table. The
//! other types have no column: they are read through `_doc`.

use teseladb_bson::types as bson;
use teseladb_columns::datatypes::{DataType, TimeUnit};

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
