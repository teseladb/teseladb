//! The types of the BI protocol a column type is announced as (contracts/bi-wire.md, "Tipos"): their identifier,
//! their name in the protocol's catalogue and their name in `information_schema`.

use teseladb_columns::datatypes::DataType;

/// A type of the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgType {
    /// Its identifier.
    pub oid: i64,
    /// Its name in the catalogue (`typname`, `udt_name`).
    pub name: &'static str,
    /// Its name in `information_schema.columns.data_type`.
    pub sql_name: &'static str,
    /// Its length in bytes, -1 for a variable one.
    pub len: i64,
    /// Its category (`typcategory`).
    pub category: &'static str,
    /// The identifier of its element for an array type, 0 otherwise.
    pub element: i64,
    /// The identifier of its array type.
    pub array: i64,
}

const fn t(
    oid: i64,
    name: &'static str,
    sql_name: &'static str,
    len: i64,
    category: &'static str,
    element: i64,
    array: i64,
) -> PgType {
    PgType { oid, name, sql_name, len, category, element, array }
}

/// Every type the node announces, with their array types.
pub const TYPES: [PgType; 18] = [
    t(16, "bool", "boolean", 1, "B", 0, 1000),
    t(17, "bytea", "bytea", -1, "U", 0, 1001),
    t(19, "name", "name", 64, "S", 0, 1003),
    t(20, "int8", "bigint", 8, "N", 0, 1016),
    t(23, "int4", "integer", 4, "N", 0, 1007),
    t(25, "text", "text", -1, "S", 0, 1009),
    t(26, "oid", "oid", 4, "N", 0, 1028),
    t(701, "float8", "double precision", 8, "N", 0, 1022),
    t(1082, "date", "date", 4, "D", 0, 1182),
    t(1184, "timestamptz", "timestamp with time zone", 8, "D", 0, 1185),
    t(1700, "numeric", "numeric", -1, "N", 0, 1231),
    t(3802, "jsonb", "jsonb", -1, "U", 0, 3807),
    t(1000, "_bool", "ARRAY", -1, "A", 16, 0),
    t(1009, "_text", "ARRAY", -1, "A", 25, 0),
    t(1016, "_int8", "ARRAY", -1, "A", 20, 0),
    t(1022, "_float8", "ARRAY", -1, "A", 701, 0),
    t(1231, "_numeric", "ARRAY", -1, "A", 1700, 0),
    t(3807, "_jsonb", "ARRAY", -1, "A", 3802, 0),
];

/// The type of identifier `oid`.
pub fn by_oid(oid: i64) -> Option<&'static PgType> {
    TYPES.iter().find(|t| t.oid == oid)
}

/// The type a column of `data_type` is announced as.
pub fn of(data_type: &DataType) -> &'static PgType {
    let oid = match data_type {
        DataType::Boolean => 16,
        DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => 20,
        DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64 => 20,
        DataType::Float32 | DataType::Float64 => 701,
        DataType::Decimal128(_, _) | DataType::Decimal256(_, _) => 1700,
        DataType::Timestamp(_, _) => 1184,
        DataType::Date32 | DataType::Date64 => 1082,
        DataType::Binary | DataType::LargeBinary => 17,
        DataType::FixedSizeBinary(12) => 25,
        DataType::FixedSizeBinary(_) => 17,
        DataType::Struct(_) => 3802,
        DataType::List(element) => match element.data_type() {
            DataType::Struct(_) => 3802,
            other => of(other).array,
        },
        _ => 25,
    };
    by_oid(oid).unwrap_or(&TYPES[5])
}
