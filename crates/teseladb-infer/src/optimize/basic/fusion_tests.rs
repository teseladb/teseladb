// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of the basic fusions (026 T287, FR-126, FR-128), with its graphs of
//! `test/testdata/transform/fusion` where it reads one and its built graphs where it builds them. Each case checks the
//! graph the fusion leaves; running the graphs before and after is the optimization pipeline's (T296). The original's
//! `ReluClip6Fusion` builds its graph for opset 6, older than the opsets the executor loads: here it is built for
//! opset 10, whose Relu and Clip are those of opset 6.

use super::elimination_tests::weight_read;
use super::elimination_tests::{count, infer, load_graph, load_single, value_name};
use super::fusion::{DivMulFusion, FuseReluClip, NotWhereFusion};
use crate::model::{AttrValue, Graph, Weight};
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

#[test]
fn relu_clip11_fusion_gh_issue_9753() {
    let (mut g, mut w) = load_graph(graph_file!("relu_clip_fusion_gh_issue_9753"));
    assert_eq!((count(&g, "Relu"), count(&g, "Clip")), (1, 1));
    run_rule(Box::new(FuseReluClip), &mut g, &mut w);
    assert_eq!((count(&g, "Relu"), count(&g, "Clip")), (0, 1));
}
