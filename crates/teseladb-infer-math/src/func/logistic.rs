// Origin: cceb03c336d2f85db9ec6add9678b68831776c732922aa2b6f541f9d1e53472a
// Origin: 6f3095ba996b7d1a03405695750e3a1b3e8bd9fe0489fa75079822eb3796e311
// Origin: 33383d3d631666b2636c1aeba9712a17f7249ac5a72de9ba15f71ad7ceb656da
//! The logistic function and SiLU (`logistic.cpp`, `LogisticKernelFma3.S`, `silu.cpp`): a rational function of `x`
//! clamped to [-18, 18], plus one half. The generic kernel clamps the result to [0, 1]; the FMA3 kernel only to 0 and
//! above, as the original's assembler does.

use super::lanes::Lanes;
use super::map_in_place;

pub(super) const LOWER_RANGE: f32 = -18.0;
pub(super) const UPPER_RANGE: f32 = 18.0;
pub(super) const ALPHA: [f32; 5] =
    [4.370_31e-11, 1.156_273_2e-7, 6.085_749e-5, 0.008_513_771, 0.248_287_95];
pub(super) const BETA: [f32; 6] =
    [6.102_473_7e-13, 5.761_021_4e-9, 6.291_068e-6, 0.001_701_988_2, 0.116_817_65, 0.993_151_9];
pub(super) const ONE_HALF: f32 = 0.5;

/// The logistic function of each lane.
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
    let r = v.add(v.div(p, q), s(ONE_HALF));
    let r = v.max(s(0.0), r);
    if V::ASSEMBLER { r } else { v.min(s(1.0), r) }
}

/// The logistic function of one element, as the original's loop that finishes a buffer.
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
    (p / q + 0.5).clamp(0.0, 1.0)
}

/// The logistic function of `buffer`, in place.
#[inline(always)]
pub(super) fn kernel<V: Lanes>(v: V, buffer: &mut [f32]) {
    map_in_place(v, buffer, |x| vector(v, x), |x| scalar(v, x));
}

/// SiLU, `x * logistic(x)`, as the original: the logistic function, then the element-wise product.
#[inline(always)]
pub(super) fn silu<V: Lanes>(v: V, input: &[f32], output: &mut [f32]) {
    output.copy_from_slice(input);
    kernel(v, output);
    super::eltwise::mul_assign(v, input, output);
}
