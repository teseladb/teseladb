//! The table of the BI protocol's types (025 FR-041, FR-069): one row per identifier, and each base type and its
//! array type name each other.

use std::collections::HashSet;

use teseladb_names::sql_wire_types::{SQL_WIRE_TYPES, oid, sql_wire_type};

#[test]
fn every_type_has_one_row_and_is_found_by_its_identifier() {
    let mut seen = HashSet::new();
    for t in &SQL_WIRE_TYPES {
        assert!(seen.insert(t.oid), "{} twice", t.oid);
        assert_eq!(sql_wire_type(t.oid), Some(t));
    }
    assert_eq!(sql_wire_type(oid::UNSPECIFIED), None);
    assert_eq!(sql_wire_type(4242), None);
}

#[test]
fn a_base_type_and_its_array_type_name_each_other() {
    for t in SQL_WIRE_TYPES.iter().filter(|t| t.element == 0) {
        let array = sql_wire_type(t.array).unwrap_or_else(|| panic!("no array type of {}", t.name));
        assert_eq!(array.element, t.oid);
        assert_eq!(array.name, format!("_{}", t.name));
        assert_eq!((array.category, array.len, array.array, array.sql_name), ("A", -1, 0, "ARRAY"));
    }
    for t in SQL_WIRE_TYPES.iter().filter(|t| t.element != 0) {
        assert_eq!(sql_wire_type(t.element).map(|e| e.array), Some(t.oid), "{}", t.name);
    }
}

#[test]
fn the_types_a_column_is_announced_as_carry_the_protocols_names() {
    let named = |o| sql_wire_type(o).map(|t| (t.name, t.sql_name, t.len));
    assert_eq!(named(oid::BOOL), Some(("bool", "boolean", 1)));
    assert_eq!(named(oid::INT8), Some(("int8", "bigint", 8)));
    assert_eq!(named(oid::FLOAT8), Some(("float8", "double precision", 8)));
    assert_eq!(named(oid::NUMERIC), Some(("numeric", "numeric", -1)));
    assert_eq!(named(oid::TEXT), Some(("text", "text", -1)));
    assert_eq!(named(oid::TIMESTAMPTZ), Some(("timestamptz", "timestamp with time zone", 8)));
    assert_eq!(named(oid::DATE), Some(("date", "date", 4)));
    assert_eq!(named(oid::BYTEA), Some(("bytea", "bytea", -1)));
    assert_eq!(named(oid::JSONB), Some(("jsonb", "jsonb", -1)));
    assert_eq!(named(oid::DATE_ARRAY), Some(("_date", "ARRAY", -1)));
}
