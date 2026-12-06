//! The attention by blocks of [`super::FlashAttention`] (026 T261, T262) against the attention written out in `f64`:
//! `softmax(scale · Q × Kᵀ) × V` of each head, with every kernel the CPU has and block sizes that divide the sequences
//! and that do not. The original tests it only through its operators; the bound is that of a softmax and two products
//! of `f32` over these lengths.

use super::tests::Lcg;
use super::{FlashAttention, FuncError};
use crate::parallel::testing::Counting;
use crate::platform::FloatKernel;

/// How far the result may land from the reference, absolute and relative.
const TOLERANCE: f32 = 2e-5;

/// One shape of the cases: batches, heads, query and key lengths, head sizes of Q and K and of V.
#[derive(Clone, Copy, Debug)]
struct Shape {
    b: usize,
    n: usize,
    s: usize,
    l: usize,
    h: usize,
    hv: usize,
}

/// The attention of `Q (B, N, S, H)`, `K (B, N, L, H)` and `V (B, N, L, H_v)` into `(B, S, N, H_v)`, in `f64`.
fn reference(shape: Shape, scale: f32, q: &[f32], k: &[f32], v: &[f32]) -> Vec<f32> {
    let Shape { b, n, s, l, h, hv } = shape;
    let mut out = vec![0.0f32; b * s * n * hv];
    for bi in 0..b {
        for ni in 0..n {
            let head = bi * n + ni;
            for si in 0..s {
                let qrow = &q[(head * s + si) * h..(head * s + si + 1) * h];
                let scores: Vec<f64> = (0..l)
                    .map(|li| {
                        let krow = &k[(head * l + li) * h..(head * l + li + 1) * h];
                        let dot: f64 =
                            qrow.iter().zip(krow).map(|(&a, &c)| f64::from(a) * f64::from(c)).sum();
                        dot * f64::from(scale)
                    })
                    .collect();
                let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let exps: Vec<f64> = scores.iter().map(|x| (x - max).exp()).collect();
                let sum: f64 = exps.iter().sum();
                let dest = ((bi * s + si) * n + ni) * hv;
                for c in 0..hv {
                    let acc: f64 =
                        (0..l).map(|li| exps[li] * f64::from(v[(head * l + li) * hv + c])).sum();
                    out[dest + c] = (acc / sum) as f32;
                }
            }
        }
    }
    out
}

fn check(shape: Shape, q_block_size: usize, kv_block_size: usize) {
    let Shape { b, n, s, l, h, hv } = shape;
    let mut rng = Lcg::new(b * 1000 + n * 100 + s * 10 + l);
    let q = rng.fill(b * n * s * h, -1.0, 1.0);
    let k = rng.fill(b * n * l * h, -1.0, 1.0);
    let v = rng.fill(b * n * l * hv, -1.0, 1.0);
    let scale = 1.0 / (h as f32).sqrt();
    let expected = reference(shape, scale, &q, &k, &v);
    let args = FlashAttention {
        batch_size: b,
        num_heads: n,
        q_sequence_length: s,
        kv_sequence_length: l,
        qk_head_size: h,
        v_head_size: hv,
        q_block_size,
        kv_block_size,
        scale,
        query: &q,
        key: &k,
        value: &v,
    };
    for kernel in FloatKernel::available() {
        let mut out = vec![f32::NAN; b * s * n * hv];
        args.run(kernel, &mut out).unwrap();
        for (i, (&got, &want)) in out.iter().zip(&expected).enumerate() {
            let diff = (got - want).abs();
            assert!(
                diff <= TOLERANCE || diff <= want.abs() * TOLERANCE,
                "{kernel:?} {shape:?} blocks ({q_block_size}, {kv_block_size}) element {i}: {got} vs {want}"
            );
        }
        let mut by_batch = vec![f32::NAN; b * s * n * hv];
        for (bi, chunk) in by_batch.chunks_mut(s * n * hv).enumerate() {
            args.run_batch(kernel, bi, chunk).unwrap();
        }
        assert_eq!(by_batch, out, "{kernel:?} {shape:?}: one batch at a time");
        // `MlasFlashAttention` runs `MlasExecuteThreaded` with one iteration per thread of the pool, each taking
        // `MlasPartitionWork` of the tasks; one thread runs on the caller's.
        for threads in [1, 3, 4] {
            let pool = Counting::new(threads);
            let mut split = vec![f32::NAN; out.len()];
            args.run_threaded(&pool, kernel, &mut split).unwrap();
            assert_eq!(split, out, "{kernel:?} {shape:?}: {threads} threads");
            assert_eq!(pool.tasks.get(), if threads == 1 { 0 } else { threads });
        }
    }
}

