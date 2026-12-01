//! A number as a number of another type: with a check that its value fits, or as the `as` of the language does.

use crate::buffer::i256;

/// A number that becomes one of a primitive type when its value fits there. A float becomes a whole number
/// without its fraction; a whole number becomes the float nearest to it.
pub trait ToPrimitive {
    /// The value as an `i64`, or `None` when it does not fit.
    fn to_i64(&self) -> Option<i64>;
    /// The value as a `u64`, or `None` when it does not fit.
    fn to_u64(&self) -> Option<u64>;

    /// The value as an `isize`, or `None` when it does not fit.
    fn to_isize(&self) -> Option<isize> {
        self.to_i64().and_then(|value| value.to_isize())
    }
    /// The value as an `i8`, or `None` when it does not fit.
    fn to_i8(&self) -> Option<i8> {
        self.to_i64().and_then(|value| value.to_i8())
    }
    /// The value as an `i16`, or `None` when it does not fit.
    fn to_i16(&self) -> Option<i16> {
        self.to_i64().and_then(|value| value.to_i16())
    }
    /// The value as an `i32`, or `None` when it does not fit.
    fn to_i32(&self) -> Option<i32> {
        self.to_i64().and_then(|value| value.to_i32())
    }
    /// The value as an `i128`, or `None` when it does not fit.
    fn to_i128(&self) -> Option<i128> {
        self.to_i64().map(Into::into)
    }
    /// The value as a `usize`, or `None` when it does not fit.
    fn to_usize(&self) -> Option<usize> {
        self.to_u64().and_then(|value| value.to_usize())
    }
    /// The value as a `u8`, or `None` when it does not fit.
    fn to_u8(&self) -> Option<u8> {
        self.to_u64().and_then(|value| value.to_u8())
    }
    /// The value as a `u16`, or `None` when it does not fit.
    fn to_u16(&self) -> Option<u16> {
        self.to_u64().and_then(|value| value.to_u16())
    }
    /// The value as a `u32`, or `None` when it does not fit.
    fn to_u32(&self) -> Option<u32> {
        self.to_u64().and_then(|value| value.to_u32())
    }
    /// The value as a `u128`, or `None` when it does not fit.
    fn to_u128(&self) -> Option<u128> {
        self.to_u64().map(Into::into)
    }
    /// The value as the `f32` nearest to it.
    fn to_f32(&self) -> Option<f32> {
        self.to_f64().and_then(|value| value.to_f32())
    }
    /// The value as the `f64` nearest to it. Every number gives its own: going through 64 bits would
    /// lose what does not fit them.
    fn to_f64(&self) -> Option<f64>;
}

/// A number made from another when the value of that one fits this type.
pub trait NumCast: Sized + ToPrimitive {
    /// The value of `number` in this type, or `None` when it does not fit.
    fn from<T: ToPrimitive>(number: T) -> Option<Self>;
}

/// The value of a number in another type, or `None` when it does not fit.
#[inline]
pub fn cast<T: NumCast, U: NumCast>(number: T) -> Option<U> {
    U::from(number)
}

/// A number as one of another type the way `as` gives it: a whole number that does not fit loses its high
/// bits, and a float that does not fit a whole number becomes the nearest end of its range.
pub trait AsPrimitive<T: Copy>: Copy {
    /// `self as T`.
    fn as_(self) -> T;
}

/// The number zero of a type.
pub trait Zero: Sized {
    /// Zero.
    fn zero() -> Self;
    /// Whether the number is zero.
    fn is_zero(&self) -> bool;
}

macro_rules! whole_to_whole {
    ($($method:ident -> $target:ty),+) => {
        $(#[inline]
        fn $method(&self) -> Option<$target> {
            <$target>::try_from(*self).ok()
        })+
    };
}

macro_rules! to_float {
    ($($method:ident -> $target:ty),+) => {
        $(#[inline]
        fn $method(&self) -> Option<$target> {
            Some(*self as $target)
        })+
    };
}

macro_rules! whole {
    ($($native:ty),+) => {
        $(impl ToPrimitive for $native {
            whole_to_whole!(
                to_isize -> isize, to_i8 -> i8, to_i16 -> i16, to_i32 -> i32, to_i64 -> i64, to_i128 -> i128,
                to_usize -> usize, to_u8 -> u8, to_u16 -> u16, to_u32 -> u32, to_u64 -> u64, to_u128 -> u128
            );
            to_float!(to_f32 -> f32, to_f64 -> f64);
        }

        impl Zero for $native {
            #[inline]
            fn zero() -> Self {
                0
            }

            #[inline]
            fn is_zero(&self) -> bool {
                *self == 0
            }
        })+
    };
}

