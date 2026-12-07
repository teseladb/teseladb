// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of `MatmulBNFusion` and `MatMulAddFusion` (026 T287, FR-126, FR-128), with its graphs of
//! `test/testdata/transform` and the graphs it builds. Each case checks the graph the fusion leaves.

use super::elimination_tests::{count, infer, load_declared, load_graph, value_name, weight_read};
use super::fusion::{MatMulAddFusion, MatmulBNFusion};
use crate::model::{Graph, Node, Value, Weight};
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::{GraphTransformer, RuleBasedTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::{DataType, Dim};

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run(transformer: &dyn GraphTransformer, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(&[transformer], graph, weights, STEPS).expect("the transformer applies");
}

fn run_matmul_bn(graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let mut t = RuleBasedTransformer::new("RuleTransformerL1");
    t.register(Box::new(MatmulBNFusion));
    run(&t, graph, weights);
}

fn ops(g: &Graph) -> (usize, usize, usize) {
    (count(g, "BatchNormalization"), count(g, "MatMul"), count(g, "Gemm"))
}

fn output_of(g: &Graph, op: &str) -> String {
    let node = g.nodes.iter().find(|n| n.op_type == op).expect("the node");
    value_name(g, node.outputs[0]).to_string()
}

/// Runs MatmulBNFusion on a graph and checks it leaves one Gemm that writes the MatMul's output, or the
/// normalization's when `bn_output` (the fusion with nothing in between).
fn matmul_bn_fuses(mut g: Graph, mut w: Vec<Weight<'static>>, bn_output: bool) {
    let expected = output_of(&g, if bn_output { "BatchNormalization" } else { "MatMul" });
    run_matmul_bn(&mut g, &mut w);
    assert_eq!(ops(&g), (0, 0, 1));
    assert_eq!(output_of(&g, "Gemm"), expected);
}

fn matmul_bn_does_not_fuse(mut g: Graph, mut w: Vec<Weight<'static>>) {
    run_matmul_bn(&mut g, &mut w);
    assert_eq!(ops(&g), (1, 1, 0));
}

fn bn_index(g: &Graph) -> usize {
    g.nodes.iter().position(|n| n.op_type == "BatchNormalization").expect("the normalization")
}

#[test]
fn fuse_matmul_bn_with_in_between_nodes() {
    let (g, w) = load_graph(graph_file!("fuse-matmul-bn-with-reshape"));
    matmul_bn_fuses(g, w, false);
}

#[test]
fn fuse_matmul_bn_with_empty_optional_output_with_in_between_nodes() {
    let (mut g, w) = load_graph(graph_file!("fuse-matmul-bn-with-reshape"));
    let bn = bn_index(&g);
    g.nodes[bn].outputs.push(None);
    matmul_bn_fuses(g, w, false);
}

#[test]
fn fuse_matmul_bn_with_optional_output_with_in_between_nodes() {
    let (mut g, w) = load_graph(graph_file!("fuse-matmul-bn-with-reshape"));
    g.values.push(Value { name: "bn_optional_output".to_string(), ty: None });
    let id = u32::try_from(g.values.len() - 1).expect("an index");
    let bn = bn_index(&g);
    g.nodes[bn].outputs.push(Some(id));
    matmul_bn_does_not_fuse(g, w);
}

#[test]
fn fuse_matmul_bn_directly() {
    let (g, w) = load_graph(graph_file!("fuse-matmul-bn-directly"));
    matmul_bn_fuses(g, w, true);
}

/// The first input of the MatMul is of three dimensions, which a Gemm does not take. The file declares the
/// normalization's output of two, which the inference refuses: the graph keeps the types it declares.
#[test]
fn do_not_apply_fuse_matmul_bn_directly() {
    let (g, w) = load_declared(graph_file!("fuse-matmul-bn-directly-dont-fuse"));
    matmul_bn_does_not_fuse(g, w);
}

#[test]
fn fuse_matmul_bn_with_only_reshape() {
    let (g, w) = load_graph(graph_file!("fuse-matmul-bn-only-reshape"));
    matmul_bn_fuses(g, w, false);
}

#[test]
fn fuse_matmul_bn_with_only_transpose() {
    let (g, w) = load_graph(graph_file!("fuse-matmul-bn-only-transpose"));
    matmul_bn_fuses(g, w, false);
}

#[test]
fn fuse_matmul_bn_without_batch_normalization() {
    let (g, mut w) = load_graph(graph_file!("fuse-matmul-bn-only-transpose"));
    let bn = bn_index(&g);
    let mut editor = Editor::new(g);
    // The original's `CanRemoveNode` refuses the BatchNormalization: it just goes.
    assert_eq!(editor.removable_node(bn), None);
    editor.remove_node(bn);
    let mut g = editor.into_graph();
    run_matmul_bn(&mut g, &mut w);
    assert_eq!(count(&g, "MatMul"), 1);
}

#[test]
fn fuse_matmul_bn_with_non_ignorable_node() {
    let (g, w) = load_graph(graph_file!("fuse-matmul-bn-non-ignorable-node"));
    matmul_bn_does_not_fuse(g, w);
}

/// The weights of the Gemm: with `s = scale / sqrt(var + epsilon)` = [2, 3], each column of B is scaled by its `s`
/// and the bias is `bias - mean * s`.
#[test]
fn matmul_bn_fusion_computes_the_gemm_weights() {
    const OPSET: i64 = 15;
    let mut b = Builder::named("matmul_bn");
    b.input("x", ty(DataType::F32, &[3, 2]));
    b.f32_weight("b", &[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    b.f32_weight("scale", &[2], &[4.0, 6.0]);
    b.f32_weight("bias", &[2], &[1.0, 1.0]);
    b.f32_weight("mean", &[2], &[0.5, 1.0]);
    b.f32_weight("var", &[2], &[3.0, 3.0]);
    b.node_in("", OPSET, "matmul", "MatMul", &["x", "b"], &["matmul_out"]);
    let bn = b.node_in(
        "",
        OPSET,
        "bn",
        "BatchNormalization",
        &["matmul_out", "scale", "bias", "mean", "var"],
        &["y"],
    );
    b.attribute(bn, "epsilon", crate::model::AttrValue::Float(1.0));
    b.output("y");
    let (mut g, mut w) = infer(b, OPSET);
    run_matmul_bn(&mut g, &mut w);
    let gemm: &Node = &g.nodes.iter().find(|n| n.op_type == "Gemm").expect("the Gemm").clone();
    assert_eq!(value_name(&g, gemm.inputs[0]), "x");
    assert_eq!(value_name(&g, gemm.outputs[0]), "y");
    assert_eq!(weight_read(&g, &w, gemm, 1).2, [2.0, 6.0, 6.0, 12.0]);
    assert_eq!(weight_read(&g, &w, gemm, 2).2, [0.0, -2.0]);
}

fn ops_add(g: &Graph) -> (usize, usize, usize) {
    (count(g, "MatMul"), count(g, "Add"), count(g, "Gemm"))
}

fn run_matmul_add(graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    run(&MatMulAddFusion::default(), graph, weights);
}

#[test]
fn matmul_add_fusion_two_input() {
    let (mut g, mut w) = load_graph(graph_file!("matmul_add_2input"));
    run_matmul_add(&mut g, &mut w);
    assert_eq!(ops_add(&g), (0, 0, 1));
}

#[test]
fn matmul_add_fusion_three_input() {
    let (mut g, mut w) = load_graph(graph_file!("matmul_add_3input"));
    run_matmul_add(&mut g, &mut w);
    assert_eq!(ops_add(&g), (0, 0, 1));
}

fn dims_of(g: &Graph, value: Option<u32>) -> Vec<Dim> {
    let ty = g.value(value.expect("a value")).and_then(|v| v.ty.clone()).expect("a type");
    ty.shape.expect("a shape").dims().to_vec()
}

/// Checks the two Reshapes around the Gemm: the input one writes `input`, the output one `output`.
fn reshapes_are(g: &Graph, input: &[usize], output: &[usize]) {
    assert_eq!(count(g, "Reshape"), 2);
    let dims = |d: &[usize]| d.iter().map(|&v| Dim::Value(v)).collect::<Vec<_>>();
    for node in g.nodes.iter().filter(|n| n.op_type == "Reshape") {
        let expected = if node.name.contains("gemm_input") { input } else { output };
        assert_eq!(dims_of(g, node.outputs[0]), dims(expected), "{}", node.name);
    }
}

#[test]
fn matmul_add_fusion_three_input_with_1d() {
    let (mut g, mut w) = load_graph(graph_file!("matmul_add_3input_1d"));
    run_matmul_add(&mut g, &mut w);
    assert_eq!(ops_add(&g), (0, 0, 1));
    reshapes_are(&g, &[1, 4], &[3]);
}

/// [M, K] * [K, N] + [1, 4] does not fuse: [1, 4] does not broadcast one way.
#[test]
fn matmul_add_fusion_not_broadcastable() {
    let (mut g, mut w) = load_graph(graph_file!("matmul_add_not_broadcastable"));
    run_matmul_add(&mut g, &mut w);
    assert_eq!(ops_add(&g), (1, 1, 0));
}

#[test]
fn matmul_add_fusion_missing_shape() {
    let (mut g, mut w) = load_graph(graph_file!("matmul_add_missing_shape"));
    run_matmul_add(&mut g, &mut w);
    assert_eq!(ops_add(&g), (1, 1, 0));
}

#[test]
fn matmul_add_fusion_need_reshape_3d() {
    let mut b = Builder::named("matmul_add");
    b.input("input", ty(DataType::F32, &[8, 16, 32]));
    b.input("weight", ty(DataType::F32, &[32, 768]));
    b.input("bias", ty(DataType::F32, &[768]));
    b.node_in("", 18, "matmul", "MatMul", &["input", "weight"], &["matmul_out"]);
    b.node_in("", 18, "add", "Add", &["matmul_out", "bias"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, 18);
    assert_eq!(ops_add(&g), (1, 1, 0));
    run_matmul_add(&mut g, &mut w);
    assert_eq!(ops_add(&g), (0, 0, 1));
    reshapes_are(&g, &[8 * 16, 32], &[8, 16, 768]);
}

/// Seven of the eleven pairs of the graph are outside the attention pattern and fuse; with the pattern not kept,
/// all eleven fuse.
#[test]
fn matmul_add_fusion_preserve_attention_pattern() {
    let (mut g, mut w) = load_graph(graph_file!("matmul_add_from_attention"));
    let (matmuls, adds, gemms) = ops_add(&g);
    run(&MatMulAddFusion { preserve_attention_pattern: true }, &mut g, &mut w);
    assert_eq!(ops_add(&g), (matmuls - 7, adds - 7, gemms + 7));
    run(&MatMulAddFusion { preserve_attention_pattern: false }, &mut g, &mut w);
    assert_eq!(ops_add(&g), (matmuls - 11, adds - 11, gemms + 11));
}

/// The fusion applies at the newest opset the executor knows.
#[test]
fn matmul_add_fusion_current_opset() {
    let opset = crate::onnx::MAX_STANDARD_OPSET;
    let mut b = Builder::named("matmul_add");
    b.input("input", ty(DataType::F32, &[2, 64]));
    b.f32_weight("weights", &[64, 32], &[0.5; 64 * 32]);
    b.f32_weight("bias", &[32], &[0.25; 32]);
    b.node_in("", opset, "matmul", "MatMul", &["input", "weights"], &["matmul_out"]);
    b.node_in("", opset, "add", "Add", &["matmul_out", "bias"], &["output"]);
    b.output("output");
    let (mut g, mut w) = infer(b, opset);
    run_matmul_add(&mut g, &mut w);
    assert_eq!(ops_add(&g), (0, 0, 1));
}
