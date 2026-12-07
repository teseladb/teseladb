// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's tests of `PadFusion` (026 T287, FR-126, FR-128), with its graphs of
//! `test/testdata/transform/fusion` and the graphs it builds. Each case checks the graph the fusion leaves.

use super::elimination_tests::{count, infer, load_graph, value_name, weight_read};
use super::fusion::PadFusion;
use crate::model::{AttrValue, Graph, Node, ValueType, Weight};
use crate::optimize::rule::{RuleBasedTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!("testdata/", $name, ".onnx"))
    };
}

/// Steps of the transformer manager.
const STEPS: usize = 5;

fn run_pad_fusion(graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let mut t = RuleBasedTransformer::new("RuleTransformerL1");
    t.register(Box::new(PadFusion));
    apply_transformers(&[&t], graph, weights, STEPS).expect("the transformer applies");
}

fn ints_of(node: &Node, name: &str) -> Option<Vec<i64>> {
    node.attribute(name).and_then(|a| a.as_ints()).map(<[i64]>::to_vec)
}

/// The pads of a Pad node: its constant input from opset 11 on, its attribute before.
fn pad_pads(g: &Graph, w: &[Weight<'_>], pad: &Node) -> Vec<i64> {
    match ints_of(pad, "pads") {
        Some(pads) => pads,
        None => weight_read(g, w, pad, 1).2.iter().map(|&v| v as i64).collect(),
    }
}

/// The pads the node after the Pad must have once fused: the spatial pads of the Pad, plus the pads it had when
/// `child_had_pads`, as the original's tests compute them.
fn expected_pads(g: &Graph, w: &[Weight<'_>], child_op: &str, child_had_pads: bool) -> Vec<i64> {
    let pad = g.nodes.iter().find(|n| n.op_type == "Pad").expect("the Pad");
    let pads = pad_pads(g, w, pad);
    let size = pads.len();
    let mut expected = vec![0; size - 4];
    let half = expected.len() / 2;
    for (index, pads_index) in (2..size / 2).enumerate() {
        expected[index] = pads[pads_index];
        expected[index + half] = pads[pads_index + size / 2];
    }
    if child_had_pads {
        let child = g.nodes.iter().find(|n| n.op_type == child_op).expect("the child");
        let child_pads = ints_of(child, "pads").expect("its pads");
        for (e, c) in expected.iter_mut().zip(child_pads) {
            *e += c;
        }
    }
    expected
}

/// Runs PadFusion on a graph of the original and checks the Pad is fused into the `child_op` node after it.
fn pad_fuses(bytes: &'static [u8], child_op: &str, child_had_pads: bool) -> Graph {
    let (mut g, mut w) = load_graph(bytes);
    let expected = expected_pads(&g, &w, child_op, child_had_pads);
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, child_op)), (0, 1));
    let child = g.nodes.iter().find(|n| n.op_type == child_op).expect("the child");
    assert_eq!(ints_of(child, "pads"), Some(expected), "the fused padding");
    g
}

fn count_include_pad(g: &Graph) -> Option<i64> {
    let pool = g.nodes.iter().find(|n| n.op_type == "AveragePool").expect("the AveragePool");
    pool.attribute("count_include_pad").and_then(|a| a.as_int())
}

#[test]
fn fuse_pad_with_conv() {
    pad_fuses(graph_file!("fuse-pad-conv"), "Conv", true);
}

#[test]
fn fuse_pad_with_no_pads_conv() {
    pad_fuses(graph_file!("fuse-pad-nopadsconv"), "Conv", false);
}

/// Runs PadFusion on a graph of the original and checks the Pad stays before the `child_op` node.
fn pad_stays(bytes: &'static [u8], child_op: &str) {
    let (mut g, mut w) = load_graph(bytes);
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, child_op)), (1, 1));
}

/// A MaxPool skips its padding where the Pad gives zeros, so a window of negative values next to the border has
/// another maximum: the original fuses it and changes the result (and here leaves a pad as large as the kernel, which
/// the MaxPool refuses). The Pad stays.
#[test]
fn fuse_pad_with_max_pool_keeps_the_pad() {
    pad_stays(graph_file!("fuse-pad-maxpool"), "MaxPool");
}

#[test]
fn fuse_pad_with_max_pool_opset_less_than_11_keeps_the_pad() {
    pad_stays(graph_file!("fuse-pad-maxpool-opset8"), "MaxPool");
}

#[test]
fn fuse_pad_with_avg_pool() {
    let g = pad_fuses(graph_file!("fuse-pad-avgpool"), "AveragePool", false);
    assert_eq!(count_include_pad(&g), Some(1));
}

