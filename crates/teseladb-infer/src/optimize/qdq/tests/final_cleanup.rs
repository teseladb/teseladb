// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `QDQFinalCleanupTransformer`, run as its tester runs them: the transformers of level 1 and
//! then the cleanup.

use super::{Options, QdqBuilder, count, dq_count, level1, q_count};
use crate::model::{AttrValue, Graph, Weight};
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME};
use crate::optimize::qdq::QdqFinalCleanup;
use crate::tensor::DataType;

const OPSETS: [i64; 3] = [12, 18, 19];
const U8_128: (DataType, f64) = (DataType::U8, 128.0);

fn cleanup(
    t: QdqBuilder,
    enable_q_dq_cleanup: bool,
    options: Options,
) -> (Graph, Vec<Weight<'static>>) {
    let (mut g, mut w) = t.build();
    let cleanup = QdqFinalCleanup { enable_q_dq_cleanup };
    level1(&mut g, &mut w, options, &[&cleanup]);
    (g, w)
}

/// Inputs, each through a Q and DQ pair, into a Concat, then a Q and a DQ to the output.
fn basic_qdq(opset: i64, contrib: bool, block_last_dq: bool, block_first_dq: bool) -> QdqBuilder {
    let mut t = QdqBuilder::new(opset, contrib);
    let mut concat_inputs = Vec::new();
    for (i, shape) in [[1, 2, 4], [1, 3, 4]].iter().enumerate() {
        let input = t.input(DataType::F32, shape);
        let dq = t.qdq_pair(&input, 0.05, U8_128);
        if i == 0 && block_first_dq {
            let out = t.output();
            t.node("Identity", &[&dq], &[&out]);
        }
        concat_inputs.push(dq);
    }
    let concat_output = t.intermediate();
    let inputs: Vec<&str> = concat_inputs.iter().map(String::as_str).collect();
    let concat = t.node("Concat", &inputs, &[&concat_output]);
    t.attribute(concat, "axis", AttrValue::Int(1));
    let q_output = t.intermediate();
    t.q(&concat_output, 0.05, Some(U8_128), &q_output);
    let output = t.output();
    t.dq(&q_output, 0.05, Some(U8_128), &output);
    if block_last_dq {
        let out = t.output();
        t.node("Identity", &[&output], &[&out]);
    }
    t
}

#[test]
fn qdq_final_cleanup_transformer_basic_qdq_cleanup() {
    for contrib in [false, true] {
        for (block_last, block_first) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            for opset in OPSETS {
                let t = basic_qdq(opset, contrib, block_last, block_first);
                let (g, _) = cleanup(t, true, Options::default());
                // The original expects every pair to go, also those it means to block.
                assert_eq!(q_count(&g, contrib), 0, "{contrib} {block_last} {block_first}");
                assert_eq!(dq_count(&g, contrib), 0);
                assert_eq!(count(&g, "Concat"), 1);
            }
        }
    }
}

/// An input, maybe through a Transpose, into a Q read by two DQ nodes, each maybe into a Transpose.
fn basic_qdqs(
    opset: i64,
    contrib: bool,
    is_input_q: bool,
    is_dq1_output: bool,
    is_dq2_output: bool,
) -> QdqBuilder {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(DataType::F32, &[1, 2, 4]);
    let q_input = if is_input_q {
        input
    } else {
        let out = t.intermediate();
        t.node("Transpose", &[&input], &[&out]);
        out
    };
    let q_output = t.intermediate();
    t.q(&q_input, 0.05, Some(U8_128), &q_output);
    for is_output in [is_dq1_output, is_dq2_output] {
        if is_output {
            let out = t.output();
            t.dq(&q_output, 0.05, Some(U8_128), &out);
        } else {
            let dq_output = t.intermediate();
            t.dq(&q_output, 0.05, Some(U8_128), &dq_output);
            let out = t.output();
            t.node("Transpose", &[&dq_output], &[&out]);
        }
    }
    t
}

const FLAGS: [(bool, bool, bool); 8] = [
    (true, true, true),
    (false, true, true),
    (true, false, true),
    (false, false, true),
    (true, true, false),
    (false, true, false),
    (true, false, false),
    (false, false, false),
];

