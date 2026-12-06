// Origin: 779f8cba0e07747bf6d81a86d728d0c01c3e580cbc34b4360e2206ee252b4350
//! The tests of GroupQueryAttention of the original's own domain (026 T261), translated from the original's
//! `test/contrib_ops/group_query_attention_op_test.cc` (026 FR-117, FR-128): each test keeps its name, data and
//! expected values. The helpers with logic of their own (the original's `RunGQASeqlensKTest`, `RunGQASharedKV`,
//! `RunGQASharedKVWithRotary`, `FillBatchedRightPaddedPackedQKV`, `RunGQAPackedQKVRotaryPrefill` and
//! `RunBatchedRightPaddedRotaryPrefillForEP`) are written by hand on the CPU path; the tests that call them are
//! generated.
//! Out with their kernels (they run the quantized key-value cache, whose kernels `qkv_quant.cpp` and
//! `flashattn_qkv.cpp` `import/runtime-files.tsv` leaves out): QuantizedKV_INT4_GQARatio4_Prompt,
//! QuantizedKV_INT4_PerChannel_Prompt, QuantizedKV_INT4_PerTensor_Prompt, QuantizedKV_INT8_LargeHead_Prompt,
//! QuantizedKV_INT8_MultiBatch_Prompt, QuantizedKV_INT8_PerChannel_Prompt, QuantizedKV_INT8_PerTensor_Prompt.
//! Out with their type (16-bit floats are not an element type of the executor, and the CPU kernel registers float
//! alone): QuantizedKV_FP16_INT4_Decode, QuantizedKV_FP16_INT4_NaivePrompt, QuantizedKV_FP16_INT4_PerChannel_Prompt,
//! QuantizedKV_FP16_INT4_Prompt, QuantizedKV_FP16_INT8_Decode, QuantizedKV_FP16_INT8_NaivePrompt,
//! QuantizedKV_FP16_INT8_PerChannel_Prompt, QuantizedKV_FP16_INT8_Prompt.
//! Out with their execution provider (they run only on CUDA or WebGPU, or skip without them):
//! BatchedRightPaddedRotaryPrefillFlashAttentionLargeSpread_WebGPU,
//! BatchedRightPaddedRotaryPrefillFlashAttention_WebGPU, BatchedRightPaddedRotaryPrefillNonFlashAttention_WebGPU,
//! BatchedRightPaddedRotaryPrefill_CUDA, BatchedRightPaddedRotaryPrefill_WebGPU, CudaAcceptsQKNormWeightInputs,
//! CudaAttentionBiasParityVsCpu, CudaRejectsNegativeQKNormEpsilon, CudaRejectsQKNormMissingKWeight,
//! CudaRejectsQKNormWrongKWeightShape, CudaRejectsZeroQKNormEpsilon, NegativeSeqlensK_CacheAppend_NoOOB_CUDA,
//! SharedKV_EmptyKV_WithPast_CUDA, SharedKV_EmptyKV_WithPast_GQARatio8_CUDA,
//! SharedKV_EmptyKV_WithPast_LargeHeadSize_CUDA, SharedKV_EmptyKV_WithPast_Prompt_CUDA,
//! SharedKV_EmptyKV_WithPast_Rotary_CUDA, SharedKV_EmptyKV_WithPast_Rotary_Prompt_CUDA, WebGPU_SharedKV_Decode,
//! WebGPU_SharedKV_Prefill, WebGPU_SharedKV_Rotary, WebGPU_SharedKV_Rotary_MultiBatch, WebGPU_SharedKV_Rotary_Prefill,
//! WebGPU_SharedKV_SlidingWindow, WebGpuQKNormWeightRotaryDecodeFunctional, WebGpuQKNormWeightRotaryPrefillFunctional.
//! The original's tests under `USE_WEBGPU` are not built for the CPU.
//!
//! Each test runs on both attentions of the CPU kernel, the plain one and the one by blocks
//! ([`super::group_query_attention_flash_tests::on_both_paths`]).

use super::group_query_attention_flash_tests::{on_both_paths, tester_on_path};
use crate::tests::support::{ExpectResult, OpTester};

/// A dimension of the original's tests, which they write as an `int`.
fn dim(value: i64) -> usize {
    usize::try_from(value).expect("dimension of the test")
}

/// A test of the operator on the CPU, as the original's `OpTester("GroupQueryAttention", 1, kMSDomain)`, on the
/// attention path of the running test ([`on_both_paths`]).
fn new_tester() -> OpTester {
    tester_on_path()
}

/// The arguments of the original's `RunGQASeqlensKTest`.
struct SeqlensKCase<'a> {
    seqlens_k_data: &'a [i32],
    total_seq_len: i32,
    batch_size: i64,
    sequence_length: i64,
    expect: ExpectResult,
    expected_message: &'a str,
    provide_past: bool,
    past_seq_len: i64,
    seqlens_k_shape: Option<&'a [i64]>,
    /// The shape, values and whether it is a weight of `total_sequence_length`, in place of `[1]` of `total_seq_len`.
    total_seq_len_input: Option<(&'a [usize], &'a [i32], bool)>,
}

/// The original's `RunGQASeqlensKTest`: a minimal node (one head of eight) with the given `seqlens_k` and
/// `total_sequence_length`, and a past when `provide_past` holds.
fn run_seqlens_k_case(case: &SeqlensKCase<'_>) {
    let (num_heads, kv_num_heads, head_size) = (1, 1, 8);
    let hidden_size = num_heads * head_size;
    let kv_hidden_size = kv_num_heads * head_size;
    let (b, s) = (dim(case.batch_size), dim(case.sequence_length));

    let mut tester = new_tester();
    tester.add_attribute_int("num_heads", num_heads as i64);
    tester.add_attribute_int("kv_num_heads", kv_num_heads as i64);
    tester.add_input::<f32>(&[b, s, hidden_size], &vec![1.0; b * s * hidden_size]);
    tester.add_input::<f32>(&[b, s, kv_hidden_size], &vec![1.0; b * s * kv_hidden_size]);
    tester.add_input::<f32>(&[b, s, kv_hidden_size], &vec![1.0; b * s * kv_hidden_size]);
    if case.provide_past {
        let p = dim(case.past_seq_len);
        let past = vec![0.5; b * kv_num_heads * p * head_size];
        tester.add_input::<f32>(&[b, kv_num_heads, p, head_size], &past);
        tester.add_input::<f32>(&[b, kv_num_heads, p, head_size], &past);
    } else {
        tester.add_optional_input_edge::<f32>(); // past_key
        tester.add_optional_input_edge::<f32>(); // past_value
    }
    let shape: Vec<usize> = match case.seqlens_k_shape {
        Some(shape) => shape.iter().map(|&d| dim(d)).collect(),
        None => vec![b],
    };
    tester.add_input::<i32>(&shape, case.seqlens_k_data);
    match case.total_seq_len_input {
        Some((dims, values, is_initializer)) => {
            tester.add_input_initializer::<i32>(dims, values, is_initializer);
        }
        None => {
            tester.add_input::<i32>(&[1], &[case.total_seq_len]);
        }
    }
    tester.add_optional_input_edge::<f32>(); // cos_cache
    tester.add_optional_input_edge::<f32>(); // sin_cache
    tester.add_optional_input_edge::<i64>(); // position_ids
    tester.add_optional_input_edge::<f32>(); // attention_bias
    tester.add_optional_input_edge::<f32>(); // head_sink

    // For failure tests with an invalid total_seq_len the declared present length is clamped, as the original's.
    let present = if case.provide_past {
        dim(case.past_seq_len)
    } else {
        dim(i64::from(case.total_seq_len.max(1)))
    };
    tester.add_output::<f32>(&[b, s, hidden_size], &vec![0.0; b * s * hidden_size]);
    let present_size = b * kv_num_heads * present * head_size;
    tester.add_output::<f32>(&[b, kv_num_heads, present, head_size], &vec![0.0; present_size]);
    tester.add_output::<f32>(&[b, kv_num_heads, present, head_size], &vec![0.0; present_size]);

    // Tolerance is intentionally loose: these tests validate shape acceptance, not output values.
    if case.expect == ExpectResult::Success {
        tester.set_output_abs_err(1e6);
    }
    tester.run_as(case.expect, case.expected_message);
}

