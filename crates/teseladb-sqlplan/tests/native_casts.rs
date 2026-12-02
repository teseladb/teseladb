//! The physical type a logical type takes for a value of a given physical type (025 T043, T212): each kind keeps
//! the shape of the origin where it can, lists and maps cast their fields, and a kind that cannot hold the origin
//! is refused — as the original's native types cast by default.

use std::rc::Rc;

use teseladb_columns::datatypes::{
    DataType, Field, Fields, IntervalUnit, TimeUnit, UnionFields, UnionMode,
};
use teseladb_sqlplan::common::types::{LogicalType, NativeType};

fn item(data_type: DataType, nullable: bool) -> Rc<Field> {
    Rc::new(Field::new_list_field(data_type, nullable))
}

fn map(value: DataType) -> DataType {
    let entries = Field::new(
        "entries",
        DataType::Struct(Fields::from(vec![
            Field::new("key", DataType::Utf8, false),
            Field::new("value", value, true),
        ])),
        false,
    );
    DataType::Map(Rc::new(entries), false)
}

#[test]
fn a_type_cast_for_a_value_of_its_own_kind_keeps_the_value_type() {
    let int = || item(DataType::Int32, true);
    let types = [
        DataType::Null,
        DataType::Boolean,
        DataType::Int8,
        DataType::Int16,
        DataType::UInt8,
        DataType::UInt16,
        DataType::UInt32,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Interval(IntervalUnit::DayTime),
        DataType::FixedSizeBinary(3),
        DataType::Binary,
        DataType::Utf8,
        DataType::List(int()),
        DataType::LargeList(int()),
        DataType::ListView(int()),
        DataType::LargeListView(int()),
        DataType::FixedSizeList(int(), 2),
        DataType::Struct(Fields::from(vec![Field::new("x", DataType::Int32, true)])),
        map(DataType::Int64),
    ];
    for data_type in types {
        let native = NativeType::from(data_type.clone());
        assert_eq!(native.default_cast_for(&data_type).expect("a cast"), data_type, "{native}");
    }
}

#[test]
fn bytes_and_texts_take_the_width_of_their_origin() {
    let cast = |native: NativeType, origin: DataType| native.default_cast_for(&origin);
    assert_eq!(cast(NativeType::Binary, DataType::Utf8View).expect("view"), DataType::BinaryView);
    assert_eq!(
        cast(NativeType::Binary, DataType::LargeUtf8).expect("large"),
        DataType::LargeBinary
    );
    assert_eq!(
        cast(NativeType::String, DataType::LargeBinary).expect("large"),
        DataType::LargeUtf8
    );
    // A kind that no width of bytes or text holds is refused.
    let list = DataType::List(item(DataType::Int32, true));
    assert!(cast(NativeType::Binary, list.clone()).is_err());
    let string_of_list = cast(NativeType::String, list);
    assert!(string_of_list.is_err() || string_of_list.is_ok_and(|t| t.is_string()));
    let bytes_of_number = cast(NativeType::Binary, DataType::Int32).expect("bytes of a number");
    assert!(
        matches!(bytes_of_number, DataType::Binary | DataType::LargeBinary | DataType::BinaryView),
        "{bytes_of_number}"
    );
}

#[test]
fn lists_cast_their_items_and_keep_the_shape_of_the_origin() {
    let native_list = NativeType::from(DataType::List(item(DataType::Int64, true)));
    for origin in [
        DataType::List(item(DataType::Int64, true)),
        DataType::FixedSizeList(item(DataType::Int64, true), 3),
        DataType::LargeList(item(DataType::Int64, true)),
        DataType::ListView(item(DataType::Int64, true)),
        DataType::LargeListView(item(DataType::Int64, true)),
    ] {
        let cast = native_list.default_cast_for(&origin).expect("a list");
        let expected = match &origin {
            DataType::FixedSizeList(field, _) => DataType::List(Rc::clone(field)),
            other => other.clone(),
        };
        assert_eq!(cast, expected, "{origin}");
    }

    let fixed = NativeType::from(DataType::FixedSizeList(item(DataType::Int64, true), 2));
    for origin in [
        DataType::List(item(DataType::Int64, true)),
        DataType::LargeList(item(DataType::Int64, true)),
        DataType::ListView(item(DataType::Int64, true)),
        DataType::LargeListView(item(DataType::Int64, true)),
    ] {
        assert_eq!(
            fixed.default_cast_for(&origin).expect("a fixed list"),
            DataType::FixedSizeList(item(DataType::Int64, true), 2),
            "{origin}"
        );
    }
    // A single value becomes a fixed list of its own type.
    assert_eq!(
        fixed.default_cast_for(&DataType::Int64).expect("one value"),
        DataType::FixedSizeList(item(DataType::Int64, true), 2)
    );
    // A fixed list of another size is one value of the fixed list: its items take the other list's shape.
    let other_size = DataType::FixedSizeList(item(DataType::Int64, true), 5);
    let wrapped = fixed.default_cast_for(&other_size).expect("a wrapped list");
    assert!(matches!(&wrapped, DataType::FixedSizeList(_, 2)), "{wrapped}");
}

