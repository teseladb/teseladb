// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! The bounds of an interval of floats, each rounded outwards.

use std::ops::{Add, BitAnd, Sub};

use crate::common::Result;
use crate::common::ScalarValue;

/// A trait to manipulate floating-point types with bitwise operations.
/// Provides functions to convert a floating-point value to/from its bitwise
/// representation as well as utility methods to handle special values.
pub trait FloatBits {
    /// The integer type used for bitwise operations.
    type Item: Copy
        + PartialEq
        + BitAnd<Output = Self::Item>
        + Add<Output = Self::Item>
        + Sub<Output = Self::Item>;

    /// The smallest positive floating-point value representable by this type.
    const TINY_BITS: Self::Item;

    /// The smallest (in magnitude) negative floating-point value representable by this type.
    const NEG_TINY_BITS: Self::Item;

    /// A mask to clear the sign bit of the floating-point value's bitwise representation.
    const CLEAR_SIGN_MASK: Self::Item;

    /// The integer value 1, used in bitwise operations.
    const ONE: Self::Item;

    /// The integer value 0, used in bitwise operations.
    const ZERO: Self::Item;
    /// The bits of negative zero.
    const NEG_ZERO: Self::Item;

    /// Converts the floating-point value to its bitwise representation.
    fn to_bits(self) -> Self::Item;

    /// Converts the bitwise representation to the corresponding floating-point value.
    fn from_bits(bits: Self::Item) -> Self;

    /// Returns true if the floating-point value is NaN (not a number).
    fn float_is_nan(self) -> bool;

    /// Returns the positive infinity value for this floating-point type.
    fn infinity() -> Self;

    /// Returns the negative infinity value for this floating-point type.
    fn neg_infinity() -> Self;
}

impl FloatBits for f32 {
    type Item = u32;
    const TINY_BITS: u32 = 0x1; // Smallest positive f32.
    const NEG_TINY_BITS: u32 = 0x8000_0001; // Smallest (in magnitude) negative f32.
    const CLEAR_SIGN_MASK: u32 = 0x7fff_ffff;
    const ONE: Self::Item = 1;
    const ZERO: Self::Item = 0;
    const NEG_ZERO: Self::Item = 0x8000_0000;

    fn to_bits(self) -> Self::Item {
        self.to_bits()
    }

    fn from_bits(bits: Self::Item) -> Self {
        f32::from_bits(bits)
    }

    fn float_is_nan(self) -> bool {
        self.is_nan()
    }

    fn infinity() -> Self {
        f32::INFINITY
    }

    fn neg_infinity() -> Self {
        f32::NEG_INFINITY
    }
}

impl FloatBits for f64 {
    type Item = u64;
    const TINY_BITS: u64 = 0x1; // Smallest positive f64.
    const NEG_TINY_BITS: u64 = 0x8000_0000_0000_0001; // Smallest (in magnitude) negative f64.
    const CLEAR_SIGN_MASK: u64 = 0x7fff_ffff_ffff_ffff;
    const ONE: Self::Item = 1;
    const ZERO: Self::Item = 0;
    const NEG_ZERO: Self::Item = 0x8000_0000_0000_0000;

    fn to_bits(self) -> Self::Item {
        self.to_bits()
    }

    fn from_bits(bits: Self::Item) -> Self {
        f64::from_bits(bits)
    }

    fn float_is_nan(self) -> bool {
        self.is_nan()
    }

    fn infinity() -> Self {
        f64::INFINITY
    }

    fn neg_infinity() -> Self {
        f64::NEG_INFINITY
    }
}

/// Returns the next representable floating-point value greater than the input value.
///
/// This function takes a floating-point value that implements the FloatBits trait,
/// calculates the next representable value greater than the input, and returns it.
///
/// If the input value is NaN or positive infinity, the function returns the input value.
///
/// # Examples
///
/// ```
/// use teseladb_sqlplan::common::rounding::next_up;
///
/// let f: f32 = 1.0;
/// let next_f = next_up(f);
/// assert_eq!(next_f, 1.0000001);
/// ```
pub fn next_up<F: FloatBits + Copy>(float: F) -> F {
    let bits = float.to_bits();
    if float.float_is_nan() || bits == F::infinity().to_bits() {
        return float;
    }

    let abs = bits & F::CLEAR_SIGN_MASK;
    let next_bits = if bits == F::ZERO {
        F::TINY_BITS
    } else if abs == F::ZERO {
        F::ZERO
    } else if bits == abs {
        bits + F::ONE
    } else {
        bits - F::ONE
    };
    F::from_bits(next_bits)
}

