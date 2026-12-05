// Origin: 1cbd929b719479ececa729498c90622b1624ebe19218e3b2c79fefb5785116cd
//! The element types of the reductions and what the original's aggregators do with each (026 T248): integers add,
//! multiply and take logarithms in double (with Kahan's compensation for the 64-bit ones) and saturate to their range
//! at the end; floats work in their own type.

use teseladb_infer::tensor::Element;

/// An element type a reduction takes.
pub(super) trait Value: Element + PartialOrd {
    /// Whether the original's aggregators treat it as an integer.
    const INTEGRAL: bool;
    /// Whether its sums in double use Kahan's compensation (`kReduceUseKahan`: int64 and uint64).
    const KAHAN: bool = false;
    /// The value as a double.
    fn to_f64(self) -> f64;
    /// A double as the value: for an integer, its largest value from it up, its smallest from it down, and the
    /// truncated double between, as the original saturates.
    fn saturate(value: f64) -> Self;
    /// A double as the value, for an integer its largest value from it up and the truncated double below.
    fn saturate_up(value: f64) -> Self;
    /// `self + other` in the type (floats only).
    fn add(self, other: Self) -> Self;
    /// `self * other` in the type (floats only).
    fn mul(self, other: Self) -> Self;
    /// `self - other` in the type (floats only).
    fn sub(self, other: Self) -> Self;
    /// `self / n` in the type (floats only): the mean of a float sum.
    fn div_count(self, n: usize) -> Self;
    /// The absolute value, an integer's smallest value giving its largest.
    fn abs(self) -> Self;
    /// The square root (floats only).
    fn sqrt(self) -> Self;
    /// The natural logarithm (floats only).
    fn ln(self) -> Self;
    /// The exponential (floats only).
    fn exp(self) -> Self;
    /// Whether the value is infinite.
    fn is_inf(self) -> bool;
    /// Whether the value is not a number.
    fn is_nan(self) -> bool;
    /// Zero.
    fn zero() -> Self;
    /// One.
    fn one() -> Self;
    /// The fill of an empty ReduceMax: `lowest()` for an integer, minus infinity for a float.
    fn max_empty() -> Self;
    /// The fill of an empty ReduceMin: `max()` for an integer, infinity for a float.
    fn min_empty() -> Self;
    /// The fill of an empty ReduceLogSum and ReduceLogSumExp: `min()` for an integer, minus infinity for a float.
    fn log_empty() -> Self;
}

macro_rules! floats {
    ($($t:ty),*) => {$(
        impl Value for $t {
            const INTEGRAL: bool = false;
            fn to_f64(self) -> f64 {
                self as f64
            }
            fn saturate(value: f64) -> $t {
                value as $t
            }
            fn saturate_up(value: f64) -> $t {
                value as $t
            }
            fn add(self, other: $t) -> $t {
                self + other
            }
            fn mul(self, other: $t) -> $t {
                self * other
            }
            fn sub(self, other: $t) -> $t {
                self - other
            }
            fn div_count(self, n: usize) -> $t {
                self / n as $t
            }
            fn abs(self) -> $t {
                <$t>::abs(self)
            }
            fn sqrt(self) -> $t {
                <$t>::sqrt(self)
            }
            fn ln(self) -> $t {
                <$t>::ln(self)
            }
            fn exp(self) -> $t {
                <$t>::exp(self)
            }
            fn is_inf(self) -> bool {
                self.is_infinite()
            }
            fn is_nan(self) -> bool {
                <$t>::is_nan(self)
            }
            fn zero() -> $t {
                0.0
            }
            fn one() -> $t {
                1.0
            }
            fn max_empty() -> $t {
                <$t>::NEG_INFINITY
            }
            fn min_empty() -> $t {
                <$t>::INFINITY
            }
            fn log_empty() -> $t {
                <$t>::NEG_INFINITY
            }
        }
    )*};
}

macro_rules! integers {
    ($($t:ty: $kahan:expr, $abs:expr);*) => {$(
        impl Value for $t {
            const INTEGRAL: bool = true;
            const KAHAN: bool = $kahan;
            fn to_f64(self) -> f64 {
                self as f64
            }
            fn saturate(value: f64) -> $t {
                if value >= <$t>::MAX as f64 {
                    <$t>::MAX
                } else if value <= <$t>::MIN as f64 {
                    <$t>::MIN
                } else {
                    value as $t
                }
            }
            fn saturate_up(value: f64) -> $t {
                if value >= <$t>::MAX as f64 { <$t>::MAX } else { value as $t }
            }
            fn add(self, other: $t) -> $t {
                self.wrapping_add(other)
            }
            fn mul(self, other: $t) -> $t {
                self.wrapping_mul(other)
            }
            fn sub(self, other: $t) -> $t {
                self.wrapping_sub(other)
            }
            fn div_count(self, n: usize) -> $t {
                self / n as $t
            }
            fn abs(self) -> $t {
                ($abs)(self)
            }
            fn sqrt(self) -> $t {
                (self as f64).sqrt() as $t
            }
            fn ln(self) -> $t {
                (self as f64).ln() as $t
            }
            fn exp(self) -> $t {
                (self as f64).exp() as $t
            }
            fn is_inf(self) -> bool {
                false
            }
            fn is_nan(self) -> bool {
                false
            }
            fn zero() -> $t {
                0
            }
            fn one() -> $t {
                1
            }
            fn max_empty() -> $t {
                <$t>::MIN
            }
            fn min_empty() -> $t {
                <$t>::MAX
            }
            fn log_empty() -> $t {
                <$t>::MIN
            }
        }
    )*};
}

floats!(f32, f64);
integers!(i8: false, i8::saturating_abs; u8: false, std::convert::identity; i32: false, i32::saturating_abs;
    i64: true, i64::saturating_abs; u32: false, std::convert::identity; u64: true, std::convert::identity);

impl Value for bool {
    const INTEGRAL: bool = true;
    fn to_f64(self) -> f64 {
        f64::from(u8::from(self))
    }
    fn saturate(value: f64) -> bool {
        value != 0.0
    }
    fn saturate_up(value: f64) -> bool {
        value != 0.0
    }
    fn add(self, other: bool) -> bool {
        self | other
    }
    fn mul(self, other: bool) -> bool {
        self & other
    }
    fn sub(self, other: bool) -> bool {
        self ^ other
    }
    fn div_count(self, _n: usize) -> bool {
        self
    }
    fn abs(self) -> bool {
        self
    }
    fn sqrt(self) -> bool {
        self
    }
    fn ln(self) -> bool {
        self
    }
    fn exp(self) -> bool {
        self
    }
    fn is_inf(self) -> bool {
        false
    }
    fn is_nan(self) -> bool {
        false
    }
    fn zero() -> bool {
        false
    }
    fn one() -> bool {
        true
    }
    fn max_empty() -> bool {
        false
    }
    fn min_empty() -> bool {
        true
    }
    fn log_empty() -> bool {
        false
    }
}
