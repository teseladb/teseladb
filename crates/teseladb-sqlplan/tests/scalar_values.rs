//! The scalar values of every column type (025 T043, decision (3)): what holds of each value as it holds in the
//! original — an array made of it gives it back, compares equal to it, carries its type and its nulls; the
//! constants of a numeric type and the arithmetic between its values follow the type.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Float64Type, Int32Type, IntervalUnit, TimeUnit, i256};
use teseladb_sqlplan::common::{HashMap, ScalarValue};

fn tz() -> Option<Rc<str>> {
    Some(Rc::from("UTC"))
}

/// One value of each kind the scalar holds, a null of it next to it.
fn samples() -> Vec<ScalarValue> {
    use ScalarValue as S;
    let list =
        ScalarValue::new_list_nullable(&[S::Int64(Some(1)), S::Int64(None)], &DataType::Int64);
    vec![
        S::Boolean(Some(true)),
        S::Int8(Some(-3)),
        S::Int16(Some(300)),
        S::Int32(Some(-70_000)),
        S::Int64(Some(5_000_000_000)),
        S::UInt8(Some(200)),
        S::UInt16(Some(60_000)),
        S::UInt32(Some(4_000_000_000)),
        S::UInt64(Some(u64::MAX)),
        S::Float32(Some(1.5)),
        S::Float64(Some(-2.25)),
        S::Decimal32(Some(12_345), 7, 2),
        S::Decimal64(Some(-123_456_789), 15, 3),
        S::Decimal128(Some(123_456), 10, 2),
        S::Decimal256(Some(i256::from_i128(-98_765)), 40, 5),
        S::Utf8(Some("text".into())),
        S::LargeUtf8(Some("large".into())),
        S::Utf8View(Some("view".into())),
        S::Binary(Some(vec![1, 2])),
        S::LargeBinary(Some(vec![3])),
        S::BinaryView(Some(vec![4, 5, 6])),
        S::FixedSizeBinary(2, Some(vec![7, 8])),
        S::Date32(Some(19_000)),
        S::Date64(Some(1_700_000_000_000)),
        S::Time32Second(Some(3_600)),
        S::Time32Millisecond(Some(3_600_000)),
        S::Time64Microsecond(Some(3_600_000_000)),
        S::Time64Nanosecond(Some(3_600_000_000_000)),
        S::TimestampSecond(Some(1_700_000_000), None),
        S::TimestampMillisecond(Some(1_700_000_000_000), tz()),
        S::TimestampMicrosecond(Some(1_700_000_000_000_000), None),
        S::TimestampNanosecond(Some(1_700_000_000_000_000_000), tz()),
        S::DurationSecond(Some(5)),
        S::DurationMillisecond(Some(-5)),
        S::DurationMicrosecond(Some(7)),
        S::DurationNanosecond(Some(9)),
        S::IntervalYearMonth(Some(14)),
        S::new_interval_dt(2, 3_000),
        S::new_interval_mdn(1, 2, 3),
        S::List(list),
        S::Dictionary(Box::new(DataType::Int32), Box::new(S::Utf8(Some("d".into())))),
        S::Null,
    ]
}

#[test]
fn an_array_of_a_value_gives_the_value_back_and_compares_equal_to_it() {
    for value in samples() {
        let data_type = value.data_type();
        let null = ScalarValue::try_from(&data_type).expect("a null of the type");
        assert!(null.is_null(), "{data_type}");
        for v in [&value, &null] {
            let array = v.to_array_of_size(3).unwrap_or_else(|e| panic!("{v:?}: {e}"));
            assert_eq!(array.len(), 3);
            assert_eq!(array.data_type(), &data_type, "{v:?}");
            let back = ScalarValue::try_from_array(array.as_ref(), 1).expect("the value back");
            assert_eq!(&back, v, "{data_type}");
            // The null type's array has no validity: its value equals it where the array says null.
            let equal = v.eq_array(&array, 2).expect("compared");
            assert_eq!(equal, *v != ScalarValue::Null || array.is_null(2), "{v:?}");
            assert!(v.size() >= std::mem::size_of::<ScalarValue>());
            assert_eq!(v.clone().compacted(), *v);
            let _ = format!("{v}");
            assert!(!format!("{v:?}").is_empty());
        }
        let built = ScalarValue::iter_to_array([value.clone(), null.clone(), value.clone()])
            .unwrap_or_else(|e| panic!("{value:?}: {e}"));
        let nulls = if value.is_null() { 3 } else { 1 };
        // A null type's array has no validity: its count of nulls is that of the logical nulls.
        assert_eq!(built.logical_null_count(), nulls, "{value:?}");
        assert_eq!(ScalarValue::try_from_array(built.as_ref(), 2).expect("last"), value);
        assert_eq!(value.partial_cmp(&value.clone()), value.partial_cmp(&value));
        let _ = value.distance(&value);
        let _ = value.is_unsigned();
    }
}

