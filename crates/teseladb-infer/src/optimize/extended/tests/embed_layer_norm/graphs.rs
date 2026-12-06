// Origin: f6d7f028bd436fbf85bc538c14d0352f48a7550659099647b0f93b473d00b905
//! The graphs of the original's embedding layer normalization cases (026 T289, FR-126, FR-128). Every one names the
//! original's own domain: each is built here node for node from the pinned graph file
//! (`test/testdata/transform/fusion`), with its weights, as `embed_layer_norm_gen.py` wrote formats 3 and 5 to 9 and
//! the multiple one (formats 1, 2 and 4 have no generator script in the pinned source). Each builder gives the graph
//! with its nodes sorted and the standard opset of the file.

use super::*;

/// `fusion/embed_layer_norm_format1` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format1() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format1");
    b.input("X", sym(DataType::I32, &["2", "3"]));
    b.input("Y", sym(DataType::I32, &["2", "3"]));
    b.input("mask", sym(DataType::I32, &["2", "3"]));
    b.f32_weight("weight", &[1, 1], &[2.0]);
    b.weight("gather_init", DataType::I32, &[2, 3], i32s(&[0, 1, 2, 0, 1, 2]));
    b.f32_weight("scale", &[1], &[3.0]);
    b.f32_weight("bias", &[1], &[3.0]);
    b.f32_weight(
        "Attention_qkv_weight",
        &[3, 9],
        &[
            0.34570968,
            0.37113792,
            0.637966,
            0.9175354,
            0.36233896,
            0.6054301,
            0.0689585,
            0.78416234,
            0.37042132,
            0.888569,
            0.6082789,
            0.8144102,
            0.08188271,
            0.40723184,
            0.11109564,
            0.6998785,
            0.02705358,
            0.5709818,
            0.65394884,
            0.6450587,
            0.39729825,
            0.4330595,
            0.96386665,
            0.21145695,
            0.048748504,
            0.9809426,
            0.71663994,
        ],
    );
    b.f32_weight(
        "Attention_qkv_bias",
        &[9],
        &[
            0.08540438, 0.39083654, 0.70013165, 0.7600767, 0.91425955, 0.6199059, 0.39798364,
            0.20416373, 0.5285964,
        ],
    );
    b.node_in("", 10, "", "Gather", &["weight", "X"], &["gather1_output"]);
    b.node_in("", 10, "", "Gather", &["weight", "gather_init"], &["gather2_output"]);
    b.node_in("", 10, "", "Add", &["gather1_output", "gather2_output"], &["add1_output"]);
    b.node_in("", 10, "", "Gather", &["weight", "Y"], &["gather3_output"]);
    b.node_in("", 10, "", "Add", &["add1_output", "gather3_output"], &["add2_output"]);
    b.node_in(
        "",
        10,
        "LayerNormalization",
        "LayerNormalization",
        &["add2_output", "scale", "bias"],
        &["ln_output"],
    );
    let n = b.node_in("", 10, "", "ReduceSum", &["mask"], &["reduce_sum_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "Attention",
        "Attention",
        &["ln_output", "Attention_qkv_weight", "Attention_qkv_bias", "reduce_sum_output"],
        &["output"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(12));
    b.output("output");
    (sorted(b), 10)
}
/// `fusion/embed_layer_norm_format2` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format2() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format2");
    b.input("X", sym(DataType::I32, &["2", "3"]));
    b.input("Y", sym(DataType::I32, &["2", "3"]));
    b.input("mask", sym(DataType::I32, &["2", "3"]));
    b.f32_weight("weight", &[1, 1], &[2.0]);
    b.weight("gather_init", DataType::I32, &[], i32s(&[1]));
    b.f32_weight("scale", &[1], &[3.0]);
    b.f32_weight("bias", &[1], &[3.0]);
    b.f32_weight(
        "Attention_qkv_weight",
        &[3, 9],
        &[
            0.62778705,
            0.04705085,
            0.9415644,
            0.086695485,
            0.713647,
            0.7907275,
            0.6531199,
            0.64499474,
            0.42387974,
            0.8951171,
            0.8521933,
            0.23286174,
            0.36521766,
            0.357793,
            0.38220307,
            0.8146378,
            0.63235253,
            0.1851138,
            0.9153752,
            0.77429676,
            0.9192297,
            0.9570406,
            0.9721583,
            0.8106909,
            0.31241345,
            0.05607328,
            0.7613874,
        ],
    );
    b.f32_weight(
        "Attention_qkv_bias",
        &[9],
        &[
            0.5979395, 0.88254726, 0.7220134, 0.2407351, 0.24931681, 0.36139336, 0.09325044,
            0.9782354, 0.98975813,
        ],
    );
    b.node_in("", 10, "", "Gather", &["weight", "X"], &["gather1_output"]);
    b.node_in("", 10, "", "Shape", &["X"], &["shape_output"]);
    b.node_in("", 10, "", "Shape", &["X"], &["shape2_output"]);
    b.node_in("", 10, "", "Gather", &["shape2_output", "gather_init"], &["gather4_output"]);
    let n = b.node_in("", 10, "", "Unsqueeze", &["gather4_output"], &["unsqueeze_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 10, "", "ConstantOfShape", &["unsqueeze_output"], &["constantofshape_output"]);
    b.node_in("", 10, "", "NonZero", &["constantofshape_output"], &["nonzero_output"]);
    b.node_in("", 10, "", "Transpose", &["nonzero_output"], &["transpose_output"]);
    let n = b.node_in("", 10, "", "Squeeze", &["transpose_output"], &["squeeze_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    let n = b.node_in("", 10, "", "Cast", &["squeeze_output"], &["cast_output"]);
    b.attribute(n, "to", AttrValue::Int(7));
    let n = b.node_in("", 10, "", "Unsqueeze", &["cast_output"], &["unsqueeze2_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 10, "", "Expand", &["unsqueeze2_output", "shape_output"], &["expand_output"]);
    b.node_in("", 10, "", "Gather", &["weight", "expand_output"], &["gather2_output"]);
    b.node_in("", 10, "", "Add", &["gather1_output", "gather2_output"], &["add1_output"]);
    b.node_in("", 10, "", "Gather", &["weight", "Y"], &["gather3_output"]);
    b.node_in("", 10, "", "Add", &["add1_output", "gather3_output"], &["add2_output"]);
    b.node_in(
        "",
        10,
        "LayerNormalization",
        "LayerNormalization",
        &["add2_output", "scale", "bias"],
        &["ln_output"],
    );
    let n = b.node_in("", 10, "", "ReduceSum", &["mask"], &["reduce_sum_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "Attention",
        "Attention",
        &["ln_output", "Attention_qkv_weight", "Attention_qkv_bias", "reduce_sum_output"],
        &["output"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(12));
    b.output("output");
    (sorted(b), 10)
}
/// `fusion/embed_layer_norm_format3` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format3() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format3");
    b.input("input_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 11, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 11, "gather0", "Gather", &["shape1_out", "indices_0"], &["gather0_out"]);
    let n = b.node_in("", 11, "unsqueeze0", "Unsqueeze", &["gather0_out"], &["unsqueeze0_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "shape2", "Shape", &["input_ids"], &["shape2_out"]);
    b.node_in("", 11, "gather1", "Gather", &["shape2_out", "indices_1"], &["gather1_out"]);
    let n = b.node_in("", 11, "unsqueeze1", "Unsqueeze", &["gather1_out"], &["unsqueeze1_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "concat",
        "Concat",
        &["unsqueeze0_out", "unsqueeze1_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 11, "cast", "Cast", &["gather1_out"], &["cast_out"]);
    b.attribute(n, "to", AttrValue::Int(7));
    b.node_in("", 11, "range", "Range", &["start_0", "cast_out", "delta_1"], &["range_out"]);
    let n = b.node_in("", 11, "unsqueeze2", "Unsqueeze", &["range_out"], &["unsqueeze2_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "expand", "Expand", &["unsqueeze2_out", "concat_out"], &["expand_out"]);
    b.node_in("", 11, "pos_gather", "Gather", &["pos_embed", "expand_out"], &["pos_gather_out"]);
    b.node_in("", 11, "word_gather", "Gather", &["word_embed", "input_ids"], &["word_gather_out"]);
    b.node_in(
        "",
        11,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    b.node_in("", 11, "seg_gather", "Gather", &["seg_embed", "segment_ids"], &["seg_gather_out"]);
    b.node_in("", 11, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        11,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in("", 11, "mask_index", "ReduceSum", &["mask_cast_out"], &["mask_index_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 11, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 11, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_format3_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format3_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format3_opset13");
    b.input("input_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 13, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 13, "gather0", "Gather", &["shape1_out", "indices_0"], &["gather0_out"]);
    b.node_in("", 13, "unsqueeze0", "Unsqueeze", &["gather0_out", "axes_0"], &["unsqueeze0_out"]);
    b.node_in("", 13, "shape2", "Shape", &["input_ids"], &["shape2_out"]);
    b.node_in("", 13, "gather1", "Gather", &["shape2_out", "indices_1"], &["gather1_out"]);
    b.node_in("", 13, "unsqueeze1", "Unsqueeze", &["gather1_out", "axes_0"], &["unsqueeze1_out"]);
    let n = b.node_in(
        "",
        13,
        "concat",
        "Concat",
        &["unsqueeze0_out", "unsqueeze1_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in("", 13, "cast", "Cast", &["gather1_out"], &["cast_out"]);
    b.attribute(n, "to", AttrValue::Int(7));
    b.node_in("", 13, "range", "Range", &["start_0", "cast_out", "delta_1"], &["range_out"]);
    b.node_in("", 13, "unsqueeze2", "Unsqueeze", &["range_out", "axes_0"], &["unsqueeze2_out"]);
    b.node_in("", 13, "expand", "Expand", &["unsqueeze2_out", "concat_out"], &["expand_out"]);
    b.node_in("", 13, "pos_gather", "Gather", &["pos_embed", "expand_out"], &["pos_gather_out"]);
    b.node_in("", 13, "word_gather", "Gather", &["word_embed", "input_ids"], &["word_gather_out"]);
    b.node_in(
        "",
        13,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    b.node_in("", 13, "seg_gather", "Gather", &["seg_embed", "segment_ids"], &["seg_gather_out"]);
    b.node_in("", 13, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        13,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index",
        "ReduceSum",
        &["mask_cast_out", "axes_1"],
        &["mask_index_out"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 13, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 13, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 13)
}
/// `fusion/embed_layer_norm_format3_no_cast` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format3_no_cast() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format3_no_cast");
    b.input("input_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 11, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 11, "gather0", "Gather", &["shape1_out", "indices_0"], &["gather0_out"]);
    let n = b.node_in("", 11, "unsqueeze0", "Unsqueeze", &["gather0_out"], &["unsqueeze0_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "shape2", "Shape", &["input_ids"], &["shape2_out"]);
    b.node_in("", 11, "gather1", "Gather", &["shape2_out", "indices_1"], &["gather1_out"]);
    let n = b.node_in("", 11, "unsqueeze1", "Unsqueeze", &["gather1_out"], &["unsqueeze1_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "concat",
        "Concat",
        &["unsqueeze0_out", "unsqueeze1_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "range", "Range", &["start_0", "gather1_out", "delta_1"], &["range_out"]);
    let n = b.node_in("", 11, "unsqueeze2", "Unsqueeze", &["range_out"], &["unsqueeze2_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "expand", "Expand", &["unsqueeze2_out", "concat_out"], &["expand_out"]);
    b.node_in("", 11, "pos_gather", "Gather", &["pos_embed", "expand_out"], &["pos_gather_out"]);
    b.node_in("", 11, "word_gather", "Gather", &["word_embed", "input_ids"], &["word_gather_out"]);
    b.node_in(
        "",
        11,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    b.node_in("", 11, "seg_gather", "Gather", &["seg_embed", "segment_ids"], &["seg_gather_out"]);
    b.node_in("", 11, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        11,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in("", 11, "mask_index", "ReduceSum", &["mask_cast_out"], &["mask_index_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 11, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 11, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_format3_no_cast_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format3_no_cast_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format3_no_cast_opset13");
    b.input("input_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 13, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 13, "gather0", "Gather", &["shape1_out", "indices_0"], &["gather0_out"]);
    b.node_in("", 13, "unsqueeze0", "Unsqueeze", &["gather0_out", "axes_0"], &["unsqueeze0_out"]);
    b.node_in("", 13, "shape2", "Shape", &["input_ids"], &["shape2_out"]);
    b.node_in("", 13, "gather1", "Gather", &["shape2_out", "indices_1"], &["gather1_out"]);
    b.node_in("", 13, "unsqueeze1", "Unsqueeze", &["gather1_out", "axes_0"], &["unsqueeze1_out"]);
    let n = b.node_in(
        "",
        13,
        "concat",
        "Concat",
        &["unsqueeze0_out", "unsqueeze1_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "range", "Range", &["start_0", "gather1_out", "delta_1"], &["range_out"]);
    b.node_in("", 13, "unsqueeze2", "Unsqueeze", &["range_out", "axes_0"], &["unsqueeze2_out"]);
    b.node_in("", 13, "expand", "Expand", &["unsqueeze2_out", "concat_out"], &["expand_out"]);
    b.node_in("", 13, "pos_gather", "Gather", &["pos_embed", "expand_out"], &["pos_gather_out"]);
    b.node_in("", 13, "word_gather", "Gather", &["word_embed", "input_ids"], &["word_gather_out"]);
    b.node_in(
        "",
        13,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    b.node_in("", 13, "seg_gather", "Gather", &["seg_embed", "segment_ids"], &["seg_gather_out"]);
    b.node_in("", 13, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        13,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index",
        "ReduceSum",
        &["mask_cast_out", "axes_1"],
        &["mask_index_out"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 13, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 13, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 13)
}
/// `fusion/embed_layer_norm_format4` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format4() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format4");
    b.input("X", sym(DataType::I32, &["2", "3"]));
    b.input("Y", sym(DataType::I32, &["2", "3"]));
    b.input("mask", sym(DataType::I32, &["2", "3"]));
    b.f32_weight("weight", &[1, 1], &[2.0]);
    b.weight("gather_init", DataType::I32, &[], i32s(&[1]));
    b.weight("gather_init2", DataType::I32, &[], i32s(&[0]));
    b.f32_weight("scale", &[1], &[3.0]);
    b.f32_weight("bias", &[1], &[3.0]);
    b.f32_weight(
        "Attention_qkv_weight",
        &[3, 9],
        &[
            0.9089615,
            0.38156602,
            0.61484426,
            0.71746826,
            0.85236114,
            0.98181915,
            0.48698318,
            0.46298355,
            0.20378472,
            0.5002439,
            0.80682266,
            0.881764,
            0.5448209,
            0.1187522,
            0.82526463,
            0.24977851,
            0.99061257,
            0.70621127,
            0.113910064,
            0.007343116,
            0.8064605,
            0.11894218,
            0.28305784,
            0.77294385,
            0.4370082,
            0.41467977,
            0.6869428,
        ],
    );
    b.f32_weight(
        "Attention_qkv_bias",
        &[9],
        &[
            0.74884117, 0.08549238, 0.1790777, 0.7459439, 0.84962726, 0.22630242, 0.5479604,
            0.18118247, 0.4587353,
        ],
    );
    b.node_in("", 10, "", "Gather", &["weight", "X"], &["gather1_output"]);
    b.node_in("", 10, "", "Shape", &["X"], &["shape_output"]);
    b.node_in("", 10, "", "Shape", &["X"], &["shape2_output"]);
    b.node_in("", 10, "", "Gather", &["shape2_output", "gather_init"], &["gather4_output"]);
    let n = b.node_in("", 10, "", "Unsqueeze", &["gather4_output"], &["unsqueeze_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 10, "", "ConstantOfShape", &["unsqueeze_output"], &["constantofshape_output"]);
    b.node_in("", 10, "", "NonZero", &["constantofshape_output"], &["nonzero_output"]);
    b.node_in("", 10, "", "Transpose", &["nonzero_output"], &["transpose_output"]);
    let n = b.node_in("", 10, "", "Squeeze", &["transpose_output"], &["squeeze_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    let n = b.node_in("", 10, "", "Cast", &["squeeze_output"], &["cast_output"]);
    b.attribute(n, "to", AttrValue::Int(7));
    let n = b.node_in("", 10, "", "Unsqueeze", &["cast_output"], &["unsqueeze2_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 10, "", "Gather", &["shape_output", "gather_init2"], &["gather5_output"]);
    let n = b.node_in("", 10, "", "Unsqueeze", &["gather5_output"], &["unsqueeze3_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 10, "", "Unsqueeze", &["gather4_output"], &["unsqueeze4_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        10,
        "",
        "Concat",
        &["unsqueeze3_output", "unsqueeze4_output"],
        &["concat_output"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 10, "", "Expand", &["unsqueeze2_output", "concat_output"], &["expand_output"]);
    b.node_in("", 10, "", "Gather", &["weight", "expand_output"], &["gather2_output"]);
    b.node_in("", 10, "", "Add", &["gather1_output", "gather2_output"], &["add1_output"]);
    b.node_in("", 10, "", "Gather", &["weight", "Y"], &["gather3_output"]);
    b.node_in("", 10, "", "Add", &["add1_output", "gather3_output"], &["add2_output"]);
    b.node_in(
        "",
        10,
        "LayerNormalization",
        "LayerNormalization",
        &["add2_output", "scale", "bias"],
        &["ln_output"],
    );
    let n = b.node_in("", 10, "", "ReduceSum", &["mask"], &["reduce_sum_output"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "Attention",
        "Attention",
        &["ln_output", "Attention_qkv_weight", "Attention_qkv_bias", "reduce_sum_output"],
        &["output"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(12));
    b.output("output");
    (sorted(b), 10)
}
/// `fusion/embed_layer_norm_format5` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format5() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format5");
    b.input("input_ids", sym(DataType::I64, &["2", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["2", "3"]));
    b.input("input_mask", sym(DataType::I64, &["2", "3"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_gather_out",
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 1.0, 2.0, 3.0, 4.0, 5.0,
            6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0,
        ],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        11,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in(
        "",
        11,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    let n = b.node_in(
        "",
        11,
        "seg_gather",
        "Gather",
        &["seg_embed", "segment_ids"],
        &["seg_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        11,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in("", 11, "mask_index", "ReduceSum", &["mask_cast_out"], &["mask_index_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 11, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 11, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_format5_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format5_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format5_opset13");
    b.input("input_ids", sym(DataType::I64, &["2", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["2", "3"]));
    b.input("input_mask", sym(DataType::I64, &["2", "3"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_gather_out",
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0, 1.0, 2.0, 3.0, 4.0, 5.0,
            6.0, 7.0, 8.0, 9.0, 8.0, 7.0, 6.0,
        ],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        13,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in(
        "",
        13,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    let n = b.node_in(
        "",
        13,
        "seg_gather",
        "Gather",
        &["seg_embed", "segment_ids"],
        &["seg_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        13,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index",
        "ReduceSum",
        &["mask_cast_out", "axes_1"],
        &["mask_index_out"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 13, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 13, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 13)
}
/// `fusion/embed_layer_norm_format6` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format6() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format6");
    b.input("input_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("reshape_init", DataType::I64, &[1], i64s(&[-1]));
    b.weight("equal_init", DataType::I64, &[2], i64s(&[-1, -1]));
    b.weight("where_init", DataType::I64, &[2], i64s(&[1, 1]));
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 11, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 11, "gather0", "Gather", &["shape1_out", "indices_0"], &["gather0_out"]);
    let n = b.node_in("", 11, "unsqueeze0", "Unsqueeze", &["gather0_out"], &["unsqueeze0_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "shape2", "Shape", &["input_ids"], &["shape2_out"]);
    b.node_in("", 11, "gather1", "Gather", &["shape2_out", "indices_1"], &["gather1_out"]);
    let n = b.node_in("", 11, "unsqueeze1", "Unsqueeze", &["gather1_out"], &["unsqueeze1_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "concat",
        "Concat",
        &["unsqueeze0_out", "unsqueeze1_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "reshape", "Reshape", &["concat_out", "reshape_init"], &["reshape_out"]);
    b.node_in("", 11, "equal", "Equal", &["reshape_out", "equal_init"], &["equal_out"]);
    b.node_in(
        "",
        11,
        "where",
        "Where",
        &["equal_out", "where_init", "reshape_out"],
        &["where_out"],
    );
    b.node_in("", 11, "range", "Range", &["start_0", "gather1_out", "delta_1"], &["range_out"]);
    let n = b.node_in("", 11, "unsqueeze2", "Unsqueeze", &["range_out"], &["unsqueeze2_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "expand", "Expand", &["unsqueeze2_out", "where_out"], &["expand_out"]);
    b.node_in("", 11, "pos_gather", "Gather", &["pos_embed", "expand_out"], &["pos_gather_out"]);
    b.node_in("", 11, "word_gather", "Gather", &["word_embed", "input_ids"], &["word_gather_out"]);
    b.node_in(
        "",
        11,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    b.node_in("", 11, "seg_gather", "Gather", &["seg_embed", "segment_ids"], &["seg_gather_out"]);
    b.node_in("", 11, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        11,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in("", 11, "mask_index", "ReduceSum", &["mask_cast_out"], &["mask_index_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 11, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 11, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_format6_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format6_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format6_opset13");
    b.input("input_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("reshape_init", DataType::I64, &[1], i64s(&[-1]));
    b.weight("equal_init", DataType::I64, &[2], i64s(&[-1, -1]));
    b.weight("where_init", DataType::I64, &[2], i64s(&[1, 1]));
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 13, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 13, "gather0", "Gather", &["shape1_out", "indices_0"], &["gather0_out"]);
    b.node_in("", 13, "unsqueeze0", "Unsqueeze", &["gather0_out", "axes_0"], &["unsqueeze0_out"]);
    b.node_in("", 13, "shape2", "Shape", &["input_ids"], &["shape2_out"]);
    b.node_in("", 13, "gather1", "Gather", &["shape2_out", "indices_1"], &["gather1_out"]);
    b.node_in("", 13, "unsqueeze1", "Unsqueeze", &["gather1_out", "axes_0"], &["unsqueeze1_out"]);
    let n = b.node_in(
        "",
        13,
        "concat",
        "Concat",
        &["unsqueeze0_out", "unsqueeze1_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "reshape", "Reshape", &["concat_out", "reshape_init"], &["reshape_out"]);
    b.node_in("", 13, "equal", "Equal", &["reshape_out", "equal_init"], &["equal_out"]);
    b.node_in(
        "",
        13,
        "where",
        "Where",
        &["equal_out", "where_init", "reshape_out"],
        &["where_out"],
    );
    b.node_in("", 13, "range", "Range", &["start_0", "gather1_out", "delta_1"], &["range_out"]);
    b.node_in("", 13, "unsqueeze2", "Unsqueeze", &["range_out", "axes_0"], &["unsqueeze2_out"]);
    b.node_in("", 13, "expand", "Expand", &["unsqueeze2_out", "where_out"], &["expand_out"]);
    b.node_in("", 13, "pos_gather", "Gather", &["pos_embed", "expand_out"], &["pos_gather_out"]);
    b.node_in("", 13, "word_gather", "Gather", &["word_embed", "input_ids"], &["word_gather_out"]);
    b.node_in(
        "",
        13,
        "word_add_pos",
        "Add",
        &["word_gather_out", "pos_gather_out"],
        &["word_add_pos_out"],
    );
    b.node_in("", 13, "seg_gather", "Gather", &["seg_embed", "segment_ids"], &["seg_gather_out"]);
    b.node_in("", 13, "add3", "Add", &["word_add_pos_out", "seg_gather_out"], &["add3_out"]);
    let n = b.node_in(
        "",
        13,
        "layernorm",
        "LayerNormalization",
        &["add3_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index",
        "ReduceSum",
        &["mask_cast_out", "axes_1"],
        &["mask_index_out"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 13, "add", "Add", &["matmul_out", "add_bias"], &["add_out"]);
    b.node_in("", 13, "add2", "Add", &["add_out", "layernorm_out"], &["add2_out"]);
    b.output("add2_out");
    (sorted(b), 13)
}
/// `fusion/embed_layer_norm_format7` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format7() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format7");
    b.input("input_ids", sym(DataType::I64, &["2", "3"]));
    b.input("input_mask", sym(DataType::I64, &["2", "3"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("pos_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start", DataType::I64, &[], i64s(&[0]));
    b.weight("delta", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        11,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "shape0", "Shape", &["input_ids"], &["shape0_out"]);
    b.node_in("", 11, "gather0", "Gather", &["shape0_out", "indices_1"], &["gather0_out"]);
    b.node_in("", 11, "range0", "Range", &["start", "gather0_out", "delta"], &["range0_out"]);
    let n = b.node_in("", 11, "unsqueeze0", "Unsqueeze", &["range0_out"], &["unsqueeze0_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 11, "expand", "Expand", &["unsqueeze0_out", "shape1_out"], &["expand_out"]);
    let n = b.node_in(
        "",
        11,
        "pos_gather",
        "Gather",
        &["pos_embed", "expand_out"],
        &["pos_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "add1", "Add", &["word_gather_out", "pos_gather_out"], &["add1_out"]);
    let n = b.node_in(
        "",
        11,
        "layernorm",
        "LayerNormalization",
        &["add1_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in("", 11, "mask_index", "ReduceSum", &["mask_cast_out"], &["mask_index_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 11, "add2", "Add", &["matmul_out", "add_bias"], &["add2_out"]);
    b.node_in("", 11, "add3", "Add", &["add2_out", "layernorm_out"], &["add3_out"]);
    b.output("add3_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_format7_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format7_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format7_opset13");
    b.input("input_ids", sym(DataType::I64, &["2", "3"]));
    b.input("input_mask", sym(DataType::I64, &["2", "3"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("pos_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start", DataType::I64, &[], i64s(&[0]));
    b.weight("delta", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        13,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "shape0", "Shape", &["input_ids"], &["shape0_out"]);
    b.node_in("", 13, "gather0", "Gather", &["shape0_out", "indices_1"], &["gather0_out"]);
    b.node_in("", 13, "range0", "Range", &["start", "gather0_out", "delta"], &["range0_out"]);
    b.node_in("", 13, "unsqueeze0", "Unsqueeze", &["range0_out", "axes_0"], &["unsqueeze0_out"]);
    b.node_in("", 13, "shape1", "Shape", &["input_ids"], &["shape1_out"]);
    b.node_in("", 13, "expand", "Expand", &["unsqueeze0_out", "shape1_out"], &["expand_out"]);
    let n = b.node_in(
        "",
        13,
        "pos_gather",
        "Gather",
        &["pos_embed", "expand_out"],
        &["pos_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "add1", "Add", &["word_gather_out", "pos_gather_out"], &["add1_out"]);
    let n = b.node_in(
        "",
        13,
        "layernorm",
        "LayerNormalization",
        &["add1_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index",
        "ReduceSum",
        &["mask_cast_out", "axes_1"],
        &["mask_index_out"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 13, "add2", "Add", &["matmul_out", "add_bias"], &["add2_out"]);
    b.node_in("", 13, "add3", "Add", &["add2_out", "layernorm_out"], &["add3_out"]);
    b.output("add3_out");
    (sorted(b), 13)
}
/// `fusion/embed_layer_norm_format8` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format8() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format8");
    b.input("input_ids", sym(DataType::I64, &["18446744073709551615", "18446744073709551615"]));
    b.input("input_mask", sym(DataType::I64, &["18446744073709551615", "18446744073709551615"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("pos_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start", DataType::I64, &[], i64s(&[0]));
    b.weight("delta", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        11,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "range0", "Range", &["start", "gather0_out", "delta"], &["range0_out"]);
    let n = b.node_in("", 11, "unsqueeze0", "Unsqueeze", &["range0_out"], &["unsqueeze0_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "pos_gather",
        "Gather",
        &["pos_embed", "expand_out"],
        &["pos_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "add1", "Add", &["word_gather_out", "pos_gather_out"], &["add1_out"]);
    let n = b.node_in(
        "",
        11,
        "layernorm",
        "LayerNormalization",
        &["add1_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in("", 11, "mask_index", "ReduceSum", &["mask_cast_out"], &["mask_index_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 11, "add2", "Add", &["matmul_out", "add_bias"], &["add2_out"]);
    b.node_in("", 11, "add3", "Add", &["add2_out", "layernorm_out"], &["add3_out"]);
    b.node_in("", 11, "shape", "Shape", &["input_ids"], &["shape_out"]);
    b.node_in("", 11, "gather0", "Gather", &["shape_out", "indices_1"], &["gather0_out"]);
    b.node_in("", 11, "expand", "Expand", &["unsqueeze0_out", "shape_out"], &["expand_out"]);
    b.output("add3_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_format8_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format8_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format8_opset13");
    b.input("input_ids", sym(DataType::I64, &["18446744073709551615", "18446744073709551615"]));
    b.input("input_mask", sym(DataType::I64, &["18446744073709551615", "18446744073709551615"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("pos_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start", DataType::I64, &[], i64s(&[0]));
    b.weight("delta", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        13,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "range0", "Range", &["start", "gather0_out", "delta"], &["range0_out"]);
    b.node_in("", 13, "unsqueeze0", "Unsqueeze", &["range0_out", "axes_0"], &["unsqueeze0_out"]);
    let n = b.node_in(
        "",
        13,
        "pos_gather",
        "Gather",
        &["pos_embed", "expand_out"],
        &["pos_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "add1", "Add", &["word_gather_out", "pos_gather_out"], &["add1_out"]);
    let n = b.node_in(
        "",
        13,
        "layernorm",
        "LayerNormalization",
        &["add1_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast", "Cast", &["input_mask"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index",
        "ReduceSum",
        &["mask_cast_out", "axes_1"],
        &["mask_index_out"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 13, "add2", "Add", &["matmul_out", "add_bias"], &["add2_out"]);
    b.node_in("", 13, "add3", "Add", &["add2_out", "layernorm_out"], &["add3_out"]);
    b.node_in("", 13, "shape", "Shape", &["input_ids"], &["shape_out"]);
    b.node_in("", 13, "gather0", "Gather", &["shape_out", "indices_1"], &["gather0_out"]);
    b.node_in("", 13, "expand", "Expand", &["unsqueeze0_out", "shape_out"], &["expand_out"]);
    b.output("add3_out");
    (sorted(b), 13)
}
/// `fusion/embed_layer_norm_format9` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format9() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format9");
    b.input("input_ids", sym(DataType::I64, &["18446744073709551615", "18446744073709551615"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("pos_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start", DataType::I64, &[], i64s(&[0]));
    b.weight("delta", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        11,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "range0", "Range", &["start", "gather0_out", "delta"], &["range0_out"]);
    let n = b.node_in("", 11, "unsqueeze0", "Unsqueeze", &["range0_out"], &["unsqueeze0_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "pos_gather",
        "Gather",
        &["pos_embed", "expand_out"],
        &["pos_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 11, "add1", "Add", &["word_gather_out", "pos_gather_out"], &["add1_out"]);
    let n = b.node_in(
        "",
        11,
        "layernorm",
        "LayerNormalization",
        &["add1_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_index", "ReduceSum", &["mask_cast_out"], &["mask_index_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 11, "add2", "Add", &["matmul_out", "add_bias"], &["add2_out"]);
    b.node_in("", 11, "add3", "Add", &["add2_out", "layernorm_out"], &["add3_out"]);
    b.node_in("", 11, "shape", "Shape", &["input_ids"], &["shape_out"]);
    b.node_in("", 11, "gather0", "Gather", &["shape_out", "indices_1"], &["gather0_out"]);
    b.node_in("", 11, "expand", "Expand", &["unsqueeze0_out", "shape_out"], &["expand_out"]);
    b.node_in("", 11, "gather1", "Gather", &["shape_out", "indices_0"], &["gather1_out"]);
    b.node_in("", 11, "gather2", "Gather", &["shape_out", "indices_1"], &["gather2_out"]);
    let n = b.node_in("", 11, "unsqueeze1", "Unsqueeze", &["gather1_out"], &["unsqueeze1_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in("", 11, "unsqueeze2", "Unsqueeze", &["gather2_out"], &["unsqueeze2_out"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "concat",
        "Concat",
        &["unsqueeze1_out", "unsqueeze2_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in(
        "",
        11,
        "constant_of_shape",
        "ConstantOfShape",
        &["concat_out"],
        &["constant_of_shape_out"],
    );
    b.attribute(
        n,
        "value",
        AttrValue::Tensor(TensorValue::Inline {
            dtype: DataType::F32,
            dims: vec![1],
            data: f32_bytes(&[1.0]),
        }),
    );
    let n = b.node_in("", 11, "mask_cast", "Cast", &["constant_of_shape_out"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    b.output("add3_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_format9_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_format9_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_format9_opset13");
    b.input("input_ids", sym(DataType::I64, &["18446744073709551615", "18446744073709551615"]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("pos_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start", DataType::I64, &[], i64s(&[0]));
    b.weight("delta", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    let n = b.node_in(
        "",
        13,
        "word_gather",
        "Gather",
        &["word_embed", "input_ids"],
        &["word_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "range0", "Range", &["start", "gather0_out", "delta"], &["range0_out"]);
    b.node_in("", 13, "unsqueeze0", "Unsqueeze", &["range0_out", "axes_0"], &["unsqueeze0_out"]);
    let n = b.node_in(
        "",
        13,
        "pos_gather",
        "Gather",
        &["pos_embed", "expand_out"],
        &["pos_gather_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in("", 13, "add1", "Add", &["word_gather_out", "pos_gather_out"], &["add1_out"]);
    let n = b.node_in(
        "",
        13,
        "layernorm",
        "LayerNormalization",
        &["add1_out", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in(
        "",
        13,
        "mask_index",
        "ReduceSum",
        &["mask_cast_out", "axes_1"],
        &["mask_index_out"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att",
        "Attention",
        &["layernorm_out", "qkv_weights", "qkv_bias", "mask_index_out"],
        &["att_out"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul", "MatMul", &["att_out", "matmul_weight"], &["matmul_out"]);
    b.node_in("", 13, "add2", "Add", &["matmul_out", "add_bias"], &["add2_out"]);
    b.node_in("", 13, "add3", "Add", &["add2_out", "layernorm_out"], &["add3_out"]);
    b.node_in("", 13, "shape", "Shape", &["input_ids"], &["shape_out"]);
    b.node_in("", 13, "gather0", "Gather", &["shape_out", "indices_1"], &["gather0_out"]);
    b.node_in("", 13, "expand", "Expand", &["unsqueeze0_out", "shape_out"], &["expand_out"]);
    b.node_in("", 13, "gather1", "Gather", &["shape_out", "indices_0"], &["gather1_out"]);
    b.node_in("", 13, "gather2", "Gather", &["shape_out", "indices_1"], &["gather2_out"]);
    b.node_in("", 13, "unsqueeze1", "Unsqueeze", &["gather1_out", "axes_0"], &["unsqueeze1_out"]);
    b.node_in("", 13, "unsqueeze2", "Unsqueeze", &["gather2_out", "axes_0"], &["unsqueeze2_out"]);
    let n = b.node_in(
        "",
        13,
        "concat",
        "Concat",
        &["unsqueeze1_out", "unsqueeze2_out"],
        &["concat_out"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    let n = b.node_in(
        "",
        13,
        "constant_of_shape",
        "ConstantOfShape",
        &["concat_out"],
        &["constant_of_shape_out"],
    );
    b.attribute(
        n,
        "value",
        AttrValue::Tensor(TensorValue::Inline {
            dtype: DataType::F32,
            dims: vec![1],
            data: f32_bytes(&[1.0]),
        }),
    );
    let n = b.node_in("", 13, "mask_cast", "Cast", &["constant_of_shape_out"], &["mask_cast_out"]);
    b.attribute(n, "to", AttrValue::Int(6));
    b.output("add3_out");
    (sorted(b), 13)
}
/// `fusion/embed_layer_norm_multiple` of the original's test data, node for node.
pub(super) fn embed_layer_norm_multiple() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_multiple");
    b.input("input_ids_1", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids_1", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask_1", sym(DataType::I64, &["batch", "3"]));
    b.input("input_ids_2", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids_2", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask_2", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 11, "shape1_1", "Shape", &["input_ids_1"], &["shape1_out_1"]);
    b.node_in("", 11, "gather0_1", "Gather", &["shape1_out_1", "indices_0"], &["gather0_out_1"]);
    let n =
        b.node_in("", 11, "unsqueeze0_1", "Unsqueeze", &["gather0_out_1"], &["unsqueeze0_out_1"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "shape2_1", "Shape", &["input_ids_1"], &["shape2_out_1"]);
    b.node_in("", 11, "gather1_1", "Gather", &["shape2_out_1", "indices_1"], &["gather1_out_1"]);
    let n =
        b.node_in("", 11, "unsqueeze1_1", "Unsqueeze", &["gather1_out_1"], &["unsqueeze1_out_1"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "concat_1",
        "Concat",
        &["unsqueeze0_out_1", "unsqueeze1_out_1"],
        &["concat_out_1"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in(
        "",
        11,
        "range_1",
        "Range",
        &["start_0", "gather1_out_1", "delta_1"],
        &["range_out_1"],
    );
    let n = b.node_in("", 11, "unsqueeze2_1", "Unsqueeze", &["range_out_1"], &["unsqueeze2_out_1"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in(
        "",
        11,
        "expand_1",
        "Expand",
        &["unsqueeze2_out_1", "concat_out_1"],
        &["expand_out_1"],
    );
    b.node_in(
        "",
        11,
        "pos_gather_1",
        "Gather",
        &["pos_embed", "expand_out_1"],
        &["pos_gather_out_1"],
    );
    b.node_in(
        "",
        11,
        "word_gather_1",
        "Gather",
        &["word_embed", "input_ids_1"],
        &["word_gather_out_1"],
    );
    b.node_in(
        "",
        11,
        "word_add_pos_1",
        "Add",
        &["word_gather_out_1", "pos_gather_out_1"],
        &["word_add_pos_out_1"],
    );
    b.node_in(
        "",
        11,
        "seg_gather_1",
        "Gather",
        &["seg_embed", "segment_ids_1"],
        &["seg_gather_out_1"],
    );
    b.node_in(
        "",
        11,
        "add3_1",
        "Add",
        &["word_add_pos_out_1", "seg_gather_out_1"],
        &["add3_out_1"],
    );
    let n = b.node_in(
        "",
        11,
        "layernorm_1",
        "LayerNormalization",
        &["add3_out_1", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out_1"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast_1", "Cast", &["input_mask_1"], &["mask_cast_out_1"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n =
        b.node_in("", 11, "mask_index_1", "ReduceSum", &["mask_cast_out_1"], &["mask_index_out_1"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att_1",
        "Attention",
        &["layernorm_out_1", "qkv_weights", "qkv_bias", "mask_index_out_1"],
        &["att_out_1"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul_1", "MatMul", &["att_out_1", "matmul_weight"], &["matmul_out_1"]);
    b.node_in("", 11, "add_1", "Add", &["matmul_out_1", "add_bias"], &["add_out_1"]);
    b.node_in("", 11, "add2_1", "Add", &["add_out_1", "layernorm_out_1"], &["add2_out_1"]);
    b.node_in("", 11, "shape1_2", "Shape", &["input_ids_2"], &["shape1_out_2"]);
    b.node_in("", 11, "gather0_2", "Gather", &["shape1_out_2", "indices_0"], &["gather0_out_2"]);
    let n =
        b.node_in("", 11, "unsqueeze0_2", "Unsqueeze", &["gather0_out_2"], &["unsqueeze0_out_2"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in("", 11, "shape2_2", "Shape", &["input_ids_2"], &["shape2_out_2"]);
    b.node_in("", 11, "gather1_2", "Gather", &["shape2_out_2", "indices_1"], &["gather1_out_2"]);
    let n =
        b.node_in("", 11, "unsqueeze1_2", "Unsqueeze", &["gather1_out_2"], &["unsqueeze1_out_2"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    let n = b.node_in(
        "",
        11,
        "concat_2",
        "Concat",
        &["unsqueeze0_out_2", "unsqueeze1_out_2"],
        &["concat_out_2"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in(
        "",
        11,
        "range_2",
        "Range",
        &["start_0", "gather1_out_2", "delta_1"],
        &["range_out_2"],
    );
    let n = b.node_in("", 11, "unsqueeze2_2", "Unsqueeze", &["range_out_2"], &["unsqueeze2_out_2"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![0]));
    b.node_in(
        "",
        11,
        "expand_2",
        "Expand",
        &["unsqueeze2_out_2", "concat_out_2"],
        &["expand_out_2"],
    );
    b.node_in(
        "",
        11,
        "pos_gather_2",
        "Gather",
        &["pos_embed", "expand_out_2"],
        &["pos_gather_out_2"],
    );
    b.node_in(
        "",
        11,
        "word_gather_2",
        "Gather",
        &["word_embed", "input_ids_2"],
        &["word_gather_out_2"],
    );
    b.node_in(
        "",
        11,
        "word_add_pos_2",
        "Add",
        &["word_gather_out_2", "pos_gather_out_2"],
        &["word_add_pos_out_2"],
    );
    b.node_in(
        "",
        11,
        "seg_gather_2",
        "Gather",
        &["seg_embed", "segment_ids_2"],
        &["seg_gather_out_2"],
    );
    b.node_in(
        "",
        11,
        "add3_2",
        "Add",
        &["word_add_pos_out_2", "seg_gather_out_2"],
        &["add3_out_2"],
    );
    let n = b.node_in(
        "",
        11,
        "layernorm_2",
        "LayerNormalization",
        &["add3_out_2", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out_2"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 11, "mask_cast_2", "Cast", &["input_mask_2"], &["mask_cast_out_2"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n =
        b.node_in("", 11, "mask_index_2", "ReduceSum", &["mask_cast_out_2"], &["mask_index_out_2"]);
    b.attribute(n, "axes", AttrValue::Ints(vec![1]));
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att_2",
        "Attention",
        &["layernorm_out_2", "qkv_weights", "qkv_bias", "mask_index_out_2"],
        &["att_out_2"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 11, "matmul_2", "MatMul", &["att_out_2", "matmul_weight"], &["matmul_out_2"]);
    b.node_in("", 11, "add_2", "Add", &["matmul_out_2", "add_bias"], &["add_out_2"]);
    b.node_in("", 11, "add2_2", "Add", &["add_out_2", "layernorm_out_2"], &["add2_out_2"]);
    b.node_in("", 11, "add3", "Add", &["add2_out_1", "add2_out_2"], &["add3_out"]);
    b.output("add3_out");
    (sorted(b), 11)
}
/// `fusion/embed_layer_norm_multiple_opset13` of the original's test data, node for node.
pub(super) fn embed_layer_norm_multiple_opset13() -> (Builder, i64) {
    let mut b = Builder::named("embed_layer_norm_multiple_opset13");
    b.input("input_ids_1", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids_1", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask_1", sym(DataType::I64, &["batch", "3"]));
    b.input("input_ids_2", sym(DataType::I64, &["batch", "3"]));
    b.input("segment_ids_2", sym(DataType::I64, &["batch", "3"]));
    b.input("input_mask_2", sym(DataType::I64, &["batch", "3"]));
    b.weight("indices_0", DataType::I64, &[], i64s(&[0]));
    b.weight("indices_1", DataType::I64, &[], i64s(&[1]));
    b.weight("start_0", DataType::I64, &[], i64s(&[0]));
    b.weight("delta_1", DataType::I64, &[], i64s(&[1]));
    b.f32_weight("word_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight(
        "pos_embed",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("seg_embed", &[2, 4], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_weight", &[4], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("layer_norm_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "qkv_weights",
        &[4, 12],
        &[
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
            0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1,
        ],
    );
    b.f32_weight("qkv_bias", &[12], &[0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4, 0.1, 0.2, 0.3, 0.4]);
    b.f32_weight(
        "matmul_weight",
        &[4, 4],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    b.f32_weight("add_bias", &[4], &[0.1, 0.2, 0.3, 0.4]);
    b.weight("axes_0", DataType::I64, &[1], i64s(&[0]));
    b.weight("axes_1", DataType::I64, &[1], i64s(&[1]));
    b.node_in("", 13, "shape1_1", "Shape", &["input_ids_1"], &["shape1_out_1"]);
    b.node_in("", 13, "gather0_1", "Gather", &["shape1_out_1", "indices_0"], &["gather0_out_1"]);
    b.node_in(
        "",
        13,
        "unsqueeze0_1",
        "Unsqueeze",
        &["gather0_out_1", "axes_0"],
        &["unsqueeze0_out_1"],
    );
    b.node_in("", 13, "shape2_1", "Shape", &["input_ids_1"], &["shape2_out_1"]);
    b.node_in("", 13, "gather1_1", "Gather", &["shape2_out_1", "indices_1"], &["gather1_out_1"]);
    b.node_in(
        "",
        13,
        "unsqueeze1_1",
        "Unsqueeze",
        &["gather1_out_1", "axes_0"],
        &["unsqueeze1_out_1"],
    );
    let n = b.node_in(
        "",
        13,
        "concat_1",
        "Concat",
        &["unsqueeze0_out_1", "unsqueeze1_out_1"],
        &["concat_out_1"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in(
        "",
        13,
        "range_1",
        "Range",
        &["start_0", "gather1_out_1", "delta_1"],
        &["range_out_1"],
    );
    b.node_in(
        "",
        13,
        "unsqueeze2_1",
        "Unsqueeze",
        &["range_out_1", "axes_0"],
        &["unsqueeze2_out_1"],
    );
    b.node_in(
        "",
        13,
        "expand_1",
        "Expand",
        &["unsqueeze2_out_1", "concat_out_1"],
        &["expand_out_1"],
    );
    b.node_in(
        "",
        13,
        "pos_gather_1",
        "Gather",
        &["pos_embed", "expand_out_1"],
        &["pos_gather_out_1"],
    );
    b.node_in(
        "",
        13,
        "word_gather_1",
        "Gather",
        &["word_embed", "input_ids_1"],
        &["word_gather_out_1"],
    );
    b.node_in(
        "",
        13,
        "word_add_pos_1",
        "Add",
        &["word_gather_out_1", "pos_gather_out_1"],
        &["word_add_pos_out_1"],
    );
    b.node_in(
        "",
        13,
        "seg_gather_1",
        "Gather",
        &["seg_embed", "segment_ids_1"],
        &["seg_gather_out_1"],
    );
    b.node_in(
        "",
        13,
        "add3_1",
        "Add",
        &["word_add_pos_out_1", "seg_gather_out_1"],
        &["add3_out_1"],
    );
    let n = b.node_in(
        "",
        13,
        "layernorm_1",
        "LayerNormalization",
        &["add3_out_1", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out_1"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast_1", "Cast", &["input_mask_1"], &["mask_cast_out_1"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index_1",
        "ReduceSum",
        &["mask_cast_out_1", "axes_1"],
        &["mask_index_out_1"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att_1",
        "Attention",
        &["layernorm_out_1", "qkv_weights", "qkv_bias", "mask_index_out_1"],
        &["att_out_1"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul_1", "MatMul", &["att_out_1", "matmul_weight"], &["matmul_out_1"]);
    b.node_in("", 13, "add_1", "Add", &["matmul_out_1", "add_bias"], &["add_out_1"]);
    b.node_in("", 13, "add2_1", "Add", &["add_out_1", "layernorm_out_1"], &["add2_out_1"]);
    b.node_in("", 13, "shape1_2", "Shape", &["input_ids_2"], &["shape1_out_2"]);
    b.node_in("", 13, "gather0_2", "Gather", &["shape1_out_2", "indices_0"], &["gather0_out_2"]);
    b.node_in(
        "",
        13,
        "unsqueeze0_2",
        "Unsqueeze",
        &["gather0_out_2", "axes_0"],
        &["unsqueeze0_out_2"],
    );
    b.node_in("", 13, "shape2_2", "Shape", &["input_ids_2"], &["shape2_out_2"]);
    b.node_in("", 13, "gather1_2", "Gather", &["shape2_out_2", "indices_1"], &["gather1_out_2"]);
    b.node_in(
        "",
        13,
        "unsqueeze1_2",
        "Unsqueeze",
        &["gather1_out_2", "axes_0"],
        &["unsqueeze1_out_2"],
    );
    let n = b.node_in(
        "",
        13,
        "concat_2",
        "Concat",
        &["unsqueeze0_out_2", "unsqueeze1_out_2"],
        &["concat_out_2"],
    );
    b.attribute(n, "axis", AttrValue::Int(0));
    b.node_in(
        "",
        13,
        "range_2",
        "Range",
        &["start_0", "gather1_out_2", "delta_1"],
        &["range_out_2"],
    );
    b.node_in(
        "",
        13,
        "unsqueeze2_2",
        "Unsqueeze",
        &["range_out_2", "axes_0"],
        &["unsqueeze2_out_2"],
    );
    b.node_in(
        "",
        13,
        "expand_2",
        "Expand",
        &["unsqueeze2_out_2", "concat_out_2"],
        &["expand_out_2"],
    );
    b.node_in(
        "",
        13,
        "pos_gather_2",
        "Gather",
        &["pos_embed", "expand_out_2"],
        &["pos_gather_out_2"],
    );
    b.node_in(
        "",
        13,
        "word_gather_2",
        "Gather",
        &["word_embed", "input_ids_2"],
        &["word_gather_out_2"],
    );
    b.node_in(
        "",
        13,
        "word_add_pos_2",
        "Add",
        &["word_gather_out_2", "pos_gather_out_2"],
        &["word_add_pos_out_2"],
    );
    b.node_in(
        "",
        13,
        "seg_gather_2",
        "Gather",
        &["seg_embed", "segment_ids_2"],
        &["seg_gather_out_2"],
    );
    b.node_in(
        "",
        13,
        "add3_2",
        "Add",
        &["word_add_pos_out_2", "seg_gather_out_2"],
        &["add3_out_2"],
    );
    let n = b.node_in(
        "",
        13,
        "layernorm_2",
        "LayerNormalization",
        &["add3_out_2", "layer_norm_weight", "layer_norm_bias"],
        &["layernorm_out_2"],
    );
    b.attribute(n, "axis", AttrValue::Int(-1));
    b.attribute(n, "epsion", AttrValue::Float(1.0e-5));
    let n = b.node_in("", 13, "mask_cast_2", "Cast", &["input_mask_2"], &["mask_cast_out_2"]);
    b.attribute(n, "to", AttrValue::Int(6));
    let n = b.node_in(
        "",
        13,
        "mask_index_2",
        "ReduceSum",
        &["mask_cast_out_2", "axes_1"],
        &["mask_index_out_2"],
    );
    b.attribute(n, "keepdims", AttrValue::Int(0));
    let n = b.node_in(
        CONTRIB,
        1,
        "att_2",
        "Attention",
        &["layernorm_out_2", "qkv_weights", "qkv_bias", "mask_index_out_2"],
        &["att_out_2"],
    );
    b.attribute(n, "num_heads", AttrValue::Int(2));
    b.node_in("", 13, "matmul_2", "MatMul", &["att_out_2", "matmul_weight"], &["matmul_out_2"]);
    b.node_in("", 13, "add_2", "Add", &["matmul_out_2", "add_bias"], &["add_out_2"]);
    b.node_in("", 13, "add2_2", "Add", &["add_out_2", "layernorm_out_2"], &["add2_out_2"]);
    b.node_in("", 13, "add3", "Add", &["add2_out_1", "add2_out_2"], &["add3_out"]);
    b.output("add3_out");
    (sorted(b), 13)
}
