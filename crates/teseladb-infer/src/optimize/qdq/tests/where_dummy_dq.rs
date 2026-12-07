// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `WhereDummyDq`, which run the optimizer once on a graph.

use super::{QdqBuilder, assert_checks, count};
use crate::model::{Graph, Weight};
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME};
use crate::optimize::qdq::WhereDummyDq;
use crate::optimize::rule::apply_transformer;
use crate::tensor::DataType;

const SHAPE: [usize; 3] = [4, 3, 32];

/// A branch of the Where: a DQ of an input of `zp_type`, or a scalar weight (or an input of floats when
/// `float_input`).
fn branch(t: &mut QdqBuilder, is_dq: bool, zp_type: DataType, float_input: bool) -> String {
    if is_dq {
        let input = t.input(zp_type, &SHAPE);
        let scale = t.scalar(DataType::F32, 1.0);
        let zp = t.scalar(zp_type, 0.0);
        let out = t.intermediate();
        t.node(DQ_OP_NAME, &[&input, &scale, &zp], &[&out]);
        out
    } else if float_input {
        t.input(DataType::F32, &SHAPE)
    } else {
        t.scalar(DataType::F32, 0.5)
    }
}

/// The optimizer once on the graph; whether it changed it.
fn apply(t: QdqBuilder) -> (Graph, Vec<Weight<'static>>, bool) {
    let (mut g, mut w) = t.build();
    let modified = apply_transformer(&WhereDummyDq, &mut g, &mut w).expect("the optimizer runs");
    assert_checks(&g, &w);
    (g, w, modified)
}

fn where_with_dq_input(
    zp_dq: DataType,
    zp_q: DataType,
    is_dq_1: bool,
    is_dq_2: bool,
    expected: (usize, usize, usize, bool),
) {
    let mut t = QdqBuilder::new(21, false);
    let in1 = branch(&mut t, is_dq_1, zp_dq, false);
    let in2 = branch(&mut t, is_dq_2, zp_dq, false);
    let cond = t.input(DataType::Bool, &SHAPE);
    let out = t.intermediate();
    t.node("Where", &[&cond, &in1, &in2], &[&out]);
    let q_scale = t.scalar(DataType::F32, 0.5);
    let q_zp = t.scalar(zp_q, 0.0);
    let q_out = t.output();
    t.node(Q_OP_NAME, &[&out, &q_scale, &q_zp], &[&q_out]);
    let (g, _, modified) = apply(t);
    let got = (count(&g, "Where"), count(&g, DQ_OP_NAME), count(&g, Q_OP_NAME), modified);
    assert_eq!(got, expected, "{zp_dq:?} {zp_q:?} {is_dq_1} {is_dq_2}");
}

#[test]
fn where_dummy_dq_test() {
    for zp in [DataType::U8, DataType::U16] {
        where_with_dq_input(zp, zp, true, true, (1, 2, 1, false));
        where_with_dq_input(zp, zp, true, false, (1, 2, 1, true));
        where_with_dq_input(zp, zp, false, true, (1, 2, 1, true));
        where_with_dq_input(zp, zp, false, false, (1, 0, 1, false));
    }
    // The DQ takes u8 and the Q gives u16.
    where_with_dq_input(DataType::U8, DataType::U16, true, false, (1, 1, 1, false));
    where_with_dq_input(DataType::U8, DataType::U16, false, true, (1, 1, 1, false));
}

/// The original's `WhereDummyDqTest_DqWithoutZeroPoint` and `WhereDummyDqTest_DqWithMissingZeroPointPlaceholder`: the
/// DQ branch has no zero point, left out or as an empty input; the optimizer leaves the graph.
fn where_with_dq_without_zero_point(placeholder: bool) {
    let mut t = QdqBuilder::new(21, false);
    let input = t.input(DataType::U8, &SHAPE);
    let scale = t.scalar(DataType::F32, 1.0);
    let in1 = t.intermediate();
    if placeholder {
        t.node(DQ_OP_NAME, &[&input, &scale, ""], &[&in1]);
    } else {
        t.node(DQ_OP_NAME, &[&input, &scale], &[&in1]);
    }
    let in2 = t.scalar(DataType::F32, 0.5);
    let cond = t.input(DataType::Bool, &SHAPE);
    let out = t.intermediate();
    t.node("Where", &[&cond, &in1, &in2], &[&out]);
    let q_scale = t.scalar(DataType::F32, 0.5);
    let q_zp = t.scalar(DataType::U8, 0.0);
    let q_out = t.output();
    t.node(Q_OP_NAME, &[&out, &q_scale, &q_zp], &[&q_out]);
    let (g, _, modified) = apply(t);
    let got = (count(&g, "Where"), count(&g, DQ_OP_NAME), count(&g, Q_OP_NAME), modified);
    assert_eq!(got, (1, 1, 1, false), "placeholder {placeholder}");
}

#[test]
fn where_dummy_dq_test_dq_without_zero_point() {
    where_with_dq_without_zero_point(false);
}

#[test]
fn where_dummy_dq_test_dq_with_missing_zero_point_placeholder() {
    where_with_dq_without_zero_point(true);
}