#[test]
fn the_constants_of_a_numeric_type_have_its_type() {
    let numeric = [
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
        DataType::Decimal32(7, 2),
        DataType::Decimal64(15, 3),
        DataType::Decimal128(10, 2),
        DataType::Decimal256(40, 5),
    ];
    for t in &numeric {
        for make in [
            ScalarValue::new_zero,
            ScalarValue::new_one,
            ScalarValue::new_ten,
            ScalarValue::new_default,
        ] {
            let v = make(t).unwrap_or_else(|e| panic!("{t}: {e}"));
            assert_eq!(&v.data_type(), t);
        }
        let min = ScalarValue::min(t).expect("a minimum");
        let max = ScalarValue::max(t).expect("a maximum");
        assert!(min < max, "{t}");
        let unsigned =
            matches!(t, DataType::UInt8 | DataType::UInt16 | DataType::UInt32 | DataType::UInt64);
        assert_eq!(ScalarValue::new_negative_one(t).is_ok(), !unsigned, "{t}");
        assert_eq!(min.is_unsigned(), unsigned);
        let one = ScalarValue::new_one(t).expect("one");
        let ten = ScalarValue::new_ten(t).expect("ten");
        let sum = one.add(&ten).expect("a sum");
        // A decimal sum or product widens its precision: compared back in the type.
        let back = |v: ScalarValue| v.cast_to(t).expect("in the type");
        assert_eq!(back(sum.sub(&ten).expect("a difference")), one, "{t}");
        assert_eq!(back(ten.mul(&one).expect("a product")), ten, "{t}");
        let _ = ten.div(&one);
        let _ = ten.rem(&one);
        // Integers overflow; floats round and decimals widen their precision.
        let integer = t.is_integer();
        assert_eq!(
            max.add_checked(&one).is_err(),
            integer,
            "{t}: the largest integer plus one overflows"
        );
        let _ = min.sub_checked(&one);
        if !unsigned {
            assert_eq!(
                one.arithmetic_negate().expect("negated"),
                ScalarValue::new_negative_one(t).expect("-1")
            );
        }
        // A decimal's distance counts the units of its scale.
        let scale = match t {
            DataType::Decimal32(_, s)
            | DataType::Decimal64(_, s)
            | DataType::Decimal128(_, s)
            | DataType::Decimal256(_, s) => u32::try_from(*s).expect("a scale"),
            _ => 0,
        };
        let distance = one.distance(&ten);
        assert!(
            distance.is_none() || distance == Some(9 * 10_usize.pow(scale)),
            "{t}: {distance:?}"
        );
    }
    for t in &[DataType::Float32, DataType::Float64] {
        for make in [
            ScalarValue::new_pi,
            ScalarValue::new_pi_upper,
            ScalarValue::new_negative_pi,
            ScalarValue::new_negative_pi_lower,
            ScalarValue::new_frac_pi_2,
            ScalarValue::new_frac_pi_2_upper,
            ScalarValue::new_neg_frac_pi_2,
            ScalarValue::new_neg_frac_pi_2_lower,
            ScalarValue::new_infinity,
            ScalarValue::new_neg_infinity,
        ] {
            assert_eq!(&make(t).expect("a constant").data_type(), t);
        }
    }
    assert!(ScalarValue::new_pi(&DataType::Int64).is_err());
}

#[test]
fn the_helpers_of_the_scalar_build_and_measure() {
    let p =
        ScalarValue::new_primitive::<Int32Type>(Some(3), &DataType::Int32).expect("a primitive");
    assert_eq!(p, ScalarValue::Int32(Some(3)));
    let none = ScalarValue::new_primitive::<Float64Type>(None, &DataType::Float64).expect("a null");
    assert!(none.is_null());
    assert_eq!(ScalarValue::new_utf8view("v"), ScalarValue::Utf8View(Some("v".into())));
    let nulls = ScalarValue::new_null_list(DataType::Int64, true, 2);
    assert!(nulls.is_null());
    let values = vec![ScalarValue::Int64(Some(1)), ScalarValue::Utf8(Some("x".into()))];
    assert!(ScalarValue::size_of_vec(&values) > 0);
    assert!(ScalarValue::size_of_vec_deque(&VecDeque::from(values.clone())) > 0);
    let mut map: HashMap<ScalarValue, u8> = HashMap::default();
    map.insert(values[0].clone(), 1);
    assert!(ScalarValue::size_of_hashmap(&map) > 0);
    let casted = ScalarValue::Int64(Some(7)).cast_to(&DataType::Utf8).expect("a cast");
    assert_eq!(casted, ScalarValue::Utf8(Some("7".into())));
    assert!(
        ScalarValue::try_new_null(&DataType::Interval(IntervalUnit::DayTime))
            .expect("null")
            .is_null()
    );
    assert!(
        ScalarValue::try_new_null(&DataType::Timestamp(TimeUnit::Second, None))
            .expect("null")
            .is_null()
    );
}
