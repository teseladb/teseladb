//! The attention by blocks of GroupQueryAttention, [`super::FlashAttentionGqa`] (026 T261, T262), against the plain
//! attention written out in `f64`: for each query row, `softmax(scale · q × Kᵀ + bias)` over the keys its causal
//! limit and its local window leave, times `V`, with the key-value head of its group. The shapes are those the
//! original's operator gives the kernel: grouped heads, a past in a present cache longer than the run, a local window,
//! a bias broadcast over the batch or the heads or neither, the packed query, a prefill by blocks that divide the
//! sequences and blocks that do not, and the decode of one token with and without the split of the keys by chunks.
//! The kernel has no softcap, smooth softmax or head sink: the operator takes the plain attention for them.

use super::tests::Lcg;
use super::{FlashAttentionGqa, FuncError, GqaAttentionBias};
use crate::parallel::testing::Counting;
use crate::platform::FloatKernel;

/// How far the result may land from the reference, absolute and relative.
const TOLERANCE: f32 = 2e-5;

/// One case: batches, heads, key-value heads, new queries, total keys, head size, past, present length, window.
#[derive(Clone, Copy, Debug)]
struct Case {
    b: usize,
    n: usize,
    kv_n: usize,
    s: usize,
    t: usize,
    h: usize,
    past: usize,
    present: usize,
    window: Option<usize>,
    /// The bias broadcast over (batch, head), or no bias.
    bias: Option<(bool, bool)>,
    /// Heads of the packed query (`N + 2 N_kv`), or `N` when unpacked.
    packed: bool,
}

/// The data of a case.
struct Data {
    q: Vec<f32>,
    q_batch_stride: usize,
    k: Vec<f32>,
    v: Vec<f32>,
    bias: Vec<f32>,
}

fn data(c: Case) -> Data {
    let mut rng = Lcg::new(c.b * 7919 + c.n * 631 + c.s * 37 + c.t * 3 + c.h);
    let q_heads = if c.packed { c.n + 2 * c.kv_n } else { c.n };
    let q_batch_stride = q_heads * c.s * c.h;
    let q = rng.fill(c.b * q_batch_stride, -1.0, 1.0);
    let cache = c.b * c.kv_n * c.present * c.h;
    let k = rng.fill(cache, -1.0, 1.0);
    let v = rng.fill(cache, -1.0, 1.0);
    let bias = match c.bias {
        Some((bb, bh)) => {
            let len = if bb { 1 } else { c.b } * if bh { 1 } else { c.n } * c.s * c.t;
            rng.fill(len, -0.5, 0.5)
        }
        None => Vec::new(),
    };
    Data { q, q_batch_stride, k, v, bias }
}

/// The plain attention of a case into `(B, S, N, H)`, in `f64`; a row that attends to no key is zero.
fn reference(c: Case, d: &Data, scale: f32) -> Vec<f32> {
    let mut out = vec![0.0f32; c.b * c.s * c.n * c.h];
    let factor = c.n / c.kv_n;
    for bi in 0..c.b {
        for ni in 0..c.n {
            let kv_head = (bi * c.kv_n + ni / factor) * c.present * c.h;
            for si in 0..c.s {
                let q_at = bi * d.q_batch_stride + (ni * c.s + si) * c.h;
                let qrow = &d.q[q_at..q_at + c.h];
                let causal_limit = c.past + si + 1;
                let start = match c.window {
                    Some(w) if causal_limit > w => causal_limit - w,
                    _ => 0,
                };
                let end = causal_limit.min(c.t);
                if start >= end {
                    continue;
                }
                let scores: Vec<f64> = (start..end)
                    .map(|ti| {
                        let krow = &d.k[kv_head + ti * c.h..kv_head + (ti + 1) * c.h];
                        let dot: f64 =
                            qrow.iter().zip(krow).map(|(&a, &k)| f64::from(a) * f64::from(k)).sum();
                        let bias = c.bias.map_or(0.0, |(bb, bh)| {
                            let heads = if bh { 1 } else { c.n };
                            let batch = if bb { 0 } else { bi };
                            let head = if bh { 0 } else { ni };
                            f64::from(d.bias[((batch * heads + head) * c.s + si) * c.t + ti])
                        });
                        dot * f64::from(scale) + bias
                    })
                    .collect();
                let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let exps: Vec<f64> = scores.iter().map(|x| (x - max).exp()).collect();
                let sum: f64 = exps.iter().sum();
                let dest = ((bi * c.s + si) * c.n + ni) * c.h;
                for col in 0..c.h {
                    let acc: f64 = (start..end)
                        .zip(&exps)
                        .map(|(ti, e)| e * f64::from(d.v[kv_head + ti * c.h + col]))
                        .sum();
                    out[dest + col] = (acc / sum) as f32;
                }
            }
        }
    }
    out
}