whole!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

// A float is cut toward zero, so the values that fit a whole type are those strictly between one under its
// least and one over its most. A float wider than the whole type holds both ends exactly. One that is not
// has no fraction at that size: the least is itself a float, and the most rounds up to one over it.
macro_rules! float_to_signed {
    ($float:ty; $($method:ident -> $target:ty),+) => {
        $(#[inline]
        fn $method(&self) -> Option<$target> {
            let fits = if size_of::<$float>() > size_of::<$target>() {
                *self > <$target>::MIN as $float - 1.0 && *self < <$target>::MAX as $float + 1.0
            } else {
                *self >= <$target>::MIN as $float && *self < <$target>::MAX as $float
            };
            fits.then_some(*self as $target)
        })+
    };
}

macro_rules! float_to_unsigned {
    ($float:ty; $($method:ident -> $target:ty),+) => {
        $(#[inline]
        fn $method(&self) -> Option<$target> {
            let past_most = if size_of::<$float>() > size_of::<$target>() {
                <$target>::MAX as $float + 1.0
            } else {
                <$target>::MAX as $float
            };
            (*self > -1.0 && *self < past_most).then_some(*self as $target)
        })+
    };
}

macro_rules! float {
    ($($native:ty),+) => {
        $(impl ToPrimitive for $native {
            float_to_signed!($native;
                to_isize -> isize, to_i8 -> i8, to_i16 -> i16, to_i32 -> i32, to_i64 -> i64, to_i128 -> i128);
            float_to_unsigned!($native;
                to_usize -> usize, to_u8 -> u8, to_u16 -> u16, to_u32 -> u32, to_u64 -> u64, to_u128 -> u128);
            to_float!(to_f32 -> f32, to_f64 -> f64);
        }

        impl Zero for $native {
            #[inline]
            fn zero() -> Self {
                0.0
            }

            #[inline]
            fn is_zero(&self) -> bool {
                *self == 0.0
            }
        })+
    };
}

float!(f32, f64);

/// A whole number of 256 bits fits the narrower types through its 128 low bits.
impl ToPrimitive for i256 {
    #[inline]
    fn to_i64(&self) -> Option<i64> {
        i256::to_i64(self)
    }

    #[inline]
    fn to_u64(&self) -> Option<u64> {
        i256::to_u64(self)
    }

    #[inline]
    fn to_f64(&self) -> Option<f64> {
        i256::to_f64(self)
    }
}

macro_rules! num_cast {
    ($($native:ty: $method:ident),+) => {
        $(impl NumCast for $native {
            #[inline]
            fn from<T: ToPrimitive>(number: T) -> Option<Self> {
                number.$method()
            }
        })+
    };
}

num_cast!(
    i8: to_i8, i16: to_i16, i32: to_i32, i64: to_i64, i128: to_i128, isize: to_isize, u8: to_u8, u16: to_u16,
    u32: to_u32, u64: to_u64, u128: to_u128, usize: to_usize, f32: to_f32, f64: to_f64
);

macro_rules! as_primitive {
    ($native:ty => $($target:ty),+) => {
        $(impl AsPrimitive<$target> for $native {
            #[inline]
            fn as_(self) -> $target {
                self as $target
            }
        })+
    };
}

macro_rules! as_every_primitive {
    ($($native:ty),+) => {
        $(as_primitive!($native => i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64);)+
    };
}

as_every_primitive!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64);

impl Zero for crate::buffer::i256 {
    #[inline]
    fn zero() -> Self {
        Self::ZERO
    }

    #[inline]
    fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{AsPrimitive, NumCast, ToPrimitive, Zero, cast};
    use crate::buffer::i256;

    #[test]
    fn a_whole_number_fits_another_whole_type_when_its_value_does() {
        assert_eq!(300_i32.to_u8(), None);
        assert_eq!(255_i32.to_u8(), Some(255));
        assert_eq!((-1_i64).to_u64(), None);
        assert_eq!(u64::MAX.to_i64(), None);
        assert_eq!(u64::MAX.to_i128(), Some(18_446_744_073_709_551_615));
        assert_eq!(i128::MIN.to_i64(), None);
        assert_eq!(cast::<u16, i8>(127), Some(127));
        assert_eq!(cast::<u16, i8>(128), None);
    }

