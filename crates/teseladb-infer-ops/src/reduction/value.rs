// Origin: 1cbd929b719479ececa729498c90622b1624ebe19218e3b2c79fefb5785116cd
//! The element types of the reductions and what the original's aggregators do with each (026 T248): every type
//! compares (ReduceMax and ReduceMin take booleans too); the numbers add and multiply (the cumulative operators and
//! the reductions that accumulate); integers add, multiply and take logarithms in double (with Kahan's compensation
//! for the 64-bit ones) and saturate to their range at the end; floats work in their own type.

use teseladb_infer::tensor::Element;

/// An element type a reduction takes: what ReduceMax, ReduceMin, ArgMax and ArgMin need.
pub(super) trait Value: Element + PartialOrd + Send + Sync {
    /// The fill of an empty ReduceMax: `lowest()` for an integer or a boolean, minus infinity for a float.
    fn max_empty() -> Self;
    /// The fill of an empty ReduceMin: `max()` for an integer or a boolean, infinity for a float.
    fn min_empty() -> Self;
}

/// A number: what the cumulative operators and the reductions that accumulate need.
pub(super) trait Number: Value {
    /// Zero.
    fn zero() -> Self;
    /// One.
    fn one() -> Self;
    /// `self + other` in the type, wrapping for an integer.
    fn add(self, other: Self) -> Self;
    /// `self * other` in the type, wrapping for an integer.
    fn mul(self, other: Self) -> Self;
    /// The fill of an empty ReduceLogSum and ReduceLogSumExp: `min()` for an integer, minus infinity for a float.
    fn log_empty() -> Self;
}

/// A float, which the reductions accumulate in its own type.
pub(super) trait Float: Number {
    /// `self - other`.
    fn sub(self, other: Self) -> Self;
    /// `self / n`: the mean of a sum.
    fn div_count(self, n: usize) -> Self;
    /// The absolute value.
    fn abs(self) -> Self;
    /// The square root.
    fn sqrt(self) -> Self;
    /// The natural logarithm.
    fn ln(self) -> Self;
    /// The exponential.
    fn exp(self) -> Self;
    /// Whether the value is infinite.
    fn is_inf(self) -> bool;
    /// Whether the value is not a number.
    fn is_nan(self) -> bool;
}

/// An integer, which the reductions accumulate in double and saturate to its range.
pub(super) trait Integer: Number {
    /// Whether its sums in double use Kahan's compensation (`kReduceUseKahan`: int64 and uint64).
    const KAHAN: bool;
    /// The value as a double.
    fn to_f64(self) -> f64;
    /// A double as the value: its largest value from it up, its smallest from it down, and the truncated double
    /// between, as the original saturates.
    fn saturate(value: f64) -> Self;
    /// A double as the value: its largest value from it up and the truncated double below.
    fn saturate_up(value: f64) -> Self;
}

macro_rules! floats {
    ($($t:ty),*) => {$(
        impl Value for $t {
            fn max_empty() -> $t {
                <$t>::NEG_INFINITY
            }
            fn min_empty() -> $t {
                <$t>::INFINITY
            }
        }
        impl Number for $t {
            fn zero() -> $t {
                0.0
            }
            fn one() -> $t {
                1.0
            }
            fn add(self, other: $t) -> $t {
                self + other
            }
            fn mul(self, other: $t) -> $t {
                self * other
            }
            fn log_empty() -> $t {
                <$t>::NEG_INFINITY
            }
        }
        impl Float for $t {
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
        }
    )*};
}

macro_rules! integers {
    ($($t:ty: $kahan:expr);*) => {$(
        impl Value for $t {
            fn max_empty() -> $t {
                <$t>::MIN
            }
            fn min_empty() -> $t {
                <$t>::MAX
            }
        }
        impl Number for $t {
            fn zero() -> $t {
                0
            }
            fn one() -> $t {
                1
            }
            fn add(self, other: $t) -> $t {
                self.wrapping_add(other)
            }
            fn mul(self, other: $t) -> $t {
                self.wrapping_mul(other)
            }
            fn log_empty() -> $t {
                <$t>::MIN
            }
        }
        impl Integer for $t {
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
        }
    )*};
}

floats!(f32, f64);
integers!(i8: false; u8: false; i32: false; i64: true; u32: false; u64: true);

impl Value for bool {
    fn max_empty() -> bool {
        false
    }
    fn min_empty() -> bool {
        true
    }
}
