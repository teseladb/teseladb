// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `ClipQuantFusion` and `ReluQuantFusion`, at its level 2.

use super::{Options, QdqBuilder, count, dq_count, level1, level2, q_count};
use crate::model::AttrValue;
use crate::tensor::DataType;

/// A DQ, a Clip to [0, 6] and a Q and DQ of `scale` and `zp`, through level 2; the Q, Clip and DQ nodes left.
fn clip(scale: f32, zp: (DataType, f64), opset: i64, contrib: bool) -> (usize, usize, usize) {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(DataType::I8, &[1, 32, 112, 112]);
    let output = t.output();
    let dq_output = t.intermediate();
    t.dq(&input, 0.0035, Some((DataType::I8, 7.0)), &dq_output);
    let clip_output = t.intermediate();
    if opset >= 11 {
        let min = t.scalar(DataType::F32, 0.0);
        let max = t.scalar(DataType::F32, 6.0);
        t.node("Clip", &[&dq_output, &min, &max], &[&clip_output]);
    } else {
        let node = t.node("Clip", &[&dq_output], &[&clip_output]);
        t.attribute(node, "min", AttrValue::Float(0.0));
        t.attribute(node, "max", AttrValue::Float(6.0));
    }
    let q_output = t.intermediate();
    t.q(&clip_output, scale, Some(zp), &q_output);
    t.dq(&q_output, scale, Some(zp), &output);
    let (mut g, mut w) = t.build();
    level2(&mut g, &mut w, Options::default());
    (q_count(&g, contrib), count(&g, "Clip"), dq_count(&g, contrib))
}

fn clip_case(scale: f32, zp: (DataType, f64), clip_count: usize, opset: i64, contrib: bool) {
    let got = clip(scale, zp, opset, contrib);
    assert_eq!(got, (1, clip_count, 2), "scale {scale} zp {zp:?} opset {opset} contrib {contrib}");
}

/// A literal of the original written with more digits than `f32` holds, as its compiler rounds it.
fn single(value: f64) -> f32 {
    value as f32
}

const I8: DataType = DataType::I8;
const U8: DataType = DataType::U8;
const I16: DataType = DataType::I16;
const U16: DataType = DataType::U16;

#[test]
fn clip_fuses_into_the_q_that_covers_its_range() {
    for opset in [12, 18, 19] {
        for contrib in [false, true] {
            clip_case(0.023_529_412, (I8, -128.0), 0, opset, contrib); // [0, 6]
            clip_case(0.02, (I8, -128.0), 0, opset, contrib); // [0, 5.1]
            clip_case(0.03, (I8, -128.0), 1, opset, contrib); // [0, 7.65]
            clip_case(0.02, (I8, 127.0), 1, opset, contrib); // [-5.1, 0]
            clip_case(0.02, (I8, 0.0), 1, opset, contrib); // [-2.56, 2.54]
            clip_case(0.04, (I8, -97.0), 1, opset, contrib); // [-1.24, 8.96]
            clip_case(single(0.023_529_411_76), (U8, 0.0), 0, opset, contrib); // [0, 6]
            clip_case(0.02, (U8, 0.0), 0, opset, contrib); // [0, 5.1]
            clip_case(0.03, (U8, 0.0), 1, opset, contrib); // [0, 7.65]
            clip_case(0.02, (U8, 255.0), 1, opset, contrib); // [-5.1, 0]
            clip_case(0.02, (U8, 128.0), 1, opset, contrib); // [-2.56, 2.54]
            clip_case(0.04, (U8, 31.0), 1, opset, contrib); // [-1.24, 8.96]
        }
        // 16 bits, of the contrib domain.
        let scale_16 = single(9.155_413_138_017_85e-5);
        clip_case(scale_16, (I16, -32768.0), 0, opset, true); // [0, 6]
        clip_case(0.0009, (I16, -32768.0), 1, opset, true); // [0, 58.98]
        clip_case(scale_16, (U16, 0.0), 0, opset, true); // [0, 6]
        clip_case(0.0009, (U16, 0.0), 1, opset, true); // [0, 58.98]
    }

    // Opset 10: min and max as attributes.
    for contrib in [false, true] {
        clip_case(0.02, (I8, -128.0), 0, 10, contrib); // [0, 5.1]
        clip_case(0.03, (I8, -128.0), 1, 10, contrib); // [0, 7.65]
        clip_case(0.02, (U8, 0.0), 0, 10, contrib); // [0, 5.1]
        clip_case(0.03, (U8, 0.0), 1, 10, contrib); // [0, 7.65]
    }

    // The bounds differ from min and max by no more than the epsilon of f32.
    let epsilon = f32::EPSILON;
    for opset in [12, 18, 19] {
        for contrib in [false, true] {
            clip_case(epsilon, (I8, -127.0), 0, opset, contrib); // [-epsilon, x], x <= 6 + epsilon
            clip_case((6.0 + epsilon) / 255.0, (I8, -128.0), 0, opset, contrib); // [0, 6 + epsilon]
            clip_case(epsilon, (U8, 1.0), 0, opset, contrib); // [-epsilon, x], x <= 6 + epsilon
            clip_case((6.0 + epsilon) / 255.0, (U8, 0.0), 0, opset, contrib); // [0, 6 + epsilon]
        }
    }
}