#[test]
fn fuse_pad_with_avg_pool_with_pad() {
    let g = pad_fuses(graph_file!("fuse-pad-avgpool_with_pad"), "AveragePool", true);
    assert_eq!(count_include_pad(&g), Some(1));
}

/// The AveragePool has padding and does not count it: nothing is fused.
#[test]
fn fuse_pad_with_avg_pool_with_pad_no_include() {
    let (mut g, mut w) = load_graph(graph_file!("fuse-pad-avgpool_with_pad-nofuse"));
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, "AveragePool")), (1, 1));
}

/// The data input, of no known rank, so that the inference does not check the length of the pads.
fn unranked() -> ValueType {
    ValueType { dtype: DataType::F32, shape: None }
}

/// The original's built graph of a Pad of opset `opset` with pads `pads` (an input from opset 11 on, an attribute
/// before) and a Conv with weight 1x1x1x1 after it, whose `pads` are `conv_pads` when given.
fn pad_conv_graph(
    opset: i64,
    pads: &[i64],
    conv_pads: Option<&[i64]>,
) -> (Graph, Vec<Weight<'static>>) {
    let mut b = Builder::named("pad_conv");
    b.input("data", unranked());
    b.f32_weight("weight", &[1, 1, 1, 1], &[1.0]);
    if opset >= 11 {
        let bytes = pads.iter().flat_map(|v| v.to_le_bytes()).collect();
        b.weight("pads", DataType::I64, &[pads.len()], bytes);
        b.node_in("", opset, "pad", "Pad", &["data", "pads"], &["pad_out"]);
    } else {
        let pad = b.node_in("", opset, "pad", "Pad", &["data"], &["pad_out"]);
        b.attribute(pad, "pads", AttrValue::Ints(pads.to_vec()));
        b.attribute(pad, "mode", AttrValue::String(b"constant".to_vec()));
    }
    let conv = b.node_in("", opset, "conv", "Conv", &["pad_out", "weight"], &["conv_out"]);
    if let Some(p) = conv_pads {
        b.attribute(conv, "pads", AttrValue::Ints(p.to_vec()));
    }
    b.output("conv_out");
    infer(b, opset)
}

fn pad_conv_not_fused(opset: i64, pads: &[i64], conv_pads: Option<&[i64]>) {
    let (mut g, mut w) = pad_conv_graph(opset, pads, conv_pads);
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, "Conv")), (1, 1), "pads {pads:?}");
}

#[test]
fn pad_fusion_rejects_short_pads_initializer() {
    for pads in [&[][..], &[0], &[0, 0], &[0, 0, 0], &[0, 0, 0, 0, 0]] {
        pad_conv_not_fused(18, pads, None);
    }
}

#[test]
fn pad_fusion_rejects_negative_pads() {
    pad_conv_not_fused(18, &[0, 0, 1, 1, 0, 0, -1, 1], None);
}

/// A padding of the batch or channel dimension, at the start or the end, stays a Pad.
#[test]
fn pad_fusion_rejects_pads_of_batch_or_channels() {
    for pads in [
        [1, 0, 0, 0, 0, 0, 0, 0],
        [0, 1, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 1, 0, 0, 0],
        [0, 0, 0, 0, 0, 1, 0, 0],
    ] {
        pad_conv_not_fused(18, &pads, None);
    }
}

/// A Cast after the Pad read by two nodes, or writing a graph output, keeps the Pad.
#[test]
fn pad_fusion_through_a_cast_read_twice_or_returned() {
    const OPSET: i64 = 18;
    for returned in [false, true] {
        let mut b = Builder::named("pad_cast_twice");
        b.input("data", ty(DataType::F64, &[1, 1, 2, 2]));
        b.f32_weight("weight", &[1, 1, 1, 1], &[1.0]);
        let pads = [0i64, 0, 1, 1, 0, 0, 1, 1];
        b.weight("pads", DataType::I64, &[8], pads.iter().flat_map(|v| v.to_le_bytes()).collect());
        b.node_in("", OPSET, "pad", "Pad", &["data", "pads"], &["pad_out"]);
        let cast = b.node_in("", OPSET, "cast", "Cast", &["pad_out"], &["cast_out"]);
        b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
        b.node_in("", OPSET, "conv", "Conv", &["cast_out", "weight"], &["conv_out"]);
        b.output("conv_out");
        if returned {
            b.output("cast_out");
        } else {
            b.node_in("", OPSET, "relu", "Relu", &["cast_out"], &["relu_out"]);
            b.output("relu_out");
        }
        let (mut g, mut w) = infer(b, OPSET);
        run_pad_fusion(&mut g, &mut w);
        assert_eq!(count(&g, "Pad"), 1, "returned {returned}");
    }
}

