// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of the rules of level 2 for a Where, a Split, a Transpose, and a Softmax or an ArgMax after a
//! DQ that writes a graph output: `Where`, `Split`, `Split_without_IdenticalChildrenConsolidation`,
//! `Split_with_IdenticalChildrenConsolidation`, `Transpose`, `Transpose_No_Fusion`,
//! `QDQSoftmaxWithDQProducingGraphOutput` and `DropDQSelectorWithDQProducingGraphOutput`. They run the whole level 2;
//! the original's level 1 optimizer of identical children, which the two consolidation cases turn off and on, leaves
//! these graphs as they are.

use super::{CONTRIB, Options, QdqBuilder, count, count_in, dq_count, level2, q_count};
use crate::model::{AttrValue, Graph};
use crate::tensor::DataType;

const I8: DataType = DataType::I8;
const U8: DataType = DataType::U8;
const I16: DataType = DataType::I16;
const U16: DataType = DataType::U16;
const I64: DataType = DataType::I64;

/// `max / 2` of a type, as the original's tests write zero points.
fn half_max(dtype: DataType) -> f64 {
    match dtype {
        DataType::I8 => f64::from(i8::MAX / 2),
        DataType::U8 => f64::from(u8::MAX / 2),
        DataType::I16 => f64::from(i16::MAX / 2),
        _ => f64::from(u16::MAX / 2),
    }
}

fn at_level2(t: QdqBuilder) -> Graph {
    let (mut g, mut w) = t.build();
    level2(&mut g, &mut w, Options::default());
    g
}

#[test]
fn r#where() {
    for contrib in [false, true] {
        let mut t = QdqBuilder::new(12, contrib);
        let cond = t.input(DataType::Bool, &[1]);
        let x = t.input(I8, &[1]);
        let y = t.input(I8, &[1]);
        let zp = Some((I8, half_max(I8)));
        let (dq_x, dq_y, where_output) = (t.intermediate(), t.intermediate(), t.intermediate());
        t.dq(&x, 0.003, zp, &dq_x);
        t.dq(&y, 0.003, zp, &dq_y);
        t.node("Where", &[&cond, &dq_x, &dq_y], &[&where_output]);
        let output = t.output();
        t.q(&where_output, 0.003, zp, &output);
        let g = at_level2(t);
        assert_eq!(count_in(&g, CONTRIB, "QLinearWhere"), 1, "{contrib}");
        assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (0, 0), "{contrib}");
    }
}

/// The original's `BuildQDQSplitTestCase` of one type: a DQ, a Split in three along axis 0 (by the `split` input at
/// opsets 13 to 17, by `num_outputs` from 18), and a Q per output, of a scale `0.001` larger when `diff_scale`.
fn split_case(dtype: DataType, opset: i64, contrib: bool, diff_scale: bool) -> QdqBuilder {
    let shape = [6, 18, 54];
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(dtype, &shape);
    let zp = Some((dtype, half_max(dtype)));
    let dq_output = t.intermediate();
    t.dq(&input, 0.003, zp, &dq_output);
    let mut inputs = vec![dq_output];
    if (13..18).contains(&opset) {
        let part = (shape[0] / 3) as f64;
        inputs.push(t.initializer(I64, &[3], &[part, part, shape[0] as f64 - 2.0 * part]));
    }
    let outputs = [t.intermediate(), t.intermediate(), t.intermediate()];
    let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
    let split = t.node("Split", &refs, &[&outputs[0], &outputs[1], &outputs[2]]);
    t.attribute(split, "axis", AttrValue::Int(0));
    if opset >= 18 {
        t.attribute(split, "num_outputs", AttrValue::Int(3));
    }
    let scale = if diff_scale { 0.003 + 0.001 } else { 0.003 };
    for output in &outputs {
        let q_output = t.output();
        t.q(output, scale, zp, &q_output);
    }
    t
}

