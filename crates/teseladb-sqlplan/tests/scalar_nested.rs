//! The nested scalar values (025 T043, T212): lists of every layout, structs, maps, unions, run-end encoded and
//! dictionary values hold what the flat ones hold in the original — an array made of one gives it back at every
//! row, compares equal to it, and a column built of several gives each back.

use std::rc::Rc;

use teseladb_columns::array::builder::{Int32Builder, MapBuilder, StringBuilder};
use teseladb_columns::array::{
    Array, ArrayRef, FixedSizeListArray, Int32Array, ListViewArray, StringArray,
};
use teseladb_columns::datatypes::{DataType, Field, Int32Type, UnionFields, UnionMode};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::scalar::ScalarStructBuilder;
use teseladb_sqlplan::common::utils::SingleRowListArrayBuilder;

fn ints(values: &[Option<i32>]) -> ArrayRef {
    Rc::new(Int32Array::from(values.to_vec()))
}

fn map_value() -> ScalarValue {
    let mut builder = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    builder.keys().append_value("k");
    builder.values().append_value(1);
    builder.keys().append_value("j");
    builder.values().append_null();
    builder.append(true).expect("one map");
    ScalarValue::Map(Rc::new(builder.finish()))
}

fn union_fields() -> UnionFields {
    UnionFields::try_new(
        vec![0, 1],
        vec![Field::new("a", DataType::Int32, true), Field::new("b", DataType::Utf8, true)],
    )
    .expect("union fields")
}

/// One value of each nested kind.
fn nested() -> Vec<ScalarValue> {
    let values = ints(&[Some(1), None, Some(3)]);
    let builder = || SingleRowListArrayBuilder::new(Rc::clone(&values));
    let fixed = FixedSizeListArray::from_iter_primitive::<Int32Type, _, _>(
        vec![Some(vec![Some(4), Some(5)])],
        2,
    );
    let view =
        ListViewArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(6), None])]);
    let structure = ScalarStructBuilder::new()
        .with_scalar(Field::new("x", DataType::Int32, true), ScalarValue::Int32(Some(7)))
        .with_scalar(Field::new("y", DataType::Utf8, true), ScalarValue::Utf8(Some("s".into())))
        .build()
        .expect("a struct");
    vec![
        builder().build_list_scalar(),
        builder().build_large_list_scalar(),
        builder().build_fixed_size_list_scalar(3),
        builder().build_list_view_scalar(),
        builder().build_large_list_view_scalar(),
        ScalarValue::FixedSizeList(Rc::new(fixed)),
        ScalarValue::ListView(Rc::new(view)),
        structure,
        map_value(),
        ScalarValue::Union(
            Some((1, Box::new(ScalarValue::Utf8(Some("u".into()))))),
            union_fields(),
            UnionMode::Sparse,
        ),
        ScalarValue::Union(
            Some((0, Box::new(ScalarValue::Int32(Some(8))))),
            union_fields(),
            UnionMode::Dense,
        ),
        ScalarValue::Dictionary(Box::new(DataType::UInt16), Box::new(ScalarValue::Int32(Some(9)))),
        ScalarValue::Dictionary(Box::new(DataType::Int8), Box::new(ScalarValue::Utf8(None))),
    ]
}

#[test]
fn an_array_of_a_nested_value_gives_the_value_back_at_every_row() {
    for value in nested() {
        let data_type = value.data_type();
        for size in [1, 3] {
            let array = value.to_array_of_size(size).unwrap_or_else(|e| panic!("{value:?}: {e}"));
            assert_eq!(array.len(), size, "{data_type}");
            assert_eq!(array.data_type(), &data_type, "{value:?}");
            for row in 0..size {
                let back =
                    ScalarValue::try_from_array(array.as_ref(), row).expect("the value back");
                assert_eq!(back, value, "{data_type} row {row}");
                assert!(value.eq_array(&array, row).expect("compared"), "{data_type}");
            }
        }
        assert_eq!(value.to_array_of_size(0).expect("empty").len(), 0, "{data_type}");
        assert!(value.size() >= std::mem::size_of::<ScalarValue>());
        assert_eq!(value.clone().compacted(), value, "{data_type}");
        assert!(!format!("{value}").is_empty());
        assert_eq!(
            value.partial_cmp(&value.clone()),
            Some(std::cmp::Ordering::Equal),
            "{data_type}"
        );
        let built = ScalarValue::iter_to_array([value.clone(), value.clone()])
            .unwrap_or_else(|e| panic!("{value:?}: {e}"));
        assert_eq!(built.len(), 2);
        assert_eq!(ScalarValue::try_from_array(built.as_ref(), 1).expect("second"), value);
    }
}

