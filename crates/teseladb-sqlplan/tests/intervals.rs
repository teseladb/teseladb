//! The intervals of values the planner reasons with (025 T043): the bounds of the trigonometric functions and of a
//! value that is never negative, an interval reflected around zero, one value as an interval, how much of an
//! interval a filter keeps, and how an interval that may hold null is shown.

use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr_common::interval_arithmetic::{
    Interval, NullableInterval, cardinality_ratio, satisfy_greater,
};

fn ints(lower: i64, upper: i64) -> Interval {
    Interval::make(Some(lower), Some(upper)).expect("the lower bound under the upper one")
}

fn float(value: f64) -> ScalarValue {
    ScalarValue::Float64(Some(value))
}

#[test]
fn the_bounds_of_the_trigonometric_functions_hold_pi() -> Result<()> {
    let pi = Interval::make_symmetric_pi_interval(&DataType::Float64)?;
    assert!(
        pi.lower() <= &float(-std::f64::consts::PI) && pi.upper() >= &float(std::f64::consts::PI)
    );
    assert!(pi.lower() > &float(-3.15) && pi.upper() < &float(3.15), "{pi}");
    let half = Interval::make_symmetric_half_pi_interval(&DataType::Float64)?;
    assert!(half.lower() <= &float(-std::f64::consts::FRAC_PI_2));
    assert!(half.upper() >= &float(std::f64::consts::FRAC_PI_2) && half.upper() < &float(1.58));
    let single = Interval::make_symmetric_pi_interval(&DataType::Float32)?;
    assert_eq!(single.data_type(), DataType::Float32);
    assert!(Interval::make_symmetric_pi_interval(&DataType::Utf8).is_err(), "no pi of text");
    Ok(())
}

#[test]
fn a_value_never_negative_starts_at_zero_and_has_no_end() -> Result<()> {
    let interval = Interval::make_non_negative_infinity_interval(&DataType::Int64)?;
    assert_eq!(interval.lower(), &ScalarValue::Int64(Some(0)));
    assert!(interval.upper().is_null(), "an unbounded end");
    assert_eq!(interval.cardinality(), None);
    Ok(())
}

#[test]
fn an_interval_reflected_around_zero_swaps_its_bounds() -> Result<()> {
    assert_eq!(ints(1, 5).arithmetic_negate()?, ints(-5, -1));
    assert_eq!(ints(-2, 3).arithmetic_negate()?, ints(-3, 2));
    let floats = Interval::try_new(float(0.5), float(2.0))?;
    assert_eq!(floats.arithmetic_negate()?, Interval::try_new(float(-2.0), float(-0.5))?);
    Ok(())
}

#[test]
fn one_value_is_an_interval_of_one_point() {
    let value = ScalarValue::Int64(Some(3));
    assert_eq!(Interval::from(&value), ints(3, 3));
    assert_eq!(Interval::from(value), ints(3, 3));
    assert_eq!(ints(3, 3).cardinality(), Some(1));
    assert_eq!(ints(1, 5).to_string(), "[1, 5]");
}

#[test]
fn a_filter_keeps_the_share_of_the_points_its_interval_holds() {
    assert!((cardinality_ratio(&ints(1, 10), &ints(3, 4)) - 0.2).abs() < 1e-12);
    assert!((cardinality_ratio(&ints(1, 10), &ints(1, 10)) - 1.0).abs() < 1e-12);
    let unbounded = Interval::make::<i64>(Some(1), None).expect("an open end");
    assert!((cardinality_ratio(&unbounded, &ints(1, 2)) - 1.0).abs() < 1e-12, "unknown means all");
}

#[test]
fn an_interval_that_may_hold_null_says_so() {
    let null = NullableInterval::Null { datatype: DataType::Int64 };
    let maybe = NullableInterval::MaybeNull { values: ints(1, 2) };
    let not_null = NullableInterval::NotNull { values: ints(1, 2) };
    assert_eq!(null.to_string(), "NullableInterval: {NULL}");
    assert_eq!(maybe.to_string(), "NullableInterval: [1, 2] U {NULL}");
    assert_eq!(not_null.to_string(), "NullableInterval: [1, 2]");
}

fn open_above(lower: i64) -> Interval {
    Interval::make::<i64>(Some(lower), None).expect("an open end")
}

fn open_below(upper: i64) -> Interval {
    Interval::make::<i64>(None, Some(upper)).expect("an open start")
}

#[test]
fn an_open_interval_may_or_may_not_be_greater() -> Result<()> {
    assert_eq!(open_above(1).gt_eq(ints(5, 6))?, Interval::TRUE_OR_FALSE);
    assert_eq!(ints(1, 2).gt_eq(open_below(6))?, Interval::TRUE_OR_FALSE);
    assert_eq!(ints(1, 2).gt_eq(ints(5, 6))?, Interval::FALSE);
    Ok(())
}

#[test]
fn a_greater_than_that_cannot_hold_narrows_to_nothing_or_to_one_point() -> Result<()> {
    assert_eq!(satisfy_greater(&ints(1, 5), &ints(5, 9), true)?, None);
    assert_eq!(satisfy_greater(&ints(1, 3), &ints(5, 9), false)?, None);
    assert_eq!(satisfy_greater(&ints(1, 5), &ints(5, 9), false)?, Some((ints(5, 5), ints(5, 5))));
    Ok(())
}

#[test]
fn products_and_quotients_of_open_intervals_around_zero_have_no_bounds() -> Result<()> {
    let around_zero = ints(-1, 2);
    for open in [open_below(3), open_above(-3)] {
        let product = around_zero.mul(&open)?;
        assert!(product.lower().is_null() && product.upper().is_null(), "{product}");
    }
    let unsigned = Interval::make(Some(10_u64), Some(20_u64))?;
    let divisor = Interval::make::<u64>(Some(1), None)?;
    let quotient = unsigned.div(&divisor)?;
    assert_eq!(quotient.data_type(), DataType::UInt64);
    Ok(())
}

#[test]
fn an_interval_without_bounds_has_no_single_value() {
    let unbounded = Interval::make_unbounded(&DataType::Int64).expect("unbounded");
    assert_eq!(NullableInterval::MaybeNull { values: unbounded.clone() }.single_value(), None);
    assert_eq!(NullableInterval::NotNull { values: unbounded }.single_value(), None);
    assert_eq!(
        NullableInterval::NotNull { values: ints(4, 4) }.single_value(),
        Some(ScalarValue::Int64(Some(4)))
    );
}
