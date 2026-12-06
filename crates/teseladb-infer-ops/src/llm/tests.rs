// Origin: 4969a6fada62a2d11c86a7b52d25e9a2edba29c07a7131263b735fbb40a3c761
// Origin: 24d0850f75d29b9f3406734890bc05d14c300d19bac6c775c0d27d41b23e8eed
// Origin: dcfbf80eae153417a574a779e1258e393d8f63049b97f3567fab1c5a5e4b81b4
//! The tests of the operators of attention and positions of the standard domain (026 T257, FR-117, FR-128), translated
//! from the original's `test/providers/cpu/llm`: Attention (opsets 23 and 24) from `attention_op_test.cc` in the
//! `attention_*` parts, and RotaryEmbedding (opset 23) from `rotary_embedding_op_test.cc` in the `rotary_embedding_*`
//! parts. Here are the original's helpers `RunTest3D`, `RunTest4D` and `AddInputs` of Attention and `RunTest` and
//! `RunTests` of RotaryEmbedding, written by hand on the float path; the tests that call them are generated. A part
//! over the line ceiling holds one test whose data alone is longer.
//! Out with their type (16-bit floats are not an element type of the executor, and `import/runtime-ops.tsv` keeps both
//! operators of float alone): Attention3DDefaultFloat16, Attention3DGqaSelfAttnCausal,
//! Attention4DAttnIsCausalBasicFloat16, Attention4DAttnMaskBoolDecodeWithPastFloat16,
//! Attention4DAttnMaskBoolPartialMaskDecodeFloat16, Attention4DAttnMaskBoolPartialMask_MultiBatch_Float16,
//! Attention4DAttnMaskBoolUnfusedPromptFloat16, Attention4DAttnMaskFloat16NegInfFullyMasked,
//! Attention4DDefaultFloat16, Attention4DMEADecodeFloat16, Attention4DSoftCapFloat16,
//! Attention_FiniteNegativeBias_RowNotZeroed_Fp16; the run of 16-bit floats of each call of `RunTests`; and
//! `attention_softmax_test.cc`'s Fp16OverflowAllocation, which calls the softmax of 16-bit floats directly.
//! Out with their execution provider (they run only on CUDA or WebGPU, or skip without them):
//! Attention_Causal_BoolMask_FullyMaskedRow_Zero_CUDA,
//! Attention_Causal_NonPadKVSeqLen_ContinuedPrefill_BottomRight_CUDA,
//! Attention_Causal_NonPadKVSeqLen_Decode_BottomRight_CUDA, Attention_Causal_NonPadKVSeqLen_Decode_FlashFP16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_FlashStructuralEmptyRows_Zero_BF16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_FlashStructuralEmptyRows_Zero_FP16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_FlashStructuralEmptyRows_Zero_SplitKV_FP16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_MEA_FP16_FullyMaskedRow_Zero_CUDA,
//! Attention_Causal_NonPadKVSeqLen_MEA_MixedBatchOffsets_ForceFlashDisabled_FP16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_MEA_NegOffset_ForceFlashDisabled_BF16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_MEA_NegOffset_ForceFlashDisabled_FP16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_MEA_PositiveOffset_ForceFlashDisabled_FP16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_MEA_ZeroOffset_ForceFlashDisabled_FP16_CUDA,
//! Attention_Causal_NonPadKVSeqLen_StructuralEmptyRows_Zero_CUDA, Attention_NonPadKVSeqLen_AllMasked_FP16_GQA,
//! Attention_NonPadKVSeqLen_BF16_Flash, Attention_Unfused_BSNH_FP16, Attention_Unfused_FP32,
//! Attention_Unfused_FiniteNegativeBias_NotZeroed_FP16_CUDA, Attention_Unfused_LargeHeadSize_Causal_FP16,
//! Attention_Unfused_LargeHeadSize_FP16, Attention_Unfused_PastKey_AttnMask_FP16,
//! Attention_Unfused_Softcap_AttnMask_FP16, Attention_Unfused_Softcap_NegInfMask_PoisonV_CUDA,
//! RotaryEmbedding_PositionIds_Negative_WebGPU_Passthrough, RotaryEmbedding_PositionIds_OOB_CUDA_Passthrough,
//! RotaryEmbedding_PositionIds_OOB_InBatch_WebGPU_Passthrough, RotaryEmbedding_PositionIds_OOB_WebGPU_Passthrough.

use crate::tests::support::{OpTester, dims};

