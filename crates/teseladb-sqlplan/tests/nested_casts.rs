//! Casts and schema checks of nested columns (025 T043, T212), as the original adapts a file's columns to a table's:
//! lists of every layout, maps whose keys are structs, unions and dictionaries are checked field by field, and what
//! would lose values or names is refused with the field it concerns.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, DictionaryArray, Int32Array, Int64Array, ListArray, ListViewArray,
    RecordBatch, StringArray, UnionArray,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
use teseladb_columns::compute::CastOptions;
use teseladb_columns::datatypes::{
    DataType, Field, Fields, Int8Type, Schema, UnionFields, UnionMode,
};
use teseladb_sqlplan::common::nested_struct::{
    adapt_batch_to_schema, cast_column, requires_nested_struct_cast,
    validate_data_type_compatibility,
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
    assert_eq!(adapt_batch_to_schema(batch.clone(), &schema).expect("the same").num_columns(), 1);
    // An equal schema that is another copy is the same schema.
    let copy = Rc::new(Schema::new(vec![field("a", DataType::Int32, true)]));
    assert_eq!(adapt_batch_to_schema(batch, &copy).expect("an equal schema").num_columns(), 1);
}

fn ints(values: &[i32]) -> ArrayRef {
    Rc::new(Int32Array::from(values.to_vec()))
}

fn item(data_type: DataType) -> Rc<Field> {
    Rc::new(Field::new_list_field(data_type, true))
}

fn longs_of(array: &ArrayRef) -> Vec<Option<i64>> {
    array.as_any().downcast_ref::<Int64Array>().expect("longs").iter().collect()
}

#[test]
fn a_list_that_ends_before_its_values_is_cast_with_only_the_values_it_reaches() {
    let list: ArrayRef = Rc::new(ListArray::new(
        item(DataType::Int32),
        OffsetBuffer::new(ScalarBuffer::from(vec![0, 1, 2])),
        ints(&[1, 2, 3]),
        None,
    ));
    let cast = cast_column(&list, &DataType::List(item(DataType::Int64)), &CastOptions::default())
        .expect("a cast");
    let cast = cast.as_any().downcast_ref::<ListArray>().expect("a list");
    assert_eq!(cast.len(), 2);
    assert_eq!(longs_of(cast.values()), vec![Some(1), Some(2)]);
}

fn list_view(
    offsets: Vec<i32>,
    sizes: Vec<i32>,
    values: &[i32],
    nulls: Option<Vec<bool>>,
) -> ArrayRef {
    Rc::new(ListViewArray::new(
        item(DataType::Int32),
        ScalarBuffer::from(offsets),
        ScalarBuffer::from(sizes),
        ints(values),
        nulls.map(NullBuffer::from),
    ))
}

fn cast_view(view: &ArrayRef) -> ListViewArray {
    let cast =
        cast_column(view, &DataType::ListView(item(DataType::Int64)), &CastOptions::default())
            .expect("a cast");
    cast.as_any().downcast_ref::<ListViewArray>().expect("a list view").clone()
}

#[test]
fn list_views_keep_their_values_when_every_value_is_reached() {
    // Dense rows, with a null and an empty row between them.
    let dense = list_view(
        vec![0, 0, 2, 2],
        vec![2, 0, 0, 1],
        &[1, 2, 3],
        Some(vec![true, true, false, true]),
    );
    let cast = cast_view(&dense);
    assert_eq!(longs_of(cast.values()), vec![Some(1), Some(2), Some(3)]);
    assert_eq!(cast.value_offsets(), &[0, 0, 2, 2]);
    // Rows out of order whose ranges together cover every value.
    let reversed = list_view(vec![2, 0], vec![1, 2], &[1, 2, 3], None);
    let cast = cast_view(&reversed);
    assert_eq!(longs_of(cast.values()), vec![Some(1), Some(2), Some(3)]);
    assert_eq!(cast.value_offsets(), &[2, 0]);
}

#[test]
fn list_views_drop_the_values_no_valid_row_reaches() {
    let sparse =
        list_view(vec![0, 1, 3], vec![1, 1, 1], &[1, 2, 3, 4], Some(vec![true, false, true]));
    let cast = cast_view(&sparse);
    assert_eq!(longs_of(cast.values()), vec![Some(1), Some(4)]);
    assert_eq!(cast.value_offsets(), &[0, 0, 1]);
    assert_eq!(cast.value_sizes(), &[1, 0, 1]);
    assert!(cast.is_null(1));
}

#[test]
fn map_entries_of_another_shape_need_no_struct_cast() {
    let three = field(
        "entries",
        structure(vec![
            field("key", DataType::Utf8, false),
            field("value", DataType::Int32, true),
            field("extra", DataType::Int32, true),
        ]),
        false,
    );
    let flat = field("entries", DataType::Int32, false);
    let normal = map_of(DataType::Utf8, structure(vec![field("v", DataType::Int32, true)]));
    for entries in [three, flat] {
        let odd = DataType::Map(Rc::new(entries), false);
        assert!(!requires_nested_struct_cast(&odd, &normal), "{odd}");
        assert!(!requires_nested_struct_cast(&normal, &odd), "{odd}");
    }
    // Fixed-size lists of other sizes are cast as they are.
    let fixed = |size| {
        DataType::FixedSizeList(item(structure(vec![field("x", DataType::Int32, true)])), size)
    };
    assert!(!requires_nested_struct_cast(&fixed(2), &fixed(3)));
    assert!(requires_nested_struct_cast(&fixed(2), &fixed(2)));
}

#[test]
fn a_required_map_key_field_may_become_nullable() {
    let key =
        |nullable| map_of(structure(vec![field("a", DataType::Int32, nullable)]), DataType::Int32);
    assert_eq!(check(&key(false), &key(true)), Ok(()));
}
