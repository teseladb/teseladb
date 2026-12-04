// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::arrow_error;
use crate::assert_or_internal_err;
use crate::common::error::_internal_err as internal_err;
use crate::common::float_semantics::{has_float_leaf, normalize_floats};
use crate::common::{Result, ScalarValue};
use crate::expr_common::columnar_value::ColumnarValue;
use crate::expr_common::operator::Operator;
use std::rc::Rc;
use teseladb_columns::array::BooleanArray;
use teseladb_columns::array::{Array, ArrayRef, Datum, make_array, make_comparator};
use teseladb_columns::buffer::{BooleanBuffer, NullBuffer};
use teseladb_columns::compute::kernels::cmp::{
    distinct, eq, gt, gt_eq, lt, lt_eq, neq, not_distinct,
};
use teseladb_columns::compute::{SortOptions, ilike, like, nilike, nlike};
use teseladb_columns::datatypes::DataType;
use teseladb_columns::error::ArrowError;

/// Applies a binary [`Datum`] kernel `f` to `lhs` and `rhs`
pub fn apply(
    lhs: &ColumnarValue,
    rhs: &ColumnarValue,
    f: impl Fn(&dyn Datum, &dyn Datum) -> Result<ArrayRef, ArrowError>,
) -> Result<ColumnarValue> {
    match (&lhs, &rhs) {
        (ColumnarValue::Array(left), ColumnarValue::Array(right)) => {
            Ok(ColumnarValue::Array(f(&left.as_ref(), &right.as_ref())?))
        }
        (ColumnarValue::Scalar(left), ColumnarValue::Array(right)) => {
            Ok(ColumnarValue::Array(f(&left.to_scalar()?, &right.as_ref())?))
        }
        (ColumnarValue::Array(left), ColumnarValue::Scalar(right)) => {
            Ok(ColumnarValue::Array(f(&left.as_ref(), &right.to_scalar()?)?))
        }
        (ColumnarValue::Scalar(left), ColumnarValue::Scalar(right)) => {
            let array = f(&left.to_scalar()?, &right.to_scalar()?)?;
            let scalar = ScalarValue::try_from_array(array.as_ref(), 0)?;
            Ok(ColumnarValue::Scalar(scalar))
        }
    }
}

/// Applies a binary [`Datum`] comparison operator `op` to `lhs` and `rhs`
pub fn apply_cmp(op: Operator, lhs: &ColumnarValue, rhs: &ColumnarValue) -> Result<ColumnarValue> {
    if lhs.data_type().is_nested() {
        apply_cmp_for_nested(op, lhs, rhs)
    } else {
        let f = match op {
            Operator::Eq => eq,
            Operator::NotEq => neq,
            Operator::Lt => lt,
            Operator::LtEq => lt_eq,
            Operator::Gt => gt,
            Operator::GtEq => gt_eq,
            Operator::IsDistinctFrom => distinct,
            Operator::IsNotDistinctFrom => not_distinct,

            Operator::LikeMatch => like,
            Operator::ILikeMatch => ilike,
            Operator::NotLikeMatch => nlike,
            Operator::NotILikeMatch => nilike,

            _ => {
                return internal_err!("Invalid compare operator: {}", op);
            }
        };

        // Arrow's comparison kernels use IEEE 754 totalOrder semantics for
        // floats, which treats `-0.0` and `+0.0` as distinct. Normalize float
        // operands so SQL semantics (`+0.0 == -0.0`) hold. No-op for
        // non-float types. A column of floats against one value is compared
        // as it is, with the zero the comparison needs as the value.
        let (lhs, rhs) = match floats_against_a_value(op, lhs, rhs) {
            Some(sides) => sides,
            None => (normalize_cmp_input(lhs), normalize_cmp_input(rhs)),
        };
        apply(&lhs, &rhs, |l, r| Ok(Rc::new(f(l, r)?)))
    }
}

fn normalize_cmp_input(cv: &ColumnarValue) -> ColumnarValue {
    match cv {
        ColumnarValue::Array(a) => {
            looked_through(a);
            ColumnarValue::Array(normalize_floats(a))
        }
        ColumnarValue::Scalar(s) => ColumnarValue::Scalar(s.clone().normalize()),
    }
}

