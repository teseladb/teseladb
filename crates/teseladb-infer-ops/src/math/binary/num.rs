// Origin: e131dc9e31717b6df3d38c2ef3c15a56d5fac2ebed95490e3f15c00fe3c03676
//! The arithmetic of the element types of the family (026 T240), as the original's element-wise functors compute it
//! in C++: integers wrap on overflow (two's complement, where C++ leaves it undefined), the integer modulus takes the
//! sign of the divisor, `fmod` of integers goes through doubles as `std::fmod` promotes them, the minimum and maximum
//! of floats give NaN when either is NaN (Eigen's `PropagateNaN`), and Pow computes in double unless both the base and
//! the exponent are floats, as the overloads of `std::pow` do.

use teseladb_infer::tensor::Element;

/// A numeric element type of the family.
pub(crate) trait Num: Element + PartialOrd + Send + Sync {
    /// Whether the type is a float.
    const FLOAT: bool;
    /// The sum.
    fn add(self, other: Self) -> Self;
    /// The difference.
    fn sub(self, other: Self) -> Self;
    /// The product.
    fn mul(self, other: Self) -> Self;
    /// The quotient, truncated for integers; the divisor of an integer is not 0.
    fn div(self, other: Self) -> Self;
    /// Whether the element is 0.
    fn is_zero(self) -> bool;
    /// The integer modulus with the sign of the divisor; the divisor is not 0.
    fn modulus(self, other: Self) -> Self;
    /// The remainder of the division truncated toward 0, as `std::fmod`.
    fn fmod(self, other: Self) -> Self;
    /// The smaller, NaN when either is NaN.
    fn min_nan(self, other: Self) -> Self;
    /// The larger, NaN when either is NaN.
    fn max_nan(self, other: Self) -> Self;
    /// The element as a double.
    fn to_f64(self) -> f64;
    /// The element of a double, as `static_cast` converts it (saturating where C++ leaves it undefined).
    fn from_f64(value: f64) -> Self;
    /// The element as a float when it is one: Pow of a float base by a float exponent stays in float.
    fn as_f32(self) -> Option<f32>;
    /// `self` to the power `exponent`, in double. An integer base to a whole exponent whose power is an integer that
    /// a double holds exactly takes that power by products, the value the double `pow` gives for it, without
    /// depending on the library's rounding.
    fn pow<E: Num>(self, exponent: E) -> Self {
        let (x, y) = (self.to_f64(), exponent.to_f64());
        if !Self::FLOAT
            && let Some(power) = exact_power(x, y)
        {
            return Self::from_f64(power);
        }
        Self::from_f64(x.powf(y))
    }
}

/// The largest magnitude below which every integer is a double.
const EXACT_LIMIT: f64 = 9_007_199_254_740_992.0;
/// The largest exponent taken by products.
const MAX_PRODUCTS: f64 = 64.0;

/// `x` to the whole power `y` by products, when every product is an integer a double holds exactly.
fn exact_power(x: f64, y: f64) -> Option<f64> {
    if y.fract() != 0.0 || !(0.0..=MAX_PRODUCTS).contains(&y) {
        return None;
    }
    let mut power = 1.0;
    for _ in 0..y as u32 {
        power *= x;
        if power.abs() >= EXACT_LIMIT {
            return None;
        }
    }
    Some(power)
}

/// The integer modulus with the sign of the divisor; an unsigned remainder has it already.
macro_rules! modulus {
    (signed, $a:expr, $b:expr) => {{
        let res = $a.wrapping_rem($b);
        if (res < 0 && $b > 0) || (res > 0 && $b < 0) { res.wrapping_add($b) } else { res }
    }};
    (unsigned, $a:expr, $b:expr) => {
        $a % $b
    };
}

macro_rules! integer {
    ($($ty:ty: $sign:ident),*) => {$(
        impl Num for $ty {
            const FLOAT: bool = false;
            fn add(self, other: $ty) -> $ty {
                self.wrapping_add(other)
            }
            fn sub(self, other: $ty) -> $ty {
                self.wrapping_sub(other)
            }
            fn mul(self, other: $ty) -> $ty {
                self.wrapping_mul(other)
            }
            fn div(self, other: $ty) -> $ty {
                self.wrapping_div(other)
            }
            fn is_zero(self) -> bool {
                self == 0
            }
            fn modulus(self, other: $ty) -> $ty {
                modulus!($sign, self, other)
            }
            fn fmod(self, other: $ty) -> $ty {
                Self::from_f64(self.to_f64() % other.to_f64())
            }
            fn min_nan(self, other: $ty) -> $ty {
                self.min(other)
            }
            fn max_nan(self, other: $ty) -> $ty {
                self.max(other)
            }
            fn to_f64(self) -> f64 {
                self as f64
            }
            fn from_f64(value: f64) -> $ty {
                value as $ty
            }
            fn as_f32(self) -> Option<f32> {
                None
            }
        }
    )*};
}
integer!(
    i8: signed,
    i16: signed,
    i32: signed,
    i64: signed,
    u8: unsigned,
    u16: unsigned,
    u32: unsigned,
    u64: unsigned
);

macro_rules! float {
    ($($ty:ty: $single:ident),*) => {$(
        impl Num for $ty {
            const FLOAT: bool = true;
            fn add(self, other: $ty) -> $ty {
                self + other
            }
            fn sub(self, other: $ty) -> $ty {
                self - other
            }
            fn mul(self, other: $ty) -> $ty {
                self * other
            }
            fn div(self, other: $ty) -> $ty {
                self / other
            }
            fn is_zero(self) -> bool {
                self == 0.0
            }
            fn modulus(self, other: $ty) -> $ty {
                self % other
            }
            fn fmod(self, other: $ty) -> $ty {
                self % other
            }
            fn min_nan(self, other: $ty) -> $ty {
                if self.is_nan() || other.is_nan() { <$ty>::NAN } else { self.min(other) }
            }
            fn max_nan(self, other: $ty) -> $ty {
                if self.is_nan() || other.is_nan() { <$ty>::NAN } else { self.max(other) }
            }
            fn to_f64(self) -> f64 {
                f64::from(self)
            }
            fn from_f64(value: f64) -> $ty {
                value as $ty
            }
            fn as_f32(self) -> Option<f32> {
                as_f32!($single, self)
            }
        }
    )*};
}

/// The float of 32 bits itself, or none for a double.
macro_rules! as_f32 {
    (single, $x:expr) => {
        Some($x)
    };
    (double, $x:expr) => {{
        let _ = $x;
        None
    }};
}
float!(f32: single, f64: double);

/// Pow of `base` by `exponent` as the original's `std::pow`: in float when both are floats of 32 bits, in double
/// otherwise, converted to the base's type.
pub(crate) fn pow<B: Num, E: Num>(base: B, exponent: E) -> B {
    match (base.as_f32(), exponent.as_f32()) {
        (Some(x), Some(y)) => B::from_f64(f64::from(x.powf(y))),
        _ => base.pow(exponent),
    }
}
