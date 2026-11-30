//! The types of the BI protocol (025 FR-041, FR-069, `contracts/bi-wire.md`, "Tipos") as the tools read them: their
//! identifiers, their names in the protocol's catalogue and in `information_schema`, their size and category. The
//! port that speaks the protocol and the catalogue tables the tools query name them from here, so that what a
//! column is announced as and what the catalogue says of it are one table.

/// The version of the protocol's server the node announces, which the tools accept; TeselaDB's follows it. The port
/// announces it at the start of a session, and `version()` and `current_setting('server_version_num')` of the
/// catalogue give it, so that a tool that asks again reads the same.
pub const ANNOUNCED_SERVER_VERSION: &str = "16.0";

/// The identifiers of the types the node announces and reads.
pub mod oid {
    /// Unspecified: the node decides.
    pub const UNSPECIFIED: u32 = 0;
    /// `bool`.
    pub const BOOL: u32 = 16;
    /// `bytea`.
    pub const BYTEA: u32 = 17;
    /// `name`.
    pub const NAME: u32 = 19;
    /// `int8`.
    pub const INT8: u32 = 20;
    /// `int2`.
    pub const INT2: u32 = 21;
    /// `int4`.
    pub const INT4: u32 = 23;
    /// `text`.
    pub const TEXT: u32 = 25;
    /// `oid`.
    pub const OID: u32 = 26;
    /// `json`.
    pub const JSON: u32 = 114;
    /// `float4`.
    pub const FLOAT4: u32 = 700;
    /// `float8`.
    pub const FLOAT8: u32 = 701;
    /// `varchar`.
    pub const VARCHAR: u32 = 1043;
    /// `date`.
    pub const DATE: u32 = 1082;
    /// `timestamp`.
    pub const TIMESTAMP: u32 = 1114;
    /// `timestamptz`.
    pub const TIMESTAMPTZ: u32 = 1184;
    /// `bpchar`, the blank-padded `char(n)`: read as text in parameters.
    pub const BPCHAR: u32 = 1042;
    /// `uuid`: read in parameters as its text.
    pub const UUID: u32 = 2950;
    /// `time`, without a zone.
    pub const TIME: u32 = 1083;
    /// The array of `time`.
    pub const TIME_ARRAY: u32 = 1183;
    /// `interval`.
    pub const INTERVAL: u32 = 1186;
    /// The array of `interval`.
    pub const INTERVAL_ARRAY: u32 = 1187;
    /// `numeric`.
    pub const NUMERIC: u32 = 1700;
    /// `jsonb`.
    pub const JSONB: u32 = 3802;
    /// The array of `json`.
    pub const JSON_ARRAY: u32 = 199;
    /// The array of `bool`.
    pub const BOOL_ARRAY: u32 = 1000;
    /// The array of `bytea`.
    pub const BYTEA_ARRAY: u32 = 1001;
    /// The array of `name`.
    pub const NAME_ARRAY: u32 = 1003;
    /// The array of `int2`.
    pub const INT2_ARRAY: u32 = 1005;
    /// The array of `int4`.
    pub const INT4_ARRAY: u32 = 1007;
    /// The array of `text`.
    pub const TEXT_ARRAY: u32 = 1009;
    /// The array of `varchar`.
    pub const VARCHAR_ARRAY: u32 = 1015;
    /// The array of `int8`.
    pub const INT8_ARRAY: u32 = 1016;
    /// The array of `float4`.
    pub const FLOAT4_ARRAY: u32 = 1021;
    /// The array of `float8`.
    pub const FLOAT8_ARRAY: u32 = 1022;
    /// The array of `oid`.
    pub const OID_ARRAY: u32 = 1028;
    /// The array of `timestamp`.
    pub const TIMESTAMP_ARRAY: u32 = 1115;
    /// The array of `date`.
    pub const DATE_ARRAY: u32 = 1182;
    /// The array of `timestamptz`.
    pub const TIMESTAMPTZ_ARRAY: u32 = 1185;
    /// The array of `numeric`.
    pub const NUMERIC_ARRAY: u32 = 1231;
    /// The array of `jsonb`.
    pub const JSONB_ARRAY: u32 = 3807;
}

/// A type of the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlWireType {
    /// Its identifier.
    pub oid: u32,
    /// Its name in the catalogue (`typname`, `udt_name`).
    pub name: &'static str,
    /// Its name in `information_schema.columns.data_type`.
    pub sql_name: &'static str,
    /// Its size in bytes, -1 when it varies.
    pub len: i16,
    /// Its category (`typcategory`).
    pub category: &'static str,
    /// The identifier of its element for an array type, 0 otherwise.
    pub element: u32,
    /// The identifier of its array type, 0 for an array type.
    pub array: u32,
}

