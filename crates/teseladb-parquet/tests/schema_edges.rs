//! Columns described for the format (025 T043, T212), as the original converts them: lists and maps with names of
//! their own keep them unless the types are coerced to the format's names, and unions and maps whose entries are
//! not a struct are refused.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Fields, Schema, UnionFields, UnionMode};
use teseladb_parquet::format::arrow::ArrowSchemaConverter;

fn schema_of(data_type: DataType) -> Schema {
    Schema::new(vec![Field::new("c", data_type, true)])
}

fn converted(data_type: DataType, coerce: bool) -> Result<String, String> {
    ArrowSchemaConverter::new()
        .with_coerce_types(coerce)
        .convert(&schema_of(data_type))
        .map(|descriptor| format!("{:?}", descriptor.root_schema()))
        .map_err(|error| error.to_string())
}

fn map_of(key: &str, value: &str) -> DataType {
    DataType::Map(
        Rc::new(Field::new(
            "entries",
            DataType::Struct(Fields::from(vec![
                Field::new(key, DataType::Utf8, false),
                Field::new(value, DataType::Int32, true),
            ])),
            false,
        )),
        false,
    )
}

#[test]
fn lists_and_maps_keep_their_names_unless_the_types_are_coerced() {
    let list = DataType::List(Rc::new(Field::new("item", DataType::Int32, true)));
    let kept = converted(list.clone(), false).expect("a list");
    assert!(kept.contains("\"item\""), "{kept}");
    let coerced = converted(list, true).expect("a list");
    assert!(coerced.contains("\"element\""), "{coerced}");
    let kept = converted(map_of("k", "v"), false).expect("a map");
    assert!(kept.contains("\"k\"") && kept.contains("\"v\""), "{kept}");
    let coerced = converted(map_of("k", "v"), true).expect("a map");
    assert!(coerced.contains("\"key\"") && coerced.contains("\"value\""), "{coerced}");
    // Names that already are the format's stay as they are.
    let named = converted(map_of("key", "value"), true).expect("a map");
    assert!(named.contains("\"key\""), "{named}");
}

#[test]
fn unions_and_maps_of_entries_that_are_not_a_struct_are_refused() {
    let union = DataType::Union(
        UnionFields::try_new(vec![0], vec![Field::new("a", DataType::Int32, true)])
            .expect("fields"),
        UnionMode::Sparse,
    );
    let error = converted(union, false).expect_err("a union");
    assert!(error.contains("union"), "{error}");
    let flat = DataType::Map(Rc::new(Field::new("entries", DataType::Int32, false)), false);
    let error = converted(flat, false).expect_err("entries that are not a struct");
    assert!(error.contains("struct"), "{error}");
}