/// The original's `RunGQASeqlensKTest`, with its arguments in its order.
macro_rules! run_gqa_seqlens_k_test {
    ($seqlens:expr, $total:expr, $batch:expr, $seq:expr, $expect:expr, $message:expr, $past:expr,
     $past_len:expr, $shape:expr) => {
        run_seqlens_k_case(&SeqlensKCase {
            seqlens_k_data: $seqlens,
            total_seq_len: $total,
            batch_size: $batch,
            sequence_length: $seq,
            expect: $expect,
            expected_message: $message,
            provide_past: $past,
            past_seq_len: $past_len,
            seqlens_k_shape: $shape,
            total_seq_len_input: None,
        })
    };
}

/// The arguments of the original's `RunGQASharedKV` and `RunGQASharedKVWithRotary`: an empty key and value, all of
/// the keys in the past.
struct SharedKvCase<'a> {
    batch_size: i64,
    q_seq_len: i64,
    past_seq_len: i64,
    query_data: &'a [f32],
    past_key_data: &'a [f32],
    past_value_data: &'a [f32],
    num_heads: i64,
    kv_num_heads: i64,
    head_size: i64,
}

/// The cos and sin caches of the original's rotary helpers: `[max_seq_len, rotary_dim / 2]` of the frequencies
/// `1 / 10000^(2d / rotary_dim)`.
fn rotary_caches(max_seq_len: usize, rotary_dim: usize) -> (Vec<f32>, Vec<f32>) {
    let half = rotary_dim / 2;
    let mut cos_cache = vec![0.0f32; max_seq_len * half];
    let mut sin_cache = vec![0.0f32; max_seq_len * half];
    for pos in 0..max_seq_len {
        for d in 0..half {
            let freq = 1.0f32 / 10000.0f32.powf(2.0 * d as f32 / rotary_dim as f32);
            cos_cache[pos * half + d] = (pos as f32 * freq).cos();
            sin_cache[pos * half + d] = (pos as f32 * freq).sin();
        }
    }
    (cos_cache, sin_cache)
}

/// The original's `RunGQASharedKV` (`rotary` false) and `RunGQASharedKVWithRotary` (`rotary` true, full rotary,
/// caches of 16 positions more than the past and the queries' positions given): the attention output.
fn run_shared_kv(case: &SharedKvCase<'_>, rotary: bool) -> Vec<f32> {
    let (b, q, p) = (dim(case.batch_size), dim(case.q_seq_len), dim(case.past_seq_len));
    let (n, kv_n, h) = (dim(case.num_heads), dim(case.kv_num_heads), dim(case.head_size));
    let hidden_size = n * h;
    let kv_hidden_size = kv_n * h;
    let total_seq_len = case.past_seq_len; // all KV data is in past

    let mut tester = new_tester();
    tester.add_attribute_int("num_heads", case.num_heads);
    tester.add_attribute_int("kv_num_heads", case.kv_num_heads);
    if rotary {
        tester.add_attribute_int("do_rotary", 1);
    }
    tester.add_input::<f32>(&[b, q, hidden_size], case.query_data);
    tester.add_input::<f32>(&[b, 0, kv_hidden_size], &[]);
    tester.add_input::<f32>(&[b, 0, kv_hidden_size], &[]);
    tester.add_input::<f32>(&[b, kv_n, p, h], case.past_key_data);
    tester.add_input::<f32>(&[b, kv_n, p, h], case.past_value_data);
    let seqlens = i32::try_from(total_seq_len - 1).expect("seqlens_k of the test");
    tester.add_input::<i32>(&[b], &vec![seqlens; b]);
    tester.add_input::<i32>(&[1], &[seqlens + 1]);
    if rotary {
        let max_seq_len = p + 16;
        let (cos_cache, sin_cache) = rotary_caches(max_seq_len, h);
        tester.add_input::<f32>(&[max_seq_len, h / 2], &cos_cache);
        tester.add_input::<f32>(&[max_seq_len, h / 2], &sin_cache);
        let past_len = total_seq_len - case.q_seq_len;
        let position_ids: Vec<i64> =
            (0..b).flat_map(|_| (0..case.q_seq_len).map(move |s| past_len + s)).collect();
        tester.add_input::<i64>(&[b, q], &position_ids);
    } else {
        tester.add_optional_input_edge::<f32>(); // cos_cache
        tester.add_optional_input_edge::<f32>(); // sin_cache
        tester.add_optional_input_edge::<i64>(); // position_ids
    }
    tester.add_optional_input_edge::<f32>(); // attention_bias
    tester.add_optional_input_edge::<f32>(); // head_sink

    let output_size = b * q * hidden_size;
    tester.add_output::<f32>(&[b, q, hidden_size], &vec![0.0; output_size]);
    let present_size = b * kv_n * p * h;
    tester.add_output::<f32>(&[b, kv_n, p, h], &vec![0.0; present_size]);
    tester.add_output::<f32>(&[b, kv_n, p, h], &vec![0.0; present_size]);
    tester.set_output_abs_err(1e6); // We compare fetched outputs ourselves
    fetched_output(&mut tester, output_size)
}

/// The first output of a run whose outputs the test compares itself, as the original's `GetFetches()[0]`.
fn fetched_output(tester: &mut OpTester, output_size: usize) -> Vec<f32> {
    let fetches = tester.run_and_fetch();
    let output = fetches[0].as_ref().expect("output of the run");
    output.as_slice::<f32>().expect("float output")[..output_size].to_vec()
}

