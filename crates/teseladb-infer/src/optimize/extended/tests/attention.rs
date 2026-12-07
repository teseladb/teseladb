// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's cases of the attention fusion (026 T289, FR-126, FR-128): the graphs of `test/testdata/transform`
//! it reads, those of them that name its own domain built in [`graphs`], and its built graph of a packed attention with
//! its projection. The original runs that built graph before and after the optimizer and compares the results; that
//! comparison is the optimization pipeline's (T296), which has the kernels: here the weights it fills at random are
//! zeros, and each case checks the graph the optimizer leaves. Its cases on the GPU device are not here: this executor
//! has none.

use super::*;
use crate::optimize::extended::AttentionFusion;

mod edits;
mod graphs;
mod packed_edits;

fn run_attention_fusion(g: &mut Graph, w: &mut Vec<Weight<'static>>) {
    run_levels(g, w, &[&[&AttentionFusion]]);
}

/// The weight a node reads at an input, which must be a weight.
fn input_weight<'a>(
    g: &Graph,
    w: &'a [Weight<'static>],
    node: &crate::model::Node,
    input: usize,
) -> &'a Weight<'static> {
    let value = node.inputs[input].expect("an input");
    let init = g.initializers.iter().find(|i| i.value == value).expect("a weight");
    &w[init.tensor as usize]
}