/// A DQ, a Relu and a Q and DQ of zero point `zp`, through level 1 or level 2; the Q, Relu and DQ nodes left.
fn relu(level: u8, zp: f64) -> (usize, usize, usize) {
    let mut t = QdqBuilder::new(18, false);
    let input = t.input(DataType::I8, &[1, 2, 2, 2]);
    let output = t.output();
    let dq_output = t.intermediate();
    t.dq(&input, 1.0, Some((I8, zp)), &dq_output);
    let relu_output = t.intermediate();
    t.node("Relu", &[&dq_output], &[&relu_output]);
    let q_output = t.intermediate();
    t.q(&relu_output, 1.0, Some((I8, zp)), &q_output);
    t.dq(&q_output, 1.0, Some((I8, zp)), &output);
    let (mut g, mut w) = t.build();
    if level == 1 {
        level1(&mut g, &mut w, Options::default(), &[]);
    } else {
        // As the original's ARM build runs level 2. Elsewhere its level 2 turns the `i8` Q and DQ pair into `u8`
        // first, and the DQ and Q pair left goes with its transposition optimizer, which runs in the pipeline (T295).
        level2(&mut g, &mut w, Options { int8_allowed: true, ..Options::default() });
    }
    (q_count(&g, false), count(&g, "Relu"), dq_count(&g, false))
}

#[test]
fn relu_quant_fusion_level2_only() {
    // Level 1 keeps the Relu.
    assert_eq!(relu(1, -128.0), (1, 1, 2));
    // Level 2 fuses it into the Q, and the final cleanup drops the DQ and Q pair left.
    assert_eq!(relu(2, -128.0), (0, 0, 1));
    // A zero point other than -128 keeps it.
    assert_eq!(relu(2, 0.0), (1, 1, 2));
}

#[test]
fn relu_quant_fusion_keeps_a_relu_the_graph_returns() {
    let mut t = QdqBuilder::new(18, false);
    let input = t.input(DataType::I8, &[1, 2, 2, 2]);
    let output = t.output();
    let dq_output = t.intermediate();
    t.dq(&input, 1.0, Some((I8, -128.0)), &dq_output);
    let relu_output = t.intermediate();
    t.node("Relu", &[&dq_output], &[&relu_output]);
    let q_output = t.intermediate();
    t.q(&relu_output, 1.0, Some((I8, -128.0)), &q_output);
    t.dq(&q_output, 1.0, Some((I8, -128.0)), &output);
    let (mut g, mut w) = t.build();
    let relu = g.nodes.iter().find(|n| n.op_type == "Relu").expect("the Relu");
    let returned = relu.outputs[0].expect("an output");
    g.outputs.push(returned);
    let mut rules = crate::optimize::rule::RuleBasedTransformer::new("rules");
    rules.register(Box::new(crate::optimize::qdq::ReluQuantFusion));
    super::run(&[&rules], &mut g, &mut w);
    // The Relu writes a graph output: it stays, and the graph passes its checks.
    assert_eq!(count(&g, "Relu"), 1);
}