/// The original's `RunGQASharedKV`, with its arguments in its order.
macro_rules! run_gqa_shared_kv {
    ($b:expr, $q:expr, $p:expr, $query:expr, $key:expr, $value:expr, $n:expr, $kv_n:expr, $h:expr) => {
        run_shared_kv(
            &SharedKvCase {
                batch_size: $b,
                q_seq_len: $q,
                past_seq_len: $p,
                query_data: $query,
                past_key_data: $key,
                past_value_data: $value,
                num_heads: $n,
                kv_num_heads: $kv_n,
                head_size: $h,
            },
            false,
        )
    };
}

/// The original's `RunGQASharedKVWithRotary`, with its arguments in its order.
macro_rules! run_gqa_shared_kv_with_rotary {
    ($b:expr, $q:expr, $p:expr, $query:expr, $key:expr, $value:expr, $n:expr, $kv_n:expr, $h:expr) => {
        run_shared_kv(
            &SharedKvCase {
                batch_size: $b,
                q_seq_len: $q,
                past_seq_len: $p,
                query_data: $query,
                past_key_data: $key,
                past_value_data: $value,
                num_heads: $n,
                kv_num_heads: $kv_n,
                head_size: $h,
            },
            true,
        )
    };
}

// GroupQueryAttentionTest.CpuRejectsQKNormWeightInputs
#[test]
fn cpu_rejects_qk_norm_weight_inputs() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let sequence_length: i64 = 1;
        let num_heads: i64 = 1;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 8;
        let hidden_size: i64 = num_heads * head_size;
        let kv_hidden_size: i64 = kv_num_heads * head_size;
        let mut test = new_tester();
        test.add_attribute_int("num_heads", num_heads);
        test.add_attribute_int("kv_num_heads", kv_num_heads);
        test.add_input::<f32>(
            &[batch_size as usize, sequence_length as usize, hidden_size as usize],
            &vec![0.1; batch_size as usize * sequence_length as usize * hidden_size as usize],
        );
        test.add_input::<f32>(
            &[batch_size as usize, sequence_length as usize, kv_hidden_size as usize],
            &vec![0.1; batch_size as usize * sequence_length as usize * kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[batch_size as usize, sequence_length as usize, kv_hidden_size as usize],
            &vec![0.1; batch_size as usize * sequence_length as usize * kv_hidden_size as usize],
        );
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_input::<i32>(&[batch_size as usize], &[0]);
        test.add_input::<i32>(&[1], &[1]);
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<i64>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_input::<f32>(&[head_size as usize], &vec![1.0; head_size as usize]);
        test.add_input::<f32>(&[head_size as usize], &vec![1.0; head_size as usize]);
        test.add_output::<f32>(
            &[batch_size as usize, sequence_length as usize, hidden_size as usize],
            &vec![0.0; batch_size as usize * sequence_length as usize * hidden_size as usize],
        );
        test.add_output::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                sequence_length as usize,
                head_size as usize,
            ],
            &vec![
                0.0;
                batch_size as usize
                    * kv_num_heads as usize
                    * sequence_length as usize
                    * head_size as usize
            ],
        );
        test.add_output::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                sequence_length as usize,
                head_size as usize,
            ],
            &vec![
                0.0;
                batch_size as usize
                    * kv_num_heads as usize
                    * sequence_length as usize
                    * head_size as usize
            ],
        );
        test.run_expect_failure("q_norm_weight / k_norm_weight inputs are not supported");
    });
}

// GroupQueryAttentionTest.NegativeSeqlensK_OOB
#[test]
fn negative_seqlens_k_oob() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[-5],
            1,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k[0]",
            false,
            0,
            None
        );
    });
}

// GroupQueryAttentionTest.OversizedSeqlensK_OOB
#[test]
fn oversized_seqlens_k_oob() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[100],
            1,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k[0]",
            false,
            0,
            None
        );
    });
}

// GroupQueryAttentionTest.MultiBatchOneBadSeqlensK_OOB
#[test]
fn multi_batch_one_bad_seqlens_k_oob() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0, -3],
            1,
            2,
            1,
            ExpectResult::Failure,
            "seqlens_k[1]",
            false,
            0,
            None
        );
    });
}

// GroupQueryAttentionTest.BoundaryValidSeqlensK
#[test]
fn boundary_valid_seqlens_k() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(&[0], 1, 1, 1, ExpectResult::Success, "", false, 0, None);
    });
}

// GroupQueryAttentionTest.NegativeSeqlensKWithPast_OOB
#[test]
fn negative_seqlens_k_with_past_oob() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[-1],
            2,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k[0]",
            true,
            1,
            None
        );
    });
}

// GroupQueryAttentionTest.BoundaryValidSeqlensKWithLargerPast
#[test]
fn boundary_valid_seqlens_k_with_larger_past() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(&[1], 2, 1, 1, ExpectResult::Success, "", true, 4, None);
    });
}

// GroupQueryAttentionTest.NonPromptSeqlensKUnderflow_OOB
#[test]
fn non_prompt_seqlens_k_underflow_oob() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[1],
            5,
            1,
            3,
            ExpectResult::Failure,
            "is too small for sequence_length",
            true,
            2,
            None
        );
    });
}

// GroupQueryAttentionTest.InvalidDynamicCacheLayout
#[test]
fn invalid_dynamic_cache_layout() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[50],
            100,
            1,
            1,
            ExpectResult::Failure,
            "must equal past_sequence_length + kv_sequence_length",
            true,
            2,
            None
        );
    });
}

// GroupQueryAttentionTest.InvalidDynamicCacheLayoutWithEmptyPast
#[test]
fn invalid_dynamic_cache_layout_with_empty_past() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[50],
            100,
            1,
            1,
            ExpectResult::Failure,
            "must equal past_sequence_length + kv_sequence_length",
            true,
            0,
            None
        );
    });
}

// GroupQueryAttentionTest.Int32MaxSeqlensK_OOB
#[test]
fn int32_max_seqlens_k_oob() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[i32::MAX],
            1,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k[0]",
            false,
            0,
            None
        );
    });
}

// GroupQueryAttentionTest.MaxBoundarySeqlensK
#[test]
fn max_boundary_seqlens_k() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(&[3], 4, 1, 1, ExpectResult::Success, "", true, 4, None);
    });
}

// GroupQueryAttentionTest.OffByOneSeqlensK_OOB
#[test]
fn off_by_one_seqlens_k_oob() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[4],
            4,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k[0]",
            true,
            4,
            None
        );
    });
}

// GroupQueryAttentionTest.TotalSeqLenZero
#[test]
fn total_seq_len_zero() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0],
            0,
            1,
            1,
            ExpectResult::Failure,
            "total_sequence_length must be positive",
            false,
            0,
            None
        );
    });
}