fn args<'a>(c: Case, d: &'a Data, blocks: (usize, usize), split: bool) -> FlashAttentionGqa<'a> {
    FlashAttentionGqa {
        batch_size: c.b,
        num_heads: c.n,
        kv_num_heads: c.kv_n,
        sequence_length: c.s,
        total_seqlen: c.t,
        head_size: c.h,
        past_seqlen: c.past,
        local_window_size: c.window,
        seqlen_present_kv: c.present,
        q_block_size: blocks.0,
        kv_block_size: blocks.1,
        scale: 1.0 / (c.h as f32).sqrt(),
        query: &d.q,
        q_batch_stride: d.q_batch_stride,
        k_cache: &d.k,
        v_cache: &d.v,
        attention_bias: c.bias.map(|(broadcast_batch, broadcast_head)| GqaAttentionBias {
            data: &d.bias,
            seqlen_stride: c.t,
            broadcast_batch,
            broadcast_head,
        }),
        flash_decoding: split,
    }
}

fn check(c: Case, blocks: (usize, usize), split: bool) {
    let d = data(c);
    let a = args(c, &d, blocks, split);
    let expected = reference(c, &d, a.scale);
    for kernel in FloatKernel::available() {
        let mut out = vec![f32::NAN; c.b * c.s * c.n * c.h];
        a.run(kernel, &mut out).unwrap();
        for (i, (&got, &want)) in out.iter().zip(&expected).enumerate() {
            let diff = (got - want).abs();
            assert!(
                diff <= TOLERANCE || diff <= want.abs() * TOLERANCE,
                "{kernel:?} {c:?} blocks {blocks:?} split {split} element {i}: {got} vs {want}"
            );
        }
        let mut by_batch = vec![f32::NAN; out.len()];
        for (bi, chunk) in by_batch.chunks_mut(c.s * c.n * c.h).enumerate() {
            a.run_batch(kernel, bi, chunk).unwrap();
        }
        assert_eq!(by_batch, out, "{kernel:?} {c:?}: one batch at a time");
        // `MlasFlashAttentionGQA` (`flashattn_gqa.cpp:774-817`): one `MlasExecuteThreaded` of one iteration per
        // thread, two for the flash decoding (the chunks, then their reduction); one thread runs on the caller's.
        let runs = if split && c.s == 1 { 2 } else { 1 };
        for threads in [1, 3, 4] {
            let pool = Counting::new(threads);
            let mut shared = vec![f32::NAN; out.len()];
            a.run_threaded(&pool, kernel, &mut shared).unwrap();
            assert_eq!(shared, out, "{kernel:?} {c:?}: {threads} threads");
            assert_eq!(pool.tasks.get(), if threads == 1 { 0 } else { runs * threads });
        }
    }
}

const PLAIN: Case = Case {
    b: 1,
    n: 1,
    kv_n: 1,
    s: 1,
    t: 1,
    h: 1,
    past: 0,
    present: 1,
    window: None,
    bias: None,
    packed: false,
};

/// The prefill cases: a first prompt, a prompt over a past, grouped heads, a window, biases, the packed query.
fn prefill_cases() -> Vec<Case> {
    vec![
        Case { b: 2, n: 4, kv_n: 2, s: 5, t: 5, h: 8, present: 5, ..PLAIN },
        Case { b: 1, n: 6, kv_n: 2, s: 7, t: 13, h: 5, past: 6, present: 16, ..PLAIN },
        Case { b: 2, n: 2, kv_n: 1, s: 9, t: 9, h: 4, present: 12, window: Some(3), ..PLAIN },
        Case {
            b: 2,
            n: 3,
            kv_n: 3,
            s: 3,
            t: 11,
            h: 6,
            past: 8,
            present: 11,
            window: Some(5),
            ..PLAIN
        },
        Case {
            b: 2,
            n: 4,
            kv_n: 2,
            s: 4,
            t: 6,
            h: 3,
            past: 2,
            present: 8,
            bias: Some((false, false)),
            ..PLAIN
        },
        Case {
            b: 2,
            n: 4,
            kv_n: 1,
            s: 4,
            t: 6,
            h: 3,
            past: 2,
            present: 6,
            bias: Some((true, false)),
            ..PLAIN
        },
        Case {
            b: 2,
            n: 2,
            kv_n: 2,
            s: 6,
            t: 6,
            h: 5,
            present: 7,
            bias: Some((false, true)),
            ..PLAIN
        },
        Case { b: 3, n: 4, kv_n: 2, s: 3, t: 7, h: 4, past: 4, present: 9, packed: true, ..PLAIN },
    ]
}

#[test]
fn prefill_by_blocks_matches_the_plain_attention() {
    let blocks: &[(usize, usize)] =
        if cfg!(miri) { &[(2, 3)] } else { &[(1, 1), (2, 3), (3, 4), (4, 64), (64, 64)] };
    for c in prefill_cases() {
        for &(qb, kb) in blocks {
            check(c, (qb.min(c.s), kb.min(c.t)), false);
        }
    }
}

