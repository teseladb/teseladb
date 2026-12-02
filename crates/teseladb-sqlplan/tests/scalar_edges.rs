//! The edges of the scalar value (025 T043, T212), as the original answers them: the multipliers between dates
//! and timestamps and the bound they check, comparisons and equality across kinds, the arrays built from values
//! that do not share a type, negation at the end of a type, the constants a type has not, the conversions to plain
//! numbers and the text of the rarer kinds.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::rc::Rc;

use teseladb_columns::array::builder::{Int32Builder, MapBuilder, StringBuilder};
use teseladb_columns::array::{
    Array, ArrayRef, BinaryViewArray, Float64Array, Int32Array, StructArray, UnionArray,
};
use teseladb_columns::buffer::ScalarBuffer;
use teseladb_columns::datatypes::{
    DataType, Field, Fields, Int8Type, IntervalUnit, TimeUnit, UnionFields, UnionMode, i256,
};
use teseladb_columns::time::NaiveDate;
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::scalar::{
    ScalarStructBuilder, date_to_timestamp_multiplier, dict_from_values,
    ensure_timestamp_in_bounds, partial_cmp_struct, timestamp_to_timestamp_multiplier,
};
use teseladb_sqlplan::common::utils::SingleRowListArrayBuilder;

fn ts(unit: TimeUnit) -> DataType {
    DataType::Timestamp(unit, None)
}

fn fields(second: &str) -> UnionFields {
    UnionFields::try_new(
        vec![0, 1],
        vec![Field::new("a", DataType::Int32, true), Field::new(second, DataType::Utf8, true)],
    )
    .expect("union fields")
}

fn union(second: &str, value: Option<ScalarValue>) -> ScalarValue {
    let value = value.map(|v| {
        let id = if v.data_type() == DataType::Int32 { 0 } else { 1 };
        (id, Box::new(v))
    });
    ScalarValue::Union(value, fields(second), UnionMode::Sparse)
}

fn run_end(run_ends: DataType, value: ScalarValue) -> ScalarValue {
    ScalarValue::RunEndEncoded(
        Rc::new(Field::new("run_ends", run_ends, false)),
        Rc::new(Field::new("values", value.data_type(), true)),
        Box::new(value),
    )
}

/// A map scalar of `rows` rows of one entry each.
fn map_of(rows: usize) -> ScalarValue {
    let mut builder = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    for row in 0..rows {
        builder.keys().append_value("k");
        builder.values().append_value(i32::try_from(row).expect("few rows"));
        builder.append(true).expect("a map row");
    }
    ScalarValue::Map(Rc::new(builder.finish()))
}

fn floats(values: &[f64]) -> ArrayRef {
    Rc::new(Float64Array::from(values.to_vec()))
}

#[test]
fn a_date_or_timestamp_widens_to_a_finer_unit_by_its_multiplier() {
    let date32 = DataType::Date32;
    let date64 = DataType::Date64;
    assert_eq!(date_to_timestamp_multiplier(&date32, &ts(TimeUnit::Second)), Some(86_400));
    assert_eq!(date_to_timestamp_multiplier(&date32, &ts(TimeUnit::Millisecond)), Some(86_400_000));
    assert_eq!(
        date_to_timestamp_multiplier(&date32, &ts(TimeUnit::Nanosecond)),
        Some(86_400_000_000_000)
    );
    // A date of milliseconds divides to seconds and keeps milliseconds: no multiplier.
    assert_eq!(date_to_timestamp_multiplier(&date64, &ts(TimeUnit::Second)), None);
    assert_eq!(date_to_timestamp_multiplier(&date64, &ts(TimeUnit::Millisecond)), None);
    assert_eq!(date_to_timestamp_multiplier(&date64, &ts(TimeUnit::Microsecond)), Some(1_000));
    assert_eq!(date_to_timestamp_multiplier(&date64, &ts(TimeUnit::Nanosecond)), Some(1_000_000));
    assert_eq!(date_to_timestamp_multiplier(&DataType::Int32, &ts(TimeUnit::Second)), None);
    assert_eq!(date_to_timestamp_multiplier(&date32, &DataType::Int64), None);

    let pairs = [
        (TimeUnit::Second, TimeUnit::Millisecond, Some(1_000)),
        (TimeUnit::Second, TimeUnit::Microsecond, Some(1_000_000)),
        (TimeUnit::Second, TimeUnit::Nanosecond, Some(1_000_000_000)),
        (TimeUnit::Millisecond, TimeUnit::Microsecond, Some(1_000)),
        (TimeUnit::Millisecond, TimeUnit::Nanosecond, Some(1_000_000)),
        (TimeUnit::Microsecond, TimeUnit::Nanosecond, Some(1_000)),
        (TimeUnit::Nanosecond, TimeUnit::Second, None),
        (TimeUnit::Second, TimeUnit::Second, None),
    ];
    for (from, to, multiplier) in pairs {
        assert_eq!(
            timestamp_to_timestamp_multiplier(&ts(from), &ts(to)),
            multiplier,
            "{from:?} to {to:?}"
        );
    }
    assert_eq!(timestamp_to_timestamp_multiplier(&DataType::Int64, &ts(TimeUnit::Second)), None);
}

