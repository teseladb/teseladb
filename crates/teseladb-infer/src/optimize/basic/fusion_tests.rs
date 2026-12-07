// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of the basic fusions (026 T287, FR-126, FR-128), with its graphs of
//! `test/testdata/transform/fusion` where it reads one and its built graphs where it builds them. Each case checks the
//! graph the fusion leaves; running the graphs before and after is the optimization pipeline's (T296). The original's
//! `ReluClip6Fusion` builds its graph for opset 6, older than the opsets the executor loads: here it is built for
//! opset 10, whose Relu and Clip are those of opset 6.

use super::elimination::UnsqueezeElimination;
use super::elimination_tests::weight_read;
use super::elimination_tests::{count, infer, load_graph, load_single, value_name};
use super::fusion::{
    ConvAddFusion, ConvBNFusion, ConvMulFusion, DivMulFusion, FuseReluClip, GemmSumFusion,
    GemmTransposeFusion, NotWhereFusion,
};
use crate::model::{AttrValue, Graph, Node, Value, Weight};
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

/// A Gemm with `transA`, `transB`, `alpha` and `beta` as given.
fn gemm_node(b: &mut Builder, inputs: &[&str], output: &str, attributes: (i64, i64, f32, f32)) {
    let (trans_a, trans_b, alpha, beta) = attributes;
    let gemm = b.node("gemm", "Gemm", inputs, &[output]);
    b.attribute(gemm, "transA", AttrValue::Int(trans_a));
    b.attribute(gemm, "transB", AttrValue::Int(trans_b));
    b.attribute(gemm, "alpha", AttrValue::Float(alpha));
    b.attribute(gemm, "beta", AttrValue::Float(beta));
}

fn transpose_node(b: &mut Builder, input: &str, output: &str, perm: &[i64]) {
    let t = b.node(&format!("transpose_{output}"), "Transpose", &[input], &[output]);
    b.attribute(t, "perm", AttrValue::Ints(perm.to_vec()));
}

#[test]
fn gemm_transpose_fusion_keeps_the_nodes_the_graph_returns() {
    let mut b = Builder::named("gemm_transpose_returned");
    b.input("A", ty(DataType::F32, &[3, 4]));
    b.input("B", ty(DataType::F32, &[5, 3]));
    transpose_node(&mut b, "A", "a_t", &[1, 0]);
    transpose_node(&mut b, "B", "b_t", &[1, 0]);
    gemm_node(&mut b, &["a_t", "b_t"], "gemm_output", (0, 0, 1.0, 1.0));
    transpose_node(&mut b, "gemm_output", "output", &[1, 0]);
    for output in ["output", "a_t", "gemm_output"] {
        b.output(output);
    }
    let (mut g, mut w) = infer(b, 13);
    run_rule(Box::new(GemmTransposeFusion), &mut g, &mut w);
    // The Transpose of A and the Gemm write graph outputs: the first stays, and the Transpose after the Gemm is not
    // folded into it. The Transpose of B goes.
    assert_eq!((count(&g, "Transpose"), count(&g, "Gemm")), (2, 1));
    let (reads, trans_a, trans_b, _, _) = gemm_of(&g, only_gemm(&g));
    assert_eq!((reads, trans_a, trans_b), (names(&["A", "B"]), true, true));
}