const fn base(
    oid: u32,
    name: &'static str,
    sql_name: &'static str,
    len: i16,
    category: &'static str,
    array: u32,
) -> SqlWireType {
    SqlWireType { oid, name, sql_name, len, category, element: 0, array }
}

const fn array_of(oid: u32, name: &'static str, element: u32) -> SqlWireType {
    SqlWireType { oid, name, sql_name: "ARRAY", len: -1, category: "A", element, array: 0 }
}

/// Every type the node announces or reads, each base type with its array type.
pub const SQL_WIRE_TYPES: [SqlWireType; 38] = [
    base(oid::BOOL, "bool", "boolean", 1, "B", oid::BOOL_ARRAY),
    base(oid::BYTEA, "bytea", "bytea", -1, "U", oid::BYTEA_ARRAY),
    base(oid::NAME, "name", "name", 64, "S", oid::NAME_ARRAY),
    base(oid::INT8, "int8", "bigint", 8, "N", oid::INT8_ARRAY),
    base(oid::INT2, "int2", "smallint", 2, "N", oid::INT2_ARRAY),
    base(oid::INT4, "int4", "integer", 4, "N", oid::INT4_ARRAY),
    base(oid::TEXT, "text", "text", -1, "S", oid::TEXT_ARRAY),
    base(oid::OID, "oid", "oid", 4, "N", oid::OID_ARRAY),
    base(oid::JSON, "json", "json", -1, "U", oid::JSON_ARRAY),
    base(oid::FLOAT4, "float4", "real", 4, "N", oid::FLOAT4_ARRAY),
    base(oid::FLOAT8, "float8", "double precision", 8, "N", oid::FLOAT8_ARRAY),
    base(oid::VARCHAR, "varchar", "character varying", -1, "S", oid::VARCHAR_ARRAY),
    base(oid::DATE, "date", "date", 4, "D", oid::DATE_ARRAY),
    base(oid::TIMESTAMP, "timestamp", "timestamp without time zone", 8, "D", oid::TIMESTAMP_ARRAY),
    base(
        oid::TIMESTAMPTZ,
        "timestamptz",
        "timestamp with time zone",
        8,
        "D",
        oid::TIMESTAMPTZ_ARRAY,
    ),
    base(oid::TIME, "time", "time without time zone", 8, "D", oid::TIME_ARRAY),
    base(oid::INTERVAL, "interval", "interval", 16, "T", oid::INTERVAL_ARRAY),
    base(oid::NUMERIC, "numeric", "numeric", -1, "N", oid::NUMERIC_ARRAY),
    base(oid::JSONB, "jsonb", "jsonb", -1, "U", oid::JSONB_ARRAY),
    array_of(oid::BOOL_ARRAY, "_bool", oid::BOOL),
    array_of(oid::BYTEA_ARRAY, "_bytea", oid::BYTEA),
    array_of(oid::NAME_ARRAY, "_name", oid::NAME),
    array_of(oid::INT8_ARRAY, "_int8", oid::INT8),
    array_of(oid::INT2_ARRAY, "_int2", oid::INT2),
    array_of(oid::INT4_ARRAY, "_int4", oid::INT4),
    array_of(oid::TEXT_ARRAY, "_text", oid::TEXT),
    array_of(oid::OID_ARRAY, "_oid", oid::OID),
    array_of(oid::JSON_ARRAY, "_json", oid::JSON),
    array_of(oid::FLOAT4_ARRAY, "_float4", oid::FLOAT4),
    array_of(oid::FLOAT8_ARRAY, "_float8", oid::FLOAT8),
    array_of(oid::VARCHAR_ARRAY, "_varchar", oid::VARCHAR),
    array_of(oid::DATE_ARRAY, "_date", oid::DATE),
    array_of(oid::TIMESTAMP_ARRAY, "_timestamp", oid::TIMESTAMP),
    array_of(oid::TIMESTAMPTZ_ARRAY, "_timestamptz", oid::TIMESTAMPTZ),
    array_of(oid::TIME_ARRAY, "_time", oid::TIME),
    array_of(oid::INTERVAL_ARRAY, "_interval", oid::INTERVAL),
    array_of(oid::NUMERIC_ARRAY, "_numeric", oid::NUMERIC),
    array_of(oid::JSONB_ARRAY, "_jsonb", oid::JSONB),
];

/// The type of identifier `oid`, if the node knows it.
pub fn sql_wire_type(oid: u32) -> Option<&'static SqlWireType> {
    SQL_WIRE_TYPES.iter().find(|t| t.oid == oid)
}
