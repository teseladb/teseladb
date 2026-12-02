//! Types of columns (025 T043, T212): which nested types hold others, which are equal as types, and the memory a
//! nested type takes.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Fields, UnionFields, UnionMode};

fn item(nullable: bool) -> Rc<Field> {
    Rc::new(Field::new_list_field(DataType::Int32, nullable))
}

fn runs(nullable: bool) -> DataType {
    DataType::RunEndEncoded(
        Rc::new(Field::new("run_ends", DataType::Int32, false)),
        Rc::new(Field::new("values", DataType::Int64, nullable)),
    )
}

fn union(mode: UnionMode, fields: usize) -> DataType {
    let ids: Vec<i8> = (0..fields).map(|i| i8::try_from(i).expect("few fields")).collect();
    let fields: Vec<Field> =
        (0..fields).map(|i| Field::new(format!("f{i}"), DataType::Int32, true)).collect();
    DataType::Union(UnionFields::try_new(ids, fields).expect("union fields"), mode)
}

fn map(sorted: bool) -> DataType {
    let entries = Fields::from(vec![
        Field::new("key", DataType::Utf8, false),
        Field::new("value", DataType::Int32, true),
    ]);
    DataType::Map(Rc::new(Field::new("entries", DataType::Struct(entries), false)), sorted)
}

#[test]
fn a_nested_type_holds_another_whose_items_it_holds() {
    for (wide, narrow) in [
        (DataType::List(item(true)), DataType::List(item(false))),
        (DataType::LargeList(item(true)), DataType::LargeList(item(false))),
        (DataType::ListView(item(true)), DataType::ListView(item(false))),
        (DataType::LargeListView(item(true)), DataType::LargeListView(item(false))),
        (DataType::FixedSizeList(item(true), 2), DataType::FixedSizeList(item(false), 2)),
    ] {
        assert!(wide.contains(&narrow), "{wide}");
        assert!(!narrow.contains(&wide), "{narrow}");
    }
    let fixed = DataType::FixedSizeList(item(true), 2);
    assert!(!fixed.contains(&DataType::FixedSizeList(item(true), 3)));
    assert!(map(false).contains(&map(false)));
    assert!(!map(false).contains(&map(true)));
    let dictionary = |k: DataType| DataType::Dictionary(Box::new(k), Box::new(DataType::Utf8));
    assert!(dictionary(DataType::Int8).contains(&dictionary(DataType::Int8)));
    assert!(!dictionary(DataType::Int8).contains(&dictionary(DataType::Int16)));
}

#[test]
fn types_are_equal_only_with_runs_of_the_same_nulls_and_unions_of_the_same_mode_and_fields() {
    assert!(runs(true).equals_datatype(&runs(true)));
    assert!(!runs(true).equals_datatype(&runs(false)));
    assert!(union(UnionMode::Sparse, 2).equals_datatype(&union(UnionMode::Sparse, 2)));
    assert!(!union(UnionMode::Sparse, 2).equals_datatype(&union(UnionMode::Dense, 2)));
    assert!(!union(UnionMode::Sparse, 2).equals_datatype(&union(UnionMode::Sparse, 3)));
}

/// A map type of keys `key`, values nullable as told, keys with `metadata`, sorted as told.
fn map_of(key: DataType, nullable: bool, metadata: bool, sorted: bool) -> DataType {
    let mut key = Field::new("key", key, false);
    if metadata {
        key = key.with_metadata([("k".to_string(), "v".to_string())]);
    }
    let entries = Fields::from(vec![key, Field::new("value", DataType::Int32, nullable)]);
    DataType::Map(Rc::new(Field::new("entries", DataType::Struct(entries), false)), sorted)
}

#[test]
fn data_of_maps_and_unions_is_equal_only_with_the_same_entries_and_mode() {
    use teseladb_columns::data::ArrayData;
    let empty = |data_type: &DataType| ArrayData::new_null(data_type, 0);
    let plain = map_of(DataType::Utf8, true, false, false);
    assert_eq!(empty(&plain), empty(&plain));
    for other in [
        map_of(DataType::LargeUtf8, true, false, false),
        map_of(DataType::Utf8, false, false, false),
        map_of(DataType::Utf8, true, true, false),
        map_of(DataType::Utf8, true, false, true),
    ] {
        assert_ne!(empty(&plain), empty(&other), "{other}");
    }
    assert_ne!(empty(&union(UnionMode::Sparse, 2)), empty(&union(UnionMode::Dense, 2)));
}

#[test]
fn a_decimal_precision_past_the_widest_of_its_width_is_refused() {
    use teseladb_columns::buffer::i256;
    use teseladb_columns::data::decimal::*;
    let error = validate_decimal32_precision(1, 10, 0).expect_err("past 9");
    assert!(error.to_string().contains("Max precision of a Decimal32 is 9"), "{error}");
    assert!(validate_decimal64_precision(1, 19, 0).is_err());
    assert!(validate_decimal_precision(1, 39, 0).is_err());
    assert!(validate_decimal256_precision(i256::from_i128(1), 77, 0).is_err());
    assert!(!is_validate_decimal32_precision(1, 10));
    assert!(!is_validate_decimal64_precision(1, 19));
    assert!(!is_validate_decimal_precision(1, 39));
    assert!(!is_validate_decimal256_precision(i256::from_i128(1), 77));
    assert!(is_validate_decimal32_precision(99, 2));
}

#[test]
fn a_nested_type_weighs_more_than_its_own_shape() {
    let shape = std::mem::size_of::<DataType>();
    for nested in [
        DataType::ListView(item(true)),
        DataType::FixedSizeList(item(true), 2),
        DataType::LargeList(item(true)),
        DataType::LargeListView(item(true)),
        DataType::Struct(Fields::from(vec![Field::new("a", DataType::Int32, true)])),
        union(UnionMode::Dense, 2),
        runs(true),
    ] {
        assert!(nested.size() > shape, "{nested}");
    }
}
