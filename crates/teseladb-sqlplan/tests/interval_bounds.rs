//! The bounds the planner propagates through comparisons and the operators it refuses (025 T043, T212): a strict
//! "greater than" moves each bound by one unit of its type, whatever the type; intervals of different types are not
//! compared; logical operators over unknown truth give either truth; and an interval that may be null keeps its type.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, IntervalDayTime, IntervalMonthDayNano};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::Operator;
use teseladb_sqlplan::expr_common::interval_arithmetic::{
    Interval, NullableInterval, apply_operator, satisfy_greater,
};

fn between(lower: ScalarValue, upper: ScalarValue) -> Interval {
    Interval::try_new(lower, upper).expect("the lower bound under the upper one")
}

/// Values of `0`, `1`, `9` and `10` units of each kind whose unit a strict comparison steps by.
fn kinds() -> Vec<[ScalarValue; 4]> {
    let tz: Option<Rc<str>> = Some("UTC".into());
    let i64s = |make: &dyn Fn(i64) -> ScalarValue| [make(0), make(1), make(9), make(10)];
    vec![
        i64s(&|v| ScalarValue::DurationSecond(Some(v))),
        i64s(&|v| ScalarValue::DurationMillisecond(Some(v))),
        i64s(&|v| ScalarValue::DurationMicrosecond(Some(v))),
        i64s(&|v| ScalarValue::DurationNanosecond(Some(v))),
        i64s(&|v| ScalarValue::TimestampSecond(Some(v), tz.clone())),
        i64s(&|v| ScalarValue::TimestampMillisecond(Some(v), None)),
        i64s(&|v| ScalarValue::TimestampMicrosecond(Some(v), None)),
        i64s(&|v| ScalarValue::TimestampNanosecond(Some(v), None)),
        [0, 1, 9, 10].map(|v| ScalarValue::IntervalYearMonth(Some(v))),
        [0, 1, 9, 10].map(|v| ScalarValue::IntervalDayTime(Some(IntervalDayTime::new(0, v)))),
        [0, 1, 9, 10].map(|v| {
            ScalarValue::IntervalMonthDayNano(Some(IntervalMonthDayNano::new(0, 0, v.into())))
        }),
    ]
}

#[test]
fn a_strict_greater_than_moves_each_bound_by_one_unit_of_its_type() -> Result<()> {
    for [zero, one, nine, ten] in kinds() {
        let left = between(zero.clone(), ten.clone());
        let right = between(zero.clone(), ten.clone());
        let (new_left, new_right) = satisfy_greater(&left, &right, true)?.expect("feasible");
        assert_eq!(new_left.lower(), &one, "{zero:?}");
        assert_eq!(new_right.upper(), &nine, "{zero:?}");
        // Not strict, the bounds stay.
        let (loose_left, loose_right) = satisfy_greater(&left, &right, false)?.expect("feasible");
        assert_eq!((loose_left.lower(), loose_right.upper()), (&zero, &ten));
        // Touching intervals meet in one value only when the comparison is not strict.
        let low = between(zero.clone(), one.clone());
        let high = between(one.clone(), ten.clone());
        assert!(satisfy_greater(&low, &high, true)?.is_none());
        let (a, b) = satisfy_greater(&low, &high, false)?.expect("one value");
        assert_eq!((a.lower(), b.upper()), (&one, &one));
    }
    Ok(())
}

#[test]
fn intervals_of_different_types_are_not_compared() {
    let ints = between(ScalarValue::Int32(Some(1)), ScalarValue::Int32(Some(2)));
    let longs = between(ScalarValue::Int64(Some(1)), ScalarValue::Int64(Some(2)));
    let texts = between(ScalarValue::from("a"), ScalarValue::from("b"));
    assert!(ints.gt(&texts).is_err());
    assert!(ints.gt_eq(&texts).is_err());
    let truths = Interval::make(Some(false), Some(true)).expect("booleans");
    assert!(ints.equal(&truths).is_err());
    assert!(ints.intersect(&truths).is_err());
    assert!(ints.contains(&truths).is_err());
    assert!(satisfy_greater(&ints, &longs, true).is_err());
    // The operators that intervals have no meaning for are refused.
    assert!(apply_operator(&Operator::StringConcat, &ints, &ints).is_err());
}

#[test]
fn logic_over_unknown_truth_may_give_either_truth() -> Result<()> {
    let unknown = Interval::make_unbounded(&DataType::Boolean)?;
    assert_eq!(unknown.and(Interval::make(Some(true), Some(true))?)?, unknown);
    assert_eq!(unknown.or(Interval::make(Some(false), Some(false))?)?, unknown);
    let ints = between(ScalarValue::Int32(Some(1)), ScalarValue::Int32(Some(2)));
    assert!(ints.and(&ints).is_err() || ints.and(&ints).is_ok_and(|i| i == unknown));
    // The count of values of an interval of floats is known; that of an unbounded one is not.
    let floats = between(ScalarValue::Float64(Some(0.0)), ScalarValue::Float64(Some(1.0)));
    assert!(floats.cardinality().is_some());
    assert_eq!(Interval::make_unbounded(&DataType::Float64)?.cardinality(), None);
    assert_eq!(between(ScalarValue::from("a"), ScalarValue::from("b")).cardinality(), None);
    Ok(())
}

#[test]
fn an_interval_that_may_be_null_keeps_its_type_and_compares_nulls_as_false() -> Result<()> {
    let values = between(ScalarValue::Int32(Some(1)), ScalarValue::Int32(Some(3)));
    let maybe = NullableInterval::MaybeNull { values: values.clone() };
    assert_eq!(maybe.data_type(), DataType::Int32);
    assert_eq!(NullableInterval::NotNull { values }.data_type(), DataType::Int32);
    let null = NullableInterval::Null { datatype: DataType::Int32 };
    // A null is not distinct from a null.
    let distinct = null.apply_operator(&Operator::IsDistinctFrom, &null)?;
    assert_eq!(distinct.single_value(), Some(ScalarValue::Boolean(Some(false))));
    // A comparison with a null is null, of booleans.
    let compared = null.apply_operator(&Operator::Eq, &maybe)?;
    assert!(
        matches!(compared, NullableInterval::Null { datatype: DataType::Boolean }),
        "{compared}"
    );
    // Whether a null contains something is not known.
    let contained = null.contains(&maybe)?;
    assert!(matches!(contained, NullableInterval::Null { datatype: DataType::Boolean }));
    let both = maybe.contains(NullableInterval::MaybeNull {
        values: between(ScalarValue::Int32(Some(2)), ScalarValue::Int32(Some(2))),
    })?;
    assert!(matches!(both, NullableInterval::MaybeNull { .. }), "{both}");
    Ok(())
}