#[test]
fn a_value_past_the_range_of_the_finer_unit_is_refused_by_name() {
    assert!(ensure_timestamp_in_bounds(i64::MAX, 1, &DataType::Int64, &DataType::Int64).is_ok());
    assert!(ensure_timestamp_in_bounds(7, 1_000, &DataType::Date64, &ts(TimeUnit::Second)).is_ok());
    for (unit, name) in [
        (TimeUnit::Second, "Timestamp(s)"),
        (TimeUnit::Millisecond, "Timestamp(ms)"),
        (TimeUnit::Microsecond, "Timestamp(us)"),
        (TimeUnit::Nanosecond, "Timestamp(ns)"),
    ] {
        let error = ensure_timestamp_in_bounds(i64::MAX, 2, &DataType::Int64, &ts(unit))
            .expect_err("past the range");
        assert!(error.to_string().contains(name), "{error}");
    }
    let error = ensure_timestamp_in_bounds(i64::MAX, 2, &DataType::Int64, &DataType::Date64)
        .expect_err("past the range");
    assert!(error.to_string().contains("Date64"), "{error}");
    // A cast of seconds past the range of milliseconds fails, and a safe cast gives a null.
    let far = ScalarValue::TimestampSecond(Some(i64::MAX / 10), None);
    assert!(far.cast_to(&ts(TimeUnit::Millisecond)).is_err());
}

#[test]
fn values_of_different_kinds_are_neither_equal_nor_ordered() {
    let list_view = SingleRowListArrayBuilder::new(floats(&[1.0])).build_list_view_scalar();
    let large_view = SingleRowListArrayBuilder::new(floats(&[1.0])).build_large_list_view_scalar();
    let int = ScalarValue::Int32(Some(1));
    let others = [
        list_view.clone(),
        large_view.clone(),
        map_of(1),
        union("b", Some(int.clone())),
        run_end(DataType::Int32, int.clone()),
    ];
    for value in &others {
        assert_ne!(value, &int, "{value:?}");
        assert_ne!(value, &ScalarValue::Null, "{value:?}");
        assert_eq!(value.partial_cmp(&int), None, "{value:?}");
        assert!(value.try_cmp(&int).is_err());
        assert_eq!(value.partial_cmp(value), Some(Ordering::Equal), "{value:?}");
    }
    let bigger = SingleRowListArrayBuilder::new(floats(&[2.0])).build_large_list_view_scalar();
    assert_eq!(large_view.partial_cmp(&bigger), Some(Ordering::Less));

    // Dictionaries of other keys, run ends of other widths and unions of other fields differ.
    let dict = |key: DataType| ScalarValue::Dictionary(Box::new(key), Box::new(int.clone()));
    assert_ne!(dict(DataType::Int8), dict(DataType::Int16));
    assert_eq!(dict(DataType::Int8).partial_cmp(&dict(DataType::Int16)), None);
    let narrow = run_end(DataType::Int16, int.clone());
    let wide = run_end(DataType::Int64, int.clone());
    assert_ne!(narrow, wide);
    assert_eq!(narrow.partial_cmp(&wide), None);
    let b = union("b", Some(int.clone()));
    let c = union("c", Some(int.clone()));
    assert_ne!(b, c);
    assert_eq!(b.partial_cmp(&c), None);
    let dense = ScalarValue::Union(Some((0, Box::new(int.clone()))), fields("b"), UnionMode::Dense);
    assert_eq!(b.partial_cmp(&dense), None);
    assert_eq!(union("b", Some(ScalarValue::Int32(Some(0)))).partial_cmp(&b), Some(Ordering::Less));

    // Structs and maps of other lengths have no order.
    let one = StructArray::from(vec![(
        Rc::new(Field::new("x", DataType::Int32, true)),
        Rc::new(Int32Array::from(vec![1])) as ArrayRef,
    )]);
    let two = StructArray::from(vec![(
        Rc::new(Field::new("x", DataType::Int32, true)),
        Rc::new(Int32Array::from(vec![1, 2])) as ArrayRef,
    )]);
    assert_eq!(partial_cmp_struct(&one, &two), None);
    assert_eq!(partial_cmp_struct(&one, &one), Some(Ordering::Equal));
    assert_eq!(map_of(1).partial_cmp(&map_of(2)), None);
}

