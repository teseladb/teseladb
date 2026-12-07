//! The contrib attentions split over the job's threads as the original's (026 T280, FR-124): the tasks of
//! GroupQueryAttention by blocks (the copy into the present caches, then `MlasFlashAttentionGQA`), its scores written
//! out, MultiHeadAttention's preparation and attention by blocks, and LinearAttention, each against one thread with
//! the same bits.
//!
//! Under Miri, where the original's 2 batches of 256 tokens ran for hours, each case runs 2 batches of
//! [`MIRI_TOKENS`] by the same rules (and a native run checks both sizes): there the copy of a key-value head and the
//! bias of MultiHeadAttention cost too little to pay a second thread, and the rest splits as at the original's size.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks};
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::group_query_attention_flash_tests::{Path, tester_for};
use crate::tests::miri_sample::both;
use crate::tests::support::{OpTester, uniform};

const CONTRIB_VERSION: i64 = 1;
/// Tokens of each batch of the cases under Miri.
const MIRI_TOKENS: usize = 32;
/// A second-level cache that leaves the attention by blocks on.
const L2_CACHE_BYTES: usize = 1 << 20;

/// The bits of every output and the tasks of a run at `threads` threads.
fn run(threads: usize, build: &dyn Fn() -> OpTester) -> (Vec<Vec<u32>>, usize) {
    let mut tester = build();
    tester.set_threads(threads);
    let outputs = tester.outputs().expect("the node runs");
    let bits = outputs
        .iter()
        .map(|t| t.as_slice::<f32>().expect("float output").iter().map(|x| x.to_bits()).collect())
        .collect();
    (bits, tester.tasks_run())
}

/// The tasks at 4 threads, after checking the outputs against one thread's, which runs on the calling thread.
fn tasks_at_four(build: &dyn Fn() -> OpTester) -> usize {
    let (alone, none) = run(1, build);
    assert_eq!(none, 0, "one thread runs on the calling thread");
    let (shared, tasks) = run(4, build);
    assert_eq!(shared, alone, "4 threads");
    tasks
}

/// Tokens of each batch of [`gqa`]: those of the original's case natively and fewer under Miri.
const GQA_TOKENS: usize = 256;
/// Head size of [`gqa`].
const GQA_HEAD_SIZE: usize = 64;

/// A prompt of GroupQueryAttention: 2 batches of `s` tokens, 8 heads over 4 key-value heads of 64.
fn gqa(s: usize, path: Path, output_qk: bool) -> OpTester {
    gqa_case(s, path, output_qk, false, [s as i32 - 1; 2])
}

/// [`gqa`] with the rotary embedding when `rotary`, and `seqlens_k` per batch (a batch shorter than the prompt is
/// padded on the right).
fn gqa_case(s: usize, path: Path, output_qk: bool, rotary: bool, seqlens_k: [i32; 2]) -> OpTester {
    let (b, n, kv, h) = (2, 8, 4, GQA_HEAD_SIZE);
    let mut t = tester_for(path);
    t.add_attribute_int("num_heads", n as i64).add_attribute_int("kv_num_heads", kv as i64);
    t.add_input::<f32>(&[b, s, n * h], &uniform(1, b * s * n * h, -1.0, 1.0));
    t.add_input::<f32>(&[b, s, kv * h], &uniform(2, b * s * kv * h, -1.0, 1.0));
    t.add_input::<f32>(&[b, s, kv * h], &uniform(3, b * s * kv * h, -1.0, 1.0));
    t.add_optional_input_edge::<f32>().add_optional_input_edge::<f32>();
    t.add_input::<i32>(&[b], &seqlens_k).add_input::<i32>(&[1], &[s as i32]);
    if rotary {
        t.add_attribute_int("do_rotary", 1);
        t.add_input::<f32>(&[s, h / 2], &uniform(4, s * h / 2, -1.0, 1.0));
        t.add_input::<f32>(&[s, h / 2], &uniform(5, s * h / 2, -1.0, 1.0));
    } else {
        t.add_optional_input_edge::<f32>().add_optional_input_edge::<f32>();
    }
    t.add_optional_input_edge::<f32>();
    t.add_optional_input_edge::<f32>().add_optional_input_edge::<f32>();
    t.add_output::<f32>(&[b, s, n * h], &vec![0.0; b * s * n * h]);
    t.add_output::<f32>(&[b, kv, s, h], &vec![0.0; b * kv * s * h]);
    t.add_output::<f32>(&[b, kv, s, h], &vec![0.0; b * kv * s * h]);
    if output_qk {
        t.add_attribute_int("qk_output", 1);
        t.add_output::<f32>(&[b, n, s, s], &vec![0.0; b * n * s * s]);
    }
    t
}

