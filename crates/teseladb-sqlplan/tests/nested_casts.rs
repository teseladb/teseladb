//! Casts and schema checks of nested columns (025 T043, T212), as the original adapts a file's columns to a table's:
//! lists of every layout, maps whose keys are structs, unions and dictionaries are checked field by field, and what
//! would lose values or names is refused with the field it concerns.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, DictionaryArray, Int32Array, RecordBatch, StringArray, UnionArray,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::compute::CastOptions;
use teseladb_columns::datatypes::{
    DataType, Field, Fields, Int8Type, Schema, UnionFields, UnionMode,
};
use teseladb_sqlplan::common::nested_struct::{
    adapt_batch_to_schema, cast_column, validate_data_type_compatibility,
};

fn field(name: &str, data_type: DataType, nullable: bool) -> Field {
    Field::new(name, data_type, nullable)
}

fn structure(fields: Vec<Field>) -> DataType {
    DataType::Struct(Fields::from(fields))
}

fn map_of(key: DataType, value: DataType) -> DataType {
    let entries = field(
        "entries",
        structure(vec![field("key", key, false), field("value", value, true)]),
        false,
    );
    DataType::Map(Rc::new(entries), false)
}

fn union_of(child: DataType) -> DataType {
    DataType::Union(
        UnionFields::try_new(vec![0], vec![field("a", child, true)]).expect("union fields"),
        UnionMode::Sparse,
    )
}

fn check(source: &DataType, target: &DataType) -> Result<(), String> {
    validate_data_type_compatibility("f", source, target).map_err(|e| e.to_string())
}

#[test]
fn lists_of_every_layout_are_checked_by_their_items() {
    let item = |t: DataType| Rc::new(Field::new_list_field(t, true));
    for (source, target) in [
        (DataType::LargeList(item(DataType::Int32)), DataType::LargeList(item(DataType::Int64))),
        (DataType::ListView(item(DataType::Int32)), DataType::ListView(item(DataType::Int64))),
        (
            DataType::LargeListView(item(DataType::Int32)),
            DataType::LargeListView(item(DataType::Int64)),
        ),
    ] {
        assert_eq!(check(&source, &target), Ok(()), "{source}");
    }
    // A null field fits only a nullable one.
    let null_item = structure(vec![field("x", DataType::Null, true)]);
    let required = structure(vec![field("x", DataType::Int32, false)]);
    let refused = check(&null_item, &required).expect_err("a null into a required field");
    assert!(refused.contains("NULL struct field 'x'"), "{refused}");
}

#[test]
fn map_keys_that_are_structs_keep_their_fields_and_nullability() {
    let key = |fields: Vec<Field>| map_of(structure(fields), DataType::Int32);
    let source = key(vec![field("a", DataType::Int32, true)]);
    let required = key(vec![field("a", DataType::Int32, false)]);
    let refused = check(&source, &required).expect_err("nullable into required");
    assert!(refused.contains("nullable Map key field 'a'"), "{refused}");
    let added = key(vec![field("a", DataType::Int32, true), field("b", DataType::Int32, false)]);
    let refused = check(&source, &added).expect_err("a required field added");
    assert!(refused.contains("Cannot add non-nullable field 'b'"), "{refused}");
    let widened = key(vec![field("a", DataType::Int32, true), field("b", DataType::Int32, true)]);
    assert_eq!(check(&source, &widened), Ok(()));
}

#[test]
fn malformed_maps_dictionaries_and_unions_are_refused_by_field() {
    // A map whose values cannot become the target's values.
    let source = map_of(DataType::Utf8, DataType::Binary);
    let target = map_of(DataType::Utf8, structure(vec![field("v", DataType::Int32, true)]));
    assert!(check(&source, &target).is_err());
    // A dictionary whose keys cannot be cast.
    let dict = |key: DataType| DataType::Dictionary(Box::new(key), Box::new(DataType::Utf8));
    let struct_key = structure(vec![field("k", DataType::Int8, true)]);
    let refused = check(&dict(DataType::Int8), &dict(struct_key)).expect_err("keys");
    assert!(refused.contains("dictionary key type"), "{refused}");
    // Unions of other children.
    let other_id = DataType::Union(
        UnionFields::try_new(vec![3], vec![field("a", DataType::Int32, true)]).expect("fields"),
        UnionMode::Sparse,
    );
    let from = union_of(DataType::Int32);
    let a = Rc::new(Int32Array::from(vec![1, 2])) as ArrayRef;
    let union_array: ArrayRef = Rc::new(
        UnionArray::try_new(
            UnionFields::try_new(vec![0], vec![field("a", DataType::Int32, true)]).expect("fields"),
            ScalarBuffer::from(vec![0_i8, 0]),
            None,
            vec![a],
        )
        .expect("a union"),
    );
    let options = CastOptions::default();
    assert!(cast_column(&union_array, &other_id, &options).is_err(), "a type id it has not");
    let narrower = union_of(DataType::Int8);
    assert!(cast_column(&union_array, &narrower, &options).is_err(), "a child it does not contain");
    assert_eq!(from, union_array.data_type().clone());
}

#[test]
fn a_dictionary_column_takes_the_key_type_of_its_target() {
    let values = StringArray::from(vec!["a", "b"]);
    let keys = teseladb_columns::array::Int8Array::from(vec![0, 1, 0]);
    let dict: ArrayRef =
        Rc::new(DictionaryArray::<Int8Type>::try_new(keys, Rc::new(values)).expect("a dictionary"));
    let target = DataType::Dictionary(Box::new(DataType::Int16), Box::new(DataType::Utf8));
    let cast = cast_column(&dict, &target, &CastOptions::default()).expect("a cast");
    assert_eq!(cast.data_type(), &target);
    assert_eq!(cast.len(), 3);
}

#[test]
fn a_batch_of_another_width_is_not_adapted() {
    let schema = Rc::new(Schema::new(vec![field("a", DataType::Int32, true)]));
    let batch = RecordBatch::try_new(
        Rc::clone(&schema),
        vec![Rc::new(Int32Array::from(vec![1])) as ArrayRef],
    )
    .expect("a batch");
    let wider = Rc::new(Schema::new(vec![
        field("a", DataType::Int32, true),
        field("b", DataType::Int32, true),
    ]));
    assert!(adapt_batch_to_schema(batch.clone(), &wider).is_err());
    assert_eq!(adapt_batch_to_schema(batch, &schema).expect("the same").num_columns(), 1);
}
