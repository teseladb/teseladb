// Origin: eeeb9658989fb071edd96db83b6d773d28f0232f8a8278a1c9009cd89b36b84f
// Origin: b8868fc468f3ab6cb13d82b8a343a5f6c3355b3c913a216e1f4923e7dddc6503
// Origin: 0be775668c64d16077f61f949c5baa0e2e4612e05e8056af8b625961ffa043f7
//! The error function and GELU (`erf.cpp`, `ErfKernelFma3.S`, `gelu.cpp`).
//!
//! Below 0.921875 in absolute value, an odd polynomial in `x`; above it, `1 - exp(-p(|x|))` with the sign of `x`, the
//! exponential by range reduction to a power of two and a polynomial. The vector kernel computes both branches and
//! merges them with masks; the scalar loop that finishes a buffer takes the branch. The FMA3 kernel is the same
//! computation on eight lanes with fused products, and finishes with one masked vector.

use super::lanes::{Lanes, LanesInt};
use super::{map, map_in_place};

pub(super) const UPPER_ABS_RANGE: f32 = 3.925;
pub(super) const SPLIT_BOUNDARY: f32 = 0.921_875;
pub(super) const SMALL: [f32; 6] =
    [-0.000_599_104_97, 0.004_993_396, -0.026_766_734, 0.112_818_025, -0.376_124_86, 0.128_379_15];
pub(super) const BIG: [f32; 7] = [
    1.729_489_3e-5,
    -0.000_383_208_68,
    0.003_883_934_3,
    -0.024_254_56,
    0.106_777_85,
    0.634_846_7,
    0.128_717_51,
];
const NEG_ZERO: f32 = -0.0;
const ONE: f32 = 1.0;
pub(super) const EXP_LOWER_RANGE: f32 = -88.376_26;
pub(super) const EXP_LOG2_RECIPROCAL: f32 = std::f32::consts::LOG2_E;
pub(super) const EXP_LOG2_HI: f32 = -0.693_145_75;
pub(super) const EXP_LOG2_LO: f32 = -1.428_606_8e-6;
pub(super) const EXP_P: [f32; 7] =
    [0.001_383_198_1, 0.008_375_5, 0.041_668_95, 0.166_664_47, 0.499_999_85, 1.0, 1.0];
pub(super) const EXP_C: f32 = 12_582_912.0;
const EXP_X7F: i32 = 127;

/// `1 / sqrt(2)`, the scale of GELU's argument.
pub(super) const INV_SQRT2: f32 = 0.707_106_77;

/// The error function of each lane.
#[inline(always)]
pub(super) fn vector<V: LanesInt>(v: V, value: V::F) -> V::F {
    let s = |x| v.splat(x);
    let neg_zero = s(NEG_ZERO);
    let sign_mask = v.and(value, neg_zero);
    let mut abs = v.and_not(neg_zero, value);
    abs = v.min(s(UPPER_ABS_RANGE), abs);
    let square = v.mul(abs, abs);

    let mut small = s(SMALL[0]);
    for &c in &SMALL[1..] {
        small = v.mul_add(small, square, s(c));
    }
    small = v.mul_add(small, abs, abs);
    let split = v.gt(abs, s(SPLIT_BOUNDARY));
    small = v.and_not(split, small);
    let abs = v.and(split, abs);

    let mut big = s(BIG[0]);
    for &c in &BIG[1..] {
        big = v.mul_add(big, abs, s(c));
    }
    big = v.mul_add(big, abs, abs);
    big = v.xor(big, neg_zero);
    big = v.max(s(EXP_LOWER_RANGE), big);

    let exp_c = s(EXP_C);
    let mut r = v.mul_add(s(EXP_LOG2_RECIPROCAL), big, exp_c);
    r = v.sub(r, exp_c);
    let mut fx = v.mul_add(r, s(EXP_LOG2_HI), big);
    fx = v.mul_add(r, s(EXP_LOG2_LO), fx);
    let mut y = s(EXP_P[0]);
    for &c in &EXP_P[1..] {
        y = v.mul_add(y, fx, s(c));
    }
    let power = v.cast_f(v.shl23(v.add_i(v.trunc_i(r), v.splat_i(EXP_X7F))));
    y = v.mul(y, power);
    y = v.sub(s(ONE), y);
    y = v.or(small, y);
    v.or(y, sign_mask)
}

/// `y * 2^e` for the integral `e` of the exponential's range reduction, rounded once as `ldexpf`.
fn ldexp(y: f32, e: i32) -> f32 {
    let pow2 = |k: i32| f32::from_bits(((k + 127) as u32) << 23);
    if e >= -126 { y * pow2(e) } else { y * pow2(-64) * pow2(e + 64) }
}

/// The error function of one element, as the original's loop that finishes a buffer.
pub(super) fn scalar<V: Lanes>(v: V, value: f32) -> f32 {
    let fma = |a, b, c| v.scalar_mul_add(a, b, c);
    let abs = value.abs();
    if abs > SPLIT_BOUNDARY {
        let abs = UPPER_ABS_RANGE.min(abs);
        let mut big = BIG[0];
        for &c in &BIG[1..] {
            big = fma(big, abs, c);
        }
        big = fma(big, abs, abs);
        big = (-big).max(EXP_LOWER_RANGE);
        let mut r = fma(EXP_LOG2_RECIPROCAL, big, EXP_C);
        r -= EXP_C;
        let mut fx = fma(r, EXP_LOG2_HI, big);
        fx = fma(r, EXP_LOG2_LO, fx);
        let mut y = EXP_P[0];
        for &c in &EXP_P[1..] {
            y = fma(y, fx, c);
        }
        let r = 1.0 - ldexp(y, r as i32);
        if value <= -0.0 { -r } else { r }
    } else {
        let square = abs * abs;
        let mut r = SMALL[0];
        for &c in &SMALL[1..] {
            r = fma(r, square, c);
        }
        fma(r, value, value)
    }
}

/// The error function of `input` into `output`, of the same length.
#[inline(always)]
pub(super) fn kernel<V: LanesInt>(v: V, input: &[f32], output: &mut [f32]) {
    map(v, input, output, |x| vector(v, x), |x| scalar(v, x));
}

/// GELU with the error function: `0.5 * x * (1 + erf(x / sqrt(2)))`, in the original's three passes.
#[inline(always)]
pub(super) fn gelu<V: LanesInt>(v: V, input: &[f32], output: &mut [f32]) {
    for (o, &x) in output.iter_mut().zip(input) {
        *o = x * INV_SQRT2;
    }
    map_in_place(v, output, |x| vector(v, x), |x| scalar(v, x));
    for (o, &x) in output.iter_mut().zip(input) {
        *o = 0.5 * x * (*o + 1.0);
    }
}