/// The data of one run of the original's `RunTest3D` and `RunTest4D`, float alone: the dimensions, the inputs, the
/// attributes (a negative integer or a NaN float leaves its attribute out) and the expected outputs (an empty one is
/// not compared).
pub(super) struct AttentionCase<'a> {
    pub(super) batch_size: i64,
    pub(super) q_num_heads: i64,
    pub(super) q_sequence_length: i64,
    pub(super) head_size: i64,
    pub(super) kv_sequence_length: i64,
    pub(super) kv_num_heads: i64,
    pub(super) v_head_size: i64,
    pub(super) past_sequence_length: i64,
    pub(super) q: &'a [f32],
    pub(super) k: &'a [f32],
    pub(super) v: &'a [f32],
    pub(super) attn_mask: &'a [f32],
    pub(super) attn_mask_bool: &'a [bool],
    pub(super) past_key: &'a [f32],
    pub(super) past_value: &'a [f32],
    pub(super) is_causal: i64,
    pub(super) qk_matmul_output_mode: i64,
    pub(super) scale: f32,
    pub(super) softcap: f32,
    pub(super) softmax_precision: i64,
    pub(super) y: &'a [f32],
    pub(super) present_key: &'a [f32],
    pub(super) present_value: &'a [f32],
    pub(super) qk_matmul_output: &'a [f32],
}

/// The opset of the original's `RunTest3D` and `RunTest4D`.
const ATTENTION_RUN_TEST_OPSET: i64 = 23;
/// The absolute tolerance the original's `AddInputs` gives output `Y` of float.
const Y_ABS_ERROR: f64 = 3e-5;

/// The shapes of the inputs and outputs of a case, as the original's `RunTest3D` (`rank4` false) and `RunTest4D` lay
/// them out.
struct Shapes {
    q: Vec<i64>,
    k: Vec<i64>,
    v: Vec<i64>,
    attn_mask: Vec<i64>,
    past_key: Vec<i64>,
    past_value: Vec<i64>,
    y: Vec<i64>,
    present_key: Vec<i64>,
    present_value: Vec<i64>,
    qk_matmul_output: Vec<i64>,
}

fn shapes(c: &AttentionCase<'_>, rank4: bool) -> Shapes {
    let (b, qn, qs, hs) = (c.batch_size, c.q_num_heads, c.q_sequence_length, c.head_size);
    let (kvs, kvn, vhs, ps) =
        (c.kv_sequence_length, c.kv_num_heads, c.v_head_size, c.past_sequence_length);
    let total = ps + kvs;
    let mut attn_mask = vec![qs, total];
    let mask_size = c.attn_mask.len() as i64;
    if qs * total != mask_size && mask_size > 0 {
        if b * qs * total == mask_size {
            attn_mask = vec![b, 1, qs, total];
        } else if b * qn * qs * total == mask_size {
            attn_mask = vec![b, qn, qs, total];
        } else {
            panic!(
                "Invalid attention mask size: {mask_size} expected {qs}*{total} or {b}*{qs}*{total}"
            );
        }
    }
    let (q, k, v, past_value, y) = if rank4 {
        (
            vec![b, qn, qs, hs],
            vec![b, kvn, kvs, hs],
            vec![b, kvn, kvs, vhs],
            vec![b, kvn, ps, vhs],
            vec![b, qn, qs, vhs],
        )
    } else {
        // The original's `RunTest3D` gives the past values the head size of the keys.
        (
            vec![b, qs, qn * hs],
            vec![b, kvs, kvn * hs],
            vec![b, kvs, kvn * vhs],
            vec![b, kvn, ps, hs],
            vec![b, qs, qn * vhs],
        )
    };
    Shapes {
        q,
        k,
        v,
        attn_mask,
        past_key: vec![b, kvn, ps, hs],
        past_value,
        y,
        present_key: vec![b, kvn, total, hs],
        present_value: vec![b, kvn, total, vhs],
        qk_matmul_output: vec![b, qn, qs, total],
    }
}

/// The attributes of the original's `AddInputs`.
fn add_attributes(test: &mut OpTester, c: &AttentionCase<'_>, rank4: bool) {
    if c.is_causal >= 0 {
        test.add_attribute_int("is_causal", c.is_causal);
    }
    if !rank4 {
        test.add_attribute_int("kv_num_heads", c.kv_num_heads);
        test.add_attribute_int("q_num_heads", c.q_num_heads);
    }
    if c.qk_matmul_output_mode >= 0 {
        test.add_attribute_int("qk_matmul_output_mode", c.qk_matmul_output_mode);
    }
    if !c.scale.is_nan() {
        test.add_attribute_float("scale", c.scale);
    }
    if !c.softcap.is_nan() {
        test.add_attribute_float("softcap", c.softcap);
    }
    if c.softmax_precision >= 0 {
        test.add_attribute_int("softmax_precision", c.softmax_precision);
    }
}

