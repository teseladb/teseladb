//! The types of the BI protocol a column type is announced as (contracts/bi-wire.md, "Tipos"). The table of the
//! types lives in `teseladb_names::sql_wire_types`, shared with the port that speaks the protocol; here is what a
//! column type of the node is announced as.

use teseladb_columns::datatypes::DataType;
pub use teseladb_names::sql_wire_types::{SQL_WIRE_TYPES as TYPES, SqlWireType as PgType};
use teseladb_names::sql_wire_types::{oid, sql_wire_type};

use crate::types::vector_dimensions;

/// The type of identifier `oid`.
pub fn by_oid(oid: i64) -> Option<&'static PgType> {
    u32::try_from(oid).ok().and_then(sql_wire_type)
}

/// The identifier a column of `data_type` is announced as: the same rule as the port's (a list of structs or of
/// lists is one `jsonb`, an ObjectId is text, a vector is text, its value `[v1,v2,…]`, 026 FR-059).
fn oid_of(data_type: &DataType) -> u32 {
    if vector_dimensions(data_type).is_some() {
        return oid::TEXT;
    }
    match data_type {
        DataType::Boolean => oid::BOOL,
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => oid::INT8,
        DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64 => oid::INT8,
        DataType::Float32 | DataType::Float64 => oid::FLOAT8,
        DataType::Decimal128(_, _) | DataType::Decimal256(_, _) => oid::NUMERIC,
        DataType::Timestamp(_, _) => oid::TIMESTAMPTZ,
        DataType::Date32 | DataType::Date64 => oid::DATE,
        DataType::Time32(_) | DataType::Time64(_) => oid::TIME,
        DataType::Interval(_) | DataType::Duration(_) => oid::INTERVAL,
        DataType::Binary | DataType::LargeBinary => oid::BYTEA,
        DataType::FixedSizeBinary(12) => oid::TEXT,
        DataType::FixedSizeBinary(_) => oid::BYTEA,
        DataType::Struct(_) => oid::JSONB,
        DataType::List(element) => match element.data_type() {
            DataType::Struct(_) | DataType::List(_) => oid::JSONB,
            other => sql_wire_type(oid_of(other)).map_or(oid::TEXT_ARRAY, |t| t.array),
        },
        _ => oid::TEXT,
    }
}

/// The type a column of `data_type` is announced as.
pub fn of(data_type: &DataType) -> &'static PgType {
    sql_wire_type(oid_of(data_type)).unwrap_or(&TYPES[6])
}
