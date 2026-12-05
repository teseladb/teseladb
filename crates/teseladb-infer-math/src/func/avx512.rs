// Origin: d07ef6fceb042fc9c9a383a9e4681a596c227e72a46e35003de2ce5c2bd5aa7a
// Origin: df0fe81625628226a4ab989c5567379ca596ac6152b9bc0fecfd6b8b84c0b98a
// Origin: 6420587df1b56a82a254c904e9905c14b8d27e4e0787d0a31ee4a8e15e3470e0
// Origin: 495c0b177ac45982888ea4fe7c4aceaf9fdce888ab10b70a0353df9a81c8e129
//! The AVX-512F kernels of the functions: the exponential and the softmax's sum of exponentials
//! (`TransKernelAvx512F.S`), the softmax's maximum (`SoftmaxKernelAvx512F.S`), GELU (`gelu_avx512f.cpp`) and SiLU
//! (`silu_avx512f.cpp`), on sixteen lanes with fused products, each buffer finished with one masked vector.
//!
//! The exponentials rebuild the power of two with `scalef` instead of the exponent's bits, so they have no upper
//! clamp and reach the subnormals in one step: `exp(100)` is infinity, `exp(+inf)` a NaN, as the original's. The sum
//! of exponentials clamps with the exponential's lower range, not the narrower one of the other kernels. GELU and SiLU
//! give back their input where it is a NaN.

use super::compute::{LOG2_HIGH, LOG2_LOW, LOG2_RECIPROCAL, LOWER_RANGE, ROUNDING_BIAS, poly};
use super::erf::{
    BIG, EXP_C, EXP_LOG2_HI, EXP_LOG2_LO, EXP_LOG2_RECIPROCAL, EXP_LOWER_RANGE, EXP_P, INV_SQRT2,
    SMALL, SPLIT_BOUNDARY, UPPER_ABS_RANGE,
};
use super::logistic::{ALPHA, BETA, ONE_HALF};
use super::wide::{LANES, Wide, x86_max};

/// `f` over `input` into `output` of the same length: whole vectors, then one masked vector over the rest.
#[inline(always)]
fn map<W: Wide>(w: W, input: &[f32], output: &mut [f32], f: impl Fn(W::F) -> W::F) {
    let whole = input.len() / LANES * LANES;
    for i in (0..whole).step_by(LANES) {
        w.store(f(w.load(&input[i..])), &mut output[i..]);
    }
    if whole < input.len() {
        let r = f(w.load_first(&input[whole..]));
        w.store_first(r, &mut output[whole..]);
    }
}

/// The exponential of each lane, `ComputeExp` of `TransKernelAvx512F.S`.
#[inline(always)]
fn exp_vector<W: Wide>(w: W, x: W::F) -> W::F {
    let s = |c| w.splat(c);
    let mut x = w.max(s(LOWER_RANGE), x);
    let bias = s(ROUNDING_BIAS);
    let m = w.sub(w.mul_add(x, s(LOG2_RECIPROCAL), bias), bias);
    x = w.mul_add(m, s(LOG2_HIGH), x);
    x = w.mul_add(m, s(LOG2_LOW), x);
    let mut p = s(poly(0));
    for i in 1..=4 {
        p = w.mul_add(p, x, s(poly(i)));
    }
    // `poly_56`, 1, twice: the fifth and the sixth coefficient.
    p = w.mul_add(p, x, s(poly(5)));
    p = w.mul_add(p, x, s(poly(5)));
    w.scalef(p, m)
}

/// The exponential of `input` into `output`, of the same length.
#[inline(always)]
pub(super) fn exp<W: Wide>(w: W, input: &[f32], output: &mut [f32]) {
    map(w, input, output, |x| exp_vector(w, x));
}

/// The sum of `exp(x + negative_maximum)` over `input`; each term goes to `output` when there is one.
///
/// The original takes three vectors per turn of its first loop, but adds them to its one accumulator in order, as
/// the loop of one vector does; the masked last vector adds only its lanes.
#[inline(always)]
pub(super) fn sum_exp<W: Wide>(
    w: W,
    input: &[f32],
    mut output: Option<&mut [f32]>,
    negative_maximum: f32,
) -> f32 {
    let neg = w.splat(negative_maximum);
    let mut acc = w.splat(0.0);
    let whole = input.len() / LANES * LANES;
    for i in (0..whole).step_by(LANES) {
        let e = exp_vector(w, w.add(neg, w.load(&input[i..])));
        acc = w.add(acc, e);
        if let Some(out) = output.as_deref_mut() {
            w.store(e, &mut out[i..]);
        }
    }
    let rest = input.len() - whole;
    if rest > 0 {
        let e = exp_vector(w, w.add(neg, w.load_first(&input[whole..])));
        acc = w.add_first(acc, e, rest);
        if let Some(out) = output {
            w.store_first(e, &mut out[whole..]);
        }
    }
    // The high eight lanes onto the low eight, two horizontal sums within each half, then the two halves.
    let a = w.to_array(acc);
    let s: [f32; 8] = std::array::from_fn(|i| a[i + 8] + a[i]);
    ((s[0] + s[1]) + (s[2] + s[3])) + ((s[4] + s[5]) + (s[6] + s[7]))
}