fn f32s(weight: &Weight<'_>) -> Vec<f32> {
    weight.data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// The first two rows of the merged weights of the original's `ValidateAttention`.
const MERGED_WEIGHTS_HEAD: [f32; 48] = [
    -0.107910156,
    -0.041931152,
    0.09051514,
    0.025787354,
    -0.115722656,
    -0.12695312,
    -0.043304443,
    -0.029846191,
    0.022125244,
    -0.017730713,
    -0.03265381,
    -0.051086426,
    0.0423584,
    0.11206055,
    0.08081055,
    0.09375,
    -0.03643799,
    0.028625488,
    0.039764404,
    0.06097412,
    -0.0022888184,
    -0.10797119,
    -0.01171875,
    0.04171753,
    0.03353882,
    -0.057556152,
    -0.049865723,
    -0.015586853,
    -0.03527832,
    0.035461426,
    0.05218506,
    0.0055656433,
    -0.043182373,
    -0.050109863,
    -0.0637207,
    -0.0082473755,
    0.14929199,
    0.048431396,
    -0.048217773,
    -0.11230469,
    0.032196045,
    0.0135650635,
    0.020233154,
    -0.050842285,
    -0.011260986,
    -0.12414551,
    -0.010116577,
    -0.0049057007,
];

/// The merged bias of the original's `ValidateAttention`.
const MERGED_BIAS: [f32; 24] = [
    -0.2368164,
    -0.16552734,
    0.21911621,
    -0.17565918,
    -0.034606934,
    -0.05316162,
    -0.33618164,
    -0.2536621,
    0.024673462,
    0.011993408,
    0.017837524,
    0.009986877,
    0.025512695,
    0.076416016,
    -0.040771484,
    0.010787964,
    -0.0058937073,
    -0.009162903,
    0.045410156,
    0.015945435,
    -0.002916336,
    -0.034729004,
    0.053588867,
    0.009109497,
];

/// The original's `ValidateAttention`: two heads, and the merged weights and bias of the fused node.
fn validate_attention(g: &Graph, w: &[Weight<'static>]) {
    for node in g.nodes.iter().filter(|n| n.op_type == "Attention") {
        let heads = node.attribute("num_heads").and_then(crate::model::Attribute::as_int);
        assert_eq!(heads, Some(2));
        let weights = input_weight(g, w, node, 1);
        assert_eq!(weights.dtype, DataType::F32);
        let values = f32s(weights);
        assert_eq!(values.len(), 192);
        assert_eq!(values[..48], MERGED_WEIGHTS_HEAD);
        let bias = input_weight(g, w, node, 2);
        assert_eq!(bias.dtype, DataType::F32);
        assert_eq!(f32s(bias), MERGED_BIAS);
    }
}

/// The counts of the original's first three cases.
fn check_bert_attention(bytes: &'static [u8], cast: Option<usize>) {
    let (mut g, mut w) = load_graph(bytes);
    run_attention_fusion(&mut g, &mut w);
    assert_eq!(count(&g, "MatMul"), 1);
    assert_eq!(count(&g, "Add"), 2);
    assert_eq!(count(&g, "Transpose"), 0);
    assert_eq!(count(&g, "Reshape"), 0);
    if let Some(cast) = cast {
        assert_eq!(count(&g, "Cast"), cast);
    }
    assert_eq!(count(&g, &contrib("Attention")), 1);
    validate_attention(&g, &w);
}

#[test]
fn attention_fusion_int32_test() {
    check_bert_attention(graph_file!("fusion/attention_int32_mask"), Some(0));
}

#[test]
fn attention_fusion_int64_test() {
    // A cast of the mask of 64-bit integers to 32-bit ones.
    check_bert_attention(graph_file!("fusion/attention_symbolic_batch"), Some(1));
}

#[test]
fn attention_fusion_float32_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/attention_mask_no_cast"));
    run_attention_fusion(&mut g, &mut w);
    assert_eq!(count(&g, "MatMul"), 1);
    assert_eq!(count(&g, "Add"), 2);
    for op in ["Transpose", "Reshape", "Mul", "Div", "Sub", "Unsqueeze"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
    assert_eq!(count(&g, &contrib("Attention")), 1);
    validate_attention(&g, &w);
}

/// The counts of the original's GPT cases, and the `unidirectional` of the fused node when it checks it.
fn check_gpt_attention((mut g, mut w): (Graph, Vec<Weight<'static>>), unidirectional: Option<i64>) {
    run_attention_fusion(&mut g, &mut w);
    assert_eq!(count(&g, "Transpose"), 0);
    assert_eq!(count(&g, "Softmax"), 0);
    assert_eq!(count(&g, &contrib("Attention")), 1);
    if let Some(expected) = unidirectional {
        for node in g.nodes.iter().filter(|n| n.op_type == "Attention") {
            let value = node.attribute("unidirectional").and_then(crate::model::Attribute::as_int);
            assert_eq!(value, Some(expected));
        }
    }
}

#[test]
fn attention_fusion_with_past_and_unidir_mask_test() {
    check_gpt_attention(graphs::attention_past_unidir(), Some(1));
}

#[test]
fn attention_fusion_with_past_and_no_unidir_mask_test() {
    check_gpt_attention(graphs::attention_past_no_unidir(), Some(0));
}

#[test]
fn attention_fusion_gpt_with_past_and_mask_test() {
    check_gpt_attention(graphs::gpt2_past_mask_one_layer(), None);
}

#[test]
fn attention_fusion_gpt_with_past_no_mask_test() {
    check_gpt_attention(graphs::gpt2_past_one_layer(), None);
}

/// The node that writes a value.
fn writer(g: &Graph, value: Option<u32>) -> usize {
    g.nodes.iter().position(|n| n.outputs.contains(&value)).expect("a writer")
}

/// The nodes that read the first output of node `n`.
fn readers(g: &Graph, n: usize) -> Vec<usize> {
    let out = g.nodes[n].outputs[0];
    (0..g.nodes.len()).filter(|&r| g.nodes[r].inputs.contains(&out)).collect()
}

/// The GPT attention with past as the transpose optimizer leaves it, as the original's `FuseGptAttention` reads it:
/// the transposes of the past and present k go, the reshaped k is transposed with `(0, 2, 1, 3)` and q·k reads a
/// `Transpose` `(0, 1, 3, 2)` of the concatenation.
fn transpose_optimized_gpt_past() -> (Graph, Vec<Weight<'static>>) {
    let (mut g, w) = graphs::gpt2_past_one_layer();
    let div = g.nodes.iter().position(|n| n.op_type == "Div").expect("the Div of q·k");
    let qk = writer(&g, g.nodes[div].inputs[0]);
    let k_concat = writer(&g, g.nodes[qk].inputs[1]);
    let past_transpose = writer(&g, g.nodes[k_concat].inputs[0]);
    let k_transpose = writer(&g, g.nodes[k_concat].inputs[1]);
    let present_transpose = readers(&g, k_concat)
        .into_iter()
        .find(|&r| g.nodes[r].op_type == "Transpose")
        .expect("the Transpose of the present k");
    let unsqueeze = readers(&g, present_transpose)[0];
    g.nodes[k_concat].inputs[0] = g.nodes[past_transpose].inputs[0];
    g.nodes[unsqueeze].inputs[0] = g.nodes[k_concat].outputs[0];
    let perm = |v: Vec<i64>| {
        vec![crate::model::Attribute { name: "perm".to_string(), value: AttrValue::Ints(v) }]
    };
    g.nodes[k_transpose].attributes = perm(vec![0, 2, 1, 3]);
    let swapped = u32::try_from(g.values.len()).expect("a value id");
    g.values.push(crate::model::Value { name: "k_swapped".to_string(), ty: None });
    let mut transpose = g.nodes[past_transpose].clone();
    transpose.name = "k_swap".to_string();
    transpose.inputs = vec![g.nodes[k_concat].outputs[0]];
    transpose.outputs = vec![Some(swapped)];
    transpose.attributes = perm(vec![0, 1, 3, 2]);
    g.nodes[qk].inputs[1] = Some(swapped);
    let (low, high) =
        (past_transpose.min(present_transpose), past_transpose.max(present_transpose));
    g.nodes.remove(high);
    g.nodes.remove(low);
    g.nodes.push(transpose);
    (crate::optimize::graph_edit::Editor::new(g).into_graph(), w)
}

#[test]
fn attention_fusion_gpt_with_past_transpose_optimized_test() {
    let (g0, w0) = transpose_optimized_gpt_past();
    let (mut g, mut w) = (g0.clone(), w0.clone());
    run_attention_fusion(&mut g, &mut w);
    assert_eq!(count(&g, &contrib("Attention")), 1);
    assert_eq!(count(&g, "Transpose"), 0);
    // A swap of the concatenation by other axes is not the moved transpose.
    let mut g1 = g0;
    let swap = g1.nodes.iter().position(|n| n.name == "k_swap").expect("the swap");
    g1.nodes[swap].attributes[0].value = AttrValue::Ints(vec![0, 2, 1, 3]);
    let mut w1 = w0;
    run_attention_fusion(&mut g1, &mut w1);
    assert_eq!(count(&g1, &contrib("Attention")), 0);
}

#[test]
fn attention_fusion_gpt_test() {
    check_gpt_attention(graphs::gpt2_one_layer(), None);
}

#[test]
fn attention_fusion_distil_bert_test() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/attention_distilbert"));
    run_attention_fusion(&mut g, &mut w);
    assert_eq!(count(&g, "ReduceSum"), 0);
    assert_eq!(count(&g, &contrib("Attention")), 1);
    for op in ["Gather", "Unsqueeze", "Concat", "Transpose", "Softmax", "Shape"] {
        assert_eq!(count(&g, op), 0, "{op}");
    }
}

/// How the original's built packed attention projects its output.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Projection {
    /// A `MatMul` and the `Add` of its bias.
    MatMulAdd,
    /// A `Gemm` between two `Reshape` nodes.
    GemmWithReshapes,
    /// A `Gemm` that reads the `Reshape` of the attention to two dimensions, and a `Reshape` after it.
    Gemm,
}

/// The sizes of the original's built packed attention.
#[derive(Clone, Copy)]
struct ShapeConfig {
    input_channels: usize,
    hidden_size: usize,
    num_heads: usize,
    head_size: usize,
    qkv_weight_input_dim: usize,
}

const DEFAULT_SHAPE: ShapeConfig = ShapeConfig {
    input_channels: 512,
    hidden_size: 512,
    num_heads: 16,
    head_size: 32,
    qkv_weight_input_dim: 512,
};

/// The tokens of the built graph: an image of 8 by 8.
const TOKENS: usize = 64;

/// A weight of zeros.
fn zeros(b: &mut Builder, name: &str, dims: &[usize]) {
    let len = dims.iter().product::<usize>() * DataType::F32.size();
    b.weight(name, DataType::F32, dims, vec![0; len]);
}

fn ints(b: &mut Builder, name: &str, values: &[i64]) {
    b.weight(name, DataType::I64, &[values.len()], i64s(values));
}

fn typed_f32(b: &mut Builder, name: &str, dims: &[usize]) {
    b.typed(name, ty(DataType::F32, dims));
}

/// The original's `BuildMobileClipAttentionTestCase`: a packed projection of q, k and v split in three, the attention
/// of each head and its projection, between the reshapes of an image of 8 by 8.
fn build_packed_attention(
    projection: Projection,
    shape: ShapeConfig,
    non_default_gemm_attributes: bool,
    runtime_projection_shape: bool,
) -> Builder {
    let ShapeConfig {
        input_channels: c,
        hidden_size: h,
        num_heads: n,
        head_size: s,
        qkv_weight_input_dim,
    } = shape;
    let (qkv_hidden, t) = (n * s, TOKENS);
    let hi = i64::try_from(h).expect("a size");
    let mut b = Builder::named("packed_attention");
    b.input("input_x", ty(DataType::F32, &[1, c, 8, 8]));
    b.input("input_skip", ty(DataType::F32, &[1, h, 8, 8]));
    let ci = i64::try_from(c).expect("a size");
    ints(&mut b, "reshape0_shape", &[1, ci, 64]);
    zeros(&mut b, "qkv_weight", &[qkv_weight_input_dim, 3 * qkv_hidden]);
    let (ni, si) = (i64::try_from(n).expect("a size"), i64::try_from(s).expect("a size"));
    ints(&mut b, "qkv_reshape_shape", &[1, 64, 3, ni, si]);
    ints(&mut b, "split_sizes", &[1, 1, 1]);
    ints(&mut b, "squeeze_axis_0", &[0]);
    ints(&mut b, "squeeze_axis_2", &[2]);
    let scale = 1.0 / f32::from(u16::try_from(s).expect("a head size")).sqrt();
    b.f32_weight("scale", &[], &[scale]);
    if runtime_projection_shape {
        b.input("reshape2_shape", ty(DataType::I64, &[3]));
    } else if projection == Projection::Gemm {
        ints(&mut b, "reshape2_shape", &[64, hi]);
    } else {
        ints(&mut b, "reshape2_shape", &[1, 64, hi]);
    }
    ints(&mut b, "proj_gemm_input_shape", &[64, hi]);
    zeros(&mut b, "proj_weight", &[h, h]);
    zeros(&mut b, "proj_bias", &[h]);
    ints(&mut b, "proj_gemm_output_shape", &[1, 64, hi]);
    ints(&mut b, "reshape3_shape", &[1, hi, 8, 8]);
    zeros(&mut b, "layer_scale", &[h, 1, 1]);

    typed_f32(&mut b, "reshape0_out", &[1, c, t]);
    typed_f32(&mut b, "transpose0_out", &[1, t, c]);
    typed_f32(&mut b, "qkv_out", &[1, t, 3 * qkv_hidden]);
    typed_f32(&mut b, "qkv_reshape_out", &[1, t, 3, n, s]);
    for name in ["split_q", "split_k", "split_v"] {
        typed_f32(&mut b, name, &[1, t, 1, n, s]);
    }
    typed_f32(&mut b, "q_transpose_out", &[1, 1, n, t, s]);
    typed_f32(&mut b, "q_squeeze_out", &[1, n, t, s]);
    typed_f32(&mut b, "k_squeeze_out", &[1, t, n, s]);
    typed_f32(&mut b, "k_transpose_out", &[1, n, s, t]);
    typed_f32(&mut b, "q_scaled_out", &[1, n, t, s]);
    typed_f32(&mut b, "qk_out", &[1, n, t, t]);
    typed_f32(&mut b, "softmax_out", &[1, n, t, t]);
    typed_f32(&mut b, "v_transpose_out", &[1, 1, n, t, s]);
    typed_f32(&mut b, "v_squeeze_out", &[1, n, t, s]);
    typed_f32(&mut b, "attn_out", &[1, n, t, s]);
    typed_f32(&mut b, "transpose3_out", &[1, t, n, s]);
    if projection == Projection::Gemm {
        typed_f32(&mut b, "reshape2_out", &[t, h]);
    } else if !runtime_projection_shape {
        typed_f32(&mut b, "reshape2_out", &[1, t, h]);
    }
    typed_f32(&mut b, "proj_gemm_input_out", &[t, h]);
    typed_f32(&mut b, "proj_gemm_out", &[t, h]);
    typed_f32(&mut b, "proj_linear_out", &[1, t, h]);
    typed_f32(&mut b, "transpose4_out", &[1, h, t]);
    typed_f32(&mut b, "reshape3_out", &[1, h, 8, 8]);
    typed_f32(&mut b, "layer_scale_out", &[1, h, 8, 8]);
    typed_f32(&mut b, "output", &[1, h, 8, 8]);

    let allowzero = |b: &mut Builder, n: usize| b.attribute(n, "allowzero", AttrValue::Int(0));
    let perm =
        |b: &mut Builder, n: usize, p: &[i64]| b.attribute(n, "perm", AttrValue::Ints(p.to_vec()));
    let n0 = b.node("reshape0", "Reshape", &["input_x", "reshape0_shape"], &["reshape0_out"]);
    allowzero(&mut b, n0);
    let t0 = b.node("transpose0", "Transpose", &["reshape0_out"], &["transpose0_out"]);
    perm(&mut b, t0, &[0, 2, 1]);
    b.node("qkv_matmul", "MatMul", &["transpose0_out", "qkv_weight"], &["qkv_out"]);
    let r =
        b.node("qkv_reshape", "Reshape", &["qkv_out", "qkv_reshape_shape"], &["qkv_reshape_out"]);
    allowzero(&mut b, r);
    let sp = b.node(
        "split",
        "Split",
        &["qkv_reshape_out", "split_sizes"],
        &["split_q", "split_k", "split_v"],
    );
    b.attribute(sp, "axis", AttrValue::Int(2));
    let qt = b.node("q_transpose", "Transpose", &["split_q"], &["q_transpose_out"]);
    perm(&mut b, qt, &[2, 0, 3, 1, 4]);
    b.node("q_squeeze", "Squeeze", &["q_transpose_out", "squeeze_axis_0"], &["q_squeeze_out"]);
    b.node("k_squeeze", "Squeeze", &["split_k", "squeeze_axis_2"], &["k_squeeze_out"]);
    let kt = b.node("k_transpose", "Transpose", &["k_squeeze_out"], &["k_transpose_out"]);
    perm(&mut b, kt, &[0, 2, 3, 1]);
    b.node("q_scale", "Mul", &["q_squeeze_out", "scale"], &["q_scaled_out"]);
    b.node("qk_matmul", "MatMul", &["q_scaled_out", "k_transpose_out"], &["qk_out"]);
    let sm = b.node("softmax", "Softmax", &["qk_out"], &["softmax_out"]);
    b.attribute(sm, "axis", AttrValue::Int(-1));
    let vt = b.node("v_transpose", "Transpose", &["split_v"], &["v_transpose_out"]);
    perm(&mut b, vt, &[2, 0, 3, 1, 4]);
    b.node("v_squeeze", "Squeeze", &["v_transpose_out", "squeeze_axis_0"], &["v_squeeze_out"]);
    b.node("attention_matmul", "MatMul", &["softmax_out", "v_squeeze_out"], &["attn_out"]);
    let t3 = b.node("transpose3", "Transpose", &["attn_out"], &["transpose3_out"]);
    perm(&mut b, t3, &[0, 2, 1, 3]);
    let r2 =
        b.node("reshape2", "Reshape", &["transpose3_out", "reshape2_shape"], &["reshape2_out"]);
    allowzero(&mut b, r2);
    match projection {
        Projection::GemmWithReshapes => {
            let ri = b.node(
                "proj_gemm_input",
                "Reshape",
                &["reshape2_out", "proj_gemm_input_shape"],
                &["proj_gemm_input_out"],
            );
            allowzero(&mut b, ri);
            let g = b.node(
                "proj_gemm",
                "Gemm",
                &["proj_gemm_input_out", "proj_weight", "proj_bias"],
                &["proj_gemm_out"],
            );
            if non_default_gemm_attributes {
                b.attribute(g, "transB", AttrValue::Int(1));
            }
            let ro = b.node(
                "proj_gemm_output",
                "Reshape",
                &["proj_gemm_out", "proj_gemm_output_shape"],
                &["proj_linear_out"],
            );
            allowzero(&mut b, ro);
        }
        Projection::Gemm => {
            b.node(
                "proj_gemm",
                "Gemm",
                &["reshape2_out", "proj_weight", "proj_bias"],
                &["proj_gemm_out"],
            );
            let ro = b.node(
                "proj_gemm_output",
                "Reshape",
                &["proj_gemm_out", "proj_gemm_output_shape"],
                &["proj_linear_out"],
            );
            allowzero(&mut b, ro);
        }
        Projection::MatMulAdd => {
            typed_f32(&mut b, "proj_matmul_out", &[1, t, h]);
            b.node("proj_matmul", "MatMul", &["reshape2_out", "proj_weight"], &["proj_matmul_out"]);
            b.node("proj_add", "Add", &["proj_bias", "proj_matmul_out"], &["proj_linear_out"]);
        }
    }
    let t4 = b.node("transpose4", "Transpose", &["proj_linear_out"], &["transpose4_out"]);
    perm(&mut b, t4, &[0, 2, 1]);
    let r3 =
        b.node("reshape3", "Reshape", &["transpose4_out", "reshape3_shape"], &["reshape3_out"]);
    allowzero(&mut b, r3);
    b.node("layer_scale_mul", "Mul", &["layer_scale", "reshape3_out"], &["layer_scale_out"]);
    b.node("residual_add", "Add", &["input_skip", "layer_scale_out"], &["output"]);
    b.output("output");
    b
}

/// The standard opset of every node of a built graph.
fn at_opset(mut b: Builder, opset: i64) -> Builder {
    for node in &mut b.graph.nodes {
        node.version = opset;
    }
    b
}

fn dims_of_value(g: &Graph, value: Option<u32>) -> Option<Vec<Dim>> {
    let ty = value.and_then(|v| g.value(v)).and_then(|v| v.ty.as_ref())?;
    ty.shape.as_ref().map(|s| s.dims().to_vec())
}

/// The original's `CheckMobileClipAttentionFusedGraph`.
fn check_packed_attention_fused(g: &Graph) {
    let expected = [
        (contrib("MultiHeadAttention"), 1),
        ("Gemm".to_string(), 1),
        ("Softmax".to_string(), 0),
        ("Squeeze".to_string(), 0),
        ("Split".to_string(), 1),
        ("MatMul".to_string(), 1),
        ("Transpose".to_string(), 2),
        ("Mul".to_string(), 1),
        ("Add".to_string(), 1),
    ];
    for (op, n) in &expected {
        assert_eq!(count(g, op), *n, "{op}");
    }
    let mha = g.nodes.iter().find(|n| n.op_type == "MultiHeadAttention").expect("the fused node");
    assert_eq!(mha.domain, CONTRIB);
    assert_eq!(mha.attribute("num_heads").and_then(crate::model::Attribute::as_int), Some(16));
    let Some(AttrValue::Float(scale)) = mha.attribute("scale").map(|a| a.value.clone()) else {
        panic!("a scale")
    };
    assert!((scale - 1.0 / 32f32.sqrt()).abs() < 1e-6);
    assert_eq!(mha.outputs.len(), 1);
    assert_eq!(dims_of_value(g, mha.outputs[0]).map(|d| d.len()), Some(3));
    let gemm = g.nodes.iter().find(|n| n.op_type == "Gemm").expect("a Gemm");
    assert_eq!(gemm.inputs.len(), 3);
    assert_eq!(gemm.outputs.len(), 1);
    assert_eq!(dims_of_value(g, gemm.inputs[0]).map(|d| d.len()), Some(2));
    assert_eq!(dims_of_value(g, gemm.outputs[0]).map(|d| d.len()), Some(2));
    let writer = g.nodes.iter().find(|n| n.outputs.contains(&gemm.inputs[0])).expect("a writer");
    assert_eq!(writer.op_type, "Reshape");
    let reader = g.nodes.iter().find(|n| n.inputs.contains(&gemm.outputs[0])).expect("a reader");
    assert_eq!(reader.op_type, "Reshape");
}

fn check_packed_attention(projection: Projection, opset: i64) {
    let b = at_opset(build_packed_attention(projection, DEFAULT_SHAPE, false, false), opset);
    let (mut g, mut w) = infer(b, opset);
    run_attention_fusion(&mut g, &mut w);
    check_packed_attention_fused(&g);
}

#[test]
fn attention_fusion_mobile_clip_mha_test() {
    check_packed_attention(Projection::MatMulAdd, 14);
}

#[test]
fn attention_fusion_mobile_clip_mha_current_opset_test() {
    check_packed_attention(Projection::MatMulAdd, MAX_STANDARD_OPSET);
}

#[test]
fn attention_fusion_mobile_clip_mha_projection_gemm_test() {
    check_packed_attention(Projection::GemmWithReshapes, 14);
}

#[test]
fn attention_fusion_mobile_clip_mha_projection_plain_gemm_test() {
    check_packed_attention(Projection::Gemm, 14);
}

/// The counts of the original's checks of a graph left unfused: operator, count.
fn check_counts(g: &Graph, expected: &[(&str, usize)]) {
    assert_eq!(count(g, &contrib("MultiHeadAttention")), 0);
    for (op, n) in expected {
        assert_eq!(count(g, op), *n, "{op}");
    }
}

/// The original's `CheckMobileClipAttentionUnfusedMatMulGraph`.
const UNFUSED_MATMUL: [(&str, usize); 9] = [
    ("Gemm", 0),
    ("Softmax", 1),
    ("Squeeze", 3),
    ("Split", 1),
    ("MatMul", 4),
    ("Transpose", 6),
    ("Reshape", 4),
    ("Mul", 2),
    ("Add", 2),
];

/// Every malformed copy of each graph the attention fusion takes is refused unchanged, or fused into a graph that
/// passes its checks (026 T374).
#[test]
fn attention_fusion_refuses_or_keeps_valid_every_malformed_graph() {
    let fuse = |g: &mut Graph, w: &mut Vec<Weight<'static>>| run_attention_fusion(g, w);
    let attention = contrib("Attention");
    let mha = contrib("MultiHeadAttention");
    let cases: Vec<(crate::optimize::mutation_tests::Build, &str)> = vec![
        (Box::new(|| load_graph(graph_file!("fusion/attention_int32_mask"))), &attention),
        (Box::new(|| load_graph(graph_file!("fusion/attention_symbolic_batch"))), &attention),
        (Box::new(|| load_graph(graph_file!("fusion/attention_mask_no_cast"))), &attention),
        (Box::new(|| load_graph(graph_file!("fusion/attention_distilbert"))), &attention),
        (Box::new(graphs::attention_past_unidir), &attention),
        (Box::new(graphs::attention_past_no_unidir), &attention),
        (Box::new(graphs::gpt2_past_mask_one_layer), &attention),
        (Box::new(graphs::gpt2_past_one_layer), &attention),
        (Box::new(graphs::gpt2_one_layer), &attention),
        (
            Box::new(|| {
                let b = build_packed_attention(Projection::MatMulAdd, DEFAULT_SHAPE, false, false);
                infer(at_opset(b, 14), 14)
            }),
            &mha,
        ),
        (
            Box::new(|| {
                let b = build_packed_attention(
                    Projection::GemmWithReshapes,
                    DEFAULT_SHAPE,
                    false,
                    false,
                );
                infer(at_opset(b, 14), 14)
            }),
            &mha,
        ),
    ];
    for (build, op) in &cases {
        let outcome = crate::optimize::mutation_tests::check_mutations(
            build.as_ref(),
            &fuse,
            &crate::optimize::mutation_tests::nodes_of(op),
            true,
        );
        assert!(outcome.refused > 0, "{outcome:?}");
    }
}

#[test]
fn attention_fusion_mobile_clip_mha_invalid_qkv_weight_shape_test() {
    let shape = ShapeConfig {
        input_channels: 512,
        hidden_size: 510,
        num_heads: 15,
        head_size: 34,
        qkv_weight_input_dim: 512,
    };
    let b = at_opset(build_packed_attention(Projection::MatMulAdd, shape, false, false), 14);
    let (mut g, mut w) = infer(b, 14);
    run_attention_fusion(&mut g, &mut w);
    check_counts(&g, &UNFUSED_MATMUL);
}

#[test]
fn attention_fusion_mobile_clip_mha_projection_gemm_non_default_attributes_test() {
    let b = build_packed_attention(Projection::GemmWithReshapes, DEFAULT_SHAPE, true, false);
    let (mut g, mut w) = infer(at_opset(b, 14), 14);
    run_attention_fusion(&mut g, &mut w);
    check_counts(
        &g,
        &[
            ("Gemm", 1),
            ("Softmax", 1),
            ("Squeeze", 3),
            ("Split", 1),
            ("MatMul", 3),
            ("Transpose", 6),
            ("Reshape", 6),
            ("Mul", 2),
            ("Add", 1),
        ],
    );
    let gemm = g.nodes.iter().find(|n| n.op_type == "Gemm").expect("a Gemm");
    assert_eq!(gemm.attribute("transB").and_then(crate::model::Attribute::as_int), Some(1));
}

/// A weight of a `MatMul` of the BERT attention changed to `f64`, or cut to half its bytes: the q, k and v weights
/// cannot be merged, so the attention stays; the output projection's does not take part.
#[test]
fn attention_fusion_refuses_projection_weights_it_cannot_merge() {
    type Change = fn(&mut Weight<'static>);
    let to_f64: Change = |weight| weight.dtype = DataType::F64;
    let halve: Change = |weight| {
        let half = weight.data.len() / 2;
        weight.data = weight.data[..half].to_vec().into();
    };
    for change in [to_f64, halve] {
        let tensors = {
            let (g, _) = load_graph(graph_file!("fusion/attention_int32_mask"));
            let weight_of = |n: &crate::model::Node| {
                let v = n.inputs.get(1).copied().flatten()?;
                g.initializers.iter().find(|i| i.value == v).map(|i| i.tensor as usize)
            };
            g.nodes
                .iter()
                .filter(|n| n.op_type == "MatMul")
                .filter_map(weight_of)
                .collect::<Vec<_>>()
        };
        let mut refused = 0;
        for &tensor in &tensors {
            let (mut g, mut w) = load_graph(graph_file!("fusion/attention_int32_mask"));
            change(&mut w[tensor]);
            run_attention_fusion(&mut g, &mut w);
            refused += usize::from(count(&g, &contrib("Attention")) == 0);
        }
        assert_eq!(refused, 3, "{tensors:?}");
    }
}

#[test]
fn attention_fusion_mobile_clip_mha_projection_rewrite_failure_leaves_graph_unfused_test() {
    let b = build_packed_attention(Projection::MatMulAdd, DEFAULT_SHAPE, false, true);
    let (mut g, mut w) = infer(at_opset(b, 14), 14);
    run_attention_fusion(&mut g, &mut w);
    check_counts(&g, &UNFUSED_MATMUL);
}
