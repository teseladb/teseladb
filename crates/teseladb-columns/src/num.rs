//! The numeric traits the columns' generic code asks of a native value.
//!
//! Each one is here because some code of this crate is written over any native type and needs it; a type that has
//! the operation as a method of its own is not asked to repeat it as a trait.

/// A subtraction that answers `None` when the result does not fit.
pub trait CheckedSub: Sized {
    /// `self - other`, or `None` when it overflows.
    fn checked_sub(&self, other: &Self) -> Option<Self>;
}

macro_rules! checked_sub {
    ($($native:ty),+) => {
        $(impl CheckedSub for $native {
            #[inline]
            fn checked_sub(&self, other: &Self) -> Option<Self> {
                <$native>::checked_sub(*self, *other)
            }
        })+
    };
}

checked_sub!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

#[cfg(test)]
mod tests {
    use super::CheckedSub;

    #[test]
    fn a_subtraction_that_does_not_fit_is_none() {
        assert_eq!(CheckedSub::checked_sub(&5_i32, &7), Some(-2));
        assert_eq!(CheckedSub::checked_sub(&i64::MIN, &1), None);
        assert_eq!(CheckedSub::checked_sub(&5_u8, &7), None);
        assert_eq!(CheckedSub::checked_sub(&usize::MAX, &usize::MAX), Some(0));
    }
}