#[test]
fn split() {
    let cases = [(I8, false), (I8, true), (I16, true), (U16, true), (I16, false), (U16, false)];
    for same_params in [true, false] {
        for (dtype, contrib) in cases {
            let opsets: &[i64] = if dtype == I8 { &[12, 13, 18, 19, 21] } else { &[21] };
            for &opset in opsets {
                let g = at_level2(split_case(dtype, opset, contrib, !same_params));
                let at = format!("{dtype:?} contrib {contrib} opset {opset} same {same_params}");
                let expected = if same_params { (0, 0) } else { (3, 1) };
                assert_eq!(count(&g, "Split"), 1, "{at}");
                assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), expected, "{at}");
            }
        }
    }
}

/// The original's `BuildConsolidationTestCase` of `i8`: a Q and DQ pair, a Split in three and a Q and DQ pair per
/// output.
fn consolidation_case(opset: i64, contrib: bool) -> QdqBuilder {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(DataType::F32, &[6, 18, 54]);
    let zp = Some((I8, half_max(I8)));
    let (upper_q, upper_dq) = (t.intermediate(), t.intermediate());
    t.q(&input, 0.003, zp, &upper_q);
    t.dq(&upper_q, 0.003, zp, &upper_dq);
    let outputs = [t.intermediate(), t.intermediate(), t.intermediate()];
    let split = t.node("Split", &[&upper_dq], &[&outputs[0], &outputs[1], &outputs[2]]);
    t.attribute(split, "axis", AttrValue::Int(0));
    if opset >= 18 {
        t.attribute(split, "num_outputs", AttrValue::Int(3));
    }
    for output in &outputs {
        let (q, dq) = (t.intermediate(), t.output());
        t.q(output, 0.003, zp, &q);
        t.dq(&q, 0.003, zp, &dq);
    }
    t
}

fn consolidation_tests() {
    for contrib in [false, true] {
        for opset in [12, 18, 19] {
            let g = at_level2(consolidation_case(opset, contrib));
            assert_eq!(count(&g, "Split"), 1, "{contrib} {opset}");
            assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 3), "{contrib} {opset}");
        }
    }
}

#[test]
fn split_without_identical_children_consolidation() {
    consolidation_tests();
}

#[test]
fn split_with_identical_children_consolidation() {
    consolidation_tests();
}

/// The original's `BuildQDQTransposeTestCase`: a DQ, a Mul and a Q before the DQ, Transpose and Q to the output.
fn transpose_case(dtype: DataType, contrib: bool, opset: i64) -> QdqBuilder {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(dtype, &[2, 13, 12, 37]);
    let output = t.output();
    let zp = Some((dtype, half_max(dtype)));
    let (dq0, mul_output, q0) = (t.intermediate(), t.intermediate(), t.intermediate());
    let mul_by = t.initializer(DataType::F32, &[1], &[2.5]);
    t.dq(&input, 0.003, zp, &dq0);
    t.node("Mul", &[&dq0, &mul_by], &[&mul_output]);
    t.q(&mul_output, 0.003, zp, &q0);
    let (dq1, transpose_output) = (t.intermediate(), t.intermediate());
    t.dq(&q0, 0.003, zp, &dq1);
    let transpose = t.node("Transpose", &[&dq1], &[&transpose_output]);
    t.attribute(transpose, "perm", AttrValue::Ints(vec![0, 3, 1, 2]));
    t.q(&transpose_output, 0.003, zp, &output);
    t
}

const TRANSPOSE_CASES: [(DataType, bool, i64); 6] = [
    (U8, false, 12),
    (U8, true, 12),
    (U16, true, 12),
    (I16, true, 12),
    (U16, false, 21),
    (I16, false, 21),
];

#[test]
fn transpose() {
    for (dtype, contrib, opset) in TRANSPOSE_CASES {
        let g = at_level2(transpose_case(dtype, contrib, opset));
        let at = format!("{dtype:?} contrib {contrib} opset {opset}");
        assert_eq!((count(&g, "Transpose"), count(&g, "Mul")), (1, 1), "{at}");
        assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 1), "{at}");
    }
}

