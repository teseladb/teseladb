// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of the basic fusions (026 T287, FR-126, FR-128), with its graphs of
//! `test/testdata/transform/fusion` where it reads one and its built graphs where it builds them. Each case checks the
//! graph the fusion leaves; running the graphs before and after is the optimization pipeline's (T296). The original's
//! `ReluClip6Fusion` builds its graph for opset 6, older than the opsets the executor loads: here it is built for
//! opset 10, whose Relu and Clip are those of opset 6.

use super::elimination_tests::weight_read;
use super::elimination_tests::{count, infer, load_graph, load_single, value_name};
use super::fusion::{
    DivMulFusion, FuseReluClip, GemmSumFusion, GemmTransposeFusion, NotWhereFusion,
};
use crate::model::{AttrValue, Graph, Node, Weight};
use crate::optimize::rule::{RewriteRule, RuleBasedTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run_rule(rule: Box<dyn RewriteRule>, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let mut t = RuleBasedTransformer::new("RuleTransformer1");
    t.register(rule);
    apply_transformers(&[&t], graph, weights, STEPS).expect("the transformer applies");
}

#[test]
fn div_mul_fusion() {
    // The graph is of half precision: the importer turns it into single precision before it optimizes.
    let (mut g, mut w) = load_single(graph_file!("div_mul"));
    assert_eq!((count(&g, "Div"), count(&g, "Mul")), (5, 5));
    run_rule(Box::new(DivMulFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Div"), count(&g, "Mul")), (5, 2));
}

/// The graph of `Div(A, X)` then `Mul(div, Y)`, A a weight of `dims` and `values`, as the original's
/// `DivMulFusion_ZeroElementInitializer` and `DivMulFusion_MultiElementInitializer` build it.
fn div_mul_graph(dims: &[usize], values: &[f32]) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("div_mul");
    b.input("X", ty(DataType::F32, &[1]));
    b.input("Y", ty(DataType::F32, &[1]));
    b.f32_weight("A", dims, values);
    b.node("div", "Div", &["A", "X"], &["div_out"]);
    b.node("mul", "Mul", &["div_out", "Y"], &["Z"]);
    b.output("Z");
    infer(b, 13)
}

#[test]
fn div_mul_fusion_zero_element_initializer() {
    let (mut g, mut w) = div_mul_graph(&[0], &[]);
    run_rule(Box::new(DivMulFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Div"), count(&g, "Mul")), (1, 1));
}

#[test]
fn div_mul_fusion_multi_element_initializer() {
    let (mut g, mut w) = div_mul_graph(&[2], &[1.0, 1.0]);
    run_rule(Box::new(DivMulFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Div"), count(&g, "Mul")), (1, 1));
}

/// The fused Div divides the other input of the Mul by the input of the Div and writes the output of the Mul.
#[test]
fn div_mul_fusion_rewires_the_div() {
    let (mut g, mut w) = div_mul_graph(&[], &[1.0]);
    run_rule(Box::new(DivMulFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Div"), count(&g, "Mul")), (1, 0));
    let div = &g.nodes[0];
    let reads: Vec<&str> = div.inputs.iter().map(|&v| value_name(&g, v)).collect();
    assert_eq!(reads, ["Y", "X"]);
    assert_eq!(value_name(&g, div.outputs[0]), "Z");
}

#[test]
fn not_where_fusion() {
    let (mut g, mut w) = load_graph(graph_file!("not_where"));
    assert_eq!((count(&g, "Not"), count(&g, "Where")), (4, 5));
    run_rule(Box::new(NotWhereFusion), &mut g, &mut w);
    // A Not that is a graph output or has a consumer that is not a Where stays.
    assert_eq!((count(&g, "Not"), count(&g, "Where")), (1, 5));
}

/// The Where reads the input of the Not and its two values swapped.
#[test]
fn not_where_fusion_swaps_the_values() {
    let mut b = Builder::named("not_where");
    b.input("cond", ty(DataType::Bool, &[2]));
    b.input("a", ty(DataType::F32, &[2]));
    b.input("b", ty(DataType::F32, &[2]));
    b.node("not", "Not", &["cond"], &["not_out"]);
    b.node("where1", "Where", &["not_out", "a", "b"], &["y1"]);
    b.node("where2", "Where", &["not_out", "b", "a"], &["y2"]);
    b.output("y1");
    b.output("y2");
    let (mut g, mut w) = infer(b, 16);
    run_rule(Box::new(NotWhereFusion), &mut g, &mut w);
    assert_eq!(count(&g, "Not"), 0);
    let reads: Vec<Vec<&str>> =
        g.nodes.iter().map(|n| n.inputs.iter().map(|&v| value_name(&g, v)).collect()).collect();
    assert_eq!(reads, [["cond", "b", "a"], ["cond", "a", "b"]]);
}

#[test]
fn relu_clip6_fusion() {
    const OPSET: i64 = 10;
    let mut b = Builder::named("relu_clip6");
    for (i, min) in [0.0f32, 1.0, -1.0].into_iter().enumerate() {
        let (input, relu, clip) =
            (format!("input{i}"), format!("relu{i}_out"), format!("clip{i}_out"));
        b.input(&input, ty(DataType::F32, &[1]));
        b.node_in("", OPSET, &format!("relu{i}"), "Relu", &[&input], &[&relu]);
        let node = b.node_in("", OPSET, &format!("clip{i}"), "Clip", &[&relu], &[&clip]);
        b.attribute(node, "min", AttrValue::Float(min));
        b.attribute(node, "max", AttrValue::Float(1.0));
        b.output(&clip);
    }
    let (mut g, mut w) = infer(b, OPSET);
    assert_eq!(count(&g, "Relu"), 3);
    run_rule(Box::new(FuseReluClip), &mut g, &mut w);
    assert_eq!(count(&g, "Relu"), 0);
    for clip in g.nodes.iter().filter(|n| n.op_type == "Clip") {
        let Some(AttrValue::Float(min)) = clip.attribute("min").map(|a| &a.value) else {
            panic!("a min")
        };
        assert!(*min >= 0.0, "{}: {min}", clip.name);
    }
}

/// The original's `ReluClip11Fusion`, its float16 minimum in single precision (the executor's types have no float16).
#[test]
fn relu_clip11_fusion() {
    let mut b = Builder::named("relu_clip11");
    for i in 0..4 {
        b.input(&format!("input{i}"), ty(DataType::F32, &[1]));
    }
    b.input("min_input_0", ty(DataType::F32, &[]));
    b.f32_weight("min_input_1", &[], &[-1.0]);
    b.f32_weight("min_input_2", &[], &[1.0]);
    let mins = ["min_input_0", "min_input_1", "min_input_2", ""];
    for (i, min) in mins.iter().enumerate() {
        b.node_in(
            "",
            11,
            &format!("relu{i}"),
            "Relu",
            &[&format!("input{i}")],
            &[&format!("relu{i}_out")],
        );
        let relu_out = format!("relu{i}_out");
        let inputs: Vec<&str> = if min.is_empty() { vec![&relu_out] } else { vec![&relu_out, min] };
        b.node_in("", 11, &format!("clip{i}"), "Clip", &inputs, &[&format!("clip{i}_out")]);
        b.output(&format!("clip{i}_out"));
    }
    let (mut g, mut w) = infer(b, 11);
    assert_eq!(count(&g, "Relu"), 4);
    run_rule(Box::new(FuseReluClip), &mut g, &mut w);
    let relus: Vec<&str> =
        g.nodes.iter().filter(|n| n.op_type == "Relu").map(|n| n.name.as_str()).collect();
    assert_eq!(relus, ["relu0"], "all except the first Relu are fused");
    for clip in g.nodes.iter().filter(|n| n.op_type == "Clip") {
        match clip.name.as_str() {
            "clip0" => assert_eq!(value_name(&g, clip.inputs[1]), "min_input_0"),
            "clip1" | "clip3" => assert_eq!(weight_read(&g, &w, clip, 1).2, [0.0]),
            "clip2" => assert_eq!(weight_read(&g, &w, clip, 1), ("min_input_2", 0, vec![1.0])),
            other => panic!("unexpected node {other}"),
        }
    }
}

/// What a Gemm is: the names it reads, `transA`, `transB`, `alpha` and `beta`, the defaults of its schema for those it
/// has not.
fn gemm_of(g: &Graph, node: &Node) -> (Vec<String>, bool, bool, f32, f32) {
    let int =
        |name: &str| matches!(node.attribute(name).map(|a| &a.value), Some(AttrValue::Int(1)));
    let float = |name: &str| match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Float(f)) => *f,
        _ => 1.0,
    };
    let reads = node.inputs.iter().map(|&v| value_name(g, v).to_string()).collect();
    (reads, int("transA"), int("transB"), float("alpha"), float("beta"))
}

fn only_gemm(g: &Graph) -> &Node {
    let gemms: Vec<&Node> = g.nodes.iter().filter(|n| n.op_type == "Gemm").collect();
    assert_eq!(gemms.len(), 1);
    gemms[0]
}

fn gemm_named<'g>(g: &'g Graph, name: &str) -> &'g Node {
    g.nodes.iter().find(|n| n.name == name).expect("the fused Gemm")
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

/// Runs GemmSumFusion on a graph of the original and checks it fuses into one Gemm that reads A, B and C and writes
/// `output`, with `transB` and `alpha`.
fn gemm_sum_fuses(bytes: &'static [u8], trans_b: bool, alpha: f32) {
    let (mut g, mut w) = load_graph(bytes);
    assert_eq!((count(&g, "Sum"), count(&g, "Gemm"), g.nodes.len()), (1, 1, 2));
    run_rule(Box::new(GemmSumFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Sum"), count(&g, "Gemm"), g.nodes.len()), (0, 1, 1));
    let gemm = only_gemm(&g);
    assert_eq!(gemm_of(&g, gemm), (names(&["A", "B", "C"]), false, trans_b, alpha, 1.0));
    assert_eq!(gemm.outputs.iter().map(|&v| value_name(&g, v)).collect::<Vec<_>>(), ["output"]);
}

#[test]
fn gemm_sum_fusion_basic() {
    gemm_sum_fuses(graph_file!("gemm_sum_basic"), false, 1.0);
}

#[test]
fn gemm_sum_fusion_attributes() {
    gemm_sum_fuses(graph_file!("gemm_sum_attributes"), true, 3.5);
}

#[test]
fn gemm_sum_fusion_broadcast() {
    gemm_sum_fuses(graph_file!("gemm_sum_fusion_broadcast"), false, 1.0);
}

#[test]
fn gemm_sum_fusion_internal_nodes() {
    let (mut g, mut w) = load_graph(graph_file!("gemm_sum_internal_nodes"));
    let ops = |g: &Graph| (count(g, "Sum"), count(g, "Gemm"), count(g, "Identity"), g.nodes.len());
    assert_eq!(ops(&g), (1, 1, 4, 6));
    run_rule(Box::new(GemmSumFusion), &mut g, &mut w);
    assert_eq!(ops(&g), (0, 1, 4, 5));
    let gemm = only_gemm(&g);
    assert_eq!(gemm_of(&g, gemm), (names(&["tp0", "tp1", "tp3"]), false, false, 1.0, 1.0));
    assert_eq!(value_name(&g, gemm.outputs[0]), "tp4");
}

/// Runs GemmSumFusion on a graph the fusion leaves as it is: the Gemm reads `gemm_reads` and the Sum reads
/// `sum_reads` after the Gemm's output and writes `output`.
fn gemm_sum_does_not_fuse(bytes: &'static [u8], gemm_reads: &[&str], sum_reads: &[&str]) {
    let (mut g, mut w) = load_graph(bytes);
    run_rule(Box::new(GemmSumFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Sum"), count(&g, "Gemm"), g.nodes.len()), (1, 1, 2));
    assert_eq!(gemm_of(&g, only_gemm(&g)).0, names(gemm_reads));
    let sum = g.nodes.iter().find(|n| n.op_type == "Sum").expect("the Sum");
    let reads: Vec<&str> = sum.inputs[1..].iter().map(|&v| value_name(&g, v)).collect();
    assert_eq!(reads, sum_reads);
    assert_eq!(value_name(&g, sum.outputs[0]), "output");
}

#[test]
fn gemm_sum_fusion_no_fusion_c_used() {
    gemm_sum_does_not_fuse(graph_file!("gemm_sum_no_fusion_c_used"), &["A", "B", "C"], &["D"]);
}

#[test]
fn gemm_sum_fusion_no_fusion_sum_multiple_inputs() {
    let bytes = graph_file!("gemm_sum_no_fusion_sum_multiple_inputs");
    gemm_sum_does_not_fuse(bytes, &["A", "B"], &["C", "D"]);
}

#[test]
fn gemm_sum_fusion_no_fusion_broadcast_failure() {
    let bytes = graph_file!("gemm_sum_no_fusion_broadcast_failure");
    gemm_sum_does_not_fuse(bytes, &["A", "B"], &["C"]);
}

#[test]
fn gemm_sum_fusion_no_fusion_original_gemm_output_used() {
    let bytes = graph_file!("gemm_sum_no_fusion_original_gemm_output_used");
    gemm_sum_does_not_fuse(bytes, &["A", "B"], &["C"]);
}

/// Runs GemmTransposeFusion on a graph of the original with `transposes` Transpose nodes and one Gemm, and checks the
/// Transposes are all fused and what the Gemm is then.
fn gemm_transpose_fuses(bytes: &'static [u8], transposes: usize, expected: (&[&str], bool, bool)) {
    let (mut g, mut w) = load_graph(bytes);
    assert_eq!((count(&g, "Transpose"), count(&g, "Gemm")), (transposes, 1));
    run_rule(Box::new(GemmTransposeFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Transpose"), count(&g, "Gemm")), (0, 1));
    let (reads, trans_a, trans_b, _, _) = gemm_of(&g, only_gemm(&g));
    assert_eq!(
        (reads[..2].to_vec(), trans_a, trans_b),
        (names(expected.0), expected.1, expected.2)
    );
}

/// (A')'B' = AB'
#[test]
fn gemm_transpose_fusion_2_inputs() {
    let bytes = graph_file!("gemm_transpose_2inputs_transposed");
    gemm_transpose_fuses(bytes, 2, (&["A", "B"], false, true));
}

/// (A'B)' = B'A
#[test]
fn gemm_transpose_fusion_output() {
    let bytes = graph_file!("gemm_transpose_output_transposed");
    gemm_transpose_fuses(bytes, 1, (&["B", "A"], true, false));
}

/// ((A')'B')' = BA'
#[test]
fn gemm_transpose_fusion_input_output() {
    let bytes = graph_file!("gemm_transpose_inputs_output_transposed");
    gemm_transpose_fuses(bytes, 3, (&["B", "A"], false, true));
}

/// (A'(B'))' = BA
#[test]
fn gemm_transpose_fusion_input_output_2() {
    let bytes = graph_file!("gemm_transpose_inputs_output_transposed_2");
    gemm_transpose_fuses(bytes, 2, (&["B", "A"], false, false));
}

/// (A')'B' = AB' where the Transpose has a reader that is not a Gemm: it stays.
#[test]
fn gemm_transpose_fusion_2_outputs_from_transpose() {
    let (mut g, mut w) = load_graph(graph_file!("gemm_transpose_2outputs_from_transpose"));
    let ops = |g: &Graph| (count(g, "Transpose"), count(g, "Gemm"), count(g, "Identity"));
    assert_eq!(ops(&g), (2, 1, 1));
    run_rule(Box::new(GemmTransposeFusion), &mut g, &mut w);
    assert_eq!(ops(&g), (1, 1, 1));
    let (reads, trans_a, trans_b, _, _) = gemm_of(&g, gemm_named(&g, "Gemm/GemmTransposeFusion/"));
    assert_eq!((reads[..2].to_vec(), trans_a, trans_b), (names(&["tp0", "B"]), true, true));
}

/// (A')'B' = AB' and (B')'C = BC where the Transpose of B has two Gemm readers.
#[test]
fn gemm_transpose_fusion_2_outputs_from_transpose_to_2_gemms() {
    let bytes = graph_file!("gemm_transpose_2outputs_from_transpose_to_2gemms");
    let (mut g, mut w) = load_graph(bytes);
    let ops = |g: &Graph| (count(g, "Transpose"), count(g, "Gemm"), count(g, "Identity"));
    assert_eq!(ops(&g), (2, 2, 1));
    run_rule(Box::new(GemmTransposeFusion), &mut g, &mut w);
    assert_eq!(ops(&g), (1, 2, 1));
    let (reads, trans_a, trans_b, _, _) = gemm_of(&g, gemm_named(&g, "Gemm1/GemmTransposeFusion/"));
    assert_eq!((reads[..2].to_vec(), trans_a, trans_b), (names(&["tp0", "B"]), true, true));
    let (reads, trans_a, trans_b, _, _) = gemm_of(&g, gemm_named(&g, "Gemm2/GemmTransposeFusion/"));
    assert_eq!((reads[..2].to_vec(), trans_a, trans_b), (names(&["B", "C"]), false, false));
}

#[test]
fn relu_clip11_fusion_gh_issue_9753() {
    let (mut g, mut w) = load_graph(graph_file!("relu_clip_fusion_gh_issue_9753"));
    assert_eq!((count(&g, "Relu"), count(&g, "Clip")), (1, 1));
    run_rule(Box::new(FuseReluClip), &mut g, &mut w);
    assert_eq!((count(&g, "Relu"), count(&g, "Clip")), (0, 1));
}