#[test]
fn unions_and_run_ends_hash_like_their_equals() {
    let set: HashSet<ScalarValue> = [
        union("b", Some(ScalarValue::Int32(Some(1)))),
        union("b", Some(ScalarValue::Int32(Some(1)))),
        union("b", None),
        run_end(DataType::Int16, ScalarValue::Int32(Some(1))),
    ]
    .into_iter()
    .collect();
    assert_eq!(set.len(), 3);
}

#[test]
fn a_dictionary_of_more_values_than_its_keys_can_number_is_refused() {
    let values: ArrayRef = Rc::new(Int32Array::from((0..300).collect::<Vec<i32>>()));
    assert!(dict_from_values::<Int8Type>(values).is_err());
    let few: ArrayRef = Rc::new(Int32Array::from(vec![Some(1), None]));
    let dict = dict_from_values::<Int8Type>(few).expect("two keys");
    assert_eq!(dict.len(), 2);
    assert!(dict.is_null(1));
}

#[test]
fn the_constants_a_type_has_not_are_refused() {
    let int = DataType::Int64;
    for make in [
        ScalarValue::new_pi_upper,
        ScalarValue::new_negative_pi_lower,
        ScalarValue::new_frac_pi_2_upper,
        ScalarValue::new_neg_frac_pi_2_lower,
        ScalarValue::new_negative_pi,
        ScalarValue::new_frac_pi_2,
        ScalarValue::new_neg_frac_pi_2,
        ScalarValue::new_infinity,
        ScalarValue::new_neg_infinity,
    ] {
        assert!(make(&int).is_err());
    }
    assert!(ScalarValue::new_ten(&DataType::Utf8).is_err());
    let date = NaiveDate::from_ymd_opt(2024, 5, 1).expect("a date");
    assert_eq!(ScalarValue::try_from_date(date, &DataType::Int32), None);
    let null = ScalarValue::try_new_null(&DataType::RunEndEncoded(
        Rc::new(Field::new("run_ends", DataType::Int32, false)),
        Rc::new(Field::new("values", DataType::Utf8, true)),
    ))
    .expect("a null run");
    assert!(matches!(&null, ScalarValue::RunEndEncoded(_, _, v) if v.is_null()));
}

#[test]
fn negation_at_the_end_of_a_type_fails_and_timestamps_negate() {
    assert!(ScalarValue::Decimal32(Some(i32::MIN), 9, 0).arithmetic_negate().is_err());
    assert!(ScalarValue::Decimal64(Some(i64::MIN), 18, 0).arithmetic_negate().is_err());
    let tz: Option<Rc<str>> = Some("UTC".into());
    for (value, negated) in [
        (
            ScalarValue::TimestampSecond(Some(5), tz.clone()),
            ScalarValue::TimestampSecond(Some(-5), tz.clone()),
        ),
        (
            ScalarValue::TimestampMillisecond(Some(5), None),
            ScalarValue::TimestampMillisecond(Some(-5), None),
        ),
        (
            ScalarValue::TimestampMicrosecond(Some(-5), None),
            ScalarValue::TimestampMicrosecond(Some(5), None),
        ),
    ] {
        assert_eq!(value.arithmetic_negate().expect("negated"), negated);
    }
}