/// The original's `AddInputs` for float data, then its run on the CPU.
pub(super) fn run_attention(c: &AttentionCase<'_>, rank4: bool) {
    let s = shapes(c, rank4);
    let mut test = OpTester::with_opset("Attention", ATTENTION_RUN_TEST_OPSET);
    add_attributes(&mut test, c, rank4);
    test.add_input::<f32>(&dims(&s.q), c.q);
    test.add_input::<f32>(&dims(&s.k), c.k);
    test.add_input::<f32>(&dims(&s.v), c.v);
    if !c.attn_mask.is_empty() {
        test.add_input::<f32>(&dims(&s.attn_mask), c.attn_mask);
    } else if !c.attn_mask_bool.is_empty() {
        test.add_input::<bool>(&dims(&s.attn_mask), c.attn_mask_bool);
    } else {
        test.add_optional_input_edge::<bool>();
    }
    if c.past_key.is_empty() {
        test.add_optional_input_edge::<f32>();
    } else {
        test.add_input::<f32>(&dims(&s.past_key), c.past_key);
    }
    if c.past_value.is_empty() {
        test.add_optional_input_edge::<f32>();
    } else {
        test.add_input::<f32>(&dims(&s.past_value), c.past_value);
    }
    test.add_output_with_tolerance::<f32>(&dims(&s.y), c.y, 0.0, Y_ABS_ERROR);
    if !c.present_key.is_empty() {
        test.add_output::<f32>(&dims(&s.present_key), c.present_key);
    } else if !c.qk_matmul_output.is_empty() {
        test.add_optional_output_edge::<f32>();
    }
    if !c.present_value.is_empty() {
        test.add_output::<f32>(&dims(&s.present_value), c.present_value);
    } else if !c.qk_matmul_output.is_empty() {
        test.add_optional_output_edge::<f32>();
    }
    if !c.qk_matmul_output.is_empty() {
        test.add_output::<f32>(&dims(&s.qk_matmul_output), c.qk_matmul_output);
    }
    test.run();
}

/// The original's `RunTest3D` and `RunTest4D` with the arguments of the original's calls, less the element type
/// (float) and the flags of the providers (the CPU alone runs).
macro_rules! run_attention_test {
    ($rank4:expr; $batch_size:expr, $q_num_heads:expr, $q_sequence_length:expr, $head_size:expr,
     $kv_sequence_length:expr, $kv_num_heads:expr, $v_head_size:expr, $past_sequence_length:expr,
     $q:expr, $k:expr, $v:expr, $attn_mask:expr, $attn_mask_bool:expr, $past_key:expr, $past_value:expr,
     $is_causal:expr, $qk_matmul_output_mode:expr, $scale:expr, $softcap:expr, $softmax_precision:expr,
     $y:expr, $present_key:expr, $present_value:expr, $qk_matmul_output:expr) => {
        $crate::llm::tests::run_attention(
            &$crate::llm::tests::AttentionCase {
                batch_size: $batch_size,
                q_num_heads: $q_num_heads,
                q_sequence_length: $q_sequence_length,
                head_size: $head_size,
                kv_sequence_length: $kv_sequence_length,
                kv_num_heads: $kv_num_heads,
                v_head_size: $v_head_size,
                past_sequence_length: $past_sequence_length,
                q: $q,
                k: $k,
                v: $v,
                attn_mask: $attn_mask,
                attn_mask_bool: $attn_mask_bool,
                past_key: $past_key,
                past_value: $past_value,
                is_causal: $is_causal,
                qk_matmul_output_mode: $qk_matmul_output_mode,
                scale: $scale,
                softcap: $softcap,
                softmax_precision: $softmax_precision,
                y: $y,
                present_key: $present_key,
                present_value: $present_value,
                qk_matmul_output: $qk_matmul_output,
            },
            $rank4,
        )
    };
}

/// The original's `RunTest3D`.
macro_rules! run_test3_d {
    ($($arg:expr),+ $(,)?) => {
        run_attention_test!(false; $($arg),+)
    };
}

/// The original's `RunTest4D`.
macro_rules! run_test4_d {
    ($($arg:expr),+ $(,)?) => {
        run_attention_test!(true; $($arg),+)
    };
}

