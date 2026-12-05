// Origin: dfd1bbf2f38d46a7db58ab1ac61d7e6ed74129ec1e24d1b0d7d737ca9c449627
// Origin: 449958217fdb90fafe3b3e3e7c134d3e6fc3b13443fc2e92e8dc12be1cae4995
//! The hyperbolic tangent (`tanh.cpp`, `TanhKernelFma3.S`): a rational function of `x` clamped to [-9, 9].

use super::lanes::Lanes;
use super::map_in_place;

const LOWER_RANGE: f32 = -9.0;
const UPPER_RANGE: f32 = 9.0;
const ALPHA: [f32; 7] = [
    -2.760_768_4e-16,
    2.000_188e-13,
    -8.604_672e-11,
    5.122_297_3e-8,
    1.485_722_35e-5,
    0.000_637_261_95,
    0.004_893_524_6,
];
const BETA: [f32; 4] = [1.198_258_4e-6, 0.000_118_534_71, 0.002_268_434_7, 0.004_893_525];

/// The hyperbolic tangent of each lane.
#[inline(always)]
pub(super) fn vector<V: Lanes>(v: V, value: V::F) -> V::F {
    let s = |x| v.splat(x);
    let value = v.min(s(UPPER_RANGE), v.max(s(LOWER_RANGE), value));
    let square = v.mul(value, value);
    let mut p = v.mul_add(square, s(ALPHA[0]), s(ALPHA[1]));
    for &c in &ALPHA[2..] {
        p = v.mul_add(p, square, s(c));
    }
    p = v.mul(p, value);
    let mut q = v.mul_add(square, s(BETA[0]), s(BETA[1]));
    for &c in &BETA[2..] {
        q = v.mul_add(q, square, s(c));
    }
    v.div(p, q)
}

/// The hyperbolic tangent of one element, as the original's loop that finishes a buffer.
pub(super) fn scalar<V: Lanes>(v: V, value: f32) -> f32 {
    let fma = |a, b, c| v.scalar_mul_add(a, b, c);
    let clamped = if value < LOWER_RANGE { LOWER_RANGE } else { value };
    let value = if clamped > UPPER_RANGE { UPPER_RANGE } else { clamped };
    let square = value * value;
    let mut p = fma(square, ALPHA[0], ALPHA[1]);
    for &c in &ALPHA[2..] {
        p = fma(p, square, c);
    }
    p *= value;
    let mut q = fma(square, BETA[0], BETA[1]);
    for &c in &BETA[2..] {
        q = fma(q, square, c);
    }
    p / q
}

/// The hyperbolic tangent of `buffer`, in place.
#[inline(always)]
pub(super) fn kernel<V: Lanes>(v: V, buffer: &mut [f32]) {
    map_in_place(v, buffer, |x| vector(v, x), |x| scalar(v, x));
}