#[test]
fn structs_maps_and_unions_cast_field_by_field() {
    let two = DataType::Struct(Fields::from(vec![
        Field::new("x", DataType::Int32, true),
        Field::new("y", DataType::Utf8, true),
    ]));
    let native = NativeType::from(two.clone());
    assert_eq!(native.default_cast_for(&two).expect("a struct"), two);
    let one = DataType::Struct(Fields::from(vec![Field::new("x", DataType::Int32, true)]));
    assert!(native.default_cast_for(&one).is_err(), "a struct of other width");
    assert!(native.default_cast_for(&DataType::Int32).is_err(), "no struct from a number");

    let native_map = NativeType::from(map(DataType::Int64));
    assert_eq!(
        native_map.default_cast_for(&map(DataType::Int64)).expect("a map"),
        map(DataType::Int64)
    );
    assert!(matches!(
        native_map.default_cast_for(&DataType::Null).expect("a map"),
        DataType::Map(..)
    ));

    let union = DataType::Union(
        UnionFields::try_new(
            vec![0, 1],
            vec![Field::new("a", DataType::Int32, true), Field::new("b", DataType::Utf8, true)],
        )
        .expect("union fields"),
        UnionMode::Sparse,
    );
    let native_union = NativeType::from(union.clone());
    assert_eq!(native_union.default_cast_for(&union).expect("a union"), union);
}

#[test]
fn a_type_says_whether_it_is_a_date_and_names_non_null_items() {
    assert!(NativeType::Date.is_date());
    assert!(!NativeType::Int32.is_date());
    let fixed = NativeType::from(DataType::FixedSizeList(item(DataType::Int32, false), 2));
    assert!(fixed.to_string().contains("non-null"), "{fixed}");
    let entries = Field::new(
        "entries",
        DataType::Struct(Fields::from(vec![
            Field::new("key", DataType::Utf8, false),
            Field::new("value", DataType::Int32, true),
        ])),
        false,
    );
    let native_map = NativeType::from(DataType::Map(Rc::new(entries), false));
    assert!(native_map.to_string().contains("non-null"), "{native_map}");
}

#[test]
fn every_kind_casts_every_origin_to_its_own_shape_or_refuses_it() {
    let union = |count: usize| {
        let ids: Vec<i8> = (0..count).map(|i| i as i8).collect();
        let fields: Vec<Field> =
            (0..count).map(|i| Field::new(format!("u{i}"), DataType::Int32, true)).collect();
        DataType::Union(UnionFields::try_new(ids, fields).expect("fields"), UnionMode::Sparse)
    };
    let types = vec![
        DataType::Null,
        DataType::Boolean,
        DataType::Int32,
        DataType::Float64,
        DataType::Decimal128(10, 2),
        DataType::Date32,
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::FixedSizeBinary(4),
        DataType::List(item(DataType::Int32, true)),
        DataType::FixedSizeList(item(DataType::Int32, false), 2),
        DataType::Struct(Fields::from(vec![Field::new("x", DataType::Int32, true)])),
        map(DataType::Int32),
        union(1),
        union(2),
    ];
    let mut cast = 0;
    for target in &types {
        let native = NativeType::from(target.clone());
        assert!(!native.to_string().is_empty());
        for origin in &types {
            if let Ok(result) = native.default_cast_for(origin) {
                cast += 1;
                assert_eq!(
                    NativeType::from(result.clone()),
                    native,
                    "{origin} as {native}: {result}"
                );
            }
        }
    }
    assert!(cast > types.len(), "{cast} casts");
}
