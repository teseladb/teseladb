// Origin: 2257451dd576cb59a7e4e606b6e5c9e433f8375e433dff0fe60f23902f79d386
// Origin: c4317e7b9d8fa06953e69977e8e87dbfd4d6c5d4153080f1deeda0c2e4a0947c
// Origin: 69cf9561f9f614c01f7108a9e0e6fc33e9ce8467d0c17983d37799168f2bd36b
//! The direct convolution kernels (026 FR-081), from the original's `MlasConvDepthwiseFloat_CHW` and
//! `MlasConvDepthwiseWithMultiplierFloat_CHW` with its AVX-512F kernel.
//!
//! The 3×3 depthwise kernel (aarch64, stride 1, padding of at most 1) computes 4 columns at a time with the original's
//! fused multiply-add per lane and the rest one by one. With the NEON kernel the 4 columns are NEON vectors; with the
//! scalar kernel they are 4 lanes of `f32::mul_add`, which give the same bits. The 7×7 kernel with two filters per
//! group (x86_64 with AVX-512F, stride 2, padding 3) reads each kernel row as one masked vector of 7 lanes, sums the
//! row products with fused multiply-adds and reduces the vector as `_mm512_reduce_add_ps`; the points whose window
//! leaves the input take the original's scalar loop.

use super::Work;
use crate::platform::FloatKernel;

/// Whether the original takes its 3×3 depthwise kernel: aarch64, two dimensions, one channel and one filter per
/// group, a 3×3 kernel, stride and dilation 1 and padding of at most 1.
pub(super) fn takes_depthwise(w: &Work) -> bool {
    cfg!(target_arch = "aarch64")
        && w.dims == 2
        && w.filters == 1
        && w.channels == 1
        && w.kernel[1..] == [3, 3]
        && w.pad_before.iter().chain(&w.pad_after).all(|&p| p <= 1)
        && w.stride[1..] == [1, 1]
        && w.dilation[1..] == [1, 1]
}

/// Whether the original takes its 7×7 kernel with two filters per group: the AVX-512F kernel, two dimensions, more
/// than one group, one channel and two filters per group, a 7×7 kernel, stride 2, dilation 1 and padding 3.
#[cfg(target_arch = "x86_64")]
pub(super) fn takes_multiplier_two(w: &Work, kernel: FloatKernel) -> bool {
    kernel.name() == "avx512f"
        && w.dims == 2
        && w.groups > 1
        && w.channels == 1
        && w.filters == 2
        && w.kernel[1..] == [7, 7]
        && w.pad_before[1..] == [3, 3]
        && w.pad_after[1..] == [3, 3]
        && w.stride[1..] == [2, 2]
        && w.dilation[1..] == [1, 1]
}

/// Outside x86_64 there is no AVX-512F kernel, so the 7×7 kernel with two filters is never taken; its code is built
/// only where it runs.
#[cfg(not(target_arch = "x86_64"))]
pub(super) fn takes_multiplier_two(_: &Work, _: FloatKernel) -> bool {
    false
}

/// The direct kernel the preparation picked ([`takes_depthwise`] or [`takes_multiplier_two`]) on one batch and group.
pub(super) fn direct(
    w: &Work,
    kernel: FloatKernel,
    input: &[f32],
    filter: &[f32],
    output: &mut [f32],
) {
    #[cfg(target_arch = "x86_64")]
    if takes_multiplier_two(w, kernel) {
        return multiplier_two(w, input, filter, output);
    }
    depthwise(w, kernel, input, filter, output);
}

/// Four columns of the output.
type Lanes = [f32; 4];

/// `acc + c · w` lane by lane with one rounding, as the original's `MlasMultiplyAddFloat32x4` with a scalar.
fn fma4(c: Lanes, w: f32, acc: Lanes) -> Lanes {
    std::array::from_fn(|i| c[i].mul_add(w, acc[i]))
}

/// The three products of one kernel row on four columns from `base`: the original's `DepthwiseAccumulateRowVector`.
fn row4(neon: bool, acc: Lanes, row: Option<&[f32]>, base: usize, w: [f32; 3]) -> Lanes {
    let Some(row) = row else { return acc };
    let load = |offset: usize| -> Lanes { std::array::from_fn(|i| row[base + offset + i]) };
    #[cfg(target_arch = "aarch64")]
    if neon {
        return neon::row4(acc, &row[base..base + 6], w);
    }
    #[cfg(not(target_arch = "aarch64"))]
    let _ = neon;
    let acc = fma4(load(0), w[0], acc);
    let acc = fma4(load(1), w[1], acc);
    fma4(load(2), w[2], acc)
}

/// The value at column `col` of a row, or 0 outside it: the original's `DepthwiseSampleValue`.
fn sample(row: Option<&[f32]>, col: isize) -> f32 {
    match row {
        Some(row) if col >= 0 && (col as usize) < row.len() => row[col as usize],
        _ => 0.0,
    }
}

