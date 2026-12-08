// Origin: 435a4ad78a0ff1dd5ffb2d279560d02699c52bd1f19885352eeee01dd8d93522
//! Tests of `QDQS8ToU8Transformer` from the rules of the original's `qdq_s8_to_u8.cc` and `s8_to_u8.h`. The original's
//! own case, `DQ_S8_to_U8`, runs level 2 and checks the MatMulIntegerToFloat the selectors make (`fused_weights.rs`).

use super::{QdqBuilder, run};
use crate::model::{Graph, Weight};
use crate::optimize::node_unit::{DQ_OP_NAME, INPUT_ID, Q_OP_NAME, ZERO_POINT_ID};
use crate::optimize::qdq::QdqS8ToU8Transformer;
use crate::tensor::DataType;

fn node<'g>(g: &'g Graph, op: &str) -> &'g crate::model::Node {
    g.nodes.iter().find(|n| n.op_type == op).expect("the node")
}

/// The weight a value of the graph is.
fn weight_of<'w>(g: &Graph, w: &'w [Weight<'_>], value: Option<u32>) -> &'w Weight<'w> {
    let value = value.expect("a value");
    let init = g.initializers.iter().find(|i| i.value == value).expect("a weight");
    &w[init.tensor as usize]
}

#[test]
fn qdq_pair_of_i8_turns_into_u8() {
    let mut t = QdqBuilder::new(13, false);
    let input = t.input(DataType::F32, &[2, 3]);
    let output = t.output();
    let dq = t.qdq_pair(&input, 0.039, (DataType::I8, 1.0));
    t.node("Relu", &[&dq], &[&output]);
    let (mut g, mut w) = t.build();
    assert!(run(&[&QdqS8ToU8Transformer { weights_to_u8: false }], &mut g, &mut w));
    let (q, dq) = (node(&g, Q_OP_NAME), node(&g, DQ_OP_NAME));
    assert_eq!(q.outputs[0], dq.inputs[INPUT_ID]);
    assert_eq!(q.inputs[ZERO_POINT_ID], dq.inputs[ZERO_POINT_ID]);
    let zp = weight_of(&g, &w, q.inputs[ZERO_POINT_ID]);
    assert_eq!((zp.dtype, zp.data.as_ref()), (DataType::U8, [129u8].as_slice()));
}

#[test]
fn qdq_pair_of_different_zero_points_stays() {
    let mut t = QdqBuilder::new(13, false);
    let input = t.input(DataType::F32, &[2, 3]);
    let output = t.output();
    let q = t.intermediate();
    t.q(&input, 0.039, Some((DataType::I8, 1.0)), &q);
    let dq = t.intermediate();
    t.dq(&q, 0.039, Some((DataType::I8, 2.0)), &dq);
    t.node("Relu", &[&dq], &[&output]);
    let (mut g, mut w) = t.build();
    assert!(!run(&[&QdqS8ToU8Transformer { weights_to_u8: false }], &mut g, &mut w));
}

/// A Q and a DQ of `i8` zero points of `q_zp` and `dq_zp` values, per axis when there are several.
fn qdq_pair_of_zero_points(q_zp: &[f64], dq_zp: &[f64]) -> bool {
    let mut t = QdqBuilder::new(13, false);
    let input = t.input(DataType::F32, &[2, 2]);
    let (q, output) = (t.intermediate(), t.output());
    let q_scale = t.initializer(DataType::F32, &[q_zp.len()], &vec![0.5; q_zp.len()]);
    let q_zero_point = t.initializer(DataType::I8, &[q_zp.len()], q_zp);
    t.node(Q_OP_NAME, &[&input, &q_scale, &q_zero_point], &[&q]);
    let dq_scale = t.initializer(DataType::F32, &[dq_zp.len()], &vec![0.5; dq_zp.len()]);
    let dq_zero_point = t.initializer(DataType::I8, &[dq_zp.len()], dq_zp);
    t.node(DQ_OP_NAME, &[&q, &dq_scale, &dq_zero_point], &[&output]);
    let (mut g, mut w) = t.build();
    run(&[&QdqS8ToU8Transformer { weights_to_u8: false }], &mut g, &mut w)
}

