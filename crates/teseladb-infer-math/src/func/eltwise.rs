// Origin: e8fc7b2f4bf1ba2e725af71edd87b505b1cffb97a10b7382d112f79815622afa
// Origin: 3212fed3089b9bc6063b14e3bc6d70744c0ca59a82e25f43c602ef46056e4d7c
// Origin: b65bcee14a4f69f0eda08f59b0b57a2f0d16a785b6fce851264c29a57b41dcda
// Origin: 4a983282f0e70c0f80900596dda176c4ef07a127627cdbcc5798ad31046ddc63
//! Element-wise sum and product of two buffers (`eltwise.cpp`): whole vectors, then element by element. The NEON
//! dispatch of the original (`eltwise_kernel_neon`) only adds 16-bit floats, which the importer converts to `f32`.

use super::lanes::Lanes;

/// `output[i] = f(left[i], right[i])` with `vector` on whole vectors and `scalar` on the rest.
#[inline(always)]
fn zip<V: Lanes>(
    v: V,
    left: &[f32],
    right: &[f32],
    output: &mut [f32],
    vector: impl Fn(V::F, V::F) -> V::F,
    scalar: impl Fn(f32, f32) -> f32,
) {
    let n = V::N;
    let whole = output.len() / n * n;
    for i in (0..whole).step_by(n) {
        let r = vector(v.load(&left[i..]), v.load(&right[i..]));
        v.store(r, &mut output[i..]);
    }
    for i in whole..output.len() {
        output[i] = scalar(left[i], right[i]);
    }
}

/// `output = left + right`.
#[inline(always)]
pub(super) fn add<V: Lanes>(v: V, left: &[f32], right: &[f32], output: &mut [f32]) {
    zip(v, left, right, output, |a, b| v.add(a, b), |a, b| a + b);
}

/// `output = left * right`.
#[inline(always)]
pub(super) fn mul<V: Lanes>(v: V, left: &[f32], right: &[f32], output: &mut [f32]) {
    zip(v, left, right, output, |a, b| v.mul(a, b), |a, b| a * b);
}

/// `buffer = left * buffer`, the product the original runs in place for SiLU.
#[inline(always)]
pub(super) fn mul_assign<V: Lanes>(v: V, left: &[f32], buffer: &mut [f32]) {
    let n = V::N;
    let whole = buffer.len() / n * n;
    for i in (0..whole).step_by(n) {
        let r = v.mul(v.load(&left[i..]), v.load(&buffer[i..]));
        v.store(r, &mut buffer[i..]);
    }
    for (b, &l) in buffer[whole..].iter_mut().zip(&left[whole..]) {
        *b *= l;
    }
}