/// The original's `DepthwiseComputeEdge`: one output column whose window may leave the input.
fn edge(rows: [Option<&[f32]>; 3], iw: isize, f: &[f32]) -> f32 {
    let mut acc = 0.0f32;
    for (r, row) in rows.iter().enumerate() {
        for c in 0..3 {
            acc += sample(*row, iw + c as isize) * f[r * 3 + c];
        }
    }
    acc
}

/// The original's `MlasConv2dSingleChannel_CHW_Kernel3x3_Pad01_Dilation1` on one batch and group.
pub(super) fn depthwise(
    w: &Work,
    kernel: FloatKernel,
    input: &[f32],
    filter: &[f32],
    output: &mut [f32],
) {
    let neon = kernel.name() == "neon";
    let [_, height, width] = w.input;
    let [_, out_rows, out_cols] = w.output;
    let (pad_top, pad_left, pad_right) = (w.pad_before[1], w.pad_before[2], w.pad_after[2]);
    let beta = w.beta;
    let accumulate = beta != 0.0;
    let f = &filter[..9];
    let weights = |r: usize| [f[r * 3], f[r * 3 + 1], f[r * 3 + 2]];
    for oh in 0..out_rows {
        let ih = oh as isize - pad_top as isize;
        let rows: [Option<&[f32]>; 3] = std::array::from_fn(|r| {
            let index = ih + r as isize;
            (index >= 0 && (index as usize) < height)
                .then(|| &input[index as usize * width..][..width])
        });
        let out_row = &mut output[oh * out_cols..][..out_cols];
        let mut ow = 0;
        let edge_at = |ow: usize, out_row: &mut [f32]| {
            let mut acc = edge(rows, ow as isize - pad_left as isize, f);
            if accumulate {
                acc += beta * out_row[ow];
            }
            out_row[ow] = acc;
        };
        // The preparation checked the output against the input: a row has `width + pad_left + pad_right - 2 >= 1`
        // columns, so the left edge is inside it; the interior has `width - 2` columns (none for a width of 1), so a
        // block of four from `base` reads up to `base + 6 <= width` (the original's guard of the block never fires).
        if pad_left != 0 {
            edge_at(ow, out_row);
            ow += 1;
        }
        let interior = out_cols.saturating_sub(pad_left + pad_right);
        let mut processed = 0;
        while processed + 4 <= interior {
            let base = ow - pad_left;
            let mut acc = [0.0f32; 4];
            for (r, row) in rows.iter().enumerate() {
                acc = row4(neon, acc, *row, base, weights(r));
            }
            if accumulate {
                let prev: Lanes = std::array::from_fn(|i| out_row[ow + i]);
                acc = fma4(prev, beta, acc);
            }
            out_row[ow..ow + 4].copy_from_slice(&acc);
            ow += 4;
            processed += 4;
        }
        while processed < interior {
            let base = ow - pad_left;
            let mut acc = 0.0f32;
            for (r, row) in rows.iter().enumerate() {
                if let Some(row) = row {
                    let wr = weights(r);
                    acc += row[base] * wr[0];
                    acc += row[base + 1] * wr[1];
                    acc += row[base + 2] * wr[2];
                }
            }
            if accumulate {
                acc += beta * out_row[ow];
            }
            out_row[ow] = acc;
            ow += 1;
            processed += 1;
        }
        // A width of 1 with padding on both sides has one column, which the left edge already wrote.
        if pad_right != 0 && ow < out_cols {
            edge_at(ow, out_row);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
mod neon {
    use std::arch::aarch64::{float32x4_t, vfmaq_n_f32, vld1q_f32, vst1q_f32};

    use super::Lanes;

    /// [`super::row4`] with NEON vectors: three fused multiply-adds of the row from 0, 1 and 2.
    pub(super) fn row4(acc: Lanes, row: &[f32], w: [f32; 3]) -> Lanes {
        assert!(row.len() >= 6, "a row of four columns and its kernel");
        let mut out = [0.0f32; 4];
        // SAFETY: NEON is part of every aarch64 target; `row` holds 6 values, so the loads at 0, 1 and 2 read 4 values
        // each inside it, and `acc` and `out` are arrays of 4 `f32`.
        unsafe {
            let mut v: float32x4_t = vld1q_f32(acc.as_ptr());
            v = vfmaq_n_f32(v, vld1q_f32(row.as_ptr()), w[0]);
            v = vfmaq_n_f32(v, vld1q_f32(row.as_ptr().add(1)), w[1]);
            v = vfmaq_n_f32(v, vld1q_f32(row.as_ptr().add(2)), w[2]);
            vst1q_f32(out.as_mut_ptr(), v);
        }
        out
    }
}

/// The original's scalar border point of the 7×7 kernel with two filters: windows that leave the input.
#[cfg(target_arch = "x86_64")]
fn multiplier_two_border(
    (input, height, width): (&[f32], usize, usize),
    (f0, f1): (&[f32], &[f32]),
    (out0, out1): (&mut [f32], &mut [f32]),
    (oh, ow, out_width): (usize, usize, usize),
    beta: f32,
) {
    let origin_y = (oh * 2) as isize - 3;
    let origin_x = (ow * 2) as isize - 3;
    let index = oh * out_width + ow;
    let mut acc0 = if beta == 0.0 { 0.0 } else { out0[index] * beta };
    let mut acc1 = if beta == 0.0 { 0.0 } else { out1[index] * beta };
    for kh in 0..7 {
        let ih = origin_y + kh as isize;
        if ih < 0 || ih >= height as isize {
            continue;
        }
        let row = &input[ih as usize * width..][..width];
        for kw in 0..7 {
            let iw = origin_x + kw as isize;
            if iw < 0 || iw >= width as isize {
                continue;
            }
            let value = row[iw as usize];
            acc0 += value * f0[kh * 7 + kw];
            acc1 += value * f1[kh * 7 + kw];
        }
    }
    out0[index] = acc0;
    out1[index] = acc1;
}

/// The original's `MlasConvDepthwiseMultiplier2CHWKernel7x7S2Avx512F` on one batch and group, whose shape
/// [`takes_multiplier_two`] accepted.
#[cfg(target_arch = "x86_64")]
fn multiplier_two(w: &Work, input: &[f32], filter: &[f32], output: &mut [f32]) {
    let [_, height, width] = w.input;
    let [_, out_height, out_width] = w.output;
    let (f0, f1) = filter[..98].split_at(49);
    let (out0, out1) = output[..2 * w.output_size].split_at_mut(w.output_size);
    for oh in 0..out_height {
        let origin_y = (oh * 2) as isize - 3;
        let interior_y = origin_y >= 0 && origin_y + 7 <= height as isize;
        for ow in 0..out_width {
            let origin_x = (ow * 2) as isize - 3;
            let interior_x = origin_x >= 0 && origin_x + 7 <= width as isize;
            if !(interior_y && interior_x) {
                let shape = (input, height, width);
                multiplier_two_border(shape, (f0, f1), (out0, out1), (oh, ow, out_width), w.beta);
                continue;
            }
            let (y, x) = (origin_y as usize, origin_x as usize);
            let window: [&[f32]; 7] = std::array::from_fn(|kh| &input[(y + kh) * width + x..][..7]);
            let (mut acc0, mut acc1) = avx512::window(&window, f0, f1);
            let index = oh * out_width + ow;
            if w.beta != 0.0 {
                acc0 += out0[index] * w.beta;
                acc1 += out1[index] * w.beta;
            }
            out0[index] = acc0;
            out1[index] = acc1;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code)]
mod avx512 {
    use std::arch::x86_64::{
        __m512, _mm512_fmadd_ps, _mm512_maskz_loadu_ps, _mm512_reduce_add_ps, _mm512_setzero_ps,
    };

    /// The 7 lanes of a kernel row.
    const VALID_KERNEL_MASK: u16 = 0x007F;

    /// The two sums of one interior window: per kernel row, the 7 input values times the 7 weights of each filter,
    /// fused into one vector per filter, then each vector reduced.
    pub(super) fn window(rows: &[&[f32]; 7], f0: &[f32], f1: &[f32]) -> (f32, f32) {
        assert!(
            rows.iter().all(|r| r.len() >= 7) && f0.len() >= 49 && f1.len() >= 49,
            "7×7 window and filters"
        );
        // SAFETY: the kernel is only prepared when the CPU has AVX-512F ([`super::takes_multiplier_two`] asks for the
        // `avx512f` matrix kernel, which only exists on such CPUs); every masked load reads 7 lanes, inside a row of at
        // least 7 values or inside a filter of 49.
        unsafe { sums(rows, f0, f1) }
    }

    /// # Safety
    ///
    /// The CPU has AVX-512F, every row holds at least 7 values and each filter at least 49.
    #[target_feature(enable = "avx512f")]
    unsafe fn sums(rows: &[&[f32]; 7], f0: &[f32], f1: &[f32]) -> (f32, f32) {
        let mut acc0: __m512 = _mm512_setzero_ps();
        let mut acc1: __m512 = _mm512_setzero_ps();
        for (kh, row) in rows.iter().enumerate() {
            // SAFETY: the caller checked that each row has 7 values and each filter 49; the mask reads lanes 0 to 6.
            let (input, w0, w1) = unsafe {
                (
                    _mm512_maskz_loadu_ps(VALID_KERNEL_MASK, row.as_ptr()),
                    _mm512_maskz_loadu_ps(VALID_KERNEL_MASK, f0.as_ptr().add(kh * 7)),
                    _mm512_maskz_loadu_ps(VALID_KERNEL_MASK, f1.as_ptr().add(kh * 7)),
                )
            };
            acc0 = _mm512_fmadd_ps(input, w0, acc0);
            acc1 = _mm512_fmadd_ps(input, w1, acc1);
        }
        (_mm512_reduce_add_ps(acc0), _mm512_reduce_add_ps(acc1))
    }
}