/// Returns the next representable floating-point value smaller than the input value.
///
/// This function takes a floating-point value that implements the FloatBits trait,
/// calculates the next representable value smaller than the input, and returns it.
///
/// If the input value is NaN or negative infinity, the function returns the input value.
///
/// # Examples
///
/// ```
/// use teseladb_sqlplan::common::rounding::next_down;
///
/// let f: f32 = 1.0;
/// let next_f = next_down(f);
/// assert_eq!(next_f, 0.99999994);
/// ```
pub fn next_down<F: FloatBits + Copy>(float: F) -> F {
    let bits = float.to_bits();
    if float.float_is_nan() || bits == F::neg_infinity().to_bits() {
        return float;
    }

    let abs = bits & F::CLEAR_SIGN_MASK;
    let next_bits = if bits == F::ZERO {
        F::NEG_ZERO
    } else if abs == F::ZERO {
        F::NEG_TINY_BITS
    } else if bits == abs {
        bits - F::ONE
    } else {
        bits + F::ONE
    };
    F::from_bits(next_bits)
}

/// The operation a bound is the result of. It tells which way the result of the processor fell from the true one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundOperation {
    /// A sum.
    Add,
    /// A difference.
    Sub,
    /// A product.
    Mul,
    /// A quotient.
    Div,
}

/// What is left of the true result of an operation after the processor rounded it to the nearest float: over
/// zero when the true result is above the rounded one, under zero when it is below, zero when the result is
/// exact. Each is computed without error: the rest of a sum by the two sums of Knuth, and that of a product
/// and of a quotient with the fused multiplication and addition, which rounds once.
macro_rules! rest_of {
    ($float:ty, $name:ident) => {
        fn $name(lhs: $float, rhs: $float, rounded: $float, operation: BoundOperation) -> $float {
            match operation {
                BoundOperation::Add | BoundOperation::Sub => {
                    let rhs = if operation == BoundOperation::Sub { -rhs } else { rhs };
                    let part = rounded - lhs;
                    (lhs - (rounded - part)) + (rhs - part)
                }
                BoundOperation::Mul => lhs.mul_add(rhs, -rounded),
                // What the quotient leaves of the dividend has the sign of the rest when the divisor is over zero.
                BoundOperation::Div => (-rounded).mul_add(rhs, lhs) * rhs.signum(),
            }
        }
    };
}
rest_of!(f64, rest_of_f64);
rest_of!(f32, rest_of_f32);

/// Whether a sum or a difference is a zero that the processor writes with the minus sign when it rounds
/// downwards: two parts that cancel, or two zeros that are not both the positive one.
macro_rules! cancels {
    ($float:ty, $name:ident) => {
        fn $name(lhs: $float, rhs: $float, rounded: $float, operation: BoundOperation) -> bool {
            let rhs = match operation {
                BoundOperation::Add => rhs,
                BoundOperation::Sub => -rhs,
                BoundOperation::Mul | BoundOperation::Div => return false,
            };
            rounded == 0.0 && !(lhs.is_sign_positive() && rhs.is_sign_positive())
        }
    };
}
cancels!(f64, cancels_f64);
cancels!(f32, cancels_f32);

/// A float moved to the bound it stands for: up when the true result is above it and the bound is an upper one,
/// down when it is below and the bound is a lower one. A result that left the range of its type comes back to
/// the largest float of its sign when the bound must not pass it.
macro_rules! outwards {
    ($float:ty, $name:ident) => {
        fn $name<const UPPER: bool>(rounded: $float, rest: $float) -> $float {
            if rounded.is_nan() || rest.is_nan() {
                return rounded;
            }
            if rounded.is_infinite() {
                return match (UPPER, rounded > 0.0) {
                    (true, false) => <$float>::MIN,
                    (false, true) => <$float>::MAX,
                    _ => rounded,
                };
            }
            if UPPER && rest > 0.0 {
                next_up(rounded)
            } else if !UPPER && rest < 0.0 {
                next_down(rounded)
            } else {
                rounded
            }
        }
    };
}
outwards!(f64, outwards_f64);
outwards!(f32, outwards_f32);