#[test]
fn qdq_pair_of_zero_points_per_axis_stays() {
    assert!(!qdq_pair_of_zero_points(&[1.0, 1.0], &[1.0, 1.0]));
    assert!(!qdq_pair_of_zero_points(&[1.0], &[1.0, 1.0]));
    assert!(qdq_pair_of_zero_points(&[1.0], &[1.0]));
}

/// The original's `RunQDQOmittedDQZeroPointTest`: a Q of zero point 0 and a DQ without one, left out or as an empty
/// input; both take one shared `u8` zero point of 128.
fn qdq_omitted_dq_zero_point(use_explicit_empty_input: bool) {
    let mut t = QdqBuilder::new(13, false);
    let input = t.input(DataType::F32, &[1]);
    let q_scale = t.scalar(DataType::F32, 0.5);
    let q_zero_point = t.scalar(DataType::I8, 0.0);
    let q_output = t.intermediate();
    t.node(Q_OP_NAME, &[&input, &q_scale, &q_zero_point], &[&q_output]);
    let dq_scale = t.scalar(DataType::F32, 0.5);
    let output = t.output();
    if use_explicit_empty_input {
        t.node(DQ_OP_NAME, &[&q_output, &dq_scale, ""], &[&output]);
    } else {
        t.node(DQ_OP_NAME, &[&q_output, &dq_scale], &[&output]);
    }
    let (mut g, mut w) = t.build();
    assert!(run(&[&QdqS8ToU8Transformer { weights_to_u8: false }], &mut g, &mut w));
    let (q, dq) = (node(&g, Q_OP_NAME), node(&g, DQ_OP_NAME));
    assert_eq!((q.inputs.len(), dq.inputs.len()), (3, 3));
    assert_eq!(q.inputs[ZERO_POINT_ID], dq.inputs[ZERO_POINT_ID]);
    let zp = weight_of(&g, &w, q.inputs[ZERO_POINT_ID]);
    assert_eq!((zp.dtype, zp.data.as_ref()), (DataType::U8, [128u8].as_slice()));
}

// QDQTransformerTests.QDQ_S8_to_U8_TruncatedDQZeroPoint
#[test]
fn qdq_s8_to_u8_truncated_dq_zero_point() {
    qdq_omitted_dq_zero_point(false);
}

// QDQTransformerTests.QDQ_S8_to_U8_ExplicitEmptyDQZeroPoint
#[test]
fn qdq_s8_to_u8_explicit_empty_dq_zero_point() {
    qdq_omitted_dq_zero_point(true);
}

/// A DQ node of an `i8` weight of `values` and zero point -10 before a MatMul.
fn lone_dq(values: &[f64]) -> (Graph, Vec<Weight<'static>>) {
    let mut t = QdqBuilder::new(13, false);
    let input = t.input(DataType::F32, &[1, 2]);
    let output = t.output();
    let weight = t.initializer(DataType::I8, &[2, 2], values);
    let dq = t.intermediate();
    t.dq(&weight, 0.003, Some((DataType::I8, -10.0)), &dq);
    t.node("MatMul", &[&input, &dq], &[&output]);
    t.build()
}

#[test]
fn lone_dq_weight_of_eight_bits_turns_into_u8() {
    let values = [-128.0, -1.0, 0.0, 127.0];
    let (mut g, mut w) = lone_dq(&values);
    assert!(!run(&[&QdqS8ToU8Transformer { weights_to_u8: false }], &mut g, &mut w));
    assert!(run(&[&QdqS8ToU8Transformer { weights_to_u8: true }], &mut g, &mut w));
    let dq = node(&g, DQ_OP_NAME);
    let weight = weight_of(&g, &w, dq.inputs[INPUT_ID]);
    assert_eq!(
        (weight.dtype, weight.data.as_ref()),
        (DataType::U8, [0u8, 127, 128, 255].as_slice())
    );
    let zp = weight_of(&g, &w, dq.inputs[ZERO_POINT_ID]);
    assert_eq!((zp.dtype, zp.data.as_ref()), (DataType::U8, [118u8].as_slice()));
}

#[test]
fn lone_dq_weight_of_seven_bits_stays() {
    let (mut g, mut w) = lone_dq(&[-64.0, -1.0, 0.0, 64.0]);
    assert!(!run(&[&QdqS8ToU8Transformer { weights_to_u8: true }], &mut g, &mut w));
}