// GroupQueryAttentionTest.TotalSeqLenNegative
#[test]
fn total_seq_len_negative() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0],
            -5,
            1,
            1,
            ExpectResult::Failure,
            "total_sequence_length must be positive",
            false,
            0,
            None
        );
    });
}

// GroupQueryAttentionTest.EmptyTotalSequenceLengthInitializerRejected
#[test]
fn empty_total_sequence_length_initializer_rejected() {
    on_both_paths(|| {
        run_seqlens_k_case(&SeqlensKCase {
            seqlens_k_data: &[0],
            total_seq_len: 1,
            batch_size: 1,
            sequence_length: 1,
            expect: ExpectResult::Failure,
            expected_message: "total_sequence_length input must contain a single element",
            provide_past: false,
            past_seq_len: 0,
            seqlens_k_shape: None,
            total_seq_len_input: Some((&[0], &[], true)),
        });
    });
}

// GroupQueryAttentionTest.TotalSeqLenLessThanKvSequenceLength
#[test]
fn total_seq_len_less_than_kv_sequence_length() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0],
            1,
            1,
            2,
            ExpectResult::Failure,
            "total_sequence_length must be at least kv_sequence_length",
            true,
            4,
            None
        );
    });
}

// GroupQueryAttentionTest.SeqlensKLegacy2DShape
#[test]
fn seqlens_k_legacy2_d_shape() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(&[0], 1, 1, 1, ExpectResult::Success, "", false, 0, Some(&[1, 1]));
    });
}

// GroupQueryAttentionTest.SeqlensKLegacy2DShapeMultiBatch
#[test]
fn seqlens_k_legacy2_d_shape_multi_batch() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0, 0],
            1,
            2,
            1,
            ExpectResult::Success,
            "",
            false,
            0,
            Some(&[2, 1])
        );
    });
}

// GroupQueryAttentionTest.SeqlensKLegacy2DShapeTrailingBatch
#[test]
fn seqlens_k_legacy2_d_shape_trailing_batch() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0, 0],
            1,
            2,
            1,
            ExpectResult::Success,
            "",
            false,
            0,
            Some(&[1, 2])
        );
    });
}

// GroupQueryAttentionTest.SeqlensKInvalidFactoredShape
#[test]
fn seqlens_k_invalid_factored_shape() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0, 0, 0, 0],
            1,
            4,
            1,
            ExpectResult::Failure,
            "seqlens_k has unexpected shape",
            false,
            0,
            Some(&[2, 2])
        );
    });
}

// GroupQueryAttentionTest.SeqlensKWrongLength
#[test]
fn seqlens_k_wrong_length() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0, 0],
            1,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k must have batch_size",
            false,
            0,
            Some(&[2])
        );
    });
}

// GroupQueryAttentionTest.SeqlensKWrongElementCount2D
#[test]
fn seqlens_k_wrong_element_count2_d() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0, 0],
            1,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k must have batch_size",
            false,
            0,
            Some(&[2, 1])
        );
    });
}

// GroupQueryAttentionTest.SeqlensKScalarRejected
#[test]
fn seqlens_k_scalar_rejected() {
    on_both_paths(|| {
        run_gqa_seqlens_k_test!(
            &[0],
            1,
            1,
            1,
            ExpectResult::Failure,
            "seqlens_k must be at least 1D",
            false,
            0,
            Some(&[])
        );
    });
}

// GroupQueryAttentionTest.SharedKV_EmptyKV_WithPast_CPU
#[test]
fn shared_kv_empty_kv_with_past_cpu() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let q_seq_len: i64 = 1;
        let past_seq_len: i64 = 8;
        let num_heads: i64 = 2;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 8;
        let hidden_size: i64 = num_heads * head_size;
        let mut query_data: Vec<f32> =
            vec![0.0; batch_size as usize * q_seq_len as usize * hidden_size as usize];
        let mut past_key_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        let mut past_value_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        for (i, value) in query_data.iter_mut().enumerate() {
            *value = 0.1 * (i % 7 + 1) as f32;
        }
        for (i, value) in past_key_data.iter_mut().enumerate() {
            *value = 0.2 * (i % 5 + 1) as f32;
        }
        for (i, value) in past_value_data.iter_mut().enumerate() {
            *value = 0.3 * (i % 3 + 1) as f32;
        }
        let output = run_gqa_shared_kv!(
            batch_size,
            q_seq_len,
            past_seq_len,
            &query_data,
            &past_key_data,
            &past_value_data,
            num_heads,
            kv_num_heads,
            head_size
        );
        let mut all_zero: bool = true;
        for (i, &value) in output.iter().enumerate() {
            assert!(!value.is_nan(), "NaN at index {}", i);
            if value != 0.0 {
                all_zero = false;
            }
        }
        assert!(!all_zero, "Output should not be all zeros");
    });
}

// GroupQueryAttentionTest.SharedKV_EmptyKV_WithPast_Prompt_CPU
#[test]
fn shared_kv_empty_kv_with_past_prompt_cpu() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let q_seq_len: i64 = 8;
        let past_seq_len: i64 = 8;
        let num_heads: i64 = 2;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 8;
        let hidden_size: i64 = num_heads * head_size;
        let mut query_data: Vec<f32> =
            vec![0.0; batch_size as usize * q_seq_len as usize * hidden_size as usize];
        let mut past_key_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        let mut past_value_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        for (i, value) in query_data.iter_mut().enumerate() {
            *value = 0.1 * (i % 7 + 1) as f32;
        }
        for (i, value) in past_key_data.iter_mut().enumerate() {
            *value = 0.2 * (i % 5 + 1) as f32;
        }
        for (i, value) in past_value_data.iter_mut().enumerate() {
            *value = 0.3 * (i % 3 + 1) as f32;
        }
        let output = run_gqa_shared_kv!(
            batch_size,
            q_seq_len,
            past_seq_len,
            &query_data,
            &past_key_data,
            &past_value_data,
            num_heads,
            kv_num_heads,
            head_size
        );
        let mut all_zero: bool = true;
        for (i, &value) in output.iter().enumerate() {
            assert!(!value.is_nan(), "NaN at index {}", i);
            if value != 0.0 {
                all_zero = false;
            }
        }
        assert!(!all_zero, "Output should not be all zeros");
    });
}