#[test]
fn a_negative_zero_inside_a_nested_value_becomes_zero() {
    let negative = floats(&[-0.0, 1.0]);
    let positive = floats(&[0.0, 1.0]);
    let builders = [
        |a: ArrayRef| SingleRowListArrayBuilder::new(a).build_large_list_scalar(),
        |a: ArrayRef| SingleRowListArrayBuilder::new(a).build_fixed_size_list_scalar(2),
        |a: ArrayRef| SingleRowListArrayBuilder::new(a).build_list_view_scalar(),
        |a: ArrayRef| SingleRowListArrayBuilder::new(a).build_large_list_view_scalar(),
    ];
    for build in builders {
        let normalized = build(Rc::clone(&negative)).normalize();
        assert_eq!(normalized, build(Rc::clone(&positive)), "{normalized:?}");
    }
    let mut map = MapBuilder::new(None, StringBuilder::new(), Int32Builder::new());
    map.keys().append_value("k");
    map.values().append_value(1);
    map.append(true).expect("a map");
    let map = ScalarValue::Map(Rc::new(map.finish()));
    assert_eq!(map.clone().normalize(), map);
}

#[test]
fn distances_need_finite_floats_and_decimals_of_one_scale() {
    let inf = ScalarValue::Float64(Some(f64::INFINITY));
    assert_eq!(inf.distance(&ScalarValue::Float64(Some(0.0))), None);
    assert_eq!(
        ScalarValue::Float64(Some(f64::NAN)).distance(&ScalarValue::Float64(Some(0.0))),
        None
    );
    assert_eq!(
        ScalarValue::Decimal32(Some(1), 5, 1).distance(&ScalarValue::Decimal32(Some(3), 5, 2)),
        None
    );
    assert_eq!(
        ScalarValue::Decimal64(Some(1), 5, 1).distance(&ScalarValue::Decimal64(Some(3), 5, 2)),
        None
    );
    assert_eq!(
        ScalarValue::Decimal64(Some(1), 5, 1).distance(&ScalarValue::Decimal64(Some(4), 5, 1)),
        Some(3)
    );
}

#[test]
fn an_array_of_values_of_different_types_is_refused() {
    let mismatched: Vec<Vec<ScalarValue>> = vec![
        vec![ScalarValue::Utf8(Some("a".into())), ScalarValue::Int32(Some(1))],
        vec![ScalarValue::Null, ScalarValue::Int32(Some(1))],
        vec![ScalarValue::Decimal32(Some(1), 5, 1), ScalarValue::Decimal32(Some(1), 6, 1)],
        vec![ScalarValue::Decimal64(Some(1), 5, 1), ScalarValue::Decimal64(Some(1), 5, 2)],
        vec![
            ScalarValue::Decimal256(Some(i256::from_i128(1)), 40, 1),
            ScalarValue::Decimal128(Some(1), 38, 1),
        ],
        vec![
            ScalarValue::Dictionary(
                Box::new(DataType::Int8),
                Box::new(ScalarValue::Int32(Some(1))),
            ),
            ScalarValue::Dictionary(
                Box::new(DataType::Int16),
                Box::new(ScalarValue::Int32(Some(1))),
            ),
        ],
        vec![
            ScalarValue::Dictionary(
                Box::new(DataType::Int8),
                Box::new(ScalarValue::Int32(Some(1))),
            ),
            ScalarValue::Int32(Some(1)),
        ],
        vec![
            run_end(DataType::Int32, ScalarValue::Int32(Some(1))),
            run_end(DataType::Int64, ScalarValue::Int32(Some(1))),
        ],
    ];
    for values in mismatched {
        assert!(ScalarValue::iter_to_array(values.clone()).is_err(), "{values:?}");
    }
    assert!(ScalarValue::iter_to_array(Vec::<ScalarValue>::new()).is_err());
}