#[test]
fn pad_fusion_rejects_mismatched_child_pads_rank() {
    pad_conv_not_fused(18, &[0, 0, 1, 1, 0, 0, 1, 1], Some(&[0, 0, 0, 0, 0, 0]));
}

#[test]
fn pad_fusion_rejects_short_pads_attribute_opset10() {
    for pads in [&[][..], &[0, 0], &[0, 0, 0]] {
        pad_conv_not_fused(10, pads, None);
    }
}

/// The built graph fuses when its pads are good, so the cases above refuse for the reason they name.
#[test]
fn pad_fusion_fuses_the_built_graph() {
    let (mut g, mut w) = pad_conv_graph(18, &[0, 0, 1, 2, 0, 0, 3, 4], None);
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, "Conv")), (0, 1));
    let conv = &g.nodes[0];
    assert_eq!(value_name(&g, conv.inputs[0]), "data");
    assert_eq!(ints_of(conv, "pads"), Some(vec![1, 2, 3, 4]));
}

/// A Cast between the Pad and the Conv reads the Pad's input instead, and its output loses the padding in its shape.
#[test]
fn pad_fusion_through_a_cast() {
    const OPSET: i64 = 18;
    let mut b = Builder::named("pad_cast_conv");
    b.input("data", ty(DataType::F64, &[1, 1, 2, 2]));
    b.f32_weight("weight", &[1, 1, 1, 1], &[1.0]);
    let pads = [0i64, 0, 1, 1, 0, 0, 1, 1];
    b.weight("pads", DataType::I64, &[8], pads.iter().flat_map(|v| v.to_le_bytes()).collect());
    b.node_in("", OPSET, "pad", "Pad", &["data", "pads"], &["pad_out"]);
    let cast = b.node_in("", OPSET, "cast", "Cast", &["pad_out"], &["cast_out"]);
    b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
    b.node_in("", OPSET, "conv", "Conv", &["cast_out", "weight"], &["conv_out"]);
    b.output("conv_out");
    let (mut g, mut w) = infer(b, OPSET);
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, "Cast"), count(&g, "Conv")), (0, 1, 1));
    let cast = g.nodes.iter().find(|n| n.op_type == "Cast").expect("the Cast");
    assert_eq!(value_name(&g, cast.inputs[0]), "data");
    let cast_out = g.value(cast.outputs[0].expect("an output")).expect("its value");
    let data = g.value(g.value_id("data").expect("data")).expect("its value");
    assert_eq!(
        cast_out.ty.as_ref().and_then(|t| t.shape.clone()),
        data.ty.as_ref().and_then(|t| t.shape.clone())
    );
    let conv = g.nodes.iter().find(|n| n.op_type == "Conv").expect("the Conv");
    assert_eq!(ints_of(conv, "pads"), Some(vec![1, 1, 1, 1]));
}

/// The pools refuse a padding as large as their kernel (the original's `PoolAttributes`): a Pad that would leave one
/// in the AveragePool after it stays, and a smaller one fuses.
#[test]
fn pad_fusion_keeps_a_pad_as_large_as_the_pool_kernel() {
    const OPSET: i64 = 18;
    for (pad, fused) in [(2i64, false), (1, true)] {
        let mut b = Builder::named("pad_average_pool");
        b.input("data", ty(DataType::F32, &[1, 1, 4, 4]));
        let pads = [0i64, 0, pad, 0, 0, 0, 0, pad];
        b.weight("pads", DataType::I64, &[8], pads.iter().flat_map(|v| v.to_le_bytes()).collect());
        b.node_in("", OPSET, "pad", "Pad", &["data", "pads"], &["pad_out"]);
        let pool = b.node_in("", OPSET, "pool", "AveragePool", &["pad_out"], &["pool_out"]);
        b.attribute(pool, "kernel_shape", AttrValue::Ints(vec![2, 2]));
        b.output("pool_out");
        let (mut g, mut w) = infer(b, OPSET);
        run_pad_fusion(&mut g, &mut w);
        let expected = if fused { (0, 1) } else { (1, 1) };
        assert_eq!((count(&g, "Pad"), count(&g, "AveragePool")), expected, "pad {pad}");
    }
}