// GroupQueryAttentionTest.SharedKV_EmptyKV_WithPast_LargeHeadSize_CPU
#[test]
fn shared_kv_empty_kv_with_past_large_head_size_cpu() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let q_seq_len: i64 = 1;
        let past_seq_len: i64 = 4;
        let num_heads: i64 = 2;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 64;
        let hidden_size: i64 = num_heads * head_size;
        let mut query_data: Vec<f32> =
            vec![0.0; batch_size as usize * q_seq_len as usize * hidden_size as usize];
        let mut past_key_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        let mut past_value_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        for (i, value) in query_data.iter_mut().enumerate() {
            *value = 0.1 * (i % 11 + 1) as f32;
        }
        for (i, value) in past_key_data.iter_mut().enumerate() {
            *value = 0.2 * (i % 7 + 1) as f32;
        }
        for (i, value) in past_value_data.iter_mut().enumerate() {
            *value = 0.3 * (i % 5 + 1) as f32;
        }
        let output = run_gqa_shared_kv!(
            batch_size,
            q_seq_len,
            past_seq_len,
            &query_data,
            &past_key_data,
            &past_value_data,
            num_heads,
            kv_num_heads,
            head_size
        );
        let mut all_zero: bool = true;
        for (i, &value) in output.iter().enumerate() {
            assert!(!value.is_nan(), "NaN at index {}", i);
            if value != 0.0 {
                all_zero = false;
            }
        }
        assert!(!all_zero, "Output should not be all zeros");
    });
}

// GroupQueryAttentionTest.SharedKV_EmptyKV_WithPast_GQARatio8_CPU
#[test]
fn shared_kv_empty_kv_with_past_gqa_ratio8_cpu() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let q_seq_len: i64 = 1;
        let past_seq_len: i64 = 4;
        let num_heads: i64 = 8;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 16;
        let hidden_size: i64 = num_heads * head_size;
        let mut query_data: Vec<f32> =
            vec![0.0; batch_size as usize * q_seq_len as usize * hidden_size as usize];
        let mut past_key_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        let mut past_value_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        for (i, value) in query_data.iter_mut().enumerate() {
            *value = 0.1 * (i % 13 + 1) as f32;
        }
        for (i, value) in past_key_data.iter_mut().enumerate() {
            *value = 0.2 * (i % 7 + 1) as f32;
        }
        for (i, value) in past_value_data.iter_mut().enumerate() {
            *value = 0.3 * (i % 5 + 1) as f32;
        }
        let output = run_gqa_shared_kv!(
            batch_size,
            q_seq_len,
            past_seq_len,
            &query_data,
            &past_key_data,
            &past_value_data,
            num_heads,
            kv_num_heads,
            head_size
        );
        let mut all_zero: bool = true;
        for (i, &value) in output.iter().enumerate() {
            assert!(!value.is_nan(), "NaN at index {}", i);
            if value != 0.0 {
                all_zero = false;
            }
        }
        assert!(!all_zero, "Output should not be all zeros");
    });
}

// GroupQueryAttentionTest.SharedKV_EmptyKV_WithPast_Batched_CPU
#[test]
fn shared_kv_empty_kv_with_past_batched_cpu() {
    on_both_paths(|| {
        let batch_size: i64 = 2;
        let q_seq_len: i64 = 1;
        let past_seq_len: i64 = 4;
        let num_heads: i64 = 2;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 8;
        let hidden_size: i64 = num_heads * head_size;
        let mut query_data: Vec<f32> =
            vec![0.0; batch_size as usize * q_seq_len as usize * hidden_size as usize];
        let mut past_key_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        let mut past_value_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        for (i, value) in query_data.iter_mut().enumerate() {
            *value = 0.1 * (i % 7 + 1) as f32;
        }
        for (i, value) in past_key_data.iter_mut().enumerate() {
            *value = 0.2 * (i % 5 + 1) as f32;
        }
        for (i, value) in past_value_data.iter_mut().enumerate() {
            *value = 0.3 * (i % 3 + 1) as f32;
        }
        let output = run_gqa_shared_kv!(
            batch_size,
            q_seq_len,
            past_seq_len,
            &query_data,
            &past_key_data,
            &past_value_data,
            num_heads,
            kv_num_heads,
            head_size
        );
        let mut all_zero: bool = true;
        for (i, &value) in output.iter().enumerate() {
            assert!(!value.is_nan(), "NaN at index {}", i);
            if value != 0.0 {
                all_zero = false;
            }
        }
        assert!(!all_zero, "Output should not be all zeros");
    });
}

// GroupQueryAttentionTest.SharedKV_EmptyKV_NoPast_Rejected
#[test]
fn shared_kv_empty_kv_no_past_rejected() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let sequence_length: i64 = 4;
        let num_heads: i64 = 2;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 8;
        let hidden_size: i64 = num_heads * head_size;
        let kv_hidden_size: i64 = kv_num_heads * head_size;
        let mut test = new_tester();
        test.add_attribute_int("num_heads", num_heads);
        test.add_attribute_int("kv_num_heads", kv_num_heads);
        test.add_input::<f32>(
            &[batch_size as usize, sequence_length as usize, hidden_size as usize],
            &vec![1.0; batch_size as usize * sequence_length as usize * hidden_size as usize],
        );
        test.add_input::<f32>(&[batch_size as usize, 0, kv_hidden_size as usize], &[]);
        test.add_input::<f32>(&[batch_size as usize, 0, kv_hidden_size as usize], &[]);
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_input::<i32>(&[batch_size as usize], &[(sequence_length - 1) as i32]);
        test.add_input::<i32>(&[1], &[sequence_length as i32]);
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<i64>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_output::<f32>(
            &[batch_size as usize, sequence_length as usize, hidden_size as usize],
            &vec![0.0; batch_size as usize * sequence_length as usize * hidden_size as usize],
        );
        test.add_output::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                sequence_length as usize,
                head_size as usize,
            ],
            &vec![
                0.0;
                batch_size as usize
                    * kv_num_heads as usize
                    * sequence_length as usize
                    * head_size as usize
            ],
        );
        test.add_output::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                sequence_length as usize,
                head_size as usize,
            ],
            &vec![
                0.0;
                batch_size as usize
                    * kv_num_heads as usize
                    * sequence_length as usize
                    * head_size as usize
            ],
        );
        test.run_expect_failure("query and key must have the same sequence length");
    });
}

