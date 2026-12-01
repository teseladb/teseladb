//! Casts between every pair of a wide set of types (025 T043, T212): wherever `can_cast_types` says a cast exists, a
//! safe cast gives an array of the target type and length with the null rows still null, and a strict cast either
//! does the same or is refused with an error, never a panic; where it says none exists, the cast is refused — as
//! the original's cast kernels and their table of casts agree.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, Int64Array, StringArray, new_null_array};
use teseladb_columns::compute::cast::{CastOptions, can_cast_types, cast, cast_with_options};
use teseladb_columns::datatypes::{DataType, Field, Fields, IntervalUnit, TimeUnit};

fn item(t: DataType) -> Rc<Field> {
    Rc::new(Field::new_list_field(t, true))
}

fn types() -> Vec<DataType> {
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
        DataType::Decimal32(9, 2),
        DataType::Decimal64(18, -2),
        DataType::Decimal128(20, 3),
        DataType::Decimal256(40, 0),
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::FixedSizeBinary(1),
        DataType::Date32,
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Interval(IntervalUnit::YearMonth),
        DataType::Interval(IntervalUnit::DayTime),
        DataType::Interval(IntervalUnit::MonthDayNano),
        DataType::List(item(DataType::Int32)),
        DataType::LargeList(item(DataType::Utf8)),
        DataType::FixedSizeList(item(DataType::Int64), 1),
        DataType::ListView(item(DataType::Int32)),
        DataType::LargeListView(item(DataType::Int64)),
        DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
        DataType::Dictionary(Box::new(DataType::UInt8), Box::new(DataType::Int64)),
        DataType::Dictionary(Box::new(DataType::Int16), Box::new(DataType::Binary)),
        DataType::RunEndEncoded(
            Rc::new(Field::new("run_ends", DataType::Int32, false)),
            Rc::new(Field::new("values", DataType::Utf8, true)),
        ),
        DataType::RunEndEncoded(
            Rc::new(Field::new("run_ends", DataType::Int64, false)),
            Rc::new(Field::new("values", DataType::Int32, true)),
        ),
        DataType::Struct(Fields::from(vec![Field::new("a", DataType::Int32, true)])),
    ];
    for unit in
        [TimeUnit::Second, TimeUnit::Millisecond, TimeUnit::Microsecond, TimeUnit::Nanosecond]
    {
        types.push(DataType::Timestamp(unit, None));
        types.push(DataType::Timestamp(unit, Some("+05:30".into())));
        types.push(DataType::Duration(unit));
    }
    types
}

/// Four rows of a type, the last null: made from integers, else from texts, else all null.
fn sample(t: &DataType) -> ArrayRef {
    // Values that are valid in every kind: a negative time of day is not, and is refused even by a safe cast to text.
    let ints: ArrayRef = Rc::new(Int64Array::from(vec![Some(0), Some(1), Some(2), None]));
    if let Ok(array) = cast(&ints, t) {
        return array;
    }
    let texts: ArrayRef = Rc::new(StringArray::from(vec![Some("0"), Some("1"), Some("2"), None]));
    if let Ok(array) = cast(&texts, t) {
        return array;
    }
    new_null_array(t, 4)
}

#[test]
fn a_run_end_encoded_array_changes_the_type_of_its_run_ends_and_keeps_its_rows() {
    let ints: ArrayRef = Rc::new(Int64Array::from(vec![Some(5), Some(5), Some(7), None]));
    let ree = |ends: DataType, values: DataType| {
        DataType::RunEndEncoded(
            Rc::new(Field::new("run_ends", ends, false)),
            Rc::new(Field::new("values", values, true)),
        )
    };
    let wide = cast(&ints, &ree(DataType::Int64, DataType::Int32)).expect("run ends of 64 bits");
    for ends in [DataType::Int16, DataType::Int32] {
        let narrow = cast(&wide, &ree(ends.clone(), DataType::Utf8)).expect("run ends narrowed");
        let back = cast(&narrow, &DataType::Utf8).expect("expanded");
        let texts: Vec<Option<&str>> = back.as_string::<i32>().iter().collect();
        assert_eq!(texts, [Some("5"), Some("5"), Some("7"), None], "{ends}");
    }
}

#[test]
fn the_table_of_casts_and_the_cast_kernels_agree() {
    let strict = CastOptions { safe: false, ..CastOptions::default() };
    let all = types();
    let mut checked = 0;
    for from in &all {
        let source = sample(from);
        assert_eq!(source.data_type(), from);
        for to in &all {
            let castable = can_cast_types(from, to);
            let safe = cast_with_options(&source, to, &CastOptions::default());
            if !castable {
                assert!(safe.is_err(), "{from} to {to} is not in the table but was cast");
                continue;
            }
            let result = safe.unwrap_or_else(|e| panic!("{from} to {to}: {e}"));
            assert_eq!(result.data_type(), to, "{from} to {to}");
            assert_eq!(result.len(), source.len(), "{from} to {to}");
            // A single value cast to a list becomes a list of that one value, a null one included.
            let wraps = !from.is_nested() && to.is_nested() && !matches!(to, DataType::Struct(_));
            if *to != DataType::Null && source.is_null(3) && !wraps {
                assert!(
                    result.is_null(3) || result.logical_nulls().is_some_and(|n| n.is_null(3)),
                    "{from} to {to}: a null stays null"
                );
            }
            if let Ok(result) = cast_with_options(&source, to, &strict) {
                assert_eq!(result.data_type(), to, "{from} to {to} strict");
            }
            checked += 1;
        }
    }
    assert!(checked > 500, "{checked} casts checked");
}