/// The largest element of `input`, starting from the lowest `f32`: four vectors at a time, then one, the lanes in a
/// tree, then the elements one by one.
#[inline(always)]
pub(super) fn reduce_max<W: Wide>(w: W, input: &[f32]) -> f32 {
    let n = input.len();
    let mut maximum = f32::MIN;
    let mut i = 0;
    if n >= LANES {
        let mut m0 = w.splat(f32::MIN);
        if n >= 4 * LANES {
            let (mut m1, mut m2, mut m3) = (m0, m0, m0);
            while n - i >= 4 * LANES {
                m0 = w.max(m0, w.load(&input[i..]));
                m1 = w.max(m1, w.load(&input[i + LANES..]));
                m2 = w.max(m2, w.load(&input[i + 2 * LANES..]));
                m3 = w.max(m3, w.load(&input[i + 3 * LANES..]));
                i += 4 * LANES;
            }
            m0 = w.max(m0, m1);
            m2 = w.max(m2, m3);
            m0 = w.max(m0, m2);
        }
        while n - i >= LANES {
            m0 = w.max(m0, w.load(&input[i..]));
            i += LANES;
        }
        let a = w.to_array(m0);
        let h8: [f32; 8] = std::array::from_fn(|j| x86_max(a[j], a[j + 8]));
        let h4: [f32; 4] = std::array::from_fn(|j| x86_max(h8[j], h8[j + 4]));
        maximum = x86_max(x86_max(h4[0], h4[2]), x86_max(h4[1], h4[3]));
    }
    for &x in &input[i..] {
        maximum = x86_max(maximum, x);
    }
    maximum
}

/// The exponential of GELU's error function, with its own polynomial and no clamp.
#[inline(always)]
fn gelu_exp<W: Wide>(w: W, value: W::F) -> W::F {
    let s = |c| w.splat(c);
    let c = s(EXP_C);
    let r = w.sub(w.mul_add(s(EXP_LOG2_RECIPROCAL), value, c), c);
    let mut fx = w.mul_add(r, s(EXP_LOG2_HI), value);
    fx = w.mul_add(r, s(EXP_LOG2_LO), fx);
    let mut y = s(EXP_P[0]);
    for &p in &EXP_P[1..] {
        y = w.mul_add(y, fx, s(p));
    }
    w.scalef(y, r)
}

/// The error function of each lane, `MlasGeluErfAvx512`.
#[inline(always)]
fn gelu_erf<W: Wide>(w: W, value: W::F) -> W::F {
    let s = |c| w.splat(c);
    let neg_zero = s(-0.0);
    let sign = w.and(value, neg_zero);
    let abs = w.min(s(UPPER_ABS_RANGE), w.and_not(neg_zero, value));
    let square = w.mul(abs, abs);
    let mut small = s(SMALL[0]);
    for &c in &SMALL[1..] {
        small = w.mul_add(small, square, s(c));
    }
    small = w.mul_add(small, abs, abs);
    let split = w.gt(abs, s(SPLIT_BOUNDARY));
    let big_input = w.blend(split, s(0.0), abs);
    let mut big = s(BIG[0]);
    for &c in &BIG[1..] {
        big = w.mul_add(big, big_input, s(c));
    }
    big = w.mul_add(big, big_input, big_input);
    big = w.max(s(EXP_LOWER_RANGE), w.xor(big, neg_zero));
    big = w.sub(s(1.0), gelu_exp(w, big));
    w.or(w.blend(split, small, big), sign)
}

/// GELU with the error function of `input` into `output`, of the same length.
#[inline(always)]
pub(super) fn gelu<W: Wide>(w: W, input: &[f32], output: &mut [f32]) {
    map(w, input, output, |x| {
        let erf = gelu_erf(w, w.mul(x, w.splat(INV_SQRT2)));
        let r = w.mul(w.mul(w.splat(0.5), x), w.add(erf, w.splat(1.0)));
        w.blend(w.unordered(x, x), r, x)
    });
}

/// The logistic function of each lane clamped to [0, 1], `MlasLogisticApproxAvx512`.
#[inline(always)]
fn logistic<W: Wide>(w: W, value: W::F) -> W::F {
    let s = |c| w.splat(c);
    let clamped =
        w.max(w.min(value, s(super::logistic::UPPER_RANGE)), s(super::logistic::LOWER_RANGE));
    let square = w.mul(clamped, clamped);
    let mut p = w.mul_add(square, s(ALPHA[0]), s(ALPHA[1]));
    for &c in &ALPHA[2..] {
        p = w.mul_add(p, square, s(c));
    }
    p = w.mul(p, clamped);
    let mut q = w.mul_add(square, s(BETA[0]), s(BETA[1]));
    for &c in &BETA[2..] {
        q = w.mul_add(q, square, s(c));
    }
    let r = w.add(w.div(p, q), s(ONE_HALF));
    w.min(w.max(r, s(0.0)), s(1.0))
}

/// SiLU, `x * logistic(x)`, of `input` into `output`, of the same length. The original takes two vectors per turn of
/// its first loop; each is computed alone.
#[inline(always)]
pub(super) fn silu<W: Wide>(w: W, input: &[f32], output: &mut [f32]) {
    map(w, input, output, |x| {
        let r = w.mul(x, logistic(w, x));
        w.blend(w.unordered(x, x), r, x)
    });
}
