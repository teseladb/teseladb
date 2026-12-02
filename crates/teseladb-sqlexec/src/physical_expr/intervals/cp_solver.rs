// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! The propagation of bounds through arithmetic and comparisons: given the interval of the result of an
//! operator and those of its operands, the narrower intervals the operands can take. Filters and the statistics
//! of expressions use it; the graph of a whole expression that the original builds on top of it stays out.

use super::utils::{
    convert_duration_type_to_interval, convert_interval_type_to_duration, get_inverse_op,
};

use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::Operator;
use teseladb_sqlplan::expr::interval_arithmetic::{Interval, apply_operator, satisfy_greater};
use teseladb_sqlplan::internal_err;

/// This function refines intervals `left_child` and `right_child` by applying
/// constraint propagation through `parent` via operation. The main idea is
/// that we can shrink ranges of variables x and y using parent interval p.
///
/// Assuming that x,y and p has ranges `[xL, xU]`, `[yL, yU]`, and `[pL, pU]`, we
/// apply the following operations:
/// - For plus operation, specifically, we would first do
///     - `[xL, xU]` <- (`[pL, pU]` - `[yL, yU]`) ∩ `[xL, xU]`, and then
///     - `[yL, yU]` <- (`[pL, pU]` - `[xL, xU]`) ∩ `[yL, yU]`.
/// - For minus operation, specifically, we would first do
///     - `[xL, xU]` <- (`[yL, yU]` + `[pL, pU]`) ∩ `[xL, xU]`, and then
///     - `[yL, yU]` <- (`[xL, xU]` - `[pL, pU]`) ∩ `[yL, yU]`.
/// - For multiplication operation, specifically, we would first do
///     - `[xL, xU]` <- (`[pL, pU]` / `[yL, yU]`) ∩ `[xL, xU]`, and then
///     - `[yL, yU]` <- (`[pL, pU]` / `[xL, xU]`) ∩ `[yL, yU]`.
/// - For division operation, specifically, we would first do
///     - `[xL, xU]` <- (`[yL, yU]` * `[pL, pU]`) ∩ `[xL, xU]`, and then
///     - `[yL, yU]` <- (`[xL, xU]` / `[pL, pU]`) ∩ `[yL, yU]`.
pub fn propagate_arithmetic(
    op: &Operator,
    parent: &Interval,
    left_child: &Interval,
    right_child: &Interval,
) -> Result<Option<(Interval, Interval)>> {
    let inverse_op = get_inverse_op(*op)?;
    match (left_child.data_type(), right_child.data_type()) {
        // If we have a child whose type is a time interval (i.e. DataType::Interval),
        // we need special handling since timestamp differencing results in a
        // Duration type.
        (DataType::Timestamp(..), DataType::Interval(_)) => {
            propagate_time_interval_at_right(left_child, right_child, parent, op, &inverse_op)
        }
        (DataType::Interval(_), DataType::Timestamp(..)) => {
            propagate_time_interval_at_left(left_child, right_child, parent, op, &inverse_op)
        }
        _ => {
            // First, propagate to the left:
            match apply_operator(&inverse_op, parent, right_child)?.intersect(left_child)? {
                // Left is feasible:
                Some(value) => Ok(
                    // Propagate to the right using the new left.
                    propagate_right(&value, parent, right_child, op, &inverse_op)?
                        .map(|right| (value, right)),
                ),
                // If the left child is infeasible, short-circuit.
                None => Ok(None),
            }
        }
    }
}

/// Compare two scalars the way runtime `Eq` does, instead of with
/// `ScalarValue`'s bit-wise equality. `ScalarValue::PartialEq` is bit-wise for
/// floats (`to_bits`), under which `-0.0 != +0.0`; runtime `Eq` normalizes
/// them via [`ScalarValue::normalize`] (see
/// `physical-expr-common/src/datum.rs`).
fn singleton_values_equal(left: &ScalarValue, right: &ScalarValue) -> bool {
    left.clone().normalize() == right.clone().normalize()
}

