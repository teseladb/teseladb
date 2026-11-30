//! The numeric traits the columns' generic code asks of a native value.
//!
//! Each one is here because some code of this crate is written over any native type and needs it; a type that has
//! the operation as a method of its own is not asked to repeat it as a trait.

use std::ops::{Add, Sub};

/// A subtraction that answers `None` when the result does not fit.
pub trait CheckedSub: Sized {
    /// `self - other`, or `None` when it overflows.
    fn checked_sub(&self, other: &Self) -> Option<Self>;
}

/// An addition that answers `None` when the result does not fit.
pub trait CheckedAdd: Sized {
    /// `self + other`, or `None` when it overflows.
    fn checked_add(&self, other: &Self) -> Option<Self>;
}

/// A product that answers `None` when the result does not fit.
pub trait CheckedMul: Sized {
    /// `self * other`, or `None` when it overflows.
    fn checked_mul(&self, other: &Self) -> Option<Self>;
}

/// A shift to the left that takes the count of places modulo the bits of the type.
pub trait WrappingShl: Sized {
    /// `self << (places mod bits)`.
    fn wrapping_shl(&self, places: u32) -> Self;
}

/// A shift to the right that takes the count of places modulo the bits of the type.
pub trait WrappingShr: Sized {
    /// `self >> (places mod bits)`.
    fn wrapping_shr(&self, places: u32) -> Self;
}

/// A number that becomes a whole one of 64 bits when its value, without its fraction, fits there.
pub trait ToPrimitive {
    /// The value toward zero, or `None` when it is not a number or does not fit.
    fn to_i64(&self) -> Option<i64>;
    /// The value toward zero as a whole number of 32 bits, or `None` when it is not a number or does not fit.
    fn to_i32(&self) -> Option<i32>;
}

impl ToPrimitive for f64 {
    #[inline]
    fn to_i64(&self) -> Option<i64> {
        // Both bounds are powers of two, which a double holds exactly: -2^63 fits and 2^63 does not.
        const LEAST: f64 = i64::MIN as f64;
        const PAST_MOST: f64 = i64::MAX as f64;
        (*self >= LEAST && *self < PAST_MOST).then_some(*self as i64)
    }

    #[inline]
    fn to_i32(&self) -> Option<i32> {
        // What is cut toward zero fits from just over one less than the least to just under one more than the most.
        const UNDER_LEAST: f64 = i32::MIN as f64 - 1.0;
        const PAST_MOST: f64 = i32::MAX as f64 + 1.0;
        (*self > UNDER_LEAST && *self < PAST_MOST).then_some(*self as i32)
    }
}

impl CheckedMul for crate::buffer::i256 {
    #[inline]
    fn checked_mul(&self, other: &Self) -> Option<Self> {
        crate::buffer::i256::checked_mul(*self, *other)
    }
}

/// A whole number of the machine: what an offset, a length or a run end is counted in.
pub trait Integer: Copy + Ord + Add<Output = Self> + Sub<Output = Self> {
    /// The number zero.
    fn zero() -> Self;
}

/// A whole number of the machine that becomes one of another width when its value fits there.
pub trait NumCast: Sized {
    /// The value in the widest signed integer, which holds every value of every other.
    fn to_wide(self) -> i128;
    /// The value of that width in this one, or `None` when it does not fit.
    fn from_wide(wide: i128) -> Option<Self>;
}

/// The value of a whole number in another width, or `None` when it does not fit.
#[inline]
pub fn cast<T: NumCast, U: NumCast>(value: T) -> Option<U> {
    U::from_wide(value.to_wide())
}

macro_rules! num_cast {
    ($($native:ty),+) => {
        $(impl NumCast for $native {
            #[inline]
            fn to_wide(self) -> i128 {
                self as i128
            }

            #[inline]
            fn from_wide(wide: i128) -> Option<Self> {
                <$native>::try_from(wide).ok()
            }
        })+
    };
}

num_cast!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

macro_rules! integer {
    ($($native:ty),+) => {
        $(impl CheckedSub for $native {
            #[inline]
            fn checked_sub(&self, other: &Self) -> Option<Self> {
                <$native>::checked_sub(*self, *other)
            }
        }

        impl CheckedAdd for $native {
            #[inline]
            fn checked_add(&self, other: &Self) -> Option<Self> {
                <$native>::checked_add(*self, *other)
            }
        }

        impl CheckedMul for $native {
            #[inline]
            fn checked_mul(&self, other: &Self) -> Option<Self> {
                <$native>::checked_mul(*self, *other)
            }
        }

        impl WrappingShl for $native {
            #[inline]
            fn wrapping_shl(&self, places: u32) -> Self {
                <$native>::wrapping_shl(*self, places)
            }
        }

        impl WrappingShr for $native {
            #[inline]
            fn wrapping_shr(&self, places: u32) -> Self {
                <$native>::wrapping_shr(*self, places)
            }
        }

        impl Integer for $native {
            #[inline]
            fn zero() -> Self {
                0
            }
        })+
    };
}

