//! Arithmetic at the edges of its types (025 T043, T212): negation of small integers and of kinds that have none,
//! dates moved past the calendar by every kind of interval, and intervals scaled by fractions past their range —
//! as the original's numeric kernels answer.

use teseladb_columns::array::{
    Array, ArrayRef, Date32Array, Date64Array, Float64Array, Int8Array, Int16Array,
    IntervalDayTimeArray, IntervalMonthDayNanoArray, IntervalYearMonthArray, StringArray,
};
use teseladb_columns::compute::arith::numeric::{add, mul, neg, neg_wrapping, sub};
use teseladb_columns::datatypes::{IntervalDayTime, IntervalMonthDayNano};

#[test]
fn small_integers_negate_and_kinds_without_a_sign_are_refused() {
    let negated = neg(&Int8Array::from(vec![1, -5])).expect("negated");
    assert_eq!(negated.as_any().downcast_ref::<Int8Array>().expect("i8").values(), &[-1, 5]);
    let negated = neg(&Int16Array::from(vec![300])).expect("negated");
    assert_eq!(negated.as_any().downcast_ref::<Int16Array>().expect("i16").value(0), -300);
    assert!(neg(&Int8Array::from(vec![i8::MIN])).is_err(), "the least i8 has no opposite");
    let wrapped = neg_wrapping(&Int8Array::from(vec![i8::MIN])).expect("wrapped");
    assert_eq!(wrapped.as_any().downcast_ref::<Int8Array>().expect("i8").value(0), i8::MIN);
    let error = neg(&StringArray::from(vec!["a"])).expect_err("texts have no sign").to_string();
    assert!(error.contains("Invalid arithmetic operation: !Utf8"), "{error}");
}

#[test]
fn a_date_moved_past_the_calendar_is_an_overflow() {
    let far32: ArrayRef = std::rc::Rc::new(Date32Array::from(vec![i32::MAX]));
    let far64: ArrayRef = std::rc::Rc::new(Date64Array::from(vec![i64::MAX]));
    let year: ArrayRef = std::rc::Rc::new(IntervalYearMonthArray::from(vec![1_200]));
    let day_time: ArrayRef =
        std::rc::Rc::new(IntervalDayTimeArray::from(vec![IntervalDayTime::new(1_000_000, 0)]));
    let month_day_nano: ArrayRef =
        std::rc::Rc::new(IntervalMonthDayNanoArray::from(vec![IntervalMonthDayNano::new(
            1_200, 1_000_000, 0,
        )]));
    for date in [&far32, &far64] {
        for interval in [&year, &day_time, &month_day_nano] {
            let error = add(date, interval).expect_err("past the calendar").to_string();
            assert!(error.contains("Date arithmetic overflow"), "{error}");
        }
    }
    let early32: ArrayRef = std::rc::Rc::new(Date32Array::from(vec![i32::MIN]));
    let early64: ArrayRef = std::rc::Rc::new(Date64Array::from(vec![i64::MIN]));
    for date in [&early32, &early64] {
        for interval in [&year, &day_time, &month_day_nano] {
            let error = sub(date, interval).expect_err("before the calendar").to_string();
            assert!(error.contains("Date arithmetic overflow"), "{error}");
        }
    }
}

#[test]
fn an_interval_scaled_past_its_range_by_a_fraction_overflows() {
    let interval = |months, days| -> ArrayRef {
        std::rc::Rc::new(IntervalMonthDayNanoArray::from(vec![IntervalMonthDayNano::new(
            months, days, 0,
        )]))
    };
    let factor = |f: f64| -> ArrayRef { std::rc::Rc::new(Float64Array::from(vec![f])) };
    let error = mul(&interval(1, 0), &factor(3.0e9 + 0.5)).expect_err("months").to_string();
    assert!(error.contains("months"), "{error}");
    let error = mul(&interval(0, i32::MAX), &factor(1.5)).expect_err("days").to_string();
    assert!(error.contains("days"), "{error}");
    let error = mul(&interval(0, 1), &factor(f64::NAN)).expect_err("not a number").to_string();
    assert!(error.contains("Overflow"), "{error}");
    // A whole factor past the integers scales nothing it cannot hold.
    assert!(mul(&interval(0, 0), &factor(1.0e30)).is_ok());
    let half = mul(&interval(2, 4), &factor(0.5)).expect("halved");
    let half = half.as_any().downcast_ref::<IntervalMonthDayNanoArray>().expect("intervals");
    assert_eq!((half.value(0).months, half.value(0).days), (1, 2));
}