/// This function refines intervals `left_child` and `right_child` by applying
/// comparison propagation through `parent` via operation. The main idea is
/// that we can shrink ranges of variables x and y using parent interval p.
/// Two intervals can be ordered in 6 ways for a Gt `>` operator:
/// ```text
///                           (1): Infeasible, short-circuit
/// left:   |        ================                                               |
/// right:  |                           ========================                    |
///
///                             (2): Update both interval
/// left:   |              ======================                                   |
/// right:  |                             ======================                    |
///                                          |
///                                          V
/// left:   |                             =======                                   |
/// right:  |                             =======                                   |
///
///                             (3): Update left interval
/// left:   |                  ==============================                       |
/// right:  |                           ==========                                  |
///                                          |
///                                          V
/// left:   |                           =====================                       |
/// right:  |                           ==========                                  |
///
///                             (4): Update right interval
/// left:   |                           ==========                                  |
/// right:  |                   ===========================                         |
///                                          |
///                                          V
/// left:   |                           ==========                                  |
/// right   |                   ==================                                  |
///
///                                   (5): No change
/// left:   |                       ============================                    |
/// right:  |               ===================                                     |
///
///                                   (6): No change
/// left:   |                                    ====================               |
/// right:  |                ===============                                        |
///
///         -inf --------------------------------------------------------------- +inf
/// ```
pub fn propagate_comparison(
    op: &Operator,
    parent: &Interval,
    left_child: &Interval,
    right_child: &Interval,
) -> Result<Option<(Interval, Interval)>> {
    if parent == &Interval::TRUE {
        match op {
            Operator::Eq => left_child
                .intersect(right_child)
                .map(|result| result.map(|intersection| (intersection.clone(), intersection))),
            Operator::Gt => satisfy_greater(left_child, right_child, true),
            Operator::GtEq => satisfy_greater(left_child, right_child, false),
            Operator::Lt => {
                satisfy_greater(right_child, left_child, true).map(|t| t.map(reverse_tuple))
            }
            Operator::LtEq => {
                satisfy_greater(right_child, left_child, false).map(|t| t.map(reverse_tuple))
            }
            _ => internal_err!("The operator must be a comparison operator to propagate intervals"),
        }
    } else if parent == &Interval::FALSE {
        match op {
            Operator::Eq => {
                // `a = b` being certainly false means `a != b`, which excludes
                // at most a single point from each child. A single interval
                // cannot represent that excluded point, so returning the
                // children unchanged is a safe over-approximation. Returning
                // `None` is not: the caller reads it as infeasible, which
                // discards satisfiable ranges (see issue #19264).
                //
                // The exception is when both children are singletons that are
                // equal under the `Eq` operator's comparison semantics: then
                // `a = b` is certainly true, so `NOT(a = b)` is infeasible.
                // `ScalarValue::PartialEq` is bit-wise for floats, so
                // `singleton_values_equal` normalizes signed zero to match
                // runtime `Eq` behavior -- both when deciding whether a child
                // is a singleton and when comparing the two children.
                // `Interval::try_new` orders endpoints with `total_cmp`, so
                // `[-0.0, +0.0]` is a valid interval whose endpoints differ
                // bit-wise but denote a single `Eq`-comparable value.
                if !left_child.is_unbounded()
                    && !right_child.is_unbounded()
                    && singleton_values_equal(left_child.lower(), left_child.upper())
                    && singleton_values_equal(right_child.lower(), right_child.upper())
                    && singleton_values_equal(left_child.lower(), right_child.lower())
                {
                    Ok(None)
                } else {
                    Ok(Some((left_child.clone(), right_child.clone())))
                }
            }
            // `satisfy_greater` gives its two intervals back in the order it takes them: the comparisons that
            // pass the right child first turn the pair around, so the left child always comes first.
            Operator::Gt => {
                satisfy_greater(right_child, left_child, false).map(|t| t.map(reverse_tuple))
            }
            Operator::GtEq => {
                satisfy_greater(right_child, left_child, true).map(|t| t.map(reverse_tuple))
            }
            Operator::Lt => satisfy_greater(left_child, right_child, false),
            Operator::LtEq => satisfy_greater(left_child, right_child, true),
            _ => internal_err!("The operator must be a comparison operator to propagate intervals"),
        }
    } else {
        // Uncertainty cannot change any end-point of the intervals.
        Ok(Some((left_child.clone(), right_child.clone())))
    }
}