#[test]
fn arrays_of_run_ends_dictionaries_and_null_lists_keep_their_values() {
    for run_ends in [DataType::Int16, DataType::Int32, DataType::Int64] {
        let values =
            [1, 1, 2, 2, 2, 3].map(|v| run_end(run_ends.clone(), ScalarValue::Int32(Some(v))));
        let array = ScalarValue::iter_to_array(values.clone()).expect("a run array");
        assert_eq!(array.len(), 6);
        for (row, value) in values.iter().enumerate() {
            assert_eq!(&ScalarValue::try_from_array(array.as_ref(), row).expect("back"), value);
            assert!(value.eq_array(&array, row).expect("compared"));
        }
        assert!(values[0].eq_array(&array, 99).is_err(), "{run_ends}");
    }
    // A 16-bit run end numbers at most 32,767 rows.
    let many = std::iter::repeat_n(run_end(DataType::Int16, ScalarValue::Int32(Some(1))), 40_000);
    assert!(ScalarValue::iter_to_array(many).is_err());

    for key in [DataType::UInt8, DataType::UInt64] {
        let values: Vec<ScalarValue> = (0..3)
            .map(|v| {
                ScalarValue::Dictionary(
                    Box::new(key.clone()),
                    Box::new(ScalarValue::Int32(Some(v))),
                )
            })
            .collect();
        let array = ScalarValue::iter_to_array(values.clone()).expect("a dictionary");
        assert_eq!(ScalarValue::try_from_array(array.as_ref(), 2).expect("back"), values[2]);
        let repeated = values[1].to_array_of_size(2).expect("repeated");
        assert!(values[1].eq_array(&repeated, 1).expect("compared"));
    }

    let null_list = ScalarValue::try_from(&DataType::new_fixed_size_list(DataType::Int32, 2, true))
        .expect("null");
    let array = ScalarValue::iter_to_array([null_list.clone(), null_list]).expect("null lists");
    assert_eq!(array.null_count(), 2);
    let empty = ScalarValue::new_list_from_iter(Vec::new().into_iter(), &DataType::Int32, true);
    assert_eq!(empty.value(0).len(), 0);
}

#[test]
fn a_union_compares_with_the_union_column_it_comes_from() {
    let union_array = UnionArray::try_new(
        fields("b"),
        ScalarBuffer::from(vec![0_i8, 1]),
        None,
        vec![
            Rc::new(Int32Array::from(vec![Some(4), None])) as ArrayRef,
            Rc::new(teseladb_columns::array::StringArray::from(vec![None, Some("s")])) as ArrayRef,
        ],
    )
    .expect("a sparse union");
    let array: ArrayRef = Rc::new(union_array);
    let four = union("b", Some(ScalarValue::Int32(Some(4))));
    assert!(four.eq_array(&array, 0).expect("compared"));
    assert!(!four.eq_array(&array, 1).expect("compared"));
    let null = union("b", None);
    assert!(!null.eq_array(&array, 0).expect("compared"));
    assert!(!null.eq_array(&array, 1).expect("compared"));
    let null_rows = null.to_array_of_size(2).expect("null rows");
    assert_eq!(null_rows.len(), 2);
}

#[test]
fn texts_come_through_dictionaries_and_runs() {
    let text = ScalarValue::Utf8(Some("x".into()));
    assert_eq!(run_end(DataType::Int32, text.clone()).try_as_str(), Some(Some("x")));
    assert_eq!(
        ScalarValue::Dictionary(Box::new(DataType::Int8), Box::new(text)).try_as_str(),
        Some(Some("x"))
    );
    assert_eq!(ScalarValue::Int32(Some(1)).try_as_str(), None);
}

#[test]
fn a_view_inside_a_list_is_compacted_with_its_list() {
    let views: ArrayRef =
        Rc::new(BinaryViewArray::from(vec![&b"a long binary value past twelve bytes"[..]]));
    let list = SingleRowListArrayBuilder::new(views).build_list_scalar();
    assert_eq!(list.clone().compacted(), list);
}

