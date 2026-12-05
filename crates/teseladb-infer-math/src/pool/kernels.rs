// Origin: abc972cf1deb834cc1a5183d6cfe759c0225ce71552a757ae2d8e7babd476637
//! The three pooling kernels of the original, on one channel each: the plain loop (`MlasPool1DKernel`,
//! `MlasPool2DKernel`, `MlasPool3DKernel`), the one of 4 columns at a time (`MlasPool2DVectorKernel`,
//! `MlasPool3DVectorKernel`) and the global one (`MlasPoolGlobalKernel`).
//!
//! The 4 columns are 4 lanes of `f32`, each operation of the original's vectors done lane by lane: the maximum of
//! two lanes is the one of `maxps` (the first if it is greater, else the second), the sum of 4 lanes adds lanes 0
//! and 2, 1 and 3, then the two. The scalar maximum is the original's `std::max`. The two differ only on NaN.

use super::{PoolKind, Work, takes_global, takes_vector};

/// One kernel: the parameters, one plane of the input and its plane of the output.
pub(crate) type Routine = fn(&Work, &[f32], &mut [f32]);

/// Four lanes of the original's vectors.
type Lanes = [f32; 4];

/// The kernel of `work`, as the original's `MlasPool` chooses it.
pub(crate) fn choose(work: &Work) -> Routine {
    if takes_global(work) {
        global
    } else if takes_vector(work) {
        vector
    } else {
        generic
    }
}

/// The value a window starts from (the original's `InitialValue`).
fn initial(kind: PoolKind) -> f32 {
    if kind == PoolKind::Maximum { f32::MIN } else { 0.0 }
}

/// One value into the reduction, as the original's scalar `Reduce`.
fn reduce(kind: PoolKind, r: f32, v: f32) -> f32 {
    match kind {
        PoolKind::Maximum => {
            if r < v {
                v
            } else {
                r
            }
        }
        PoolKind::AverageExcludePad | PoolKind::AverageIncludePad => r + v,
    }
}

/// One lane into the reduction, as the original's vector `Reduce`.
fn reduce_lane(kind: PoolKind, r: f32, v: f32) -> f32 {
    match kind {
        PoolKind::Maximum => {
            if r > v {
                r
            } else {
                v
            }
        }
        PoolKind::AverageExcludePad | PoolKind::AverageIncludePad => r + v,
    }
}

fn reduce_lanes(kind: PoolKind, r: Lanes, v: Lanes) -> Lanes {
    std::array::from_fn(|l| reduce_lane(kind, r[l], v[l]))
}

/// The 4 lanes into one value, as the original's `MlasReduceMaximumFloat32x4` and `MlasReduceAddFloat32x4`.
fn horizontal(kind: PoolKind, v: Lanes) -> f32 {
    let (a, b) = (reduce_lane(kind, v[0], v[2]), reduce_lane(kind, v[1], v[3]));
    reduce_lane(kind, a, b)
}

/// The window of output `p` on axis `d`, clamped to the input: `start..end`.
fn window(work: &Work, d: usize, p: usize) -> (usize, usize) {
    let start = (p * work.stride[d]) as i64 - work.pad_before[d] as i64;
    let end = (start + work.kernel[d] as i64).min(work.input[d] as i64);
    (start.max(0) as usize, end.max(0) as usize)
}

/// The plain loop over every window, the last axis fastest.
fn generic(work: &Work, input: &[f32], output: &mut [f32]) {
    let kind = work.kind;
    let [_, ih, iw] = [work.input[0], work.input[1], work.input[2]];
    let kernel_size = (work.kernel[0] * work.kernel[1] * work.kernel[2]) as f32;
    let mut out = output.iter_mut();
    for pd in 0..work.output[0] {
        let (d0, d1) = window(work, 0, pd);
        for ph in 0..work.output[1] {
            let (h0, h1) = window(work, 1, ph);
            for pw in 0..work.output[2] {
                let (w0, w1) = window(work, 2, pw);
                let mut m = initial(kind);
                for d in d0..d1 {
                    for h in h0..h1 {
                        for &v in &input[(d * ih + h) * iw + w0..(d * ih + h) * iw + w1.max(w0)] {
                            m = reduce(kind, m, v);
                        }
                    }
                }
                let count = d1.saturating_sub(d0) * h1.saturating_sub(h0) * w1.saturating_sub(w0);
                m = match kind {
                    PoolKind::Maximum => m,
                    PoolKind::AverageExcludePad => m / count as f32,
                    PoolKind::AverageIncludePad => m / kernel_size,
                };
                if let Some(o) = out.next() {
                    *o = m;
                }
            }
        }
    }
}