#[cfg(test)]
thread_local! {
    /// The columns of floats this thread's comparisons looked through for their zeros below zero
    /// ([`looked_through`]).
    static LOOKED_THROUGH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a column of floats looked through for its zeros below zero before a comparison.
#[inline]
fn looked_through(_column: &ArrayRef) {
    #[cfg(test)]
    if has_float_leaf(_column.data_type()) {
        LOOKED_THROUGH.with(|columns| columns.set(columns.get() + 1));
    }
}

/// The two sides of the comparison `op` of a column of floats with one value, as the kernels take them, when
/// the column gives the answers of SQL as it is; `None` when the comparison is another one, or has to look
/// through the column.
///
/// The kernels order the floats by their bits, with the zero below zero before the other, and SQL holds the two
/// equal: a column is looked through for its zeros below zero before it is compared, and copied without them
/// when it has one. Against one value that look is not needed. A value that is not a zero has both zeros on the
/// same side, so the column answers as it is. Against a zero, the column is under it, or at least it, when it is
/// so of the zero below zero; and at most it, or over it, when it is so of the other. Only whether a column is
/// equal to a zero asks of both. The look was 5.8 % of the CPU of a join without an equality that compares a
/// million scores with the two ends of ten ranges (025 campaign, profiled pass `g9-all`), and 0.12 of the 0.31
/// ns a value of a comparison (example `compare_floor` of `teseladb-sqlexec`).
fn floats_against_a_value(
    op: Operator,
    lhs: &ColumnarValue,
    rhs: &ColumnarValue,
) -> Option<(ColumnarValue, ColumnarValue)> {
    let (column, value, value_at_right) = match (lhs, rhs) {
        (ColumnarValue::Array(column), ColumnarValue::Scalar(value)) => (column, value, true),
        (ColumnarValue::Scalar(value), ColumnarValue::Array(column)) => (column, value, false),
        _ => return None,
    };
    // What the column is asked of the value: `value < column` asks whether the column is over it.
    let asked = if value_at_right { op } else { op.swap()? };
    let ordered = matches!(asked, Operator::Lt | Operator::LtEq | Operator::Gt | Operator::GtEq);
    let equality = matches!(
        asked,
        Operator::Eq | Operator::NotEq | Operator::IsDistinctFrom | Operator::IsNotDistinctFrom
    );
    if !ordered && !equality {
        return None;
    }
    let zero = match (column.data_type(), value) {
        (DataType::Float64, ScalarValue::Float64(value)) => value.is_some_and(|v| v == 0.0),
        (DataType::Float32, ScalarValue::Float32(value)) => value.is_some_and(|v| v == 0.0),
        _ => return None,
    };
    // Under a zero and at least a zero are asked of the zero below zero.
    let of_the_lower = matches!(asked, Operator::Lt | Operator::GtEq);
    let value = match (zero, equality, value) {
        (false, _, value) => value.clone(),
        (true, true, _) => return None,
        (true, false, ScalarValue::Float32(_)) => {
            ScalarValue::Float32(Some(if of_the_lower { -0.0 } else { 0.0 }))
        }
        (true, false, _) => ScalarValue::Float64(Some(if of_the_lower { -0.0 } else { 0.0 })),
    };
    let (column, value) = (ColumnarValue::Array(Rc::clone(column)), ColumnarValue::Scalar(value));
    Some(if value_at_right { (column, value) } else { (value, column) })
}

/// Applies a binary [`Datum`] comparison operator `op` to `lhs` and `rhs` for nested type like
/// List, FixedSizeList, LargeList, Struct, Union, Map, or a dictionary of a nested type
pub fn apply_cmp_for_nested(
    op: Operator,
    lhs: &ColumnarValue,
    rhs: &ColumnarValue,
) -> Result<ColumnarValue> {
    let left_data_type = lhs.data_type();
    let right_data_type = rhs.data_type();

    assert_or_internal_err!(
        matches!(
            op,
            Operator::Eq
                | Operator::NotEq
                | Operator::Lt
                | Operator::Gt
                | Operator::LtEq
                | Operator::GtEq
                | Operator::IsDistinctFrom
                | Operator::IsNotDistinctFrom
        ) && left_data_type.equals_datatype(&right_data_type),
        "invalid operator or data type mismatch for nested data, op {op} left {left_data_type}, right {right_data_type}",
    );

    apply(lhs, rhs, |l, r| Ok(Rc::new(compare_op_for_nested(op, l, r)?)))
}

/// Compare with eq with either nested or non-nested
pub fn compare_with_eq(lhs: &dyn Datum, rhs: &dyn Datum, is_nested: bool) -> Result<BooleanArray> {
    if is_nested {
        compare_op_for_nested(Operator::Eq, lhs, rhs)
    } else {
        eq(lhs, rhs).map_err(|e| arrow_error!(e))
    }
}

fn normalize_nested_float_zero(array: &dyn Array) -> Option<ArrayRef> {
    has_float_leaf(array.data_type()).then(|| normalize_floats(&make_array(array.to_data())))
}

/// Compare on nested type List, Struct, and so on
pub fn compare_op_for_nested(
    op: Operator,
    lhs: &dyn Datum,
    rhs: &dyn Datum,
) -> Result<BooleanArray> {
    let (l, is_l_scalar) = lhs.get();
    let (r, is_r_scalar) = rhs.get();
    let l_norm = normalize_nested_float_zero(l);
    let r_norm = normalize_nested_float_zero(r);
    let l = l_norm.as_deref().unwrap_or(l);
    let r = r_norm.as_deref().unwrap_or(r);
    let l_len = l.len();
    let r_len = r.len();

    assert_or_internal_err!(l_len == r_len || is_l_scalar || is_r_scalar, "len mismatch");

    let len = match is_l_scalar {
        true => r_len,
        false => l_len,
    };

    // fast path, if compare with one null and operator is not 'distinct', then we can return null array directly
    if !matches!(op, Operator::IsDistinctFrom | Operator::IsNotDistinctFrom)
        && (is_l_scalar && l.null_count() == 1 || is_r_scalar && r.null_count() == 1)
    {
        return Ok(BooleanArray::new_null(len));
    }

    // TODO: make SortOptions configurable we choose the default behaviour which has null-first that
    // follow spark's behaviour
    let cmp = make_comparator(l, r, SortOptions::default())?;

    let cmp_with_op = |i, j| match op {
        Operator::Eq | Operator::IsNotDistinctFrom => cmp(i, j).is_eq(),
        Operator::Lt => cmp(i, j).is_lt(),
        Operator::Gt => cmp(i, j).is_gt(),
        Operator::LtEq => !cmp(i, j).is_gt(),
        Operator::GtEq => !cmp(i, j).is_lt(),
        Operator::NotEq | Operator::IsDistinctFrom => !cmp(i, j).is_eq(),
        _ => unreachable!("unexpected operator found"),
    };

    let values = match (is_l_scalar, is_r_scalar) {
        (false, false) => BooleanBuffer::collect_bool(len, |i| cmp_with_op(i, i)),
        (true, false) => BooleanBuffer::collect_bool(len, |i| cmp_with_op(0, i)),
        (false, true) => BooleanBuffer::collect_bool(len, |i| cmp_with_op(i, 0)),
        (true, true) => std::iter::once(cmp_with_op(0, 0)).collect(),
    };

    // Distinct understand how to compare with NULL
    // i.e NULL is distinct from NULL -> false
    if matches!(op, Operator::IsDistinctFrom | Operator::IsNotDistinctFrom) {
        Ok(BooleanArray::new(values, None))
    } else {
        // If one of the side is NULL, we return NULL
        // i.e. NULL eq NULL -> NULL
        // For nested comparisons, we need to ensure the null buffer matches the result length
        let nulls = match (is_l_scalar, is_r_scalar) {
            (false, false) | (true, true) => NullBuffer::union(l.nulls(), r.nulls()),
            (true, false) => {
                // When left is null-scalar and right is array, expand left nulls to match result length
                match l.nulls().filter(|nulls| nulls.is_null(0)) {
                    Some(_) => Some(NullBuffer::new_null(len)), // Left scalar is null
                    None => r.nulls().cloned(),                 // Left scalar is non-null
                }
            }
            (false, true) => {
                // When right is null-scalar and left is array, expand right nulls to match result length
                match r.nulls().filter(|nulls| nulls.is_null(0)) {
                    Some(_) => Some(NullBuffer::new_null(len)), // Right scalar is null
                    None => l.nulls().cloned(),                 // Right scalar is non-null
                }
            }
        };
        Ok(BooleanArray::new(values, nulls))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_columns::array::{Float32Array, Float64Array};

    /// The comparison as it was made before: both sides without their zeros below zero, then the kernel.
    fn looking_through(op: Operator, lhs: &ColumnarValue, rhs: &ColumnarValue) -> ArrayRef {
        let side = |side: &ColumnarValue| match side {
            ColumnarValue::Array(column) => ColumnarValue::Array(normalize_floats(column)),
            ColumnarValue::Scalar(value) => ColumnarValue::Scalar(value.clone().normalize()),
        };
        let kernel = match op {
            Operator::Eq => eq,
            Operator::NotEq => neq,
            Operator::Lt => lt,
            Operator::LtEq => lt_eq,
            Operator::Gt => gt,
            Operator::GtEq => gt_eq,
            Operator::IsDistinctFrom => distinct,
            _ => not_distinct,
        };
        apply(&side(lhs), &side(rhs), |l, r| Ok(Rc::new(kernel(l, r)?)))
            .expect("compared")
            .into_array(0)
            .expect("the answers of a column")
    }

    const OPERATORS: [Operator; 8] = [
        Operator::Lt,
        Operator::LtEq,
        Operator::Gt,
        Operator::GtEq,
        Operator::Eq,
        Operator::NotEq,
        Operator::IsDistinctFrom,
        Operator::IsNotDistinctFrom,
    ];

    /// Compares `column` with each of `values` by every operator and with the value at either side: the answers
    /// are those of the column looked through first, and it is looked through only to be told equal to a zero.
    fn compare_with_each(column: &ArrayRef, values: &[ScalarValue]) {
        for value in values {
            let zero = matches!(value, ScalarValue::Float64(Some(v)) if *v == 0.0)
                || matches!(value, ScalarValue::Float32(Some(v)) if *v == 0.0);
            for op in OPERATORS {
                for value_at_right in [true, false] {
                    let (column, value) = (
                        ColumnarValue::Array(Rc::clone(column)),
                        ColumnarValue::Scalar(value.clone()),
                    );
                    let (lhs, rhs) =
                        if value_at_right { (&column, &value) } else { (&value, &column) };
                    let expected = looking_through(op, lhs, rhs);
                    let before = LOOKED_THROUGH.with(std::cell::Cell::get);
                    let answers = apply_cmp(op, lhs, rhs)
                        .expect("compared")
                        .into_array(0)
                        .expect("the answers of a column");
                    let looked = LOOKED_THROUGH.with(std::cell::Cell::get) - before;
                    assert_eq!(
                        &answers,
                        &expected,
                        "{op} with {value:?} at the {}",
                        if value_at_right { "right" } else { "left" }
                    );
                    let equality = !matches!(
                        op,
                        Operator::Lt | Operator::LtEq | Operator::Gt | Operator::GtEq
                    );
                    assert_eq!(
                        looked,
                        u64::from(zero && equality),
                        "{op} with {value:?} looked through its column {looked} times"
                    );
                }
            }
        }
    }

    #[test]
    fn a_column_of_floats_against_a_value_is_not_looked_through_for_its_zeros() {
        let doubles: ArrayRef = Rc::new(Float64Array::from(vec![
            Some(-0.0),
            Some(0.0),
            Some(1.5),
            Some(-1.5),
            Some(f64::NAN),
            Some(-f64::NAN),
            None,
            Some(f64::INFINITY),
            Some(f64::NEG_INFINITY),
            Some(f64::MIN_POSITIVE),
            Some(-f64::MIN_POSITIVE),
        ]));
        let values: Vec<ScalarValue> = [
            Some(0.0),
            Some(-0.0),
            Some(1.5),
            Some(-1.5),
            Some(f64::NAN),
            Some(-f64::NAN),
            Some(f64::NEG_INFINITY),
            None,
        ]
        .into_iter()
        .map(ScalarValue::Float64)
        .collect();
        compare_with_each(&doubles, &values);

        let singles: ArrayRef = Rc::new(Float32Array::from(vec![
            Some(-0.0),
            Some(0.0),
            Some(2.5),
            Some(-2.5),
            Some(f32::NAN),
            Some(-f32::NAN),
            None,
        ]));
        let values: Vec<ScalarValue> = [Some(0.0), Some(-0.0), Some(2.5), Some(f32::NAN), None]
            .into_iter()
            .map(ScalarValue::Float32)
            .collect();
        compare_with_each(&singles, &values);
    }

    #[test]
    fn two_columns_of_floats_are_looked_through_before_they_are_compared() {
        let left: ArrayRef = Rc::new(Float64Array::from(vec![-0.0, 0.0, 1.0]));
        let right: ArrayRef = Rc::new(Float64Array::from(vec![0.0, -0.0, 1.0]));
        let (lhs, rhs) = (ColumnarValue::Array(left), ColumnarValue::Array(right));
        let before = LOOKED_THROUGH.with(std::cell::Cell::get);
        let answers =
            apply_cmp(Operator::Eq, &lhs, &rhs).expect("compared").into_array(3).expect("answers");
        assert_eq!(LOOKED_THROUGH.with(std::cell::Cell::get) - before, 2);
        let expected: ArrayRef = Rc::new(BooleanArray::from(vec![true, true, true]));
        assert_eq!(&answers, &expected);
    }
}