// GroupQueryAttentionTest.SharedKV_EmptyKV_WithPast_Rotary_CPU
#[test]
fn shared_kv_empty_kv_with_past_rotary_cpu() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let q_seq_len: i64 = 1;
        let past_seq_len: i64 = 8;
        let num_heads: i64 = 2;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 16;
        let hidden_size: i64 = num_heads * head_size;
        let mut query_data: Vec<f32> =
            vec![0.0; batch_size as usize * q_seq_len as usize * hidden_size as usize];
        let mut past_key_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        let mut past_value_data: Vec<f32> = vec![
            0.0;
            batch_size as usize
                * kv_num_heads as usize
                * past_seq_len as usize
                * head_size as usize
        ];
        for (i, value) in query_data.iter_mut().enumerate() {
            *value = 0.1 * (i % 7 + 1) as f32;
        }
        for (i, value) in past_key_data.iter_mut().enumerate() {
            *value = 0.2 * (i % 5 + 1) as f32;
        }
        for (i, value) in past_value_data.iter_mut().enumerate() {
            *value = 0.3 * (i % 3 + 1) as f32;
        }
        let output = run_gqa_shared_kv_with_rotary!(
            batch_size,
            q_seq_len,
            past_seq_len,
            &query_data,
            &past_key_data,
            &past_value_data,
            num_heads,
            kv_num_heads,
            head_size
        );
        let output_no_rotary = run_gqa_shared_kv!(
            batch_size,
            q_seq_len,
            past_seq_len,
            &query_data,
            &past_key_data,
            &past_value_data,
            num_heads,
            kv_num_heads,
            head_size
        );
        let mut all_zero: bool = true;
        let mut differs_from_no_rotary: bool = false;
        for (i, &value) in output.iter().enumerate() {
            assert!(!value.is_nan(), "NaN at index {}", i);
            if value != 0.0 {
                all_zero = false;
            }
            if (value - output_no_rotary[i]).abs() > 1.0e-6 {
                differs_from_no_rotary = true;
            }
        }
        assert!(!all_zero, "Output should not be all zeros");
        assert!(differs_from_no_rotary, "Rotary output should differ from non-rotary output");
    });
}