integer!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

#[cfg(test)]
mod tests {
    use super::{
        CheckedAdd, CheckedMul, CheckedSub, Integer, ToPrimitive, WrappingShl, WrappingShr,
    };
    use crate::buffer::i256;

    #[test]
    fn a_product_that_does_not_fit_is_none() {
        assert_eq!(CheckedMul::checked_mul(&6_i32, &7), Some(42));
        assert_eq!(CheckedMul::checked_mul(&i32::MAX, &2), None);
        assert_eq!(CheckedMul::checked_mul(&i128::MIN, &-1), None);
        assert_eq!(CheckedMul::checked_mul(&i256::from(6), &i256::from(7)), Some(i256::from(42)));
        assert_eq!(CheckedMul::checked_mul(&i256::MAX, &i256::from(2)), None);
    }

    #[test]
    fn a_shift_takes_its_places_modulo_the_bits() {
        assert_eq!(WrappingShl::wrapping_shl(&1_u8, 3), 8);
        assert_eq!(WrappingShl::wrapping_shl(&1_u8, 9), 2);
        assert_eq!(WrappingShr::wrapping_shr(&-16_i32, 2), -4);
        assert_eq!(WrappingShr::wrapping_shr(&0x80_u8, 15), 1);
    }

    #[test]
    fn a_double_is_a_whole_number_of_64_bits_when_it_fits_without_its_fraction() {
        assert_eq!(ToPrimitive::to_i64(&-2.9), Some(-2));
        assert_eq!(ToPrimitive::to_i64(&2.9), Some(2));
        assert_eq!(ToPrimitive::to_i64(&-9_223_372_036_854_775_808.0), Some(i64::MIN));
        assert_eq!(
            ToPrimitive::to_i64(&9_223_372_036_854_774_784.0),
            Some(9_223_372_036_854_774_784)
        );
        assert_eq!(ToPrimitive::to_i64(&9_223_372_036_854_775_808.0), None);
        assert_eq!(ToPrimitive::to_i64(&-9_223_372_036_854_777_856.0), None);
        assert_eq!(ToPrimitive::to_i64(&f64::NAN), None);
        assert_eq!(ToPrimitive::to_i64(&f64::INFINITY), None);
    }

    #[test]
    fn a_double_is_a_whole_number_of_32_bits_when_it_fits_without_its_fraction() {
        assert_eq!(ToPrimitive::to_i32(&-2.9), Some(-2));
        assert_eq!(ToPrimitive::to_i32(&2_147_483_647.9), Some(i32::MAX));
        assert_eq!(ToPrimitive::to_i32(&-2_147_483_648.9), Some(i32::MIN));
        assert_eq!(ToPrimitive::to_i32(&2_147_483_648.0), None);
        assert_eq!(ToPrimitive::to_i32(&-2_147_483_649.0), None);
        assert_eq!(ToPrimitive::to_i32(&f64::NAN), None);
        assert_eq!(ToPrimitive::to_i32(&f64::NEG_INFINITY), None);
    }

    #[test]
    fn an_addition_that_does_not_fit_is_none() {
        assert_eq!(CheckedAdd::checked_add(&5_i32, &7), Some(12));
        assert_eq!(CheckedAdd::checked_add(&i64::MAX, &1), None);
        assert_eq!(CheckedAdd::checked_add(&250_u8, &7), None);
    }

    #[test]
    fn a_whole_number_takes_another_width_only_when_it_fits() {
        use super::cast;
        assert_eq!(cast::<i64, i8>(127), Some(127));
        assert_eq!(cast::<i64, i8>(128), None);
        assert_eq!(cast::<i8, u64>(-1), None);
        assert_eq!(cast::<u64, i64>(u64::MAX), None);
        assert_eq!(cast::<u64, u64>(u64::MAX), Some(u64::MAX));
        assert_eq!(cast::<i64, i64>(i64::MIN), Some(i64::MIN));
        assert_eq!(cast::<u8, i16>(200), Some(200));
        assert_eq!(cast::<usize, u16>(70_000), None);
        assert_eq!(cast::<i32, isize>(-5), Some(-5));
        assert_eq!(cast::<i16, u32>(9), Some(9));
    }

    #[test]
    fn every_whole_number_has_its_zero() {
        fn span<T: Integer>(values: &[T]) -> T {
            values.iter().fold(T::zero(), |sum, value| sum + *value) - T::zero()
        }
        assert_eq!((span(&[1_i32, 2, 3]), span(&[4_u64, 5]), span::<i8>(&[])), (6, 9, 0));
    }

    #[test]
    fn a_subtraction_that_does_not_fit_is_none() {
        assert_eq!(CheckedSub::checked_sub(&5_i32, &7), Some(-2));
        assert_eq!(CheckedSub::checked_sub(&i64::MIN, &1), None);
        assert_eq!(CheckedSub::checked_sub(&5_u8, &7), None);
        assert_eq!(CheckedSub::checked_sub(&usize::MAX, &usize::MAX), Some(0));
    }
}