/// The value the dummy DQ of a scalar branch `x` gives back, for a DQ branch of `zp_type`.
fn dummy_dq_value(zp_type: DataType, x: f64) -> f32 {
    let mut t = QdqBuilder::new(21, false);
    let in1 = branch(&mut t, true, zp_type, false);
    let in2 = t.scalar(DataType::F32, x);
    let cond = t.input(DataType::Bool, &SHAPE);
    let out = t.intermediate();
    t.node("Where", &[&cond, &in1, &in2], &[&out]);
    let (q_scale, q_zp, q_out) = (t.scalar(DataType::F32, 0.5), t.scalar(zp_type, 0.0), t.output());
    t.node(Q_OP_NAME, &[&out, &q_scale, &q_zp], &[&q_out]);
    let (g, w, modified) = apply(t);
    assert!(modified, "{zp_type:?} {x}");
    let where_node = g.nodes.iter().find(|n| n.op_type == "Where").expect("the Where");
    let dummy = g
        .nodes
        .iter()
        .find(|n| n.op_type == DQ_OP_NAME && n.outputs[0] == where_node.inputs[2])
        .expect("the dummy DQ");
    let scalar = |i: usize| {
        let value = dummy.inputs[i].expect("an input");
        let init = g.initializers.iter().find(|x| x.value == value).expect("a weight");
        crate::optimize::graph_edit::weight_f64s(&w[init.tensor as usize])[0]
    };
    #[expect(clippy::cast_possible_truncation, reason = "a dequantized value of single precision")]
    let value = ((scalar(0) - scalar(2)) * scalar(1)) as f32;
    value
}

#[test]
fn where_dummy_dq_gives_back_zero_and_negative_scalars() {
    for zp_type in [DataType::I8, DataType::U8, DataType::I16, DataType::U16] {
        for x in [0.0f32, -0.5, 0.75] {
            let got = dummy_dq_value(zp_type, f64::from(x));
            assert!((got - x).abs() < 1e-6, "{zp_type:?} {x}: {got}");
        }
    }
}

fn where_with_non_q_consumer(
    zp: DataType,
    is_dq_1: bool,
    is_dq_2: bool,
    expected_dq: usize,
    use_op_consumer: bool,
) {
    let mut t = QdqBuilder::new(21, false);
    let in1 = branch(&mut t, is_dq_1, zp, false);
    let in2 = branch(&mut t, is_dq_2, zp, false);
    let cond = t.input(DataType::Bool, &SHAPE);
    if use_op_consumer {
        let out = t.intermediate();
        t.node("Where", &[&cond, &in1, &in2], &[&out]);
        let add_input = t.input(DataType::F32, &SHAPE);
        let add_out = t.output();
        t.node("Add", &[&out, &add_input], &[&add_out]);
    } else {
        let out = t.output();
        t.node("Where", &[&cond, &in1, &in2], &[&out]);
    }
    let (g, _, modified) = apply(t);
    let got = (count(&g, "Where"), count(&g, DQ_OP_NAME), count(&g, Q_OP_NAME), modified);
    assert_eq!(got, (1, expected_dq, 0, false), "{zp:?} {is_dq_1} {is_dq_2} {use_op_consumer}");
}

#[test]
fn where_dummy_dq_test_non_q_linear_consumer() {
    for zp in [DataType::U8, DataType::U16] {
        where_with_non_q_consumer(zp, true, true, 2, false);
        where_with_non_q_consumer(zp, true, false, 1, false);
        where_with_non_q_consumer(zp, false, true, 1, false);
        where_with_non_q_consumer(zp, false, false, 0, false);
    }
    where_with_non_q_consumer(DataType::U8, true, true, 2, true);
    where_with_non_q_consumer(DataType::U8, true, false, 1, true);
    where_with_non_q_consumer(DataType::U8, false, true, 1, true);
    where_with_non_q_consumer(DataType::U8, false, false, 0, true);
}

fn where_with_multiple_consumers(
    zp: DataType,
    is_dq_1: bool,
    is_dq_2: bool,
    expected_dq: usize,
    use_two_q_consumers: bool,
) {
    let mut t = QdqBuilder::new(21, false);
    let in1 = branch(&mut t, is_dq_1, zp, true);
    let in2 = branch(&mut t, is_dq_2, zp, true);
    let cond = t.input(DataType::Bool, &SHAPE);
    let out = t.intermediate();
    t.node("Where", &[&cond, &in1, &in2], &[&out]);
    let q_scale = t.scalar(DataType::F32, 1.0);
    let q_zp = t.scalar(zp, 0.0);
    let q_out = t.output();
    t.node(Q_OP_NAME, &[&out, &q_scale, &q_zp], &[&q_out]);
    if use_two_q_consumers {
        let q_scale = t.scalar(DataType::F32, 1.0);
        let q_zp = t.scalar(zp, 0.0);
        let q_out = t.output();
        t.node(Q_OP_NAME, &[&out, &q_scale, &q_zp], &[&q_out]);
    } else {
        let add_input = t.input(DataType::F32, &SHAPE);
        let add_out = t.output();
        t.node("Add", &[&out, &add_input], &[&add_out]);
    }
    let (g, _, modified) = apply(t);
    let got = (count(&g, "Where"), count(&g, DQ_OP_NAME), modified);
    assert_eq!(got, (1, expected_dq, false), "{zp:?} {is_dq_1} {is_dq_2} {use_two_q_consumers}");
}

#[test]
fn where_dummy_dq_test_multiple_consumers() {
    for zp in [DataType::U8, DataType::U16] {
        where_with_multiple_consumers(zp, true, true, 2, true);
        where_with_multiple_consumers(zp, true, false, 1, true);
        where_with_multiple_consumers(zp, false, true, 1, true);
        where_with_multiple_consumers(zp, false, false, 0, true);
    }
    where_with_multiple_consumers(DataType::U8, true, true, 2, false);
    where_with_multiple_consumers(DataType::U8, true, false, 1, false);
    where_with_multiple_consumers(DataType::U8, false, true, 1, false);
    where_with_multiple_consumers(DataType::U8, false, false, 0, false);
}