/// Runs an operation between two bounds and gives its result rounded outwards: the smallest float that is not
/// under the true result for an upper bound, and the largest that is not over it for a lower one.
///
/// It is the result the processor gives with its rounding turned that way. The processor is left as it is: the
/// result rounded to the nearest float is moved one step when what the rounding left out says it fell short.
pub fn alter_fp_rounding_mode<const UPPER: bool, F>(
    lhs: &ScalarValue,
    rhs: &ScalarValue,
    kind: BoundOperation,
    operation: F,
) -> Result<ScalarValue>
where
    F: FnOnce(&ScalarValue, &ScalarValue) -> Result<ScalarValue>,
{
    let mut result = operation(lhs, rhs)?;
    match (&mut result, lhs, rhs) {
        (
            ScalarValue::Float64(Some(value)),
            ScalarValue::Float64(Some(l)),
            ScalarValue::Float64(Some(r)),
        ) if l.is_finite() && r.is_finite() => {
            let rest = if value.is_finite() { rest_of_f64(*l, *r, *value, kind) } else { 0.0 };
            *value = outwards_f64::<UPPER>(*value, rest);
            if !UPPER && cancels_f64(*l, *r, *value, kind) {
                *value = -0.0;
            }
        }
        (
            ScalarValue::Float32(Some(value)),
            ScalarValue::Float32(Some(l)),
            ScalarValue::Float32(Some(r)),
        ) if l.is_finite() && r.is_finite() => {
            let rest = if value.is_finite() { rest_of_f32(*l, *r, *value, kind) } else { 0.0 };
            *value = outwards_f32::<UPPER>(*value, rest);
            if !UPPER && cancels_f32(*l, *r, *value, kind) {
                *value = -0.0;
            }
        }
        _ => {}
    }
    Ok(result)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{BoundOperation, alter_fp_rounding_mode, next_down, next_up};
    use crate::common::ScalarValue;

    /// The lower and the upper bound of an operation between two floats.
    fn bounds(lhs: f64, rhs: f64, kind: BoundOperation) -> (f64, f64) {
        let run = |lhs: &ScalarValue, rhs: &ScalarValue| match kind {
            BoundOperation::Add => lhs.add_checked(rhs),
            BoundOperation::Sub => lhs.sub_checked(rhs),
            BoundOperation::Mul => lhs.mul_checked(rhs),
            BoundOperation::Div => lhs.div(rhs),
        };
        let (lhs, rhs) = (ScalarValue::from(lhs), ScalarValue::from(rhs));
        let value = |bound: ScalarValue| match bound {
            ScalarValue::Float64(Some(value)) => value,
            other => panic!("not a float: {other:?}"),
        };
        (
            value(alter_fp_rounding_mode::<false, _>(&lhs, &rhs, kind, run).unwrap()),
            value(alter_fp_rounding_mode::<true, _>(&lhs, &rhs, kind, run).unwrap()),
        )
    }

    #[test]
    fn an_exact_result_is_both_of_its_bounds() {
        assert_eq!(bounds(1.0, 2.0, BoundOperation::Add), (3.0, 3.0));
        assert_eq!(bounds(0.75, 0.5, BoundOperation::Sub), (0.25, 0.25));
        assert_eq!(bounds(1.5, 4.0, BoundOperation::Mul), (6.0, 6.0));
        assert_eq!(bounds(1.0, 4.0, BoundOperation::Div), (0.25, 0.25));
        assert_eq!(bounds(-1.0, -4.0, BoundOperation::Div), (0.25, 0.25));
    }

    #[test]
    fn a_result_that_is_not_exact_lies_between_two_floats_that_follow_one_another() {
        // The nearest float to the sum is over it, to the third it is under it, to the square it is over it.
        assert_eq!(bounds(0.1, 0.2, BoundOperation::Add), (next_down(0.1 + 0.2), 0.1 + 0.2));
        assert_eq!(bounds(1.0, 3.0, BoundOperation::Div), (1.0 / 3.0, next_up(1.0 / 3.0)));
        assert_eq!(bounds(1.0, -3.0, BoundOperation::Div), (next_down(-1.0 / 3.0), -1.0 / 3.0));
        assert_eq!(bounds(0.1, 0.1, BoundOperation::Mul), (next_down(0.1 * 0.1), 0.1 * 0.1));
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut any = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1_u64 << 40) as f64 - 4_096.0
        };
        for _ in 0..20_000 {
            let (lhs, rhs) = (any(), any());
            for kind in
                [BoundOperation::Add, BoundOperation::Sub, BoundOperation::Mul, BoundOperation::Div]
            {
                let (lower, upper) = bounds(lhs, rhs, kind);
                assert!(
                    lower == upper || next_up(lower) == upper,
                    "{lhs} {kind:?} {rhs}: {lower} {upper}"
                );
                let nearest = match kind {
                    BoundOperation::Add => lhs + rhs,
                    BoundOperation::Sub => lhs - rhs,
                    BoundOperation::Mul => lhs * rhs,
                    BoundOperation::Div => lhs / rhs,
                };
                assert!(nearest == lower || nearest == upper, "{lhs} {kind:?} {rhs}: {nearest}");
            }
        }
    }

    #[test]
    fn parts_that_cancel_give_the_zero_with_a_minus_as_their_lower_bound() {
        let signs = |(lower, upper): (f64, f64)| {
            (lower, lower.is_sign_negative(), upper, upper.is_sign_negative())
        };
        assert_eq!(signs(bounds(f64::MAX, f64::MIN, BoundOperation::Add)), (0.0, true, 0.0, false));
        assert_eq!(signs(bounds(2.5, 2.5, BoundOperation::Sub)), (0.0, true, 0.0, false));
        assert_eq!(signs(bounds(0.0, 0.0, BoundOperation::Add)), (0.0, false, 0.0, false));
        assert_eq!(signs(bounds(0.0, -0.0, BoundOperation::Add)), (0.0, true, 0.0, false));
        assert_eq!(signs(bounds(-0.0, -0.0, BoundOperation::Add)), (0.0, true, 0.0, true));
        assert_eq!(signs(bounds(0.0, 5.0, BoundOperation::Mul)), (0.0, false, 0.0, false));
    }

    #[test]
    fn a_result_past_the_range_comes_back_to_the_bound_it_must_not_pass() {
        assert_eq!(bounds(f64::MAX, f64::MAX, BoundOperation::Add), (f64::MAX, f64::INFINITY));
        assert_eq!(bounds(f64::MIN, f64::MAX, BoundOperation::Sub), (f64::NEG_INFINITY, f64::MIN));
        assert_eq!(bounds(f64::MAX, 2.0, BoundOperation::Mul), (f64::MAX, f64::INFINITY));
        let single = |upper: bool| {
            let (lhs, rhs) = (ScalarValue::from(0.1_f32), ScalarValue::from(0.2_f32));
            let run = |lhs: &ScalarValue, rhs: &ScalarValue| lhs.add_checked(rhs);
            if upper {
                alter_fp_rounding_mode::<true, _>(&lhs, &rhs, BoundOperation::Add, run).unwrap()
            } else {
                alter_fp_rounding_mode::<false, _>(&lhs, &rhs, BoundOperation::Add, run).unwrap()
            }
        };
        // In single precision the nearest float to the sum is over it.
        assert_eq!(single(true), ScalarValue::from(0.1_f32 + 0.2_f32));
        assert_eq!(single(false), ScalarValue::from(next_down(0.1_f32 + 0.2_f32)));
    }

    #[test]
    fn test_next_down() {
        let x = 1.0f64;
        // Clamp value into range [0, 1).
        let clamped = x.clamp(0.0, next_down(1.0f64));
        assert!(clamped < 1.0);
        assert_eq!(next_up(clamped), 1.0);
    }

    #[test]
    fn test_next_up_small_positive() {
        let value: f64 = 1.0;
        let result = next_up(value);
        assert_eq!(result, 1.0000000000000002);
    }

    #[test]
    fn test_next_up_small_negative() {
        let value: f64 = -1.0;
        let result = next_up(value);
        assert_eq!(result, -0.9999999999999999);
    }

    #[test]
    fn test_next_up_pos_infinity() {
        let value: f64 = f64::INFINITY;
        let result = next_up(value);
        assert_eq!(result, f64::INFINITY);
    }

    #[test]
    fn test_next_up_nan() {
        let value: f64 = f64::NAN;
        let result = next_up(value);
        assert!(result.is_nan());
    }

    #[test]
    fn test_next_down_small_positive() {
        let value: f64 = 1.0;
        let result = next_down(value);
        assert_eq!(result, 0.9999999999999999);
    }

    #[test]
    fn test_next_down_small_negative() {
        let value: f64 = -1.0;
        let result = next_down(value);
        assert_eq!(result, -1.0000000000000002);
    }

    #[test]
    fn test_next_down_neg_infinity() {
        let value: f64 = f64::NEG_INFINITY;
        let result = next_down(value);
        assert_eq!(result, f64::NEG_INFINITY);
    }

    #[test]
    fn test_next_down_nan() {
        let value: f64 = f64::NAN;
        let result = next_down(value);
        assert!(result.is_nan());
    }

    #[test]
    fn test_next_up_small_positive_f32() {
        let value: f32 = 1.0;
        let result = next_up(value);
        assert_eq!(result, 1.0000001);
    }

    #[test]
    fn test_next_up_small_negative_f32() {
        let value: f32 = -1.0;
        let result = next_up(value);
        assert_eq!(result, -0.99999994);
    }

    #[test]
    fn test_next_up_pos_infinity_f32() {
        let value: f32 = f32::INFINITY;
        let result = next_up(value);
        assert_eq!(result, f32::INFINITY);
    }

    #[test]
    fn test_next_up_nan_f32() {
        let value: f32 = f32::NAN;
        let result = next_up(value);
        assert!(result.is_nan());
    }
    #[test]
    fn test_next_down_small_positive_f32() {
        let value: f32 = 1.0;
        let result = next_down(value);
        assert_eq!(result, 0.99999994);
    }
    #[test]
    fn test_next_down_small_negative_f32() {
        let value: f32 = -1.0;
        let result = next_down(value);
        assert_eq!(result, -1.0000001);
    }
    #[test]
    fn test_next_down_neg_infinity_f32() {
        let value: f32 = f32::NEG_INFINITY;
        let result = next_down(value);
        assert_eq!(result, f32::NEG_INFINITY);
    }
    #[test]
    fn test_next_down_nan_f32() {
        let value: f32 = f32::NAN;
        let result = next_down(value);
        assert!(result.is_nan());
    }

    #[test]
    fn test_next_up_neg_zero_f32() {
        let value: f32 = -0.0;
        let result = next_up(value);
        assert_eq!(result, 0.0);
    }

    #[test]
    fn test_next_down_zero_f32() {
        let value: f32 = 0.0;
        let result = next_down(value);
        assert_eq!(result, -0.0);
    }

    #[test]
    fn test_next_up_neg_zero_f64() {
        let value: f64 = -0.0;
        let result = next_up(value);
        assert_eq!(result, 0.0);
    }

    #[test]
    fn test_next_down_zero_f64() {
        let value: f64 = 0.0;
        let result = next_down(value);
        assert_eq!(result, -0.0);
    }

    #[test]
    fn next_down_of_the_negative_zero_is_the_smallest_negative_float() {
        assert_eq!(next_down(-0.0_f64), -f64::from_bits(1));
        assert_eq!(next_down(-0.0_f32), -f32::from_bits(1));
    }

    /// An infinite operand gives the result the operation gives: there is no rest to round outwards.
    #[test]
    fn an_infinite_operand_keeps_the_result_of_the_operation() {
        let add = |lhs: &ScalarValue, rhs: &ScalarValue| lhs.add_checked(rhs);
        for (lhs, rhs) in [
            (ScalarValue::from(f64::INFINITY), ScalarValue::from(1.0_f64)),
            (ScalarValue::from(1.0_f64), ScalarValue::from(f64::NEG_INFINITY)),
            (ScalarValue::from(f32::INFINITY), ScalarValue::from(1.0_f32)),
            (ScalarValue::from(1.0_f32), ScalarValue::from(f32::NEG_INFINITY)),
        ] {
            let want = lhs.add_checked(&rhs).unwrap();
            let upper = alter_fp_rounding_mode::<true, _>(&lhs, &rhs, BoundOperation::Add, add);
            let lower = alter_fp_rounding_mode::<false, _>(&lhs, &rhs, BoundOperation::Add, add);
            assert_eq!(upper.unwrap(), want, "{lhs:?} + {rhs:?}");
            assert_eq!(lower.unwrap(), want, "{lhs:?} + {rhs:?}");
        }
    }
}
