// Origin: eec01106e4eefc595efa5be3fdb17eabeff4a8bd82d6a1059520263b41fb75e7
// Origin: 5808efae77368a43c489eef29451dcc4d1f4a36f2b51b4ba2e1236a033b4ad8e
// Origin: 6f3abaa529a9f1844b79b3adb4c468efad78c0ddb561035c6799ffb9083f8c65
// Origin: 8c483ad1408d1772b5293125fd25875ba94f3ac5fd21f75c9d8edcfb358eeee1
//! The exponential, the softmax and its logarithm, and the minimum and maximum of a buffer (`compute.cpp`, with the
//! FMA3 exponential kernels of `TransKernelFma3.S` and the AVX softmax kernels of `SoftmaxKernelAvx.S`).
//!
//! The exponential reduces `x` to `2^m * exp(r)` with `m` rounded by adding a large constant, evaluates `exp(r)` by a
//! polynomial and rebuilds the power of two in two factors, which covers results down to the subnormals; the sum of
//! exponentials of a softmax takes inputs already reduced by the row's maximum and rebuilds the power in one factor.
//! A softmax row is its maximum, the sum of `exp(x - max)` (kept in the output unless the logarithm is asked for),
//! then a product by the inverse of the sum or a subtraction of its logarithm. The original spreads the rows over
//! its thread pool; here the caller's thread runs them all (the parallel trait of T280 spreads work in this crate).

use super::lanes::{Lanes, LanesInt};

pub(super) const LOWER_RANGE: f32 = -103.972_084;
const UPPER_RANGE: f32 = 88.776_26;
const LOWER_RANGE_SUM_EXP: f32 = -88.376_26;
pub(super) const ROUNDING_BIAS: f32 = 12_582_912.0;
pub(super) const LOG2_RECIPROCAL: f32 = std::f32::consts::LOG2_E;
pub(super) const LOG2_HIGH: f32 = -0.693_145_75;
pub(super) const LOG2_LOW: f32 = -1.428_606_8e-6;
/// `0x1.694000p-10`, `0x1.125edcp-7`, `0x1.555b5ap-5`, `0x1.555450p-3`, `0x1.fffff6p-2` and `0x1.000000p+0`.
const POLY: [u32; 6] =
    [0x3ab4_a000, 0x3c09_2f6e, 0x3d2a_adad, 0x3e2a_aa28, 0x3eff_fffb, 0x3f80_0000];
const MINIMUM_EXPONENT: i32 = 0xc100_0000_u32 as i32;
const MAXIMUM_EXPONENT: i32 = 0x3f80_0000;

pub(super) fn poly(i: usize) -> f32 {
    f32::from_bits(POLY[i])
}

/// The exponential of each lane.
#[inline(always)]
pub(super) fn exp_vector<V: LanesInt>(v: V, value: V::F) -> V::F {
    let s = |x| v.splat(x);
    let mut value = v.min(s(UPPER_RANGE), v.max(s(LOWER_RANGE), value));
    let bias = s(ROUNDING_BIAS);
    let biased = v.mul_add(value, s(LOG2_RECIPROCAL), bias);
    let m = v.sub(biased, bias);
    value = v.mul_add(m, s(LOG2_HIGH), value);
    value = v.mul_add(m, s(LOG2_LOW), value);

    let maximum = v.splat_i(MAXIMUM_EXPONENT);
    let mut overflow = v.shl23(v.cast_i(biased));
    let mut normal = v.min_i(overflow, maximum);
    normal = v.max_i(normal, v.splat_i(MINIMUM_EXPONENT));
    overflow = v.sub_i(overflow, normal);
    overflow = v.add_i(overflow, maximum);
    normal = v.add_i(normal, maximum);

    let mut p = s(poly(0));
    for i in 1..=5 {
        p = v.mul_add(p, value, s(poly(i)));
    }
    let overflow = v.cast_f(overflow);
    value = v.mul(value, overflow);
    p = v.mul_add(p, value, overflow);
    v.mul(p, v.cast_f(normal))
}

/// The exponential of `buffer`, in place: whole vectors, then one element at a time in the first lane (generic) or
/// one masked vector (FMA3).
#[inline(always)]
pub(super) fn exp<V: LanesInt>(v: V, buffer: &mut [f32]) {
    super::map_in_place(v, buffer, |x| exp_vector(v, x), |x| v.lane0(exp_vector(v, v.splat(x))));
}

/// `exp(x + negative_maximum)` for inputs at or below the maximum.
#[inline(always)]
fn sum_exp_vector<V: LanesInt>(v: V, value: V::F, negative_maximum: V::F) -> V::F {
    let s = |x| v.splat(x);
    let mut value = v.add(value, negative_maximum);
    value = v.max(s(LOWER_RANGE_SUM_EXP), value);
    let bias = s(ROUNDING_BIAS);
    let biased = v.mul_add(value, s(LOG2_RECIPROCAL), bias);
    let m = v.sub(biased, bias);
    value = v.mul_add(m, s(LOG2_HIGH), value);
    value = v.mul_add(m, s(LOG2_LOW), value);
    let normal = v.add_i(v.shl23(v.cast_i(biased)), v.splat_i(MAXIMUM_EXPONENT));
    let mut p = s(poly(0));
    for i in 1..=5 {
        p = v.mul_add(p, value, s(poly(i)));
    }
    p = v.mul_add(p, value, s(poly(5)));
    v.mul(p, v.cast_f(normal))
}