/// `gqa_attention_base.h:1058-1111, 1231`: the copy of each of the 8 key-value heads costs 16,384 cycles and 128 KiB
/// read and written, 38,912 cycles in all: 8 blocks of one at 4 threads; then `MlasFlashAttentionGQA`, one task per
/// thread. Of 32 tokens a copy costs 2,048 cycles and does not pay a second thread.
#[test]
fn group_query_attention_by_blocks_copies_by_cost_and_splits_its_tasks_by_thread() {
    for (s, tasks) in both((GQA_TOKENS, 8 + 4), (MIRI_TOKENS, 4)) {
        assert_eq!(tasks_at_four(&|| gqa(s, Path::Registered, false)), tasks, "{s} tokens");
    }
}

/// `gqa_attention_base.h:1232-1287`: batches of different lengths run one after the other, each through
/// `MlasFlashAttentionGQA` with the pool, one task per thread each, after the same copy into the caches.
#[test]
fn ragged_batches_each_split_their_tasks_by_thread() {
    for (s, short, tasks) in both((GQA_TOKENS, 200, 8 + 2 * 4), (MIRI_TOKENS, 25, 2 * 4)) {
        let ragged = || gqa_case(s, Path::Registered, false, false, [s as i32 - 1, short]);
        assert_eq!(tasks_at_four(&ragged), tasks, "{s} tokens");
    }
}

/// `group_query_attention.cc`: the rotary embedding of the query and of the key goes through `RunRotaryEmbedding`
/// with the pool, `TryParallelFor` over the heads of every token at `2 · 64 · 4 + 32 · 64` cycles each.
#[test]
fn group_query_attention_rotates_its_heads_with_the_pool() {
    let cost = TensorOpCost::cycles(2560.0);
    for s in both(GQA_TOKENS, MIRI_TOKENS) {
        let rotary_blocks = |heads: usize| blocks(2 * s * heads, &cost, 4).len();
        let with = tasks_at_four(&|| gqa_case(s, Path::Registered, false, true, [s as i32 - 1; 2]));
        let without = tasks_at_four(&|| gqa(s, Path::Registered, false));
        assert!(rotary_blocks(4) > 1, "{s} tokens");
        assert_eq!(with, without + rotary_blocks(8) + rotary_blocks(4), "{s} tokens");
    }
}

/// `gqa_attention_base.h:1356`: with the scores written out the heads go to the same `TryParallelFor`, each writing
/// its scores too: the tasks are those of the plain attention without them.
#[test]
fn written_scores_split_with_their_heads() {
    for s in both(GQA_TOKENS, MIRI_TOKENS) {
        let with = tasks_at_four(&|| gqa(s, Path::Standard, true));
        let without = tasks_at_four(&|| gqa(s, Path::Standard, false));
        assert!(without > 0, "{s} tokens");
        assert_eq!(with, without, "{s} tokens");
    }
}

