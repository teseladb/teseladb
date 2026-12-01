//! The zero and the default value of every type (025 T043, T212): each is a value of the type asked for, the zero of
//! a number or a time is its zero, the default of a text, bytes or a list is empty, a struct's default holds its
//! fields' defaults, and a type without one is refused — as the original's scalars answer.

use std::rc::Rc;

use teseladb_columns::datatypes::{
    DataType, Field, Fields, IntervalUnit, TimeUnit, UnionFields, UnionMode,
};
use teseladb_sqlplan::common::ScalarValue;

fn item(t: DataType) -> Rc<Field> {
    Rc::new(Field::new_list_field(t, true))
}

fn numbers_and_times() -> Vec<DataType> {
    let mut types = vec![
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
        DataType::Decimal32(9, 2),
        DataType::Decimal64(18, 2),
        DataType::Decimal128(38, 2),
        DataType::Decimal256(76, 2),
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Interval(IntervalUnit::YearMonth),
        DataType::Interval(IntervalUnit::DayTime),
        DataType::Interval(IntervalUnit::MonthDayNano),
        DataType::Date32,
        DataType::Date64,
    ];
    for unit in
        [TimeUnit::Second, TimeUnit::Millisecond, TimeUnit::Microsecond, TimeUnit::Nanosecond]
    {
        types.push(DataType::Timestamp(unit, None));
        types.push(DataType::Timestamp(unit, Some("+01:00".into())));
        types.push(DataType::Duration(unit));
    }
    types
}

#[test]
fn the_zero_of_a_number_or_a_time_is_its_default() {
    for t in numbers_and_times() {
        let zero = ScalarValue::new_zero(&t).unwrap_or_else(|e| panic!("{t}: {e}"));
        assert_eq!(zero.data_type(), t);
        assert!(!zero.is_null(), "{t}");
        assert_eq!(ScalarValue::new_default(&t).expect("a default"), zero, "{t}");
    }
    let error = ScalarValue::new_zero(&DataType::Utf8).expect_err("no zero text");
    assert!(error.to_string().contains("Can't create a zero scalar from data_type"), "{error}");
}

#[test]
fn every_other_type_has_a_default_of_its_own_type() {
    let entries = DataType::Struct(Fields::from(vec![
        Field::new("key", DataType::Utf8, false),
        Field::new("value", DataType::Int32, true),
    ]));
    let union = UnionFields::try_new(
        vec![3, 5],
        vec![Field::new("i", DataType::Int64, true), Field::new("s", DataType::Utf8, true)],
    )
    .expect("union fields");
    let types = [
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::FixedSizeBinary(4),
        DataType::List(item(DataType::Int32)),
        DataType::LargeList(item(DataType::Utf8)),
        DataType::FixedSizeList(item(DataType::Int64), 0),
        DataType::ListView(item(DataType::Int8)),
        DataType::LargeListView(item(DataType::Boolean)),
        DataType::Struct(Fields::from(vec![
            Field::new("a", DataType::Int32, true),
            Field::new("b", DataType::Utf8, true),
        ])),
        DataType::Struct(Fields::empty()),
        DataType::Dictionary(Box::new(DataType::Int8), Box::new(DataType::Utf8)),
        DataType::RunEndEncoded(
            Rc::new(Field::new("run_ends", DataType::Int32, false)),
            Rc::new(Field::new("values", DataType::Float64, true)),
        ),
        DataType::Map(Rc::new(Field::new("entries", entries, false)), false),
        DataType::Union(union, UnionMode::Sparse),
    ];
    for t in types {
        let default = ScalarValue::new_default(&t).unwrap_or_else(|e| panic!("{t}: {e}"));
        assert_eq!(default.data_type(), t, "{default:?}");
    }
    assert_eq!(ScalarValue::new_default(&DataType::Null).expect("null"), ScalarValue::Null);
    assert_eq!(
        ScalarValue::new_default(&DataType::FixedSizeBinary(2)).expect("bytes"),
        ScalarValue::FixedSizeBinary(2, Some(vec![0, 0]))
    );
    assert_eq!(
        ScalarValue::new_default(&DataType::Utf8View).expect("text"),
        ScalarValue::Utf8View(Some(String::new()))
    );
    let empty_union = DataType::Union(UnionFields::empty(), UnionMode::Dense);
    let error = ScalarValue::new_default(&empty_union).expect_err("no field");
    assert!(error.to_string().contains("Union type must have at least one field"), "{error}");
}