/// The sum of `exp(x + negative_maximum)` over `input`; each term goes to `output` when there is one.
#[inline(always)]
pub(super) fn sum_exp<V: LanesInt>(
    v: V,
    input: &[f32],
    mut output: Option<&mut [f32]>,
    negative_maximum: f32,
) -> f32 {
    let n = V::N;
    let neg_max = v.splat(negative_maximum);
    let whole = input.len() / n * n;
    let rest = &input[whole..];
    let mut acc = v.splat(0.0);
    for i in (0..whole).step_by(n) {
        let e = sum_exp_vector(v, v.load(&input[i..]), neg_max);
        acc = v.add(acc, e);
        if let Some(out) = output.as_deref_mut() {
            v.store(e, &mut out[i..]);
        }
    }
    if V::ASSEMBLER {
        if !rest.is_empty() {
            // One masked vector: the unused lanes read 0 with their maximum masked to 0, and their results are
            // dropped before the sum.
            let mut lanes = [0.0f32; 16];
            lanes[..rest.len()].copy_from_slice(rest);
            let mut maxima = [0.0f32; 16];
            maxima[..rest.len()].fill(negative_maximum);
            let e = sum_exp_vector(v, v.load(&lanes), v.load(&maxima));
            v.store(e, &mut lanes);
            lanes[rest.len()..].fill(0.0);
            acc = v.add(acc, v.load(&lanes));
            if let Some(out) = output {
                out[whole..].copy_from_slice(&lanes[..rest.len()]);
            }
        }
        return v.reduce_add(acc);
    }
    let mut total = if whole > 0 { v.reduce_add(acc) } else { 0.0 };
    for (j, &x) in rest.iter().enumerate() {
        let e = v.lane0(sum_exp_vector(v, v.splat(x), neg_max));
        total += e;
        if let Some(out) = output.as_deref_mut() {
            out[whole + j] = e;
        }
    }
    total
}

/// The largest element of `input`, starting from the lowest `f32`: four vectors at a time, then one, then elements.
#[inline(always)]
pub(super) fn reduce_max<V: Lanes>(v: V, input: &[f32]) -> f32 {
    let n = V::N;
    let mut maximum = f32::MIN;
    let mut i = 0;
    if input.len() >= n {
        let mut m0 = v.splat(maximum);
        if input.len() >= 4 * n {
            let (mut m1, mut m2, mut m3) = (m0, m0, m0);
            while input.len() - i >= 4 * n {
                m0 = v.max(m0, v.load(&input[i..]));
                m1 = v.max(m1, v.load(&input[i + n..]));
                m2 = v.max(m2, v.load(&input[i + 2 * n..]));
                m3 = v.max(m3, v.load(&input[i + 3 * n..]));
                i += 4 * n;
            }
            m0 = v.max(m0, m1);
            m2 = v.max(m2, m3);
            m0 = v.max(m0, m2);
        }
        while input.len() - i >= n {
            m0 = v.max(m0, v.load(&input[i..]));
            i += n;
        }
        maximum = v.reduce_max(m0);
    }
    for &x in &input[i..] {
        maximum = if maximum < x { x } else { maximum };
    }
    maximum
}

/// The smallest and the largest element of `input`.
#[inline(always)]
pub(super) fn min_max<V: Lanes>(v: V, input: &[f32]) -> (f32, f32) {
    let n = V::N;
    let mut minimum = f32::MAX;
    let mut maximum = f32::MIN;
    let mut i = 0;
    if input.len() >= n {
        let mut lo = [v.splat(minimum); 4];
        let mut hi = [v.splat(maximum); 4];
        while input.len() - i >= 4 * n {
            for k in 0..4 {
                let x = v.load(&input[i + k * n..]);
                hi[k] = v.max(hi[k], x);
                lo[k] = v.min(lo[k], x);
            }
            i += 4 * n;
        }
        let mut lo0 = v.min(v.min(lo[0], lo[1]), v.min(lo[2], lo[3]));
        let mut hi0 = v.max(v.max(hi[0], hi[1]), v.max(hi[2], hi[3]));
        while input.len() - i >= n {
            let x = v.load(&input[i..]);
            hi0 = v.max(hi0, x);
            lo0 = v.min(lo0, x);
            i += n;
        }
        minimum = v.reduce_min(lo0);
        maximum = v.reduce_max(hi0);
    }
    for &x in &input[i..] {
        maximum = if maximum < x { x } else { maximum };
        minimum = if x < minimum { x } else { minimum };
    }
    (minimum, maximum)
}

/// `buffer *= scale`, the last step of a softmax row.
#[inline(always)]
pub(super) fn softmax_output<V: Lanes>(v: V, buffer: &mut [f32], scale: f32) {
    let sv = v.splat(scale);
    super::map_in_place(v, buffer, |x| v.mul(sv, x), |x| x * scale);
}

/// `output = input + negative_maximum - logarithm`, the last step of a log-softmax row.
#[inline(always)]
pub(super) fn log_softmax_output<V: Lanes>(
    v: V,
    input: &[f32],
    output: &mut [f32],
    negative_maximum: f32,
    log: f32,
) {
    let nm = v.splat(negative_maximum);
    let lg = v.splat(log);
    output.copy_from_slice(input);
    super::map_in_place(v, output, |x| v.sub(v.add(x, nm), lg), |x| x + negative_maximum - log);
}
