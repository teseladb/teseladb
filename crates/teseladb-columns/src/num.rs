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

/// A whole number of the machine: what an offset, a length or a run end is counted in.
pub trait Integer: Copy + Ord + Add<Output = Self> + Sub<Output = Self> {
    /// The number zero.
    fn zero() -> Self;
}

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
    use super::{CheckedAdd, CheckedSub, Integer};

    #[test]
    fn an_addition_that_does_not_fit_is_none() {
        assert_eq!(CheckedAdd::checked_add(&5_i32, &7), Some(12));
        assert_eq!(CheckedAdd::checked_add(&i64::MAX, &1), None);
        assert_eq!(CheckedAdd::checked_add(&250_u8, &7), None);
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