// GroupQueryAttentionTest.QuantizedKV_MissingScale
#[test]
fn quantized_kv_missing_scale() {
    on_both_paths(|| {
        let batch_size: i64 = 1;
        let seq_len: i64 = 4;
        let num_heads: i64 = 2;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 8;
        let hidden_size: i64 = num_heads * head_size;
        let kv_hidden_size: i64 = kv_num_heads * head_size;
        let mut test = new_tester();
        test.add_attribute_int("num_heads", num_heads);
        test.add_attribute_int("kv_num_heads", kv_num_heads);
        test.add_attribute_string("k_quant_type", "PER_TENSOR");
        test.add_attribute_string("v_quant_type", "PER_TENSOR");
        test.add_attribute_int("kv_cache_bit_width", 8);
        test.add_input::<f32>(
            &[batch_size as usize, seq_len as usize, hidden_size as usize],
            &vec![0.1; batch_size as usize * seq_len as usize * hidden_size as usize],
        );
        test.add_input::<f32>(
            &[batch_size as usize, seq_len as usize, kv_hidden_size as usize],
            &vec![0.1; batch_size as usize * seq_len as usize * kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[batch_size as usize, seq_len as usize, kv_hidden_size as usize],
            &vec![0.1; batch_size as usize * seq_len as usize * kv_hidden_size as usize],
        );
        test.add_input::<i8>(
            &[batch_size as usize, kv_num_heads as usize, seq_len as usize, head_size as usize],
            &vec![
                0;
                batch_size as usize
                    * kv_num_heads as usize
                    * seq_len as usize
                    * head_size as usize
            ],
        );
        test.add_input::<i8>(
            &[batch_size as usize, kv_num_heads as usize, seq_len as usize, head_size as usize],
            &vec![
                0;
                batch_size as usize
                    * kv_num_heads as usize
                    * seq_len as usize
                    * head_size as usize
            ],
        );
        test.add_input::<i32>(&[batch_size as usize], &[seq_len as i32 - 1]);
        test.add_input::<i32>(&[1], &[seq_len as i32]);
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<i64>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_output::<f32>(
            &[batch_size as usize, seq_len as usize, hidden_size as usize],
            &vec![0.0; batch_size as usize * seq_len as usize * hidden_size as usize],
        );
        test.add_output::<i8>(
            &[batch_size as usize, kv_num_heads as usize, seq_len as usize, head_size as usize],
            &vec![
                0;
                batch_size as usize
                    * kv_num_heads as usize
                    * seq_len as usize
                    * head_size as usize
            ],
        );
        test.add_output::<i8>(
            &[batch_size as usize, kv_num_heads as usize, seq_len as usize, head_size as usize],
            &vec![
                0;
                batch_size as usize
                    * kv_num_heads as usize
                    * seq_len as usize
                    * head_size as usize
            ],
        );
        test.run_expect_failure("k_scale must be provided");
    });
}

// GroupQueryAttentionTest.SeqlensKExceedsCosCache_OOB
#[test]
fn seqlens_k_exceeds_cos_cache_oob() {
    on_both_paths(|| {
        let num_heads: i64 = 1;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 16;
        let hidden_size: i64 = num_heads * head_size;
        let kv_hidden_size: i64 = kv_num_heads * head_size;
        let rotary_half_dim: i64 = head_size / 2;
        let cos_cache_max_seq: i64 = 4;
        let past_seq_len: i64 = 16;
        let seqlens_k_val: i64 = 10;
        let total_seq_len: i64 = 4;
        let mut test = new_tester();
        test.add_attribute_int("num_heads", num_heads);
        test.add_attribute_int("kv_num_heads", kv_num_heads);
        test.add_attribute_int("do_rotary", 1);
        test.add_input::<f32>(&[1, 1, hidden_size as usize], &vec![1.0; hidden_size as usize]);
        test.add_input::<f32>(
            &[1, 1, kv_hidden_size as usize],
            &vec![1.0; kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[1, 1, kv_hidden_size as usize],
            &vec![1.0; kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.5; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.add_input::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.5; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.add_input::<i32>(&[1], &[seqlens_k_val as i32]);
        test.add_input::<i32>(&[1], &[total_seq_len as i32]);
        test.add_input::<f32>(
            &[cos_cache_max_seq as usize, rotary_half_dim as usize],
            &vec![1.0; cos_cache_max_seq as usize * rotary_half_dim as usize],
        );
        test.add_input::<f32>(
            &[cos_cache_max_seq as usize, rotary_half_dim as usize],
            &vec![0.0; cos_cache_max_seq as usize * rotary_half_dim as usize],
        );
        test.add_optional_input_edge::<i64>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_output::<f32>(&[1, 1, hidden_size as usize], &vec![0.0; hidden_size as usize]);
        test.add_output::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.0; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.add_output::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.0; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.run_expect_failure("is out of range for rotary cache dimension 0");
    });
}

// GroupQueryAttentionTest.SeqlensKWithinCosCache_Rotary
#[test]
fn seqlens_k_within_cos_cache_rotary() {
    on_both_paths(|| {
        let num_heads: i64 = 1;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 16;
        let hidden_size: i64 = num_heads * head_size;
        let kv_hidden_size: i64 = kv_num_heads * head_size;
        let rotary_half_dim: i64 = head_size / 2;
        let cos_cache_max_seq: i64 = 16;
        let past_seq_len: i64 = 16;
        let seqlens_k_val: i64 = 3;
        let total_seq_len: i64 = 4;
        let mut test = new_tester();
        test.add_attribute_int("num_heads", num_heads);
        test.add_attribute_int("kv_num_heads", kv_num_heads);
        test.add_attribute_int("do_rotary", 1);
        test.add_input::<f32>(&[1, 1, hidden_size as usize], &vec![1.0; hidden_size as usize]);
        test.add_input::<f32>(
            &[1, 1, kv_hidden_size as usize],
            &vec![1.0; kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[1, 1, kv_hidden_size as usize],
            &vec![1.0; kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.5; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.add_input::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.5; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.add_input::<i32>(&[1], &[seqlens_k_val as i32]);
        test.add_input::<i32>(&[1], &[total_seq_len as i32]);
        test.add_input::<f32>(
            &[cos_cache_max_seq as usize, rotary_half_dim as usize],
            &vec![1.0; cos_cache_max_seq as usize * rotary_half_dim as usize],
        );
        test.add_input::<f32>(
            &[cos_cache_max_seq as usize, rotary_half_dim as usize],
            &vec![0.0; cos_cache_max_seq as usize * rotary_half_dim as usize],
        );
        test.add_optional_input_edge::<i64>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_output::<f32>(&[1, 1, hidden_size as usize], &vec![0.0; hidden_size as usize]);
        test.add_output::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.0; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.add_output::<f32>(
            &[1, kv_num_heads as usize, past_seq_len as usize, head_size as usize],
            &vec![0.0; kv_num_heads as usize * past_seq_len as usize * head_size as usize],
        );
        test.set_output_abs_err(1000000.0);
        test.run();
    });
}

// GroupQueryAttentionTest.MismatchedRotaryCacheShapes
#[test]
fn mismatched_rotary_cache_shapes() {
    on_both_paths(|| {
        let head_size = 16_usize;
        let half_rotary_dimension = head_size / 2;
        let mut test = new_tester();
        test.add_attribute_int("num_heads", 1);
        test.add_attribute_int("kv_num_heads", 1);
        test.add_attribute_int("do_rotary", 1);
        test.add_input::<f32>(&[1, 1, head_size], &vec![0.1; head_size]);
        test.add_input::<f32>(&[1, 1, head_size], &vec![0.2; head_size]);
        test.add_input::<f32>(&[1, 1, head_size], &vec![0.3; head_size]);
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_input::<i32>(&[1], &[0]);
        test.add_input::<i32>(&[1], &[1]);
        test.add_input::<f32>(&[2, half_rotary_dimension], &vec![1.0; 2 * half_rotary_dimension]);
        test.add_input::<f32>(&[1, half_rotary_dimension], &vec![0.0; half_rotary_dimension]);
        test.add_optional_input_edge::<i64>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_output::<f32>(&[1, 1, head_size], &vec![0.0; head_size]);
        test.add_output::<f32>(&[1, 1, 1, head_size], &vec![0.0; head_size]);
        test.add_output::<f32>(&[1, 1, 1, head_size], &vec![0.0; head_size]);
        test.run_expect_failure("cos_cache and sin_cache must have the same shape");
    });
}

// GroupQueryAttentionTest.SeqlensKExceedsCosCache_MultiBatch
#[test]
fn seqlens_k_exceeds_cos_cache_multi_batch() {
    on_both_paths(|| {
        let num_heads: i64 = 1;
        let kv_num_heads: i64 = 1;
        let head_size: i64 = 16;
        let hidden_size: i64 = num_heads * head_size;
        let kv_hidden_size: i64 = kv_num_heads * head_size;
        let rotary_half_dim: i64 = head_size / 2;
        let cos_cache_max_seq: i64 = 4;
        let past_seq_len: i64 = 16;
        let total_seq_len: i64 = 4;
        let batch_size: i64 = 2;
        let mut test = new_tester();
        test.add_attribute_int("num_heads", num_heads);
        test.add_attribute_int("kv_num_heads", kv_num_heads);
        test.add_attribute_int("do_rotary", 1);
        test.add_input::<f32>(
            &[batch_size as usize, 1, hidden_size as usize],
            &vec![1.0; batch_size as usize * hidden_size as usize],
        );
        test.add_input::<f32>(
            &[batch_size as usize, 1, kv_hidden_size as usize],
            &vec![1.0; batch_size as usize * kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[batch_size as usize, 1, kv_hidden_size as usize],
            &vec![1.0; batch_size as usize * kv_hidden_size as usize],
        );
        test.add_input::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                past_seq_len as usize,
                head_size as usize,
            ],
            &vec![
                0.5;
                batch_size as usize
                    * kv_num_heads as usize
                    * past_seq_len as usize
                    * head_size as usize
            ],
        );
        test.add_input::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                past_seq_len as usize,
                head_size as usize,
            ],
            &vec![
                0.5;
                batch_size as usize
                    * kv_num_heads as usize
                    * past_seq_len as usize
                    * head_size as usize
            ],
        );
        test.add_input::<i32>(&[batch_size as usize], &[3, 10]);
        test.add_input::<i32>(&[1], &[total_seq_len as i32]);
        test.add_input::<f32>(
            &[cos_cache_max_seq as usize, rotary_half_dim as usize],
            &vec![1.0; cos_cache_max_seq as usize * rotary_half_dim as usize],
        );
        test.add_input::<f32>(
            &[cos_cache_max_seq as usize, rotary_half_dim as usize],
            &vec![0.0; cos_cache_max_seq as usize * rotary_half_dim as usize],
        );
        test.add_optional_input_edge::<i64>();
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<f32>();
        test.add_output::<f32>(
            &[batch_size as usize, 1, hidden_size as usize],
            &vec![0.0; batch_size as usize * hidden_size as usize],
        );
        test.add_output::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                past_seq_len as usize,
                head_size as usize,
            ],
            &vec![
                0.0;
                batch_size as usize
                    * kv_num_heads as usize
                    * past_seq_len as usize
                    * head_size as usize
            ],
        );
        test.add_output::<f32>(
            &[
                batch_size as usize,
                kv_num_heads as usize,
                past_seq_len as usize,
                head_size as usize,
            ],
            &vec![
                0.0;
                batch_size as usize
                    * kv_num_heads as usize
                    * past_seq_len as usize
                    * head_size as usize
            ],
        );
        test.run_expect_failure("seqlens_k[1] = 10");
    });
}

// GroupQueryAttentionTest.BatchedRightPaddedRotaryPrefill_CPU
#[test]
fn batched_right_padded_rotary_prefill_cpu() {
    on_both_paths(|| {
        run_batched_right_padded_rotary_prefill_for_ep(&[4, 2, 6], false);
    });
}

/// The original's `FillBatchedRightPaddedPackedQKV`: packed `[Q, K, V]` tokens of values of order 1 at the real
/// positions of each batch and zeros at the right padding.
fn fill_batched_right_padded_packed_qkv(
    batch_size: usize,
    sequence_length: usize,
    hidden_size: usize,
    kv_hidden_size: usize,
    real_lens: &[usize],
) -> Vec<f32> {
    let token_size = hidden_size + 2 * kv_hidden_size;
    let mut packed = vec![0.0f32; batch_size * sequence_length * token_size];
    for (b, &real_len) in real_lens.iter().enumerate().take(batch_size) {
        for s in 0..real_len {
            let token = &mut packed[(b * sequence_length + s) * token_size..][..token_size];
            for (c, value) in token.iter_mut().enumerate().take(hidden_size) {
                *value = 0.1 + 0.3 * (((b * 7 + s * 3 + c) % 13) + 1) as f32;
            }
            for c in 0..kv_hidden_size {
                token[hidden_size + c] = 0.1 + 0.25 * (((b * 5 + s * 2 + c) % 11) + 1) as f32;
                token[hidden_size + kv_hidden_size + c] =
                    0.1 + 0.2 * (((b * 3 + s + c) % 9) + 1) as f32;
            }
        }
    }
    packed
}

/// The heads of the original's `RunBatchedRightPaddedRotaryPrefillForEP`.
#[derive(Clone, Copy)]
struct PackedHeads {
    num_heads: usize,
    kv_num_heads: usize,
    head_size: usize,
}

/// The original's `RunGQAPackedQKVRotaryPrefill` on the CPU: a packed-QKV prefill with rotary of the given
/// `seqlens_k`; the output `[B, S, N * H]`.
fn run_gqa_packed_qkv_rotary_prefill(
    batch_size: usize,
    sequence_length: usize,
    heads: &PackedHeads,
    seqlens_k_data: &[i32],
    packed_qkv_data: &[f32],
    smooth_softmax: bool,
) -> Vec<f32> {
    let PackedHeads { num_heads, kv_num_heads, head_size } = *heads;
    let hidden_size = num_heads * head_size;
    let qkv_hidden = hidden_size + 2 * kv_num_heads * head_size;
    let total_sequence_length = sequence_length; // prefill: no past
    let half_rotary = head_size / 2;
    let max_seq_len = sequence_length + 8;

    let mut tester = new_tester();
    tester.add_attribute_int("num_heads", num_heads as i64);
    tester.add_attribute_int("kv_num_heads", kv_num_heads as i64);
    tester.add_attribute_int("do_rotary", 1);
    if smooth_softmax {
        tester.add_attribute_int("smooth_softmax", 1);
    }
    tester.add_input::<f32>(&[batch_size, sequence_length, qkv_hidden], packed_qkv_data);
    tester.add_optional_input_edge::<f32>(); // key (signals packed)
    tester.add_optional_input_edge::<f32>(); // value (signals packed)
    tester.add_optional_input_edge::<f32>(); // past_key
    tester.add_optional_input_edge::<f32>(); // past_value
    tester.add_input::<i32>(&[batch_size], seqlens_k_data);
    let total = i32::try_from(total_sequence_length).expect("total_sequence_length of the test");
    tester.add_input_initializer::<i32>(&[1], &[total], true);
    let (cos_cache, sin_cache) = rotary_caches(max_seq_len, head_size);
    tester.add_input::<f32>(&[max_seq_len, half_rotary], &cos_cache);
    tester.add_input::<f32>(&[max_seq_len, half_rotary], &sin_cache);
    tester.add_optional_input_edge::<i64>(); // position_ids
    tester.add_optional_input_edge::<f32>(); // attention_bias
    tester.add_optional_input_edge::<f32>(); // head_sink

    let output_size = batch_size * sequence_length * hidden_size;
    let present_shape = [batch_size, kv_num_heads, total_sequence_length, head_size];
    let present_size = batch_size * kv_num_heads * total_sequence_length * head_size;
    tester.add_output::<f32>(&[batch_size, sequence_length, hidden_size], &vec![0.0; output_size]);
    tester.add_output::<f32>(&present_shape, &vec![0.0; present_size]);
    tester.add_output::<f32>(&present_shape, &vec![0.0; present_size]);
    tester.set_output_abs_err(1e6); // We fetch and compare outputs ourselves.
    fetched_output(&mut tester, output_size)
}

/// The original's `RunBatchedRightPaddedRotaryPrefillForEP` on the CPU: each batch's real last token of a
/// right-padded batched prefill matches the prefill of its prompt alone.
fn run_batched_right_padded_rotary_prefill_for_ep(real_lens: &[i64], smooth_softmax: bool) {
    let batch_size = 3;
    let heads = PackedHeads { num_heads: 4, kv_num_heads: 2, head_size: 16 };
    let hidden_size = heads.num_heads * heads.head_size;
    let kv_hidden_size = heads.kv_num_heads * heads.head_size;
    let qkv_hidden = hidden_size + 2 * kv_hidden_size;

    assert_eq!(real_lens.len(), batch_size);
    let real_lens: Vec<usize> = real_lens.iter().map(|&len| dim(len)).collect();
    let sequence_length = *real_lens.iter().max().expect("lengths of the test");
    let packed_batched = fill_batched_right_padded_packed_qkv(
        batch_size,
        sequence_length,
        hidden_size,
        kv_hidden_size,
        &real_lens,
    );

    // Single-prompt references: each batch's real slice run as a batch of one.
    let ref_outputs: Vec<Vec<f32>> = real_lens
        .iter()
        .enumerate()
        .map(|(b, &real_len)| {
            let start = b * sequence_length * qkv_hidden;
            let packed_single = &packed_batched[start..start + real_len * qkv_hidden];
            let seqlens = [i32::try_from(real_len - 1).expect("seqlens_k of the test")];
            run_gqa_packed_qkv_rotary_prefill(
                1,
                real_len,
                &heads,
                &seqlens,
                packed_single,
                smooth_softmax,
            )
        })
        .collect();

    // All batches together with right-padding.
    let seqlens_k_data: Vec<i32> = real_lens
        .iter()
        .map(|&len| i32::try_from(len - 1).expect("seqlens_k of the test"))
        .collect();
    let batched_output = run_gqa_packed_qkv_rotary_prefill(
        batch_size,
        sequence_length,
        &heads,
        &seqlens_k_data,
        &packed_batched,
        smooth_softmax,
    );
    for (i, value) in batched_output.iter().enumerate() {
        assert!(value.is_finite(), "non-finite value at index {i} in batched GQA output");
    }

    let tolerance = 5e-3f32;
    for (b, &real_len) in real_lens.iter().enumerate() {
        let q_last = real_len - 1;
        let batched_last =
            &batched_output[(b * sequence_length + q_last) * hidden_size..][..hidden_size];
        let ref_last = &ref_outputs[b][q_last * hidden_size..][..hidden_size];
        for (c, (got, want)) in batched_last.iter().zip(ref_last).enumerate() {
            assert!(
                (got - want).abs() <= tolerance,
                "batch {b} real_len={real_len} channel {c} mismatch: {got} vs {want}"
            );
        }
    }
}