#[test]
fn gemm_transpose_fusion_does_not_fuse_identity_transpose() {
    let mut b = Builder::named("gemm_identity_transpose");
    b.input("input", ty(DataType::F32, &[3, 4]));
    b.input("weight", ty(DataType::F32, &[4, 5]));
    transpose_node(&mut b, "weight", "transposed_weight", &[0, 1]);
    gemm_node(&mut b, &["input", "transposed_weight"], "output", (0, 0, 1.0, 1.0));
    b.output("output");
    let (mut g, mut w) = infer(b, 13);
    run_rule(Box::new(GemmTransposeFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Transpose"), count(&g, "Gemm")), (1, 1));
    assert_eq!(gemm_of(&g, only_gemm(&g)).0, names(&["input", "transposed_weight"]));
}

#[test]
fn gemm_transpose_fusion_does_not_fuse_identity_transpose_at_output() {
    let mut b = Builder::named("gemm_identity_transpose_output");
    b.input("A", ty(DataType::F32, &[4, 3]));
    b.input("B", ty(DataType::F32, &[4, 5]));
    gemm_node(&mut b, &["A", "B"], "gemm_output", (1, 0, 2.0, 3.0));
    transpose_node(&mut b, "gemm_output", "output", &[0, 1]);
    b.output("output");
    let (mut g, mut w) = infer(b, 13);
    run_rule(Box::new(GemmTransposeFusion), &mut g, &mut w);
    assert_eq!((count(&g, "Transpose"), count(&g, "Gemm")), (1, 1));
    assert_eq!(gemm_of(&g, only_gemm(&g)), (names(&["A", "B"]), true, false, 2.0, 3.0));
}

#[test]
fn gemm_transpose_fusion_preserves_identity_output_when_fusing_input() {
    for transpose_input_b in [false, true] {
        let mut b = Builder::named("gemm_identity_output");
        b.input("A", ty(DataType::F32, if transpose_input_b { &[3, 4] } else { &[4, 3] }));
        b.input("B", ty(DataType::F32, if transpose_input_b { &[5, 4] } else { &[4, 5] }));
        transpose_node(&mut b, if transpose_input_b { "B" } else { "A" }, "transposed", &[1, 0]);
        let inputs = if transpose_input_b { ["A", "transposed"] } else { ["transposed", "B"] };
        gemm_node(&mut b, &inputs, "gemm_output", (0, 0, 2.0, 3.0));
        transpose_node(&mut b, "gemm_output", "output", &[0, 1]);
        b.output("output");
        let (mut g, mut w) = infer(b, 13);
        run_rule(Box::new(GemmTransposeFusion), &mut g, &mut w);
        assert_eq!((count(&g, "Transpose"), count(&g, "Gemm")), (1, 1), "{transpose_input_b}");
        let want = (names(&["A", "B"]), !transpose_input_b, transpose_input_b, 2.0, 3.0);
        assert_eq!(gemm_of(&g, only_gemm(&g)), want, "{transpose_input_b}");
        let transpose = g.nodes.iter().find(|n| n.op_type == "Transpose").expect("the Transpose");
        assert_eq!(
            transpose.attribute("perm").map(|a| &a.value),
            Some(&AttrValue::Ints(vec![0, 1]))
        );
        assert!(g.outputs.iter().any(|&o| transpose.outputs.contains(&Some(o))));
    }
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

fn conv_rules(rules: Vec<Box<dyn RewriteRule>>, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let mut t = RuleBasedTransformer::new("RuleTransformer1");
    for rule in rules {
        t.register(rule);
    }
    apply_transformers(&[&t], graph, weights, STEPS).expect("the transformer applies");
}

#[test]
fn fuse_conv_mul_no_bias() {
    let (mut g, mut w) = load_graph(graph_file!("fuse-conv-mul-no-bias"));
    conv_rules(vec![Box::new(UnsqueezeElimination), Box::new(ConvMulFusion)], &mut g, &mut w);
    assert_eq!((count(&g, "Mul"), count(&g, "Unsqueeze")), (0, 0));
}

#[test]
fn fuse_conv_add_no_bias() {
    let (mut g, mut w) = load_graph(graph_file!("fuse-conv-add-no-bias"));
    conv_rules(vec![Box::new(UnsqueezeElimination), Box::new(ConvAddFusion)], &mut g, &mut w);
    assert_eq!((count(&g, "Add"), count(&g, "Unsqueeze")), (0, 0));
}

/// The weights of the Conv and the Add are graph inputs too, so they are not constants: nothing is fused.
#[test]
fn negative_fuse_conv_add_no_bias() {
    let (mut g, mut w) = load_graph(graph_file!("negative-fuse-conv-add-no-bias"));
    conv_rules(vec![Box::new(UnsqueezeElimination), Box::new(ConvAddFusion)], &mut g, &mut w);
    assert_ne!(count(&g, "Add"), 0);
    assert_ne!(count(&g, "Unsqueeze"), 0);
}

/// The original adds a missing optional output to the normalization first; the fusion still applies.
#[test]
fn fuse_conv_bn_no_bias() {
    let (mut g, mut w) = load_graph(graph_file!("fuse-conv-bn-no-bias"));
    let bn = g.nodes.iter_mut().find(|n| n.op_type == "BatchNormalization").expect("the BN");
    bn.outputs.push(None);
    let bn_output = bn.outputs[0];
    let bn_output_name = value_name(&g, bn_output).to_string();
    conv_rules(vec![Box::new(ConvBNFusion)], &mut g, &mut w);
    assert_eq!(count(&g, "BatchNormalization"), 0);
    let conv = g.nodes.iter().find(|n| n.op_type == "Conv").expect("the Conv");
    assert_eq!(value_name(&g, conv.outputs[0]), bn_output_name, "the output of the last node");
}

#[test]
fn dont_fuse_conv_with_bn_with_optional_outputs() {
    let (mut g, mut w) = load_graph(graph_file!("fuse-conv-bn-no-bias"));
    let index = g.nodes.iter().position(|n| n.op_type == "BatchNormalization").expect("the BN");
    let mean = g.nodes[index].inputs[3].expect("the mean");
    let name = format!("{}.output", value_name(&g, Some(mean)));
    let ty = g.values[mean as usize].ty.clone();
    g.values.push(Value { name, ty });
    let id = u32::try_from(g.values.len() - 1).expect("an index");
    g.nodes[index].outputs.push(Some(id));
    conv_rules(vec![Box::new(ConvBNFusion)], &mut g, &mut w);
    assert_eq!(count(&g, "BatchNormalization"), 1);
}

#[test]
fn fuse_conv_bn_mul_add_unsqueeze() {
    let models: [&'static [u8]; 3] = [
        graph_file!("fuse-conv-bn-mul-add-unsqueeze"),
        graph_file!("fuse-conv-bn-mul-add-unsqueeze.negative_axes"),
        graph_file!("fuse-conv-bn-mul-add-unsqueeze-no-bias"),
    ];
    for bytes in models {
        let (mut g, mut w) = load_graph(bytes);
        let rules: Vec<Box<dyn RewriteRule>> = vec![
            Box::new(UnsqueezeElimination),
            Box::new(ConvAddFusion),
            Box::new(ConvBNFusion),
            Box::new(ConvMulFusion),
        ];
        conv_rules(rules, &mut g, &mut w);
        let ops = (
            count(&g, "BatchNormalization"),
            count(&g, "Mul"),
            count(&g, "Add"),
            count(&g, "Unsqueeze"),
        );
        assert_eq!(ops, (0, 0, 0, 0));
    }
}

/// The weights a fused Conv computes: with `s = scale / sqrt(var + epsilon)` = [2, 2], the filters [1, 2] become
/// [2, 4] and the bias `B - mean * s` = [0, -1]; a Mul by 0.5 after it halves both, and an Add of [1, 2] adds to the
/// bias.
#[test]
fn conv_fusions_compute_the_new_weights() {
    const OPSET: i64 = 15;
    let mut b = Builder::named("conv_bn");
    b.input("x", ty(DataType::F32, &[1, 1, 1, 1]));
    b.f32_weight("w", &[2, 1, 1, 1], &[1.0, 2.0]);
    b.f32_weight("scale", &[2], &[4.0, 6.0]);
    b.f32_weight("bias", &[2], &[1.0, 1.0]);
    b.f32_weight("mean", &[2], &[0.5, 1.0]);
    b.f32_weight("var", &[2], &[3.0, 8.0]);
    b.f32_weight("half", &[], &[0.5]);
    b.f32_weight("shift", &[2, 1, 1], &[1.0, 2.0]);
    b.node_in("", OPSET, "conv", "Conv", &["x", "w"], &["conv_out"]);
    let bn = b.node_in(
        "",
        OPSET,
        "bn",
        "BatchNormalization",
        &["conv_out", "scale", "bias", "mean", "var"],
        &["bn_out"],
    );
    b.attribute(bn, "epsilon", AttrValue::Float(1.0));
    b.node_in("", OPSET, "mul", "Mul", &["bn_out", "half"], &["mul_out"]);
    b.node_in("", OPSET, "add", "Add", &["mul_out", "shift"], &["y"]);
    b.output("y");
    let (mut g, mut w) = infer(b, OPSET);
    let rules: Vec<Box<dyn RewriteRule>> =
        vec![Box::new(ConvAddFusion), Box::new(ConvBNFusion), Box::new(ConvMulFusion)];
    conv_rules(rules, &mut g, &mut w);
    let ops: Vec<&str> = g.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["Conv"]);
    let conv = &g.nodes[0];
    assert_eq!(value_name(&g, conv.outputs[0]), "y");
    assert_eq!(weight_read(&g, &w, conv, 1).2, [1.0, 2.0]);
    assert_eq!(weight_read(&g, &w, conv, 2).2, [1.0, 1.5]);
}