#[test]
fn flash_attention_matches_the_attention_written_out() {
    let shapes = [
        Shape { b: 1, n: 1, s: 1, l: 1, h: 1, hv: 1 },
        Shape { b: 2, n: 3, s: 4, l: 6, h: 8, hv: 8 },
        Shape { b: 1, n: 2, s: 7, l: 13, h: 5, hv: 3 },
        Shape { b: 3, n: 1, s: 2, l: 33, h: 16, hv: 9 },
    ];
    let blocks: &[(usize, usize)] =
        if cfg!(miri) { &[(1, 1), (3, 4)] } else { &[(1, 1), (2, 3), (3, 4), (4, 64), (64, 64)] };
    for &shape in &shapes {
        for &(qb, kb) in blocks {
            check(shape, qb.min(shape.s), kb.min(shape.l));
        }
    }
}

#[test]
fn flash_attention_of_large_scores_stays_finite() {
    // Scores near 80 overflow `exp` without the running maximum: the blocks must rescale their sums.
    let (b, n, s, l, h) = (1, 1, 2, 8, 4);
    let q = vec![4.5f32; b * n * s * h];
    let k: Vec<f32> = (0..b * n * l * h).map(|i| 4.0 + (i % 5) as f32 * 0.1).collect();
    let v: Vec<f32> = (0..b * n * l * h).map(|i| i as f32 / 10.0).collect();
    let shape = Shape { b, n, s, l, h, hv: h };
    let expected = reference(shape, 1.0, &q, &k, &v);
    let args = FlashAttention {
        batch_size: b,
        num_heads: n,
        q_sequence_length: s,
        kv_sequence_length: l,
        qk_head_size: h,
        v_head_size: h,
        q_block_size: 1,
        kv_block_size: 3,
        scale: 1.0,
        query: &q,
        key: &k,
        value: &v,
    };
    for kernel in FloatKernel::available() {
        let mut out = vec![0.0f32; s * h];
        args.run(kernel, &mut out).unwrap();
        for (&got, &want) in out.iter().zip(&expected) {
            assert!(
                (got - want).abs() <= 1e-4 * want.abs().max(1.0),
                "{kernel:?}: {got} vs {want}"
            );
        }
    }
}

#[test]
fn flash_attention_rejects_wrong_buffers() {
    let data = [0.0f32; 8];
    let mut args = FlashAttention {
        batch_size: 1,
        num_heads: 1,
        q_sequence_length: 2,
        kv_sequence_length: 2,
        qk_head_size: 2,
        v_head_size: 2,
        q_block_size: 1,
        kv_block_size: 1,
        scale: 1.0,
        query: &data[..4],
        key: &data[..4],
        value: &data[..3],
    };
    let mut out = [0.0f32; 4];
    assert_eq!(
        args.run(FloatKernel::scalar(), &mut out),
        Err(FuncError::Length { expected: 4, found: 3 })
    );
    args.value = &data[..4];
    assert_eq!(
        args.run(FloatKernel::scalar(), &mut out[..3]),
        Err(FuncError::Length { expected: 4, found: 3 })
    );
    args.kv_block_size = 0;
    assert_eq!(args.run(FloatKernel::scalar(), &mut out), Err(FuncError::BlockSize));
    args.kv_block_size = 1;
    assert_eq!(args.run_batch(FloatKernel::scalar(), 1, &mut out), Err(FuncError::Batch(1)));
}
