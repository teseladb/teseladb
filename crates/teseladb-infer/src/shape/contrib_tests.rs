// Origin: 380e631f739f8f22895fc47d6d7c469c4bfef434c3072ab5918124182a407440
//! Tests of the inference of the original's own families `bert` and `quantization` (026 T219): the cases of
//! `attention_optional_outputs_shape_inference_test.cc` that fall in the executor's operators, and one test per
//! operator built from its inference function in the original's schema files.

use teseladb_names::ONNX_DOMAIN_CONTRIB as MS;

use super::tests::{OneNode, fixed};
use crate::tensor::{DataType, Dim};

const F32: DataType = DataType::F32;
const I32: DataType = DataType::I32;
const I8: DataType = DataType::I8;
const U8: DataType = DataType::U8;

fn some(dtype: DataType, dims: &[usize]) -> Option<(DataType, Option<Vec<Dim>>)> {
    Some((dtype, fixed(dims)))
}

fn i32_scalar(v: i32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

/// `MultiHeadAttentionPresentValueOmitted` of the original: with `present_value` left out the node resolves.
#[test]
fn multi_head_attention_resolves_with_present_value_left_out() {
    let out = mha_with_past().outputs(&["output", "present_key"]).infer().expect("resolves");
    // With no key or value the output has the query's type and no shape.
    assert_eq!(out[0], Some((F32, None)));
}

/// `MultiHeadAttentionAllPresentOutputs` of the original: both present outputs get an element type.
#[test]
fn multi_head_attention_types_both_present_outputs() {
    let out = mha_with_past()
        .outputs(&["output", "present_key", "present_value"])
        .infer()
        .expect("resolves");
    assert_eq!(out[1].as_ref().map(|t| t.0), Some(F32));
    assert_eq!(out[2].as_ref().map(|t| t.0), Some(F32));
}

/// The node of the two tests above: a query, five inputs left out, the past key and value and its length.
fn mha_with_past() -> OneNode {
    let mut node = OneNode::new(MS, "MultiHeadAttention").input("query", F32, &[2, 1, 4]);
    for _ in 0..5 {
        node = node.missing();
    }
    node.input("past_key", F32, &[2, 2, 3, 2])
        .input("past_value", F32, &[2, 2, 3, 2])
        .input("past_sequence_length", I32, &[1])
        .int("num_heads", 2)
}

#[test]
fn multi_head_attention_shapes_packed_and_four_dimensional_values() {
    let packed = OneNode::new(MS, "MultiHeadAttention")
        .input("qkv", F32, &[2, 3, 2, 3, 4])
        .int("num_heads", 2)
        .infer()
        .expect("infers");
    assert_eq!(packed, vec![some(F32, &[2, 3, 8])]);
    let cross = OneNode::new(MS, "MultiHeadAttention")
        .input("query", F32, &[2, 3, 6])
        .input("key", F32, &[2, 2, 5, 3])
        .input("value", F32, &[2, 2, 5, 3])
        .int("num_heads", 2)
        .infer()
        .expect("infers");
    assert_eq!(cross, vec![some(F32, &[2, 3, 6])]);
    // A present grows the past by the length of the values.
    let mut node = OneNode::new(MS, "MultiHeadAttention")
        .input("query", F32, &[2, 1, 4])
        .input("key", F32, &[2, 1, 4])
        .input("value", F32, &[2, 1, 4]);
    for _ in 0..3 {
        node = node.missing();
    }
    let out = node
        .input("past_key", F32, &[2, 2, 3, 2])
        .input("past_value", F32, &[2, 2, 3, 2])
        .int("num_heads", 2)
        .outputs(&["y", "present_key", "present_value"])
        .infer()
        .expect("infers");
    assert_eq!(out[0], some(F32, &[2, 1, 4]));
    let wrong = OneNode::new(MS, "MultiHeadAttention")
        .input("query", F32, &[2, 4])
        .int("num_heads", 2)
        .infer()
        .expect_err("refused");
    assert_eq!(wrong.message, "Inputs 0 (query) shall be 3 or 5 dimensions");
}

#[test]
fn attention_takes_the_value_size_from_the_bias_or_its_attribute() {
    let build = || {
        OneNode::new(MS, "Attention")
            .input("input", F32, &[2, 3, 4])
            .input("weights", F32, &[4, 12])
            .input("bias", F32, &[12])
            .int("num_heads", 2)
    };
    assert_eq!(build().infer().expect("infers"), vec![some(F32, &[2, 3, 4])]);
    let sized = build().ints("qkv_hidden_sizes", &[4, 4, 6]).infer().expect("infers");
    assert_eq!(sized, vec![some(F32, &[2, 3, 6])]);
    let wrong = build().ints("qkv_hidden_sizes", &[4, 4]).infer().expect_err("refused");
    assert_eq!(wrong.message, "qkv_hidden_sizes should have 3 elements");
    let present = build()
        .missing()
        .input("past", F32, &[2, 2, 2, 1, 2])
        .outputs(&["y", "present"])
        .infer()
        .expect("infers");
    assert_eq!(present[1], some(F32, &[2, 2, 2, 4, 2]));
}

/// A `GroupQueryAttention` of 4 query heads and 2 key and value heads of size 2.
fn gqa(past: bool) -> OneNode {
    let node = OneNode::new(MS, "GroupQueryAttention")
        .input("query", F32, &[1, 3, 8])
        .input("key", F32, &[1, 3, 4])
        .input("value", F32, &[1, 3, 4]);
    let node = if past {
        node.input("past_key", F32, &[1, 2, 5, 2]).input("past_value", F32, &[1, 2, 5, 2])
    } else {
        node.missing().missing()
    };
    node.input("seqlens_k", I32, &[1])
        .weight("total_sequence_length", I32, &[], i32_scalar(8))
        .int("num_heads", 4)
        .int("kv_num_heads", 2)
        .outputs(&["y", "present_key", "present_value"])
}

#[test]
fn group_query_attention_grows_the_present_to_the_total_length() {
    let out = gqa(true).infer().expect("infers");
    assert_eq!(
        out,
        vec![some(F32, &[1, 3, 8]), some(F32, &[1, 2, 8, 2]), some(F32, &[1, 2, 8, 2])]
    );
    let first = gqa(false).infer().expect("infers");
    assert_eq!(first[1], some(F32, &[1, 2, 8, 2]));
    let packed = OneNode::new(MS, "GroupQueryAttention")
        .input("qkv", F32, &[1, 3, 16])
        .missing()
        .missing()
        .missing()
        .missing()
        .input("seqlens_k", I32, &[1])
        .weight("total_sequence_length", I32, &[], i32_scalar(8))
        .int("num_heads", 4)
        .int("kv_num_heads", 2)
        .infer()
        .expect("infers");
    assert_eq!(packed, vec![some(F32, &[1, 3, 8])]);
    let qk = gqa(true)
        .outputs(&["y", "present_key", "present_value", "qk"])
        .infer()
        .expect_err("refused");
    assert_eq!(
        qk.message,
        "Output QK buffer was provided but qk_output attribute was not configured"
    );
    let with_qk = gqa(true)
        .int("qk_output", 1)
        .outputs(&["y", "present_key", "present_value", "qk"])
        .infer()
        .expect("infers");
    assert_eq!(with_qk[3], some(F32, &[1, 4, 3, 8]));
}

#[test]
fn linear_attention_shapes_its_output_and_state() {
    let build = |window: i64| {
        OneNode::new(MS, "LinearAttention")
            .input("query", F32, &[2, 3, 8])
            .input("key", F32, &[2, 3, 8])
            .input("value", F32, &[2, 3, 12])
            .int("q_num_heads", 2)
            .int("kv_num_heads", 2)
            .int("state_window", window)
            .outputs(&["y", "present_state"])
            .infer()
    };
    assert_eq!(build(0).expect("infers"), vec![some(F32, &[2, 3, 12]), some(F32, &[2, 2, 4, 6])]);
    assert_eq!(build(3).expect("infers")[1], some(F32, &[3, 2, 2, 4, 6]));
    let e = build(9).expect_err("refused");
    assert_eq!(e.message, "LinearAttention: state_window must be in [0, 8], got 9");
}

/// An `EmbedLayerNormalization` or its quantized form of hidden size 8, with segments.
fn embed(op: &'static str, table: DataType, position_hidden: usize) -> OneNode {
    OneNode::new(MS, op)
        .input("input_ids", I32, &[2, 5])
        .input("segment_ids", I32, &[2, 5])
        .input("word_embedding", table, &[100, 8])
        .input("position_embedding", table, &[50, position_hidden])
        .input("segment_embedding", table, &[2, 8])
        .input("gamma", table, &[8])
        .input("beta", table, &[8])
        .outputs(&["y", "mask_index"])
}

#[test]
fn embed_layer_normalization_adds_the_hidden_size_and_checks_the_tables() {
    let out = embed("EmbedLayerNormalization", F32, 8).infer().expect("infers");
    assert_eq!(out, vec![some(F32, &[2, 5, 8]), some(I32, &[2])]);
    let e = embed("EmbedLayerNormalization", F32, 6).infer().expect_err("refused");
    assert_eq!(
        e.message,
        "position_embedding should have 2 dimensions, dimension size known, and same hidden size as \
         word_embedding."
    );
}

/// The node of [`embed`] with gamma and beta of the given shapes.
fn embed_with_norms(gamma: &[usize], beta: &[usize]) -> OneNode {
    OneNode::new(MS, "EmbedLayerNormalization")
        .input("input_ids", I32, &[2, 5])
        .input("segment_ids", I32, &[2, 5])
        .input("word_embedding", F32, &[100, 8])
        .input("position_embedding", F32, &[50, 8])
        .input("segment_embedding", F32, &[2, 8])
        .input("gamma", F32, gamma)
        .input("beta", F32, beta)
        .outputs(&["y", "mask_index"])
}

/// The original read the rank of gamma in place of beta's, so a beta of rank 2 or a scalar passed; and its message
/// for gamma said 2 dimensions.
#[test]
fn embed_layer_normalization_checks_the_rank_of_beta() {
    for beta in [&[8, 3][..], &[][..]] {
        let e = embed_with_norms(&[8], beta).infer().expect_err("refused");
        assert_eq!(
            e.message,
            "beta should have 1 dimension, dimension size known, and same hidden size as word_embedding.",
            "{beta:?}"
        );
    }
    let e = embed_with_norms(&[8, 8], &[8]).infer().expect_err("refused");
    assert_eq!(
        e.message,
        "gamma should have 1 dimension, dimension size known, and same hidden size as word_embedding."
    );
}

/// The original's `ResolveGroupQueryAttention`: a packed query of `query` (no key and value), or with
/// `unshaped_value` a key of `[1, 1, 8]` and a value of no shape; `seqlens_k` and `total_sequence_length` of one.
fn packed_gqa(num_heads: i64, kv_num_heads: i64, query: Vec<Dim>, unshaped_value: bool) -> OneNode {
    let node = OneNode::new(MS, "GroupQueryAttention").input_dims("query", F32, Some(query));
    let node = if unshaped_value {
        node.input("key", F32, &[1, 1, 8]).input_dims("value", F32, None)
    } else {
        node.missing().missing()
    };
    node.missing()
        .missing()
        .input("seqlens_k", I32, &[1])
        .weight("total_sequence_length", I32, &[1], i32_scalar(1))
        .int("num_heads", num_heads)
        .int("kv_num_heads", kv_num_heads)
}

fn gqa_failure(num_heads: i64, kv_num_heads: i64, hidden: usize) -> String {
    let query = vec![Dim::Value(1), Dim::Value(1), Dim::Value(hidden)];
    packed_gqa(num_heads, kv_num_heads, query, false)
        .outputs(&["output"])
        .infer()
        .expect_err("refused")
        .message
}

// GroupQueryAttentionShapeInferenceTest.RejectsNonPositiveHeadCounts, RejectsGroupedHeadCountOverflow and
// RejectsNonDivisiblePackedHiddenSize.
#[test]
fn group_query_attention_packed_rejects_invalid_head_counts() {
    for (heads, kv_heads) in [(0, 1), (-1, 1), (1, 0), (1, -1)] {
        assert_eq!(gqa_failure(heads, kv_heads, 3), "num_heads and kv_num_heads must be positive.");
    }
    assert_eq!(gqa_failure(i64::MAX, 1, 3), "num_heads + 2 * kv_num_heads must not overflow.");
    assert_eq!(
        gqa_failure(2, 1, 5),
        "Packed query hidden size must be divisible by the grouped head count."
    );
}

// GroupQueryAttentionShapeInferenceTest.LeavesDerivedSymbolicHiddenSizeUnknown
#[test]
fn group_query_attention_packed_leaves_symbolic_hidden_size_unknown() {
    let query = vec![Dim::Value(1), Dim::Value(2), Dim::Param("packed_hidden_size".into())];
    let out = packed_gqa(2, 1, query, false).outputs(&["output"]).infer().expect("resolves");
    assert_eq!(out[0], Some((F32, Some(vec![Dim::Value(1), Dim::Value(2), Dim::Unknown]))));
}

// GroupQueryAttentionShapeInferenceTest.UnshapedValueInputIsNotPacked
#[test]
fn group_query_attention_unshaped_value_input_is_not_packed() {
    let query = vec![Dim::Value(1), Dim::Value(1), Dim::Value(32)];
    let out = packed_gqa(4, 1, query, true)
        .outputs(&["output", "present_key", "present_value"])
        .infer()
        .expect("resolves");
    assert_eq!(out[0], some(F32, &[1, 1, 32]));
    for present in &out[1..] {
        let dims = present.as_ref().and_then(|(_, d)| d.clone()).expect("a shape");
        assert_eq!((dims.len(), &dims[3]), (4, &Dim::Value(8)));
    }
}

#[test]
fn skip_layer_normalization_types_its_statistics_as_float() {
    for op in ["SkipLayerNormalization", "SkipSimplifiedLayerNormalization"] {
        let out = OneNode::new(MS, op)
            .input("input", F32, &[2, 3, 4])
            .input("skip", F32, &[2, 3, 4])
            .input("gamma", F32, &[4])
            .outputs(&["y", "mean", "inv_std_var", "sum"])
            .infer()
            .expect("infers");
        assert_eq!(
            out,
            vec![
                some(F32, &[2, 3, 4]),
                some(F32, &[2, 3, 1]),
                some(F32, &[2, 3, 1]),
                some(F32, &[2, 3, 4])
            ],
            "{op}"
        );
    }
}

#[test]
fn fast_gelu_and_rotary_embeddings_keep_their_first_input() {
    let gelu = OneNode::new(MS, "FastGelu").input("x", F32, &[2, 7]).infer().expect("infers");
    assert_eq!(gelu, vec![some(F32, &[2, 7])]);
    let rotary = OneNode::new(MS, "RotaryEmbedding")
        .input("input", F32, &[1, 3, 8])
        .input("position_ids", DataType::I64, &[1, 3])
        .input("cos_cache", F32, &[16, 2])
        .input("sin_cache", F32, &[16, 2])
        .infer()
        .expect("infers");
    assert_eq!(rotary, vec![some(F32, &[1, 3, 8])]);
}

#[test]
fn quantize_and_dequantize_linear_set_their_types() {
    let to_u8 = OneNode::new(MS, "QuantizeLinear")
        .input("x", F32, &[2, 3])
        .input("y_scale", F32, &[])
        .infer()
        .expect("infers");
    assert_eq!(to_u8, vec![some(U8, &[2, 3])]);
    let to_i8 = OneNode::new(MS, "QuantizeLinear")
        .input("x", F32, &[2, 3])
        .input("y_scale", F32, &[])
        .input("y_zero_point", I8, &[])
        .infer()
        .expect("infers");
    assert_eq!(to_i8, vec![some(I8, &[2, 3])]);
    let back = OneNode::new(MS, "DequantizeLinear")
        .input("x", I8, &[2, 3])
        .input("x_scale", F32, &[])
        .infer()
        .expect("infers");
    assert_eq!(back, vec![some(F32, &[2, 3])]);
}

#[test]
fn quantized_products_multiply_as_matmul_and_gemm() {
    let dynamic = OneNode::new(MS, "DynamicQuantizeMatMul")
        .input("a", F32, &[5, 2, 3])
        .input("b", I8, &[3, 4])
        .input("b_scale", F32, &[])
        .infer()
        .expect("infers");
    assert_eq!(dynamic, vec![some(F32, &[5, 2, 4])]);
    let to_float = OneNode::new(MS, "MatMulIntegerToFloat")
        .input("a", U8, &[2, 3])
        .input("b", I8, &[3, 4])
        .input("a_scale", F32, &[])
        .input("b_scale", F32, &[])
        .infer()
        .expect("infers");
    assert_eq!(to_float, vec![some(F32, &[2, 4])]);
    let gemm = |zero_point: bool| {
        let node = OneNode::new(MS, "QGemm")
            .input("a", U8, &[2, 3])
            .input("a_scale", F32, &[])
            .input("a_zero_point", U8, &[])
            .input("b", I8, &[4, 3])
            .input("b_scale", F32, &[])
            .input("b_zero_point", I8, &[])
            .int("transB", 1);
        let node = if zero_point {
            node.missing().input("y_scale", F32, &[]).input("y_zero_point", U8, &[])
        } else {
            node
        };
        node.infer().expect("infers")
    };
    assert_eq!(gemm(false), vec![some(F32, &[2, 4])]);
    assert_eq!(gemm(true), vec![some(U8, &[2, 4])]);
}

#[test]
fn quantized_attention_and_embedding_share_the_float_functions() {
    let qattention = OneNode::new(MS, "QAttention")
        .input("input", U8, &[2, 3, 4])
        .input("weight", U8, &[4, 12])
        .input("bias", F32, &[12])
        .input("input_scale", F32, &[])
        .input("weight_scale", F32, &[])
        .int("num_heads", 2)
        .infer()
        .expect("infers");
    assert_eq!(qattention, vec![some(F32, &[2, 3, 4])]);
    let mut embed = OneNode::new(MS, "QEmbedLayerNormalization")
        .input("input_ids", I32, &[2, 5])
        .input("segment_ids", I32, &[2, 5])
        .input("word_embedding", U8, &[100, 8])
        .input("position_embedding", U8, &[50, 8])
        .input("segment_embedding", U8, &[2, 8])
        .input("gamma", U8, &[8])
        .input("beta", U8, &[8])
        .missing();
    for scale in ["word_scale", "position_scale", "segment_scale", "gamma_scale", "beta_scale"] {
        embed = embed.input(scale, F32, &[]);
    }
    for zero_point in ["word_zp", "position_zp", "segment_zp", "gamma_zp", "beta_zp"] {
        embed = embed.input(zero_point, U8, &[]);
    }
    let out = embed.outputs(&["layernorm_out", "mask_index_out"]).infer().expect("infers");
    // The function types the first output from the word embedding, of 8 bits here; the runtime then sets it from
    // its constraint `T`, which allows only float.
    assert_eq!(out, vec![some(F32, &[2, 5, 8]), some(I32, &[2])]);
}

/// Output types the pinned runtime gives one-node models where the type constraint of an output fixes its type
/// (`testdata/runtime_type_cases.txt`, written by the compat repository's `embed/reference/onnx/runtime_type_cases.py`).
#[test]
fn output_types_match_the_runtime_where_the_constraint_fixes_them() {
    super::tests::assert_cases(include_str!("testdata/runtime_type_cases.txt"), 1);
}

/// A binary quantized operator of 8 bits over `a` and `b`, with scalar scales and zero points.
fn qlinear_binary(op: &'static str, a: &[usize], b: &[usize], c_scale: &[usize]) -> OneNode {
    OneNode::new(MS, op)
        .input("a", U8, a)
        .input("a_scale", F32, &[])
        .input("a_zero_point", U8, &[])
        .input("b", U8, b)
        .input("b_scale", F32, &[])
        .input("b_zero_point", U8, &[])
        .input("c_scale", F32, c_scale)
        .input("c_zero_point", U8, &[])
}

#[test]
fn quantized_add_and_mul_broadcast_and_check_their_scales() {
    for op in ["QLinearAdd", "QLinearMul"] {
        let out = qlinear_binary(op, &[2, 1, 4], &[3, 1], &[]).infer().expect("infers");
        assert_eq!(out, vec![some(U8, &[2, 3, 4])], "{op}");
        let e = qlinear_binary(op, &[2, 1, 4], &[3, 1], &[2]).infer().expect_err("refused");
        assert_eq!(e.message, "Scale and Zero-point must be a scalar", "{op}");
    }
}

#[test]
fn quantized_concat_adds_the_axis_and_merges_the_rest() {
    let build = |axis: i64| {
        OneNode::new(MS, "QLinearConcat")
            .input("y_scale", F32, &[])
            .input("y_zero_point", U8, &[])
            .input("a", U8, &[2, 3])
            .input("a_scale", F32, &[])
            .input("a_zero_point", U8, &[])
            .input("b", U8, &[2, 5])
            .input("b_scale", F32, &[])
            .input("b_zero_point", U8, &[])
            .int("axis", axis)
            .infer()
    };
    // The function copies the element type of its first input, the output's scale; the runtime then sets the type
    // of `Y` from the zero point bound to its parameter `T8`.
    assert_eq!(build(-1).expect("infers"), vec![some(U8, &[2, 8])]);
    assert_eq!(build(2).expect_err("refused").message, "axis must be in [-rank, rank)");
    let e = build(0).expect_err("refused");
    assert_eq!(
        e.message,
        "Can't merge shape info. Both inferred and declared dimension have values but they differ. \
         Inferred=5 Declared=3 Dimension=1"
    );
}

#[test]
fn quantized_unary_softmax_and_where_keep_or_broadcast_their_shapes() {
    let unary = |op: &'static str| {
        OneNode::new(MS, op)
            .input("x", I8, &[2, 3])
            .input("x_scale", F32, &[])
            .input("x_zero_point", I8, &[])
            .input("y_scale", F32, &[])
            .input("y_zero_point", I8, &[])
    };
    for op in ["QLinearLeakyRelu", "QLinearSigmoid", "QLinearSoftmax"] {
        assert_eq!(unary(op).infer().expect("infers"), vec![some(I8, &[2, 3])], "{op}");
    }
    let e = unary("QLinearSoftmax").int("axis", 2).infer().expect_err("refused");
    assert_eq!(e.message, "'axis' must be in [-2 , 1]. Its actual value is: 2");
    let out = OneNode::new(MS, "QLinearWhere")
        .input("condition", DataType::Bool, &[2, 1])
        .input("x", U8, &[1, 3])
        .input("x_scale", F32, &[])
        .input("x_zero_point", U8, &[])
        .input("Y", U8, &[3])
        .input("y_scale", F32, &[])
        .input("y_zero_point", U8, &[])
        .input("z_scale", F32, &[])
        .input("z_zero_point", U8, &[])
        .infer()
        .expect("infers");
    assert_eq!(out, vec![some(U8, &[2, 3])]);
}

#[test]
fn dynamic_quantize_lstm_shapes_as_the_format_lstm() {
    let mut node = OneNode::new(MS, "DynamicQuantizeLSTM")
        .input("X", F32, &[5, 2, 3])
        .input("W", I8, &[1, 3, 8])
        .input("R", I8, &[1, 2, 8]);
    for _ in 0..5 {
        node = node.missing();
    }
    let out = node
        .input("W_scale", F32, &[1])
        .input("W_zero_point", I8, &[1])
        .input("R_scale", F32, &[1])
        .input("R_zero_point", I8, &[1])
        .int("hidden_size", 2)
        .outputs(&["Y", "Y_h", "Y_c"])
        .infer()
        .expect("infers");
    assert_eq!(out, vec![some(F32, &[5, 1, 2, 2]), some(F32, &[1, 2, 2]), some(F32, &[1, 2, 2])]);
}