#[test]
fn qdq_final_cleanup_transformer_basic_qdqs_cleanup() {
    for contrib in [false, true] {
        for (a, b, c) in FLAGS {
            for opset in OPSETS {
                let (g, _) = cleanup(basic_qdqs(opset, contrib, a, b, c), true, Options::default());
                assert_eq!(q_count(&g, contrib), 0, "{contrib} {a} {b} {c}");
                assert_eq!(dq_count(&g, contrib), 0);
                let transposes = usize::from(!a) + usize::from(!b) + usize::from(!c);
                assert_eq!(count(&g, "Transpose"), transposes);
            }
        }
    }
}

#[test]
fn qdq_final_cleanup_transformer_basic_dq_q_clean_up() {
    for contrib in [false, true] {
        for matching in [true, false] {
            for opset in OPSETS {
                let mut t = QdqBuilder::new(opset, contrib);
                let input = t.input(DataType::F32, &[1, 2, 4]);
                let dq1 = t.qdq_pair(&input, 0.05, U8_128);
                let (scale2, zp2) = if matching { (0.05, 128.0) } else { (0.06, 129.0) };
                let q2 = t.intermediate();
                t.q(&dq1, scale2, Some((DataType::U8, zp2)), &q2);
                let out = t.output();
                t.dq(&q2, scale2, Some((DataType::U8, zp2)), &out);
                let (g, _) = cleanup(t, false, Options::default());
                // The double pair remover fuses both pairs into one in either case.
                let ops: Vec<&str> = g.nodes.iter().map(|n| n.op_type.as_str()).collect();
                assert_eq!(ops, [Q_OP_NAME, DQ_OP_NAME], "{contrib} {matching}");
                assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 1));
            }
        }
    }
}

/// An input, maybe through a Transpose, into a DQ read by two Q nodes, each maybe into a Transpose.
fn basic_dqqs(
    opset: i64,
    contrib: bool,
    is_input_dq: bool,
    is_q1_output: bool,
    is_q2_output: bool,
) -> QdqBuilder {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(DataType::U8, &[1, 2, 4]);
    let dq_input = if is_input_dq {
        input
    } else {
        let out = t.intermediate();
        t.node("Transpose", &[&input], &[&out]);
        out
    };
    let dq_output = t.intermediate();
    t.dq(&dq_input, 0.05, Some(U8_128), &dq_output);
    for is_output in [is_q1_output, is_q2_output] {
        if is_output {
            let out = t.output();
            t.q(&dq_output, 0.05, Some(U8_128), &out);
        } else {
            let q_output = t.intermediate();
            t.q(&dq_output, 0.05, Some(U8_128), &q_output);
            let out = t.output();
            t.node("Transpose", &[&q_output], &[&out]);
        }
    }
    t
}

#[test]
fn qdq_final_cleanup_transformer_basic_dq_qs_cleanup() {
    // The original turns the optimizers of quantization off at level 1 for these graphs.
    let options = Options { disable_quant_qdq: true, ..Options::default() };
    for contrib in [false, true] {
        for (a, b, c) in FLAGS {
            for opset in OPSETS {
                let (g, _) = cleanup(basic_dqqs(opset, contrib, a, b, c), true, options);
                assert_eq!(q_count(&g, contrib), 0, "{contrib} {a} {b} {c}");
                assert_eq!(dq_count(&g, contrib), 0);
                let transposes = usize::from(!a) + usize::from(!b) + usize::from(!c);
                assert_eq!(count(&g, "Transpose"), transposes);
            }
        }
    }
}

#[test]
fn qdq_final_cleanup_transformer_graph_input_to_output() {
    for contrib in [false, true] {
        for is_q_dq in [true, false] {
            for opset in OPSETS {
                let mut t = QdqBuilder::new(opset, contrib);
                let dtype = if is_q_dq { DataType::F32 } else { DataType::U8 };
                let input = t.input(dtype, &[1, 2, 4]);
                let first = t.intermediate();
                let second = t.output();
                if is_q_dq {
                    t.q(&input, 0.05, Some(U8_128), &first);
                    t.dq(&first, 0.05, Some(U8_128), &second);
                } else {
                    t.dq(&input, 0.05, Some(U8_128), &first);
                    t.q(&first, 0.05, Some(U8_128), &second);
                }
                let (g, _) = cleanup(t, is_q_dq, Options::default());
                // An Identity joins the graph input to the graph output.
                assert_eq!(q_count(&g, contrib), 0, "{contrib} {is_q_dq}");
                assert_eq!(dq_count(&g, contrib), 0);
                assert_eq!(count(&g, "Identity"), 1);
            }
        }
    }
}