#[test]
fn transpose_no_fusion() {
    let cases = [
        (I8, false, 12),
        (I8, true, 12),
        (I16, true, 12),
        (U16, true, 12),
        (I16, false, 21),
        (U16, false, 21),
    ];
    for (dtype, contrib, opset) in cases {
        let mut t = QdqBuilder::new(opset, contrib);
        let input = t.input(dtype, &[2, 13, 12, 37]);
        let output = t.output();
        let dq_output = t.intermediate();
        t.dq(&input, 0.003, Some((dtype, 1.0)), &dq_output);
        // The output of the Transpose is a graph output: the group cannot be made.
        let transpose_output = t.output();
        let transpose = t.node("Transpose", &[&dq_output], &[&transpose_output]);
        t.attribute(transpose, "perm", AttrValue::Ints(vec![0, 3, 1, 2]));
        t.q(&transpose_output, 0.003, Some((dtype, 1.0)), &output);
        let g = at_level2(t);
        let at = format!("{dtype:?} contrib {contrib} opset {opset}");
        assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 1), "{at}");
    }
}

#[test]
fn qdq_softmax_with_dq_producing_graph_output() {
    for contrib in [false, true] {
        for opset in [12, 18, 19] {
            let mut t = QdqBuilder::new(opset, contrib);
            let input = t.input(DataType::F32, &[1, 12, 37]);
            let (dq_output, output) = (t.output(), t.output());
            let input_q = t.intermediate();
            t.q(&input, 0.105, Some((U8, 127.0)), &input_q);
            t.dq(&input_q, 0.105, Some((U8, 127.0)), &dq_output);
            let softmax_output = t.intermediate();
            let softmax = t.node("Softmax", &[&dq_output], &[&softmax_output]);
            t.attribute(softmax, "axis", AttrValue::Int(-1));
            let q = t.intermediate();
            let scale = 1.0 / 256.0;
            t.q(&softmax_output, scale, Some((U8, 0.0)), &q);
            t.dq(&q, scale, Some((U8, 0.0)), &output);
            let g = at_level2(t);
            let at = format!("contrib {contrib} opset {opset}");
            assert_eq!(
                (count_in(&g, CONTRIB, "QLinearSoftmax"), count(&g, "Softmax")),
                (1, 0),
                "{at}"
            );
            // The copy of the first DQ and the second DQ.
            assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 2), "{at}");
        }
    }
}

#[test]
fn drop_dq_selector_with_dq_producing_graph_output() {
    for dq_produces_graph_output in [false, true] {
        for contrib in [false, true] {
            for opset in [12, 18, 19] {
                let mut t = QdqBuilder::new(opset, contrib);
                let input = t.input(DataType::F32, &[1, 4, 8]);
                let output = t.output();
                let input_q = t.intermediate();
                let dq_output =
                    if dq_produces_graph_output { t.output() } else { t.intermediate() };
                t.q(&input, 0.105, Some((U8, 127.0)), &input_q);
                t.dq(&input_q, 0.105, Some((U8, 127.0)), &dq_output);
                let argmax_output = t.intermediate();
                let argmax = t.node("ArgMax", &[&dq_output], &[&argmax_output]);
                t.attribute(argmax, "axis", AttrValue::Int(-1));
                t.node("Identity", &[&argmax_output], &[&output]);
                let g = at_level2(t);
                let at = format!(
                    "graph output {dq_produces_graph_output} contrib {contrib} opset {opset}"
                );
                // With the DQ writing a graph output, the unique DQ nodes give the ArgMax a copy that goes.
                assert_eq!(dq_count(&g, contrib), usize::from(dq_produces_graph_output), "{at}");
                // The ArgMax reads the Q.
                let editor = crate::optimize::graph_edit::Editor::new(g);
                let argmax = editor
                    .node_indices()
                    .into_iter()
                    .find(|&i| editor.node(i).is_some_and(|n| n.op_type == "ArgMax"))
                    .expect("the ArgMax");
                let edges = editor.input_edges(argmax);
                assert_eq!(edges.len(), 1, "{at}");
                let source = editor.node(edges[0].src).map(|n| n.op_type.as_str());
                assert_eq!(source, Some(crate::optimize::node_unit::Q_OP_NAME), "{at}");
            }
        }
    }
}