#[test]
fn a_null_of_a_nested_type_is_null_and_builds_null_rows() {
    let types = [
        DataType::new_list(DataType::Int32, true),
        DataType::new_large_list(DataType::Int32, true),
        DataType::new_fixed_size_list(DataType::Int32, 2, true),
        DataType::ListView(Rc::new(Field::new_list_field(DataType::Int32, true))),
        DataType::LargeListView(Rc::new(Field::new_list_field(DataType::Int32, true))),
        DataType::Struct(vec![Field::new("x", DataType::Int32, true)].into()),
        map_value().data_type(),
    ];
    for data_type in types {
        let null = ScalarValue::try_from(&data_type).unwrap_or_else(|e| panic!("{data_type}: {e}"));
        assert!(null.is_null(), "{data_type}");
        assert_eq!(null.data_type(), data_type);
        let array = null.to_array_of_size(2).expect("null rows");
        assert_eq!(array.logical_null_count(), 2, "{data_type}");
        assert!(null.eq_array(&array, 1).expect("compared"), "{data_type}");
        let back = ScalarValue::try_from_array(array.as_ref(), 0).expect("a null back");
        assert!(back.is_null(), "{data_type}");
    }
}

#[test]
fn the_rows_of_a_list_column_become_vectors_of_scalars() {
    let list = SingleRowListArrayBuilder::new(ints(&[Some(1), Some(2)]));
    let expected = vec![Some(vec![ScalarValue::Int32(Some(1)), ScalarValue::Int32(Some(2))])];
    let arrays: [ArrayRef; 4] = [
        Rc::new(list.clone().build_list_array()),
        Rc::new(list.clone().build_large_list_array()),
        Rc::new(list.clone().build_list_view_array()),
        Rc::new(list.build_large_list_view_array()),
    ];
    for array in arrays {
        assert_eq!(
            ScalarValue::convert_array_to_scalar_vec(array.as_ref()).expect("rows"),
            expected,
            "{}",
            array.data_type()
        );
    }
    let strings = StringArray::from(vec!["a"]);
    assert!(ScalarValue::convert_array_to_scalar_vec(&strings).is_err());
}

#[test]
fn a_run_end_encoded_value_repeats_one_value_over_its_rows() {
    for run_ends in [DataType::Int16, DataType::Int32, DataType::Int64] {
        let value = ScalarValue::RunEndEncoded(
            Rc::new(Field::new("run_ends", run_ends.clone(), false)),
            Rc::new(Field::new("values", DataType::Utf8, true)),
            Box::new(ScalarValue::Utf8(Some("r".into()))),
        );
        let array = value.to_array_of_size(4).expect("a run array");
        assert_eq!(array.len(), 4, "{run_ends}");
        assert_eq!(ScalarValue::try_from_array(array.as_ref(), 3).expect("back"), value);
        assert!(ScalarValue::try_from_array(array.as_ref(), 9).is_err(), "{run_ends}");
        assert!(value.eq_array(&array, 2).expect("compared"));
    }
    let narrow = ScalarValue::RunEndEncoded(
        Rc::new(Field::new("run_ends", DataType::Int16, false)),
        Rc::new(Field::new("values", DataType::Int32, true)),
        Box::new(ScalarValue::Int32(Some(1))),
    );
    // A run end must fit its type: 40,000 rows do not fit a 16-bit run end.
    assert!(narrow.to_array_of_size(40_000).is_err());
}
