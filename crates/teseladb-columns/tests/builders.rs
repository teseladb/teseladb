//! Builders made from a data type at run time (025 T043, T212): each one builds arrays of exactly that type, starts
//! empty, and grows as values are added through its concrete kind; a type with no builder is refused — as the
//! original's `make_builder` answers.

use std::rc::Rc;

use teseladb_columns::array::Array;
use teseladb_columns::array::builder::{ArrayBuilder, Int32Builder, make_builder};
use teseladb_columns::datatypes::{
    DataType, Field, Fields, IntervalUnit, TimeUnit, UnionFields, UnionMode,
};

fn list_of(t: DataType) -> Rc<Field> {
    Rc::new(Field::new_list_field(t, true))
}

fn every_type() -> Vec<DataType> {
    let entries = DataType::Struct(Fields::from(vec![
        Field::new("key", DataType::Utf8, false),
        Field::new("value", DataType::Int64, true),
    ]));
    let mut types = vec![
        DataType::Null,
        DataType::Boolean,
        DataType::Int8,
        DataType::Int16,
        DataType::Int32,
        DataType::Int64,
        DataType::UInt8,
        DataType::UInt16,
        DataType::UInt32,
        DataType::UInt64,
        DataType::Float32,
        DataType::Float64,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::FixedSizeBinary(3),
        DataType::Decimal32(9, 2),
        DataType::Decimal64(18, 2),
        DataType::Decimal128(38, 2),
        DataType::Decimal256(76, 2),
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Date32,
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Interval(IntervalUnit::YearMonth),
        DataType::Interval(IntervalUnit::DayTime),
        DataType::Interval(IntervalUnit::MonthDayNano),
        DataType::List(list_of(DataType::Int32)),
        DataType::LargeList(list_of(DataType::Utf8)),
        DataType::FixedSizeList(list_of(DataType::Float64), 2),
        DataType::ListView(list_of(DataType::Int8)),
        DataType::LargeListView(list_of(DataType::Boolean)),
        DataType::Map(Rc::new(Field::new("entries", entries, false)), false),
        DataType::Struct(Fields::from(vec![Field::new("a", DataType::Int32, true)])),
    ];
    for unit in
        [TimeUnit::Second, TimeUnit::Millisecond, TimeUnit::Microsecond, TimeUnit::Nanosecond]
    {
        types.push(DataType::Timestamp(unit, None));
        types.push(DataType::Timestamp(unit, Some("+01:00".into())));
        types.push(DataType::Duration(unit));
    }
    for key in [DataType::Int8, DataType::Int16, DataType::Int32, DataType::Int64] {
        for value in [DataType::Utf8, DataType::LargeUtf8, DataType::Binary, DataType::LargeBinary]
        {
            types.push(DataType::Dictionary(Box::new(key.clone()), Box::new(value)));
        }
    }
    types
}

#[test]
fn a_builder_made_for_a_type_builds_arrays_of_that_type() {
    for t in every_type() {
        let mut builder = make_builder(&t, 4);
        assert!(builder.is_empty(), "{t}");
        assert_eq!(builder.len(), 0, "{t}");
        let cloned = builder.finish_cloned();
        assert_eq!(cloned.data_type(), &t);
        let array = builder.finish();
        assert_eq!(array.data_type(), &t);
        assert_eq!(array.len(), 0, "{t}");
    }
}

#[test]
fn a_boxed_builder_grows_through_its_concrete_kind() {
    let mut builder: Box<dyn ArrayBuilder> = make_builder(&DataType::Int32, 2);
    builder.as_any_mut().downcast_mut::<Int32Builder>().expect("an Int32 builder").append_value(7);
    assert_eq!(builder.len(), 1);
    assert!(!builder.is_empty());
    let kept = builder.finish_preserve_values();
    assert_eq!(kept.len(), 1);
    let boxed: Box<Box<dyn ArrayBuilder>> = Box::new(builder);
    let any = boxed.into_box_any();
    assert!(any.downcast::<Box<dyn ArrayBuilder>>().is_ok(), "the box itself comes back");
}

#[test]
fn a_type_without_builder_is_refused() {
    let unsupported = [
        DataType::Union(UnionFields::empty(), UnionMode::Dense),
        DataType::Dictionary(Box::new(DataType::UInt8), Box::new(DataType::Utf8)),
        DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Int32)),
        DataType::Map(Rc::new(Field::new("entries", DataType::Int32, false)), false),
    ];
    for t in unsupported {
        let made = std::panic::catch_unwind(|| make_builder(&t, 1));
        assert!(made.is_err(), "{t} has no builder");
    }
}