    #[test]
    fn a_whole_number_becomes_the_nearest_float() {
        assert_eq!(16_777_217_i32.to_f32(), Some(16_777_216.0));
        assert_eq!(u64::MAX.to_f64(), Some(18_446_744_073_709_551_616.0));
        assert_eq!(<f64 as NumCast>::from(-3_i8), Some(-3.0));
    }

    #[test]
    fn a_float_is_a_whole_number_when_it_fits_without_its_fraction() {
        assert_eq!((-2.9_f64).to_i64(), Some(-2));
        assert_eq!(9_223_372_036_854_774_784.0_f64.to_i64(), Some(9_223_372_036_854_774_784));
        assert_eq!(9_223_372_036_854_775_808.0_f64.to_i64(), None);
        assert_eq!((-9_223_372_036_854_775_808.0_f64).to_i64(), Some(i64::MIN));
        assert_eq!(2_147_483_647.9_f64.to_i32(), Some(i32::MAX));
        assert_eq!((-2_147_483_648.9_f64).to_i32(), Some(i32::MIN));
        assert_eq!(2_147_483_648.0_f64.to_i32(), None);
        assert_eq!((-0.9_f32).to_u8(), Some(0));
        assert_eq!((-1.0_f32).to_u8(), None);
        assert_eq!(255.9_f32.to_u8(), Some(255));
        assert_eq!(256.0_f32.to_u8(), None);
        // A single is no wider than a whole number of 32 bits: the most of the type rounds up to one over it.
        assert_eq!(2_147_483_648.0_f32.to_i32(), None);
        assert_eq!(2_147_483_520.0_f32.to_i32(), Some(2_147_483_520));
        // The most of 128 bits rounds up past every single, so the largest single fits.
        assert_eq!(f32::MAX.to_u128(), Some(340_282_346_638_528_859_811_704_183_484_516_925_440));
        assert_eq!(f32::INFINITY.to_u128(), None);
        assert_eq!(f64::NAN.to_i8(), None);
        assert_eq!(f64::INFINITY.to_u128(), None);
    }

    #[test]
    fn a_float_becomes_a_float_of_another_width_always() {
        assert_eq!(1e300_f64.to_f32(), Some(f32::INFINITY));
        assert_eq!(0.1_f32.to_f64(), Some(0.100_000_001_490_116_12));
        assert!(f64::NAN.to_f32().is_some_and(f32::is_nan));
    }

    #[test]
    fn a_whole_number_of_256_bits_fits_through_its_low_half() {
        assert_eq!(ToPrimitive::to_i32(&i256::from_i128(-7)), Some(-7));
        assert_eq!(ToPrimitive::to_i32(&i256::from_i128(9_223_372_036_854_775_807)), None);
        assert_eq!(ToPrimitive::to_u8(&i256::from_i128(255)), Some(255));
        assert_eq!(ToPrimitive::to_f32(&i256::from_i128(1 << 40)), Some(1_099_511_627_776.0));
        // What does not fit 64 bits is not a number of 128 bits through this trait, as in the original.
        assert_eq!(ToPrimitive::to_i128(&i256::from_i128(i128::MAX)), None);
        assert_eq!(<f64 as NumCast>::from(i256::MAX), Some(2_f64.powi(255)));
    }

    #[test]
    fn a_number_is_cut_to_another_type_as_the_language_does() {
        assert_eq!(AsPrimitive::<u8>::as_(300_i32), 44);
        assert_eq!(AsPrimitive::<i8>::as_(-1.9_f64), -1);
        assert_eq!(AsPrimitive::<u8>::as_(1e9_f32), 255);
        assert_eq!(AsPrimitive::<f64>::as_(i64::MAX), 9_223_372_036_854_775_808.0);
    }

    #[test]
    fn every_type_has_its_zero() {
        assert!(<i128 as Zero>::zero().is_zero() && <f32 as Zero>::zero().is_zero());
        assert!(!1_u8.is_zero() && !f64::MIN_POSITIVE.is_zero() && (-0.0_f64).is_zero());
        assert!(<i256 as Zero>::zero().is_zero());
        assert!(!i256::from_i128(-1).is_zero());
    }

    #[test]
    fn a_whole_number_of_256_bits_reaches_the_widths_of_the_platform_and_of_128_bits() {
        let five = i256::from_i128(5);
        assert_eq!(ToPrimitive::to_isize(&five), Some(5));
        assert_eq!(ToPrimitive::to_usize(&five), Some(5));
        assert_eq!(ToPrimitive::to_u128(&five), Some(5));
        assert_eq!(ToPrimitive::to_usize(&i256::from_i128(-5)), None);
    }
}