/// MultiHeadAttention of 2 batches of 256 tokens, 8 heads of 32, with or without the bias of its query, key and
/// value.
fn mha(s: usize, bias: bool) -> OpTester {
    let (b, d) = (2, 256);
    let mut t = OpTester::with_domain("MultiHeadAttention", CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    t.set_l2_cache_size(L2_CACHE_BYTES);
    t.add_attribute_int("num_heads", 8);
    for seed in 1..=3 {
        t.add_input::<f32>(&[b, s, d], &uniform(seed, b * s * d, -1.0, 1.0));
    }
    if bias {
        t.add_input::<f32>(&[3 * d], &uniform(4, 3 * d, -0.5, 0.5));
    }
    t.add_output::<f32>(&[b, s, d], &vec![0.0; b * s * d]);
    t
}

/// `attention_utils.cc:60-112`: each of Q, K and V gets its bias with `TryParallelFor` over 512 rows at
/// `{1024, 1024, 256}` (608 cycles a row: 8 blocks of 65 rows), then `Transpose_BSNH_to_BNSH` with the pool, the
/// strided copy of 131,072 floats at 2.375 cycles (8 blocks); `MlasFlashAttention` adds one task per thread. Without
/// a bias the transposes run with no pool. Of 32 tokens the bias and the copy do not pay a second thread.
#[test]
fn multi_head_attention_prepares_its_inputs_and_splits_its_tasks_as_the_original() {
    for (s, with_bias) in both((256, 3 * (8 + 8) + 4), (MIRI_TOKENS, 4)) {
        assert_eq!(tasks_at_four(&|| mha(s, true)), with_bias, "{s} tokens");
        assert_eq!(tasks_at_four(&|| mha(s, false)), 4, "{s} tokens");
    }
}

/// RotaryEmbedding of 2 batches of `s` tokens, 8 heads of 64, of the contrib domain or of the standard one.
fn rotary(s: usize, contrib: bool) -> OpTester {
    let (b, n, h) = (2, 8, 64);
    let mut t = if contrib {
        OpTester::with_domain("RotaryEmbedding", CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB)
    } else {
        OpTester::with_opset("RotaryEmbedding", 23)
    };
    t.add_attribute_int("num_heads", n as i64);
    t.add_input::<f32>(&[b, s, n * h], &uniform(1, b * s * n * h, -1.0, 1.0));
    let positions: Vec<i64> = (0..(b * s) as i64).map(|i| i % s as i64).collect();
    if contrib {
        t.add_input::<i64>(&[b, s], &positions);
    }
    t.add_input::<f32>(&[s, h / 2], &uniform(2, s * h / 2, -1.0, 1.0));
    t.add_input::<f32>(&[s, h / 2], &uniform(3, s * h / 2, -1.0, 1.0));
    if !contrib {
        t.add_input::<i64>(&[b, s], &positions);
    }
    t.add_output::<f32>(&[b, s, n * h], &vec![0.0; b * s * n * h]);
    t
}

/// `contrib_ops/cpu/bert/rotary_embedding.cc:137-142` and `core/providers/cpu/llm/rotary_embedding.cc:115-120`:
/// `TryParallelFor` over the 2,048 heads of every token (2 · 128 · 8) at `2 · 64 · 4 + 32 · 64` cycles each.
#[test]
fn rotary_embedding_splits_its_heads_by_their_cost() {
    for s in both(128, MIRI_TOKENS) {
        let blocks = blocks(2 * s * 8, &TensorOpCost::cycles(2560.0), 4).len();
        assert!(blocks > 1, "{s} tokens");
        assert_eq!(tasks_at_four(&|| rotary(s, true)), blocks, "{s} tokens");
        assert_eq!(tasks_at_four(&|| rotary(s, false)), blocks, "{s} tokens");
    }
}

/// `linear_attention.cc:474-504`: `TryParallelFor` over the 8 pairs of batch and head at `3 · 64 · 32 · 32` cycles
/// each, one block per pair at 4 threads.
#[test]
fn linear_attention_splits_its_heads_by_their_cost() {
    for s in both(64, MIRI_TOKENS) {
        assert_eq!(tasks_at_four(&|| linear(s)), 8, "{s} tokens");
    }
}

/// LinearAttention of 2 batches of `s` tokens, 4 heads of 32.
fn linear(s: usize) -> OpTester {
    let (b, heads, dk) = (2, 4, 32);
    let mut t = OpTester::with_domain("LinearAttention", CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_string("update_rule", "linear");
    t.add_attribute_int("q_num_heads", heads as i64)
        .add_attribute_int("kv_num_heads", heads as i64);
    for seed in 1..=3 {
        t.add_input::<f32>(&[b, s, heads * dk], &uniform(seed, b * s * heads * dk, -0.1, 0.1));
    }
    t.add_output::<f32>(&[b, s, heads * dk], &vec![0.0; b * s * heads * dk]);
    t.add_output::<f32>(&[b, heads, dk, dk], &vec![0.0; b * heads * dk * dk]);
    t
}