/// This is a subfunction of the `propagate_arithmetic` function that propagates to the right child.
fn propagate_right(
    left: &Interval,
    parent: &Interval,
    right: &Interval,
    op: &Operator,
    inverse_op: &Operator,
) -> Result<Option<Interval>> {
    match op {
        Operator::Minus => apply_operator(op, left, parent),
        Operator::Plus => apply_operator(inverse_op, parent, left),
        Operator::Divide => apply_operator(op, left, parent),
        Operator::Multiply => apply_operator(inverse_op, parent, left),
        _ => internal_err!("Interval arithmetic does not support the operator {}", op),
    }?
    .intersect(right)
}

/// During the propagation of [`Interval`] values on an [`ExprIntervalGraph`],
/// if there exists a `timestamp - timestamp` operation, the result would be
/// of type `Duration`. However, we may encounter a situation where a time interval
/// is involved in an arithmetic operation with a `Duration` type. This function
/// offers special handling for such cases, where the time interval resides on
/// the left side of the operation.
fn propagate_time_interval_at_left(
    left_child: &Interval,
    right_child: &Interval,
    parent: &Interval,
    op: &Operator,
    inverse_op: &Operator,
) -> Result<Option<(Interval, Interval)>> {
    // We check if the child's time interval(s) has a non-zero month or day field(s).
    // If so, we return it as is without propagating. Otherwise, we first convert
    // the time intervals to the `Duration` type, then propagate, and then convert
    // the bounds to time intervals again.
    let result = if let Some(duration) = convert_interval_type_to_duration(left_child) {
        match apply_operator(inverse_op, parent, right_child)?.intersect(duration)? {
            Some(value) => {
                let left = convert_duration_type_to_interval(&value);
                let right = propagate_right(&value, parent, right_child, op, inverse_op)?;
                match (left, right) {
                    (Some(left), Some(right)) => Some((left, right)),
                    _ => None,
                }
            }
            None => None,
        }
    } else {
        propagate_right(left_child, parent, right_child, op, inverse_op)?
            .map(|right| (left_child.clone(), right))
    };
    Ok(result)
}

/// During the propagation of [`Interval`] values on an [`ExprIntervalGraph`],
/// if there exists a `timestamp - timestamp` operation, the result would be
/// of type `Duration`. However, we may encounter a situation where a time interval
/// is involved in an arithmetic operation with a `Duration` type. This function
/// offers special handling for such cases, where the time interval resides on
/// the right side of the operation.
fn propagate_time_interval_at_right(
    left_child: &Interval,
    right_child: &Interval,
    parent: &Interval,
    op: &Operator,
    inverse_op: &Operator,
) -> Result<Option<(Interval, Interval)>> {
    // We check if the child's time interval(s) has a non-zero month or day field(s).
    // If so, we return it as is without propagating. Otherwise, we first convert
    // the time intervals to the `Duration` type, then propagate, and then convert
    // the bounds to time intervals again.
    let result = if let Some(duration) = convert_interval_type_to_duration(right_child) {
        match apply_operator(inverse_op, parent, &duration)?.intersect(left_child)? {
            Some(value) => propagate_right(left_child, parent, &duration, op, inverse_op)?
                .and_then(|right| convert_duration_type_to_interval(&right))
                .map(|right| (value, right)),
            None => None,
        }
    } else {
        apply_operator(inverse_op, parent, right_child)?
            .intersect(left_child)?
            .map(|value| (value, right_child.clone()))
    };
    Ok(result)
}

