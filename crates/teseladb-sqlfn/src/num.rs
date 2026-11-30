//! The numeric traits the functions' generic code asks of a number, beyond those of the columns.
//!
//! The functions are written over any native type of a column and call these by the names the code that came knew
//! them by. Each is implemented by delegating to the method the type has of its own.

use std::ops::{Add, Div, Mul, Neg, Rem, Sub};

pub use teseladb_columns::num::*;

/// The number one of a type, which multiplies.
pub trait One: Sized + Mul<Self, Output = Self> {
    /// One.
    fn one() -> Self;
}

/// A negation that answers `None` when the result does not fit.
pub trait CheckedNeg: Sized {
    /// `-self`, or `None` when it overflows.
    fn checked_neg(&self) -> Option<Self>;
}

/// A number with a sign and its arithmetic.
pub trait Signed:
    Sized
    + Neg<Output = Self>
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + Div<Output = Self>
    + Rem<Output = Self>
{
    /// The absolute value.
    fn abs(&self) -> Self;
    /// Whether the number is below zero.
    fn is_negative(&self) -> bool;
    /// Whether the number is above zero.
    fn is_positive(&self) -> bool;
}

/// The trait of a number with a sign, by the path the code that came named it.
pub mod sign {
    pub use super::Signed;
}

/// A whole number of the machine, with its arithmetic.
pub trait PrimInt:
    Copy
    + Ord
    + Zero
    + One
    + NumCast
    + CheckedMul
    + CheckedAdd
    + CheckedSub
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + Div<Output = Self>
    + Rem<Output = Self>
{
}

/// `base` to the power `exp`, by squaring.
pub fn pow<T: Clone + One + Mul<T, Output = T>>(mut base: T, mut exp: usize) -> T {
    let mut result = T::one();
    while exp > 0 {
        if exp & 1 == 1 {
            result = result * base.clone();
        }
        exp >>= 1;
        if exp > 0 {
            base = base.clone() * base;
        }
    }
    result
}

/// `base` to the power `exp`, or `None` when a step overflows.
pub fn checked_pow<T: Clone + One + CheckedMul>(mut base: T, mut exp: usize) -> Option<T> {
    let mut result = T::one();
    while exp > 0 {
        if exp & 1 == 1 {
            result = result.checked_mul(&base)?;
        }
        exp >>= 1;
        if exp > 0 {
            base = base.checked_mul(&base)?;
        }
    }
    Some(result)
}

/// A floating point number.
pub trait Float:
    Copy
    + PartialOrd
    + NumCast
    + Zero
    + One
    + Neg<Output = Self>
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + Div<Output = Self>
    + Rem<Output = Self>
{
    /// Not a number.
    fn nan() -> Self;
    /// The positive infinity.
    fn infinity() -> Self;
    /// The negative infinity.
    fn neg_infinity() -> Self;
    /// The difference between one and the next number.
    fn epsilon() -> Self;
    /// The greatest finite number.
    fn max_value() -> Self;
    /// The least finite number.
    fn min_value() -> Self;
    /// Whether it is not a number.
    fn is_nan(self) -> bool;
    /// Whether it is an infinity.
    fn is_infinite(self) -> bool;
    /// Whether it is neither infinite nor not a number.
    fn is_finite(self) -> bool;
    /// Whether its sign bit is clear.
    fn is_sign_positive(self) -> bool;
    /// Whether its sign bit is set.
    fn is_sign_negative(self) -> bool;
    /// The greatest whole number at or below it.
    fn floor(self) -> Self;
    /// The least whole number at or above it.
    fn ceil(self) -> Self;
    /// The nearest whole number, halves away from zero.
    fn round(self) -> Self;
    /// Its whole part.
    fn trunc(self) -> Self;
    /// Its part after the point.
    fn fract(self) -> Self;
    /// Its absolute value.
    fn abs(self) -> Self;
    /// One with its sign, or not a number.
    fn signum(self) -> Self;
    /// It to a whole power.
    fn powi(self, n: i32) -> Self;
    /// It to a power.
    fn powf(self, n: Self) -> Self;
    /// Its square root.
    fn sqrt(self) -> Self;
    /// Its natural logarithm.
    fn ln(self) -> Self;
    /// Its logarithm in `base`.
    fn log(self, base: Self) -> Self;
    /// Its logarithm in base two.
    fn log2(self) -> Self;
    /// Its logarithm in base ten.
    fn log10(self) -> Self;
    /// The greater of the two, ignoring not a number.
    fn max(self, other: Self) -> Self;
    /// The lesser of the two, ignoring not a number.
    fn min(self, other: Self) -> Self;
}