/// A Clip of constant bounds or a Relu that reads a graph input, before a Q that covers its range. The Relu goes: the Q
/// reads the graph input. The Clip has no input edge and three inputs, which the editor's merge does not take: it
/// stays, and the rule reports no change.
#[test]
fn quant_fusions_of_a_graph_input() {
    for (op, left) in [("Clip", 1), ("Relu", 0)] {
        let mut t = QdqBuilder::new(18, false);
        let input = t.input(DataType::F32, &[1, 2, 2, 2]);
        let out = t.intermediate();
        if op == "Clip" {
            let (lo, hi) = (t.scalar(DataType::F32, 0.0), t.scalar(DataType::F32, 6.0));
            t.node("Clip", &[&input, &lo, &hi], &[&out]);
        } else {
            t.node("Relu", &[&input], &[&out]);
        }
        let output = t.output();
        t.q(&out, 0.04, Some((U8, 0.0)), &output);
        let (mut g, mut w) = t.build();
        let mut rules = crate::optimize::rule::RuleBasedTransformer::new("rules");
        rules.register(Box::new(crate::optimize::qdq::ClipQuantFusion));
        rules.register(Box::new(crate::optimize::qdq::ReluQuantFusion));
        super::run(&[&rules], &mut g, &mut w);
        assert_eq!(count(&g, op), left, "{op}");
    }
}

/// A Relu before a Q whose zero point has two elements stays; one of single precision, a type of no quantized range,
/// lets it go (the original compares the zero point with the lowest value only when the type has one).
#[test]
fn relu_quant_fusion_by_the_zero_point_of_the_q() {
    for (dtype, data, dims, left) in
        [(U8, vec![0, 0], vec![2], 1), (DataType::F32, 0f32.to_le_bytes().to_vec(), vec![], 0)]
    {
        let mut t = QdqBuilder::new(18, false);
        let input = t.input(DataType::F32, &[1, 2, 2, 2]);
        let out = t.intermediate();
        t.node("Relu", &[&input], &[&out]);
        let output = t.output();
        t.q(&out, 0.04, Some((U8, 0.0)), &output);
        let (mut g, mut w) = t.build();
        let q = g.nodes.iter().find(|n| n.op_type == "QuantizeLinear").expect("the Q");
        let zp = q.inputs[2].expect("a zero point");
        let tensor = g.initializers.iter().find(|i| i.value == zp).expect("a weight").tensor;
        let weight = &mut w[tensor as usize];
        (weight.dtype, weight.data, weight.dims) = (dtype, data.into(), dims);
        let mut rules = crate::optimize::rule::RuleBasedTransformer::new("rules");
        rules.register(Box::new(crate::optimize::qdq::ReluQuantFusion));
        super::run(&[&rules], &mut g, &mut w);
        assert_eq!(count(&g, "Relu"), left, "{dtype:?}");
    }
}

#[test]
fn clip_quant_fusion_multiple_input_edges() {
    let mut t = QdqBuilder::new(18, false);
    let input = t.input(DataType::U8, &[1, 2, 2, 2]);
    let data_dq = t.intermediate();
    t.dq(&input, 0.04, Some((U8, 0.0)), &data_dq);
    let min_q = t.scalar(U8, 0.0);
    let min_dq = t.intermediate();
    t.dq(&min_q, 0.04, Some((U8, 0.0)), &min_dq);
    let clip_output = t.intermediate();
    t.node("Clip", &[&data_dq, &min_dq], &[&clip_output]);
    let output_q = t.intermediate();
    t.q(&clip_output, 0.04, Some((U8, 0.0)), &output_q);
    let output = t.output();
    t.dq(&output_q, 0.04, Some((U8, 0.0)), &output);
    let (mut g, mut w) = t.build();
    level2(&mut g, &mut w, Options::default());
    // The min comes from a DQ node: the Clip has two input edges and cannot be removed.
    assert_eq!(count(&g, "Clip"), 1);
}