/// The opset of the original's `RunTest` of RotaryEmbedding.
const ROTARY_RUN_TEST_OPSET: i64 = 23;
/// The absolute tolerance the original's `RunTest` of RotaryEmbedding gives the output of float and 16-bit floats.
const ROTARY_OUTPUT_ABS_ERROR: f64 = 0.002;

/// The data of one run of the original's `RunTest` of RotaryEmbedding, float alone.
pub(super) struct RotaryCase<'a> {
    pub(super) input_data: &'a [f32],
    pub(super) position_ids: &'a [i64],
    pub(super) cos_cache: &'a [f32],
    pub(super) sin_cache: &'a [f32],
    pub(super) output_data: &'a [f32],
    pub(super) batch_size: i64,
    pub(super) sequence_length: i64,
    pub(super) head_size: i64,
    pub(super) rotary_embedding_dim: i64,
    pub(super) num_heads: i64,
    pub(super) max_sequence_length: i64,
    pub(super) interleaved: i64,
    pub(super) input_is_4d: bool,
}

/// The original's `RunTest` of RotaryEmbedding for float data on the CPU.
pub(super) fn run_rotary_case(c: &RotaryCase<'_>) {
    let hidden_size = c.num_heads * c.head_size;
    let input_dims = if c.input_is_4d {
        vec![c.batch_size, c.num_heads, c.sequence_length, c.head_size]
    } else {
        vec![c.batch_size, c.sequence_length, hidden_size]
    };
    let half =
        if c.rotary_embedding_dim > 0 { c.rotary_embedding_dim / 2 } else { c.head_size / 2 };
    let cache_dims = if c.position_ids.is_empty() {
        vec![c.batch_size, c.sequence_length, half]
    } else {
        vec![c.max_sequence_length, half]
    };
    assert!(hidden_size != 0 && c.head_size != 0 && c.num_heads != 0 && c.max_sequence_length != 0);
    assert!(c.max_sequence_length >= c.sequence_length);
    let pos_dims = vec![c.batch_size, c.sequence_length];
    let mut test = OpTester::with_opset("RotaryEmbedding", ROTARY_RUN_TEST_OPSET);
    test.add_attribute_int("interleaved", c.interleaved);
    test.add_attribute_int("num_heads", c.num_heads);
    if c.rotary_embedding_dim > 0 {
        test.add_attribute_int("rotary_embedding_dim", c.rotary_embedding_dim);
    }
    test.add_input::<f32>(&dims(&input_dims), c.input_data);
    test.add_input::<f32>(&dims(&cache_dims), c.cos_cache);
    test.add_input::<f32>(&dims(&cache_dims), c.sin_cache);
    if c.position_ids.is_empty() {
        test.add_optional_input_edge::<i64>();
    } else {
        test.add_input::<i64>(&dims(&pos_dims), c.position_ids);
    }
    test.add_output::<f32>(&dims(&input_dims), c.output_data);
    test.set_output_abs_err(ROTARY_OUTPUT_ABS_ERROR);
    test.run();
}

/// The original's `RunTests` of RotaryEmbedding with the arguments of the original's calls, less `use_float16`: its
/// run of float (the run of 16-bit floats stays out with its type).
macro_rules! run_tests {
    ($input_data:expr, $position_ids:expr, $cos_cache:expr, $sin_cache:expr, $output_data:expr,
     $batch_size:expr, $sequence_length:expr, $head_size:expr, $rotary_embedding_dim:expr, $num_heads:expr,
     $max_sequence_length:expr, $interleaved:expr, $input_is_4d:expr) => {
        $crate::llm::tests::run_rotary_case(&$crate::llm::tests::RotaryCase {
            input_data: $input_data,
            position_ids: $position_ids,
            cos_cache: $cos_cache,
            sin_cache: $sin_cache,
            output_data: $output_data,
            batch_size: $batch_size,
            sequence_length: $sequence_length,
            head_size: $head_size,
            rotary_embedding_dim: $rotary_embedding_dim,
            num_heads: $num_heads,
            max_sequence_length: $max_sequence_length,
            interleaved: $interleaved,
            input_is_4d: $input_is_4d,
        })
    };
}

mod attention_1;
mod attention_10;
mod attention_11;
mod attention_12;
mod attention_13;
mod attention_2;
mod attention_3;
mod attention_4;
mod attention_5;
mod attention_6;
mod attention_7;
mod attention_8;
mod attention_9;
mod rotary_embedding_1;
mod rotary_embedding_2;
mod rotary_embedding_3;