macro_rules! float {
    ($($t:ty),+) => {$(
        impl One for $t {
            #[inline]
            fn one() -> Self {
                1.0
            }
        }

        impl Float for $t {
            #[inline] fn nan() -> Self { <$t>::NAN }
            #[inline] fn infinity() -> Self { <$t>::INFINITY }
            #[inline] fn neg_infinity() -> Self { <$t>::NEG_INFINITY }
            #[inline] fn epsilon() -> Self { <$t>::EPSILON }
            #[inline] fn max_value() -> Self { <$t>::MAX }
            #[inline] fn min_value() -> Self { <$t>::MIN }
            #[inline] fn is_nan(self) -> bool { <$t>::is_nan(self) }
            #[inline] fn is_infinite(self) -> bool { <$t>::is_infinite(self) }
            #[inline] fn is_finite(self) -> bool { <$t>::is_finite(self) }
            #[inline] fn is_sign_positive(self) -> bool { <$t>::is_sign_positive(self) }
            #[inline] fn is_sign_negative(self) -> bool { <$t>::is_sign_negative(self) }
            #[inline] fn floor(self) -> Self { <$t>::floor(self) }
            #[inline] fn ceil(self) -> Self { <$t>::ceil(self) }
            #[inline] fn round(self) -> Self { <$t>::round(self) }
            #[inline] fn trunc(self) -> Self { <$t>::trunc(self) }
            #[inline] fn fract(self) -> Self { <$t>::fract(self) }
            #[inline] fn abs(self) -> Self { <$t>::abs(self) }
            #[inline] fn signum(self) -> Self { <$t>::signum(self) }
            #[inline] fn powi(self, n: i32) -> Self { <$t>::powi(self, n) }
            #[inline] fn powf(self, n: Self) -> Self { <$t>::powf(self, n) }
            #[inline] fn sqrt(self) -> Self { <$t>::sqrt(self) }
            #[inline] fn ln(self) -> Self { <$t>::ln(self) }
            #[inline] fn log(self, base: Self) -> Self { <$t>::log(self, base) }
            #[inline] fn log2(self) -> Self { <$t>::log2(self) }
            #[inline] fn log10(self) -> Self { <$t>::log10(self) }
            #[inline] fn max(self, other: Self) -> Self { <$t>::max(self, other) }
            #[inline] fn min(self, other: Self) -> Self { <$t>::min(self, other) }
        }
    )+};
}
float!(f32, f64);

macro_rules! whole {
    ($($t:ty),+) => {$(
        impl One for $t {
            #[inline]
            fn one() -> Self {
                1
            }
        }

        impl PrimInt for $t {}
    )+};
}
whole!(i8, i16, i32, i64, i128, u8, u16, u32, u64, u128);

macro_rules! signed {
    ($($t:ty),+) => {$(
        impl CheckedNeg for $t {
            #[inline]
            fn checked_neg(&self) -> Option<Self> {
                <$t>::checked_neg(*self)
            }
        }

        impl Signed for $t {
            #[inline]
            fn abs(&self) -> Self {
                <$t>::abs(*self)
            }
            #[inline]
            fn is_negative(&self) -> bool {
                *self < 0
            }
            #[inline]
            fn is_positive(&self) -> bool {
                *self > 0
            }
        }
    )+};
}
signed!(i8, i16, i32, i64, i128);

impl One for teseladb_columns::buffer::i256 {
    #[inline]
    fn one() -> Self {
        Self::ONE
    }
}

impl CheckedNeg for teseladb_columns::buffer::i256 {
    #[inline]
    fn checked_neg(&self) -> Option<Self> {
        Self::checked_neg(*self)
    }
}

impl Signed for teseladb_columns::buffer::i256 {
    #[inline]
    fn abs(&self) -> Self {
        self.wrapping_abs()
    }
    #[inline]
    fn is_negative(&self) -> bool {
        Self::is_negative(*self)
    }
    #[inline]
    fn is_positive(&self) -> bool {
        *self > Self::ZERO
    }
}