/// The decode cases: one new token over a past, grouped heads, a window, a bias, the packed query.
fn decode_cases() -> Vec<Case> {
    vec![
        Case { b: 2, n: 4, kv_n: 2, s: 1, t: 9, h: 8, past: 8, present: 12, ..PLAIN },
        Case {
            b: 1,
            n: 3,
            kv_n: 1,
            s: 1,
            t: 17,
            h: 5,
            past: 16,
            present: 17,
            window: Some(6),
            ..PLAIN
        },
        Case {
            b: 2,
            n: 2,
            kv_n: 1,
            s: 1,
            t: 10,
            h: 4,
            past: 9,
            present: 10,
            bias: Some((false, false)),
            ..PLAIN
        },
        Case {
            b: 2,
            n: 4,
            kv_n: 2,
            s: 1,
            t: 7,
            h: 3,
            past: 6,
            present: 8,
            bias: Some((true, true)),
            ..PLAIN
        },
        Case {
            b: 2,
            n: 2,
            kv_n: 2,
            s: 1,
            t: 11,
            h: 9,
            past: 10,
            present: 11,
            packed: true,
            ..PLAIN
        },
    ]
}

#[test]
fn decode_matches_the_plain_attention_with_and_without_the_split() {
    let blocks: &[usize] = if cfg!(miri) { &[3] } else { &[1, 2, 3, 4, 64] };
    for c in decode_cases() {
        for &kb in blocks {
            for split in [false, true] {
                check(c, (1, kb.min(c.t)), split);
            }
        }
    }
}

#[test]
fn decode_kernels_sum_over_eight_lanes_and_a_tail() {
    // Head sizes around the eight accumulators of the original's dot products.
    let sizes: &[usize] = if cfg!(miri) { &[7, 9] } else { &[1, 7, 8, 9, 16, 17] };
    for &h in sizes {
        let c = Case { b: 1, n: 2, kv_n: 1, s: 1, t: 5, h, past: 4, present: 5, ..PLAIN };
        check(c, (1, 2), false);
        check(c, (1, 2), true);
    }
}

#[test]
fn a_row_with_no_key_in_its_window_is_zero() {
    // A window of zero keys masks every key: the original writes zeros for such a row.
    for (s, past, split) in [(3, 0, false), (1, 4, false), (1, 4, true)] {
        let c = Case {
            b: 1,
            n: 2,
            kv_n: 1,
            s,
            t: s + past,
            h: 4,
            past,
            present: s + past,
            window: Some(0),
            ..PLAIN
        };
        let d = data(c);
        let a = args(c, &d, (1, 2), split);
        let mut out = vec![f32::NAN; c.s * c.n * c.h];
        a.run(FloatKernel::scalar(), &mut out).unwrap();
        assert!(out.iter().all(|&x| x == 0.0), "{c:?} split {split}: {out:?}");
    }
}

#[test]
fn large_scores_stay_finite_across_blocks() {
    // Scores near 80 overflow `exp` without the running maximum: the blocks must rescale their sums.
    let c = Case { b: 1, n: 1, kv_n: 1, s: 4, t: 8, h: 4, past: 4, present: 8, ..PLAIN };
    let mut d = data(c);
    d.q.iter_mut().for_each(|x| *x = 9.0);
    d.k.iter_mut().enumerate().for_each(|(i, x)| *x = 4.0 + (i % 5) as f32 * 0.1);
    let a = args(c, &d, (2, 3), false);
    let expected = reference(c, &d, a.scale);
    let mut out = vec![0.0f32; c.s * c.h];
    a.run(FloatKernel::scalar(), &mut out).unwrap();
    for (&got, &want) in out.iter().zip(&expected) {
        assert!((got - want).abs() <= 1e-4 * want.abs().max(1.0), "{got} vs {want}");
    }
}

#[test]
fn flash_attention_gqa_rejects_wrong_arguments() {
    let c = Case { b: 1, n: 2, kv_n: 1, s: 2, t: 2, h: 2, present: 2, ..PLAIN };
    let d = data(c);
    let mut out = vec![0.0f32; 8];
    let kernel = FloatKernel::scalar();
    let mut a = args(c, &d, (1, 1), false);
    a.kv_block_size = 0;
    assert_eq!(a.run(kernel, &mut out), Err(FuncError::BlockSize));
    let mut a = args(c, &d, (1, 1), false);
    a.kv_num_heads = 3;
    assert_eq!(a.run(kernel, &mut out), Err(FuncError::Heads { num_heads: 2, kv_num_heads: 3 }));
    let a = args(c, &d, (1, 1), false);
    assert_eq!(a.run(kernel, &mut out[..7]), Err(FuncError::Length { expected: 8, found: 7 }));
    let mut a = args(c, &d, (1, 1), false);
    a.k_cache = &d.k[..3];
    assert_eq!(a.run(kernel, &mut out), Err(FuncError::Length { expected: 4, found: 3 }));
    let mut a = args(c, &d, (1, 1), false);
    a.total_seqlen = 3;
    assert_eq!(a.run(kernel, &mut out), Err(FuncError::Length { expected: 3, found: 2 }));
    let mut a = args(c, &d, (1, 1), false);
    a.query = &d.q[..7];
    assert_eq!(a.run(kernel, &mut out), Err(FuncError::Length { expected: 8, found: 7 }));
    let a = args(c, &d, (1, 1), false);
    assert_eq!(a.run_batch(kernel, 1, &mut out), Err(FuncError::Batch(1)));
}
