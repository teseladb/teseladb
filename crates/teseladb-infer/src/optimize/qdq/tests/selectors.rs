// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of the Q/DQ selectors: `QDQ_Selector_Test` and its variants with a Clip, a Relu, an Add, a
//! Clip of quantized bounds and a Pad. The original's checks of node units run only in its builds with the providers
//! of other devices; here [`all_node_units`] runs them on every build.

use super::{QdqBuilder, graph_file, load_graph};
use crate::model::AttrValue;
use crate::optimize::graph_edit::Editor;
use crate::optimize::node_unit::{NodeGroup, NodeUnitType};
use crate::optimize::qdq::{
    ClipNodeGroupSelector, ConvNodeGroupSelector, NodeGroupSelector, PadNodeGroupSelector,
    SelectorManager, UnaryNodeGroupSelector, all_node_units, get_qdq_selection,
};
use crate::tensor::DataType;

const U8: DataType = DataType::U8;
const I32: DataType = DataType::I32;

fn editor(t: QdqBuilder) -> (Editor, Vec<crate::model::Weight<'static>>) {
    let (g, w) = t.build();
    (Editor::new(g), w)
}

fn select(
    selector: &dyn NodeGroupSelector,
    e: &Editor,
    w: &[crate::model::Weight<'_>],
    node: usize,
) -> Option<NodeGroup> {
    get_qdq_selection(selector, e, w, node)
}

/// Node 3 of `qdq_conv.onnx` is a Conv with DQ nodes 0, 1 and 2 and Q node 4.
#[test]
fn qdq_selector_test() {
    let (g, w) = load_graph(graph_file!("qdq_conv"));
    let e = Editor::new(g);
    assert_eq!(e.node(3).map(|n| n.op_type.as_str()), Some("Conv"));
    let conv = ConvNodeGroupSelector::default();
    let expected =
        NodeGroup { dq_nodes: vec![0, 1, 2], q_nodes: vec![4], target: 3, redundant_clip: None };
    assert_eq!(select(&conv, &e, &w, 3), Some(expected.clone()));
    let selections = SelectorManager::new().qdq_selections(&e, &w);
    assert_eq!(selections.first(), Some(&expected));

    let (units, unit_of) = all_node_units(&e, &w);
    assert_eq!(units.len(), 1);
    assert_eq!(unit_of.len(), 5);
    assert_eq!(units[0].unit_type(), NodeUnitType::QdqGroup);
    assert_eq!(units[0].inputs().len(), 3);
    assert_eq!(units[0].outputs().len(), 1);
    assert_eq!(units[0].target(), 3);
    for (k, dq) in [0usize, 1, 2].into_iter().enumerate() {
        let dq = e.node(dq).expect("the DQ node");
        assert_eq!(units[0].inputs()[k].value, dq.inputs[0]);
        assert_eq!(units[0].inputs()[k].quant_param.map(|q| q.scale), dq.inputs[1]);
    }
    assert_eq!(units[0].outputs()[0].value, e.node(4).and_then(|q| q.outputs[0]));

    // A view of nodes 0, 3 and 4 alone: the group lacks two of its DQ nodes.
    let mut partial = e.clone();
    partial.remove_node(1);
    partial.remove_node(2);
    assert_eq!(partial.node_count(), 3);
    assert_eq!(select(&conv, &partial, &w, 3), None);
    assert!(SelectorManager::new().qdq_selections(&partial, &w).is_empty());
}

/// DQ nodes of the input, the weight and the bias of a Conv of two groups, at opset 18; the scale of the bias is that
/// of the input times that of the weight.
fn conv_with_dqs(t: &mut QdqBuilder) -> String {
    let input = t.input(U8, &[1, 2, 4, 4]);
    let weight = t.input(U8, &[2, 1, 3, 3]);
    let bias = t.input(I32, &[2]);
    let (dq_input, dq_weight, dq_bias) = (t.intermediate(), t.intermediate(), t.intermediate());
    t.dq(&input, 0.02348, Some((U8, 0.0)), &dq_input);
    t.dq(&weight, 0.307, Some((U8, 0.0)), &dq_weight);
    t.dq(&bias, 0.007_208_36, Some((I32, 0.0)), &dq_bias);
    let conv_output = t.intermediate();
    let conv = t.node("Conv", &[&dq_input, &dq_weight, &dq_bias], &[&conv_output]);
    t.attribute(conv, "pads", AttrValue::Ints(vec![1, 1, 1, 1]));
    t.attribute(conv, "strides", AttrValue::Ints(vec![1, 1]));
    t.attribute(conv, "dilations", AttrValue::Ints(vec![1, 1]));
    t.attribute(conv, "group", AttrValue::Int(2));
    t.attribute(conv, "kernel_shape", AttrValue::Ints(vec![3, 3]));
    conv_output
}

/// A Clip of quantized bounds after the Conv, with a Q that makes it redundant: `scalar_bounds` gives the bounds no
/// dimension, otherwise one of size 1.
fn conv_clip(scalar_bounds: bool) {
    let mut t = QdqBuilder::new(18, false);
    let conv_output = conv_with_dqs(&mut t);
    let dims: &[usize] = if scalar_bounds { &[] } else { &[1] };
    let clip_min = t.initializer(U8, dims, &[128.0]);
    let clip_max = t.initializer(U8, dims, &[255.0]);
    let (min_dq, max_dq) = (t.intermediate(), t.intermediate());
    t.dq(&clip_min, 0.007_843_138, Some((U8, 128.0)), &min_dq);
    t.dq(&clip_max, 0.023_529_338, Some((U8, 0.0)), &max_dq);
    let clip_fp32 = t.intermediate();
    t.node("Clip", &[&conv_output, &min_dq, &max_dq], &[&clip_fp32]);
    let (clip_q, clip_dq) = (t.intermediate(), t.output());
    t.q(&clip_fp32, 0.008_294_059, Some((U8, 0.0)), &clip_q);
    t.dq(&clip_q, 0.008_294_059, Some((U8, 0.0)), &clip_dq);
    let (e, w) = editor(t);
    assert_eq!(e.node(3).map(|n| n.op_type.as_str()), Some("Conv"));
    let group = select(&ConvNodeGroupSelector::default(), &e, &w, 3).expect("the group");
    assert_eq!(group.target, 3);
    assert_eq!(group.redundant_clip, Some(6));
}

#[test]
fn qdq_selector_test_conv_clip() {
    conv_clip(true);
}

#[test]
fn qdq_selector_test_conv_clip_non_scalar() {
    conv_clip(false);
}

/// The Conv, a Relu and a Q of zero point `zero_point`.
fn conv_relu(zero_point: f64) -> (Editor, Vec<crate::model::Weight<'static>>) {
    let mut t = QdqBuilder::new(18, false);
    let conv_output = conv_with_dqs(&mut t);
    let relu_output = t.intermediate();
    t.node("Relu", &[&conv_output], &[&relu_output]);
    let q_output = t.output();
    t.q(&relu_output, 0.02348, Some((U8, zero_point)), &q_output);
    editor(t)
}

#[test]
fn qdq_selector_test_conv_relu() {
    // The Relu is redundant.
    let (e, w) = conv_relu(0.0);
    let expected =
        NodeGroup { dq_nodes: vec![0, 1, 2], q_nodes: vec![5], target: 3, redundant_clip: Some(4) };
    assert_eq!(select(&ConvNodeGroupSelector::default(), &e, &w, 3), Some(expected.clone()));
    assert_eq!(SelectorManager::new().qdq_selections(&e, &w).first(), Some(&expected));
    let (units, unit_of) = all_node_units(&e, &w);
    assert_eq!((units.len(), unit_of.len()), (1, 6));
    assert_eq!(units[0].unit_type(), NodeUnitType::QdqGroup);
    assert_eq!((units[0].inputs().len(), units[0].outputs().len()), (3, 1));
    assert_eq!(units[0].redundant_clip(), Some(4));
    assert_eq!(units[0].outputs()[0].value, e.node(5).and_then(|q| q.outputs[0]));

    // The Relu is not redundant.
    let (e, w) = conv_relu(127.0);
    assert_eq!(select(&ConvNodeGroupSelector::default(), &e, &w, 3), None);
    assert!(SelectorManager::new().qdq_selections(&e, &w).is_empty());
    let (units, unit_of) = all_node_units(&e, &w);
    assert_eq!((units.len(), unit_of.len()), (6, 6));
}

/// The original's `ConvRedundantActivationNotFusedIntoQ` (its Relu case): a Q without a zero point makes the Relu
/// redundant, but the Relu fusion into the Q needs a zero point; the Relu goes with the group. From opset 21 shape
/// inference writes `output_dtype` 0 on the Q, which keeps `u8`.
#[test]
fn conv_redundant_activation_not_fused_into_q() {
    for opset in [18, 21] {
        let mut t = QdqBuilder::new(opset, false);
        let conv_output = conv_with_dqs(&mut t);
        let relu_output = t.intermediate();
        t.node("Relu", &[&conv_output], &[&relu_output]);
        let q_output = t.output();
        t.q(&relu_output, 0.0039, None, &q_output);
        let g = super::with_selector_actions(t, false);
        let count = |op: &str| super::count(&g, op);
        assert_eq!(
            (count("QLinearConv"), count("Conv"), count("Relu")),
            (1, 0, 0),
            "opset {opset}"
        );
    }
}

/// An Add of two DQ nodes, a Clip of `min` and `max` and a Q.
fn add_clip(min: f64, max: f64) -> (Editor, Vec<crate::model::Weight<'static>>) {
    let mut t = QdqBuilder::new(18, false);
    let input_0 = t.input(U8, &[2, 3, 3, 3]);
    let input_1 = t.input(U8, &[2, 1, 3, 3]);
    let (dq_0, dq_1) = (t.intermediate(), t.intermediate());
    t.dq(&input_0, 0.02348, Some((U8, 0.0)), &dq_0);
    t.dq(&input_1, 0.307, Some((U8, 0.0)), &dq_1);
    let add_output = t.intermediate();
    t.node("Add", &[&dq_0, &dq_1], &[&add_output]);
    let clip_min = t.scalar(DataType::F32, min);
    let clip_max = t.scalar(DataType::F32, max);
    let clip_output = t.intermediate();
    t.node("Clip", &[&add_output, &clip_min, &clip_max], &[&clip_output]);
    let q_output = t.output();
    t.q(&clip_output, 0.02348, Some((U8, 0.0)), &q_output);
    editor(t)
}

#[test]
fn qdq_selector_test_add_clip() {
    // The Clip is redundant.
    let (e, w) = add_clip(0.0, 6.0);
    assert_eq!(e.node(2).map(|n| n.op_type.as_str()), Some("Add"));
    let expected =
        NodeGroup { dq_nodes: vec![0, 1], q_nodes: vec![4], target: 2, redundant_clip: Some(3) };
    let binary = crate::optimize::qdq::BinaryNodeGroupSelector::default();
    assert_eq!(select(&binary, &e, &w, 2), Some(expected.clone()));
    assert_eq!(SelectorManager::new().qdq_selections(&e, &w).first(), Some(&expected));
    let (units, unit_of) = all_node_units(&e, &w);
    assert_eq!((units.len(), unit_of.len()), (1, 5));
    assert_eq!((units[0].inputs().len(), units[0].outputs().len()), (2, 1));
    assert_eq!(units[0].target(), 2);

    // The Clip is not redundant.
    let (e, w) = add_clip(1.0, 5.0);
    assert_eq!(select(&binary, &e, &w, 2), None);
    assert!(SelectorManager::new().qdq_selections(&e, &w).is_empty());
    let (units, unit_of) = all_node_units(&e, &w);
    assert_eq!((units.len(), unit_of.len()), (5, 5));
}

/// The node of an operator in the graph.
fn find(e: &Editor, op: &str) -> usize {
    e.node_indices().into_iter().find(|&i| e.node(i).is_some_and(|n| n.op_type == op)).expect(op)
}

/// `n` values from `lo` to `hi`, in place of the original's random values of that range.
fn sweep(n: usize, lo: f64, hi: f64) -> Vec<f64> {
    let last = (n.max(2) - 1) as f64;
    (0..n).map(|i| lo + (hi - lo) * i as f64 / last).collect()
}

#[test]
fn qdq_selector_test_clip_with_quantized_min_max() {
    for with_max in [false, true] {
        let mut t = QdqBuilder::new(18, false);
        let data = t.initializer(U8, &[1, 3, 4, 4], &sweep(48, 0.0, 255.0));
        let data_dq = t.intermediate();
        t.dq(&data, 0.0078, Some((U8, 128.0)), &data_dq);
        let min = t.scalar(U8, 0.0);
        let min_dq = t.intermediate();
        t.dq(&min, 0.004, Some((U8, 128.0)), &min_dq);
        let mut inputs = vec![data_dq, min_dq];
        if with_max {
            let max = t.scalar(U8, 255.0);
            let max_dq = t.intermediate();
            t.dq(&max, 0.004, Some((U8, 128.0)), &max_dq);
            inputs.push(max_dq);
        }
        let clip_output = t.intermediate();
        let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
        t.node("Clip", &refs, &[&clip_output]);
        let output_q = t.output();
        t.q(&clip_output, 0.0078, Some((U8, 128.0)), &output_q);
        let (e, w) = editor(t);
        let clip = find(&e, "Clip");
        let group = select(&ClipNodeGroupSelector::default(), &e, &w, clip).expect("the group");
        assert_eq!(group.target, clip);
        assert_eq!(group.dq_nodes.len(), 2 + usize::from(with_max));
        assert_eq!(group.q_nodes.len(), 1);
        if !with_max {
            // The unary selector takes one DQ node alone.
            assert_eq!(select(&UnaryNodeGroupSelector::default(), &e, &w, clip), None);
        }
    }
}

#[test]
fn qdq_selector_test_pad() {
    // A Pad of float data and a Q: no DQ node, no group.
    let mut t = QdqBuilder::new(18, false);
    let data = t.input(DataType::F32, &[1, 3, 4, 4]);
    let pads = t.initializer(DataType::I64, &[8], &[0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0]);
    let pad_output = t.intermediate();
    t.node("Pad", &[&data, &pads], &[&pad_output]);
    let output_q = t.output();
    t.q(&pad_output, 0.0078, Some((U8, 128.0)), &output_q);
    let (e, w) = editor(t);
    assert_eq!(select(&PadNodeGroupSelector, &e, &w, find(&e, "Pad")), None);

    // A DQ of the data, a Pad of plain pads, and a Q.
    let mut t = QdqBuilder::new(18, false);
    let data = t.initializer(U8, &[1, 3, 4, 4], &sweep(48, 0.0, 255.0));
    let data_dq = t.intermediate();
    t.dq(&data, 0.0078, Some((U8, 128.0)), &data_dq);
    let pads = t.initializer(DataType::I64, &[8], &[0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 1.0]);
    let pad_output = t.intermediate();
    t.node("Pad", &[&data_dq, &pads], &[&pad_output]);
    let output_q = t.output();
    t.q(&pad_output, 0.0078, Some((U8, 128.0)), &output_q);
    let (e, w) = editor(t);
    let pad = find(&e, "Pad");
    let group = select(&PadNodeGroupSelector, &e, &w, pad).expect("the group");
    assert_eq!(group.target, pad);
    assert_eq!((group.dq_nodes.len(), group.q_nodes.len()), (1, 1));
}