/// The global pooling of one plane: 4 lanes at a time, the lanes into one value, then the rest one at a time.
fn global(work: &Work, input: &[f32], output: &mut [f32]) {
    let kind = work.kind;
    let mut lanes = [initial(kind); 4];
    let (chunks, rest) = input.as_chunks::<4>();
    for &c in chunks {
        lanes = reduce_lanes(kind, lanes, c);
    }
    let mut m = horizontal(kind, lanes);
    for &v in rest {
        m = reduce(kind, m, v);
    }
    if kind != PoolKind::Maximum {
        m /= work.input_size as f32;
    }
    output[0] = m;
}

/// The rows of output `p` on a row axis as the kernel of 4 columns takes them: a start before or past the input
/// becomes 0, as the original's unsigned start does.
fn rows(work: &Work, d: usize, p: usize) -> (usize, usize) {
    let start = (p * work.stride[d]) as i64 - work.pad_before[d] as i64;
    let end = (start + work.kernel[d] as i64).min(work.input[d] as i64) as usize;
    let start = if start < 0 || start >= work.input[d] as i64 { 0 } else { start as usize };
    (start, end)
}

/// The kernel of 4 columns, for 2 and 3 dimensions (axis 0 of a 2-dimensional pooling is the depth of 1): for each
/// output row, each input column reduced across the rows of the window into a row buffer with the padding, then
/// the buffer reduced across the kernel's width 4 outputs at a time.
fn vector(work: &Work, input: &[f32], output: &mut [f32]) {
    let kind = work.kind;
    let (ih, iw) = (work.input[1], work.input[2]);
    let (kw, sw, pl) = (work.kernel[2], work.stride[2], work.pad_before[2]);
    let ow = work.output[2];
    let steps = if sw == 1 { ow.div_ceil(4) } else { ow.div_ceil(2) };
    let len = (pl + iw + work.pad_after[2] + 3).max(4 * steps.saturating_sub(1) + kw + 3);
    let mut buffer = vec![initial(kind); len];
    let kernel_size = (work.kernel[0] * work.kernel[1] * kw) as f32;
    let vector_cols = iw - iw % 4;
    let three_dims = work.dims == 3;
    let mut out = 0;
    for pd in 0..work.output[0] {
        let (d0, d1) = rows(work, 0, pd);
        for ph in 0..work.output[1] {
            let (h0, h1) = rows(work, 1, ph);
            let row_count = ((d1 - d0) * (h1 - h0)) as f32;
            for col in 0..iw {
                let lane = col < vector_cols;
                let mut values =
                    (d0..d1).flat_map(|d| (h0..h1).map(move |h| (d * ih + h) * iw + col));
                // The 2-dimensional kernel starts from its first row, the 3-dimensional one from the initial value.
                let mut m = if three_dims {
                    initial(kind)
                } else {
                    values.next().map_or(0.0, |i| input[i])
                };
                for i in values {
                    m = if lane {
                        reduce_lane(kind, m, input[i])
                    } else {
                        reduce(kind, m, input[i])
                    };
                }
                buffer[pl + col] = m;
            }
            for step in 0..steps {
                let base = 4 * step;
                let mut red: Lanes = std::array::from_fn(|l| buffer[base + l]);
                for t in 1..kw {
                    red = reduce_lanes(kind, red, std::array::from_fn(|l| buffer[base + t + l]));
                }
                red = divide(work, red, base, row_count, kernel_size);
                if sw == 1 {
                    let n = (ow - 4 * step).min(4);
                    output[out..out + n].copy_from_slice(&red[..n]);
                    out += n;
                } else {
                    let n = (ow - 2 * step).min(2);
                    output[out] = red[0];
                    if n == 2 {
                        output[out + 1] = red[2];
                    }
                    out += n;
                }
            }
        }
    }
}

/// The average of 4 lanes whose windows start at columns `base..base + 4` of the padded row, as the original's
/// `DivideExcludePad` and `DivideIncludePad`; the maximum as it is.
fn divide(work: &Work, red: Lanes, base: usize, row_count: f32, kernel_size: f32) -> Lanes {
    match work.kind {
        PoolKind::Maximum => red,
        PoolKind::AverageIncludePad => red.map(|r| r / kernel_size),
        PoolKind::AverageExcludePad => {
            let (kw, lower, upper) = (
                work.kernel[2] as f32,
                work.pad_before[2] as f32,
                (work.pad_before[2] + work.input[2]) as f32,
            );
            std::array::from_fn(|l| {
                let index = (base + l) as f32;
                let delta = (index + kw).min(upper) - index.max(lower);
                let divisor = reduce_lane(PoolKind::Maximum, delta * row_count, 1.0);
                red[l] / divisor
            })
        }
    }
}