fn reverse_tuple<T, U>((first, second): (T, U)) -> (U, T) {
    (second, first)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    use teseladb_columns::array::types::{IntervalDayTime, IntervalMonthDayNano};

    fn nanos(value: i64) -> ScalarValue {
        ScalarValue::TimestampNanosecond(Some(value), None)
    }

    fn millis(value: i64) -> ScalarValue {
        ScalarValue::TimestampMillisecond(Some(value), None)
    }

    #[test]
    fn a_timestamp_plus_a_day_narrows_the_timestamp_and_keeps_the_interval() -> Result<()> {
        let one_day = ScalarValue::IntervalMonthDayNano(Some(IntervalMonthDayNano {
            months: 0,
            days: 1,
            nanoseconds: 321,
        }));
        let parent =
            Interval::try_new(nanos(1_602_756_672_000_000_321), nanos(1_602_843_072_000_000_321))?;
        let timestamp =
            Interval::try_new(nanos(1_602_324_672_000_000_000), nanos(1_603_188_672_000_000_000))?;
        let interval = Interval::try_new(one_day.clone(), one_day.clone())?;

        assert_eq!(
            propagate_arithmetic(&Operator::Plus, &parent, &timestamp, &interval)?,
            Some((
                Interval::try_new(
                    nanos(1_602_670_272_000_000_000),
                    nanos(1_602_756_672_000_000_000)
                )?,
                Interval::try_new(one_day.clone(), one_day)?,
            ))
        );
        Ok(())
    }

    #[test]
    fn an_interval_plus_a_timestamp_narrows_both() -> Result<()> {
        let days = |milliseconds| {
            ScalarValue::IntervalDayTime(Some(IntervalDayTime { days: 0, milliseconds }))
        };
        let parent = Interval::try_new(millis(1_602_756_672_000), millis(1_602_843_072_000))?;
        let timestamp = Interval::try_new(millis(1_602_324_672_000), millis(1_603_188_672_000))?;
        let interval = Interval::try_new(days(172_800_000), days(864_000_000))?;

        assert_eq!(
            propagate_arithmetic(&Operator::Plus, &parent, &interval, &timestamp)?,
            Some((
                Interval::try_new(days(172_800_000), days(518_400_000))?,
                Interval::try_new(millis(1_602_324_672_000), millis(1_602_670_272_000))?,
            ))
        );
        Ok(())
    }

    #[test]
    fn an_interval_with_months_beside_a_timestamp_is_kept_as_it_is() -> Result<()> {
        let month = ScalarValue::new_interval_mdn(1, 0, 0);
        let interval = Interval::try_new(month.clone(), month)?;
        let timestamp = Interval::make_unbounded(&nanos(0).data_type())?;
        let parent = Interval::try_new(nanos(0), nanos(1_000))?;

        let (left, right) = propagate_arithmetic(&Operator::Plus, &parent, &interval, &timestamp)?
            .expect("a month leaves room");
        assert_eq!(left, interval);
        assert_eq!(right.data_type(), timestamp.data_type());

        let (left, right) = propagate_arithmetic(&Operator::Plus, &parent, &timestamp, &interval)?
            .expect("a month leaves room");
        assert_eq!(left.data_type(), timestamp.data_type());
        assert_eq!(right, interval);
        Ok(())
    }

    /// A certainly false comparison narrows the children as its negation does, and gives the left child first.
    #[test]
    fn a_false_comparison_narrows_like_its_negation_with_the_left_child_first() -> Result<()> {
        let left = Interval::make(Some(0_i64), Some(10_i64))?;
        let right = Interval::make(Some(5_i64), Some(5_i64))?;
        for (op, narrowed_left) in [
            // NOT (l > r) is l <= r
            (Operator::Gt, Interval::make(Some(0_i64), Some(5_i64))?),
            // NOT (l >= r) is l < r
            (Operator::GtEq, Interval::make(Some(0_i64), Some(4_i64))?),
            // NOT (l < r) is l >= r
            (Operator::Lt, Interval::make(Some(5_i64), Some(10_i64))?),
            // NOT (l <= r) is l > r
            (Operator::LtEq, Interval::make(Some(6_i64), Some(10_i64))?),
        ] {
            assert_eq!(
                propagate_comparison(&op, &Interval::FALSE, &left, &right)?,
                Some((narrowed_left, right.clone())),
                "NOT {op}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_false_comparison_of_equal_points_is_infeasible_and_of_others_keeps_them() -> Result<()> {
        let zero = Interval::make(Some(0_i64), Some(0_i64))?;
        let one = Interval::make(Some(1_i64), Some(1_i64))?;
        assert_eq!(propagate_comparison(&Operator::Eq, &Interval::FALSE, &zero, &zero)?, None);
        assert_eq!(
            propagate_comparison(&Operator::Eq, &Interval::FALSE, &zero, &one)?,
            Some((zero.clone(), one.clone()))
        );
        let negative_zero =
            Interval::try_new(ScalarValue::Float64(Some(-0.0)), ScalarValue::Float64(Some(-0.0)))?;
        let positive_zero =
            Interval::try_new(ScalarValue::Float64(Some(0.0)), ScalarValue::Float64(Some(0.0)))?;
        assert_eq!(
            propagate_comparison(&Operator::Eq, &Interval::FALSE, &negative_zero, &positive_zero)?,
            None
        );
        Ok(())
    }

    #[test]
    fn a_false_equality_of_children_that_are_not_both_one_point_keeps_them() -> Result<()> {
        let point = Interval::make(Some(3_i64), Some(3_i64))?;
        let range = Interval::make(Some(0_i64), Some(10_i64))?;
        let unbounded = Interval::make_unbounded(&ScalarValue::Int64(Some(0)).data_type())?;
        for (left, right) in
            [(&unbounded, &point), (&point, &unbounded), (&range, &point), (&point, &range)]
        {
            assert_eq!(
                propagate_comparison(&Operator::Eq, &Interval::FALSE, left, right)?,
                Some((left.clone(), right.clone())),
                "{left} = {right}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_timestamp_plus_an_interval_of_time_only_narrows_both_through_durations() -> Result<()> {
        let hours = |n: i64| ScalarValue::new_interval_mdn(0, 0, n * 3_600_000_000_000);
        let parent =
            Interval::try_new(nanos(10 * 3_600_000_000_000), nanos(12 * 3_600_000_000_000))?;
        let timestamp = Interval::try_new(nanos(0), nanos(20 * 3_600_000_000_000))?;
        let interval = Interval::try_new(hours(1), hours(5))?;
        let (left, right) = propagate_arithmetic(&Operator::Plus, &parent, &timestamp, &interval)?
            .expect("room left");
        assert_eq!(
            left,
            Interval::try_new(nanos(5 * 3_600_000_000_000), nanos(11 * 3_600_000_000_000))?
        );
        assert_eq!(right, interval);
        // No timestamp can reach the parent: infeasible.
        let far =
            Interval::try_new(nanos(100 * 3_600_000_000_000), nanos(101 * 3_600_000_000_000))?;
        assert_eq!(propagate_arithmetic(&Operator::Plus, &far, &timestamp, &interval)?, None);
        Ok(())
    }

    #[test]
    fn a_non_comparison_operator_cannot_propagate_a_certain_result() -> Result<()> {
        let left = Interval::make(Some(0_i64), Some(10_i64))?;
        for parent in [Interval::TRUE, Interval::FALSE] {
            let err = propagate_comparison(&Operator::Plus, &parent, &left, &left)
                .expect_err("plus is no comparison");
            assert!(err.to_string().contains("must be a comparison operator"), "{err}");
        }
        assert_eq!(
            propagate_comparison(&Operator::Plus, &Interval::TRUE_OR_FALSE, &left, &left)?,
            Some((left.clone(), left))
        );
        Ok(())
    }
}