/// A Pad of opset 18 before `op` (with `attrs`, and outputs `outputs`), built without inferred types; the counts of
/// Pad nodes and `op` nodes once fused, and the graph.
fn pad_before(
    op: &str,
    pad_inputs: &[&str],
    outputs: &[&str],
    attrs: &[(&str, AttrValue)],
) -> ((usize, usize), Graph) {
    const OPSET: i64 = 18;
    let mut b = Builder::named("pad_before");
    b.input("data", ty(DataType::F32, &[1, 1, 4, 4]));
    b.f32_weight("weight", &[1, 1, 1, 1], &[1.0]);
    let pads = [0i64, 0, 1, 1, 0, 0, 1, 1];
    b.weight("pads", DataType::I64, &[8], pads.iter().flat_map(|v| v.to_le_bytes()).collect());
    b.f32_weight("value", &[], &[0.0]);
    b.weight(
        "axes",
        DataType::I64,
        &[4],
        [0i64, 1, 2, 3].iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    b.node_in("", OPSET, "pad", "Pad", pad_inputs, &["pad_out"]);
    let inputs: &[&str] = if op == "Conv" { &["pad_out", "weight"] } else { &["pad_out"] };
    let node = b.node_in("", OPSET, "child", op, inputs, outputs);
    for (name, value) in attrs {
        b.attribute(node, name, value.clone());
    }
    for out in outputs {
        b.output(out);
    }
    let (mut g, mut w) = (b.graph, b.weights);
    run_pad_fusion(&mut g, &mut w);
    ((count(&g, "Pad"), count(&g, op)), g)
}

/// A Pad of four inputs, a Conv of two outputs and an AveragePool of no kernel or of a kernel of another rank keep
/// the Pad; the same Conv of one output takes it.
#[test]
fn pad_fusion_keeps_the_pad_before_a_node_it_does_not_fit() {
    let pad = ["data", "pads"];
    assert_eq!(pad_before("Conv", &pad, &["y"], &[]).0, (0, 1));
    assert_eq!(pad_before("Conv", &["data", "pads", "value", "axes"], &["y"], &[]).0, (1, 1));
    assert_eq!(pad_before("Conv", &pad, &["y", "z"], &[]).0, (1, 1));
    assert_eq!(pad_before("AveragePool", &pad, &["y"], &[]).0, (1, 1));
    let kernel_1d = [("kernel_shape", AttrValue::Ints(vec![3]))];
    assert_eq!(pad_before("AveragePool", &pad, &["y"], &kernel_1d).0, (1, 1));
    let kernel_2d = [("kernel_shape", AttrValue::Ints(vec![3, 3]))];
    assert_eq!(pad_before("AveragePool", &pad, &["y"], &kernel_2d).0, (0, 1));
}

/// A Cast of an output of no known type, between the Pad and the Conv: the fusion leaves the output untyped.
#[test]
fn pad_fusion_through_a_cast_of_an_untyped_output() {
    const OPSET: i64 = 18;
    let mut b = Builder::named("pad_cast_untyped");
    b.input("data", ty(DataType::F64, &[1, 1, 2, 2]));
    b.f32_weight("weight", &[1, 1, 1, 1], &[1.0]);
    let pads = [0i64, 0, 1, 1, 0, 0, 1, 1];
    b.weight("pads", DataType::I64, &[8], pads.iter().flat_map(|v| v.to_le_bytes()).collect());
    b.node_in("", OPSET, "pad", "Pad", &["data", "pads"], &["pad_out"]);
    let cast = b.node_in("", OPSET, "cast", "Cast", &["pad_out"], &["cast_out"]);
    b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::F32.format_code())));
    b.node_in("", OPSET, "conv", "Conv", &["cast_out", "weight"], &["conv_out"]);
    b.output("conv_out");
    let (mut g, mut w) = (b.graph, b.weights);
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, "Cast")), (0, 1));
    let cast_out = g.value(g.value_id("cast_out").expect("cast_out")).expect("its value");
    assert_eq!(cast_out.ty, None);
}

/// A Pad whose constant value is not zero stays.
#[test]
fn pad_fusion_keeps_a_pad_of_another_value() {
    const OPSET: i64 = 18;
    let mut b = Builder::named("pad_value");
    b.input("data", ty(DataType::F32, &[1, 1, 2, 2]));
    b.f32_weight("weight", &[1, 1, 1, 1], &[1.0]);
    let pads = [0i64, 0, 1, 1, 0, 0, 1, 1];
    b.weight("pads", DataType::I64, &[8], pads.iter().flat_map(|v| v.to_le_bytes()).collect());
    b.f32_weight("value", &[], &[1.0]);
    b.node_in("", OPSET, "pad", "Pad", &["data", "pads", "value"], &["pad_out"]);
    b.node_in("", OPSET, "conv", "Conv", &["pad_out", "weight"], &["conv_out"]);
    b.output("conv_out");
    let (mut g, mut w) = infer(b, OPSET);
    run_pad_fusion(&mut g, &mut w);
    assert_eq!((count(&g, "Pad"), count(&g, "Conv")), (1, 1));
}