#[test]
fn every_temporal_type_has_a_least_and_a_greatest_value() {
    let tz: Option<Rc<str>> = Some("+01:00".into());
    let types = [
        DataType::Date32,
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Timestamp(TimeUnit::Second, tz.clone()),
        DataType::Timestamp(TimeUnit::Millisecond, None),
        DataType::Timestamp(TimeUnit::Microsecond, tz),
        DataType::Timestamp(TimeUnit::Nanosecond, None),
        DataType::Duration(TimeUnit::Second),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Duration(TimeUnit::Microsecond),
        DataType::Duration(TimeUnit::Nanosecond),
    ];
    for t in &types {
        let min = ScalarValue::min(t).expect("a least value");
        let max = ScalarValue::max(t).expect("a greatest value");
        assert_eq!(&min.data_type(), t);
        assert_eq!(&max.data_type(), t);
        assert!(min < max, "{t}");
    }
    assert_eq!(ScalarValue::min(&DataType::Utf8), None);
    assert_eq!(ScalarValue::max(&DataType::Interval(IntervalUnit::DayTime)), None);
}

#[test]
fn plain_numbers_come_only_from_their_own_kinds() {
    assert_eq!(i32::try_from(ScalarValue::Date32(Some(3))).expect("days"), 3);
    assert_eq!(i32::try_from(ScalarValue::Time32Millisecond(Some(4))).expect("ms"), 4);
    assert!(i32::try_from(ScalarValue::Utf8(Some("3".into()))).is_err());
    assert_eq!(i64::try_from(ScalarValue::TimestampSecond(Some(5), None)).expect("s"), 5);
    assert_eq!(i64::try_from(ScalarValue::Time64Nanosecond(Some(6))).expect("ns"), 6);
    assert!(i64::try_from(ScalarValue::Int32(Some(1))).is_err());
    assert!(i128::try_from(ScalarValue::Int8(Some(1))).is_err());
    assert_eq!(
        i256::try_from(ScalarValue::Decimal256(Some(i256::from_i128(7)), 40, 0)).expect("i256"),
        i256::from_i128(7)
    );
    assert!(i256::try_from(ScalarValue::Decimal128(Some(7), 10, 0)).is_err());
    assert!(u8::try_from(ScalarValue::Int8(Some(1))).is_err());
}

#[test]
fn the_rarer_kinds_print_as_the_original_prints_them() {
    // Dates past the calendar print as nothing.
    assert_eq!(ScalarValue::Date32(Some(i32::MAX)).to_string(), "");
    assert_eq!(ScalarValue::Date64(Some(i64::MIN)).to_string(), "");
    assert_eq!(ScalarValue::Date64(Some(86_400_000)).to_string(), "1970-01-02");
    let inner = ScalarStructBuilder::new()
        .with_scalar(Field::new("b", DataType::Int32, true), ScalarValue::Int32(Some(1)))
        .build()
        .expect("inner");
    let outer = ScalarStructBuilder::new()
        .with_scalar(Field::new("a", inner.data_type(), true), inner)
        .build()
        .expect("outer");
    assert_eq!(outer.to_string(), "{a:{b:1}}");
    let map_type = map_of(1).data_type();
    assert_eq!(ScalarValue::try_from(&map_type).expect("a null map").to_string(), "NULL");
    assert_eq!(map_of(1).to_string(), "[{k:0}]");
    let u = union("b", Some(ScalarValue::Utf8(Some("u".into()))));
    assert_eq!(u.to_string(), "1:u");
    assert_eq!(format!("{u:?}"), "Union 1:u");
    assert_eq!(union("b", None).to_string(), "NULL");
    assert_eq!(format!("{:?}", union("b", None)), "Union(NULL)");
    let empty_struct = ScalarValue::try_from(&DataType::Struct(Fields::empty())).expect("a null");
    assert!(empty_struct.is_null());
}

#[test]
fn days_widen_to_microseconds_and_more_temporal_kinds_give_plain_numbers() {
    assert_eq!(
        date_to_timestamp_multiplier(&DataType::Date32, &ts(TimeUnit::Microsecond)),
        Some(86_400_000_000)
    );
    assert_eq!(i32::try_from(ScalarValue::Time32Second(Some(3))).expect("s"), 3);
    for value in [
        ScalarValue::Date64(Some(5)),
        ScalarValue::Time64Microsecond(Some(5)),
        ScalarValue::TimestampNanosecond(Some(5), None),
        ScalarValue::TimestampMicrosecond(Some(5), None),
        ScalarValue::TimestampMillisecond(Some(5), None),
    ] {
        assert_eq!(i64::try_from(value.clone()).expect("a number"), 5, "{value:?}");
    }
}

#[test]
fn a_run_end_value_weighs_compacts_and_prints_as_its_value() {
    let mut runs = run_end(DataType::Int32, ScalarValue::Int64(Some(4)));
    assert!(runs.size() > ScalarValue::Int64(Some(4)).size());
    runs.compact();
    assert_eq!(runs, run_end(DataType::Int32, ScalarValue::Int64(Some(4))));
    assert_eq!(runs.to_string(), "4");
    let mut empty = union("b", None);
    empty.compact();
    assert_eq!(empty, union("b", None));
}

#[test]
fn decimals_of_another_precision_or_scale_make_no_array() {
    let pairs = [
        (ScalarValue::Decimal32(Some(1), 5, 2), ScalarValue::Decimal32(Some(1), 6, 2)),
        (ScalarValue::Decimal64(Some(1), 10, 2), ScalarValue::Decimal64(Some(1), 10, 3)),
        (
            ScalarValue::Decimal256(Some(i256::from_i128(1)), 40, 2),
            ScalarValue::Decimal256(Some(i256::from_i128(1)), 40, 3),
        ),
        (
            ScalarValue::Decimal256(Some(i256::from_i128(1)), 40, 2),
            ScalarValue::Decimal256(Some(i256::from_i128(1)), 41, 2),
        ),
    ];
    for (first, second) in pairs {
        assert!(ScalarValue::iter_to_array([first.clone(), second]).is_err(), "{first:?}");
    }
}

#[test]
fn decimals_of_another_scale_or_precision_of_the_narrow_kinds_make_no_array() {
    let pairs = [
        (ScalarValue::Decimal32(Some(1), 5, 2), ScalarValue::Decimal32(Some(1), 5, 3)),
        (ScalarValue::Decimal64(Some(1), 10, 2), ScalarValue::Decimal64(Some(1), 11, 2)),
    ];
    for (first, second) in pairs {
        assert!(ScalarValue::iter_to_array([first.clone(), second]).is_err(), "{first:?}");
    }
}

#[test]
fn a_float_distance_past_the_widest_count_is_none() {
    let far = ScalarValue::Float64(Some(1e30));
    assert_eq!(far.distance_u64(&ScalarValue::Float64(Some(0.0))), None);
    let near = ScalarValue::Float32(Some(2.4));
    assert_eq!(near.distance_u64(&ScalarValue::Float32(Some(0.0))), Some(2));
}

#[test]
fn maps_of_other_row_counts_and_runs_of_other_value_fields_differ() {
    assert_ne!(map_of(1), map_of(2));
    let int = ScalarValue::Int32(Some(1));
    let nullable = run_end(DataType::Int32, int.clone());
    let required = ScalarValue::RunEndEncoded(
        Rc::new(Field::new("run_ends", DataType::Int32, false)),
        Rc::new(Field::new("values", DataType::Int32, false)),
        Box::new(int),
    );
    assert_ne!(nullable, required);
    assert_eq!(nullable.partial_cmp(&required), None);
}

#[test]
fn null_values_come_back_from_their_arrays_as_nulls_of_their_kind() {
    let nulls = [
        ScalarValue::Decimal32(None, 5, 2),
        ScalarValue::Decimal64(None, 10, 2),
        ScalarValue::Decimal128(None, 20, 2),
        ScalarValue::Decimal256(None, 40, 2),
        ScalarValue::FixedSizeBinary(3, None),
        ScalarValue::Dictionary(Box::new(DataType::Int8), Box::new(ScalarValue::Int32(None))),
    ];
    for null in nulls {
        let array = null.to_array().expect("an array of one null");
        let back = ScalarValue::try_from_array(&array, 0).expect("the value");
        assert_eq!(back, null);
        assert!(back.is_null(), "{back:?}");
    }
}
