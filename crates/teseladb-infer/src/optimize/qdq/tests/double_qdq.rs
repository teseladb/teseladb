// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `DoubleQDQPairsRemover`.

use super::{Options, QdqBuilder, dq_count, level1, q_count, run};
use crate::optimize::qdq::DoubleQdqPairsRemover;
use crate::tensor::DataType;

/// Q1, DQ1, Q2 and DQ2 of the zero points and scales given, as the original's `BuildDoubleQDQTestCases`, through
/// level 1; the Q and DQ nodes left.
fn double_qdq(
    opset: i64,
    contrib: bool,
    zps: [(DataType, f64); 4],
    scales: [f32; 4],
) -> (usize, usize) {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(DataType::F32, &[11, 22, 33, 44]);
    let q1 = t.intermediate();
    let dq1 = t.intermediate();
    let q2 = t.intermediate();
    let dq2 = t.output();
    t.q(&input, scales[0], Some(zps[0]), &q1);
    t.dq(&q1, scales[1], Some(zps[1]), &dq1);
    t.q(&dq1, scales[2], Some(zps[2]), &q2);
    t.dq(&q2, scales[3], Some(zps[3]), &dq2);
    let (mut g, mut w) = t.build();
    level1(&mut g, &mut w, Options::default(), &[]);
    (q_count(&g, contrib), dq_count(&g, contrib))
}

const GOOD_U8_1: f64 = 80.0;
const GOOD_U8_2: f64 = 40.0;
const BAD_U8: f64 = 13.0;
const GOOD_S8_1: f64 = 99.0;
const GOOD_S8_2: f64 = -112.0;
const BAD_S8: f64 = 42.0;
const GOOD_FP_1: f32 = 4.0;
const GOOD_FP_2: f32 = 8.0;
const BAD_FP: f32 = 1.11;

fn expected(succeed: bool) -> (usize, usize) {
    if succeed { (1, 1) } else { (2, 2) }
}

fn all_u8(succeed: bool, zps: [f64; 4], scales: [f32; 4]) {
    for contrib in [false, true] {
        let zps = zps.map(|z| (DataType::U8, z));
        assert_eq!(double_qdq(12, contrib, zps, scales), expected(succeed), "contrib {contrib}");
    }
}

fn all_s8(succeed: bool, zps: [f64; 4], scales: [f32; 4]) {
    for contrib in [false, true] {
        for opset in [12, 18, 19] {
            let zps = zps.map(|z| (DataType::I8, z));
            let got = double_qdq(opset, contrib, zps, scales);
            assert_eq!(got, expected(succeed), "contrib {contrib} opset {opset}");
        }
    }
}

#[test]
fn double_qdq_pairs() {
    let good = [GOOD_FP_1, GOOD_FP_1, GOOD_FP_2, GOOD_FP_2];
    all_u8(true, [GOOD_U8_1, GOOD_U8_1, GOOD_U8_2, GOOD_U8_2], good);
    all_s8(true, [GOOD_S8_1, GOOD_S8_1, GOOD_S8_2, GOOD_S8_2], good);

    // Two unsigned and two signed.
    for contrib in [false, true] {
        let zps = [
            (DataType::U8, GOOD_U8_1),
            (DataType::U8, GOOD_U8_1),
            (DataType::I8, GOOD_S8_2),
            (DataType::I8, GOOD_S8_2),
        ];
        assert_eq!(double_qdq(12, contrib, zps, good), (2, 2));
    }

    // A different zero point within a pair.
    all_u8(false, [GOOD_U8_1, BAD_U8, GOOD_U8_2, GOOD_U8_2], good);
    all_u8(false, [GOOD_U8_1, GOOD_U8_1, GOOD_U8_2, BAD_U8], good);
    all_s8(false, [GOOD_S8_1, BAD_S8, GOOD_S8_2, GOOD_S8_2], good);
    all_s8(false, [GOOD_S8_1, GOOD_S8_1, GOOD_S8_2, BAD_S8], good);

    // A different scale within a pair.
    let u8s = [GOOD_U8_1, GOOD_U8_1, GOOD_U8_2, GOOD_U8_2];
    all_u8(false, u8s, [GOOD_FP_1, BAD_FP, GOOD_FP_2, GOOD_FP_2]);
    all_u8(false, u8s, [GOOD_FP_1, GOOD_FP_1, BAD_FP, GOOD_FP_2]);
}

/// The middle zero point of a type, as the original's `(max - min) / 2`.
fn middle(dtype: DataType) -> f64 {
    match dtype {
        DataType::U8 => 127.0,
        _ => 32767.0,
    }
}

/// Q, DQ, Q and DQ of the same scale and zero point, where the node `output_index` writes the graph output, as the
/// original's `BuildDoubleQDQWithoutLastOutput`.
fn without_last_output(
    dtype: DataType,
    output_index: usize,
    contrib: bool,
    opset: i64,
) -> (usize, usize) {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(DataType::F32, &[2, 3, 4]);
    let outputs: Vec<String> =
        (0..4).map(|i| if i == output_index { t.output() } else { t.intermediate() }).collect();
    let zp = Some((dtype, middle(dtype)));
    let scale = 0.003;
    t.q(&input, scale, zp, &outputs[0]);
    t.dq(&outputs[0], scale, zp, &outputs[1]);
    t.q(&outputs[1], scale, zp, &outputs[2]);
    t.dq(&outputs[2], scale, zp, &outputs[3]);
    let (mut g, mut w) = t.build();
    level1(&mut g, &mut w, Options::default(), &[]);
    (q_count(&g, contrib), dq_count(&g, contrib))
}

#[test]
fn double_qdq_without_last_node_being_output() {
    let ms = true;
    // The original's cases of output index 0 and 1 end with a DQ and Q pair in the middle that its transpose optimizer
    // removes at the end of level 1 (an empty DQ and Q pair), not the remover: they are the pipeline's (T295), which
    // runs that optimizer.
    assert_eq!(without_last_output(DataType::U8, 2, false, 12), (2, 2));
    assert_eq!(without_last_output(DataType::U8, 2, ms, 12), (2, 2));
    assert_eq!(without_last_output(DataType::U16, 2, ms, 12), (2, 2));
    assert_eq!(without_last_output(DataType::U16, 2, !ms, 21), (2, 2));

    // The last node writing a graph output does not keep the DQ and Q in the middle.
    assert_eq!(without_last_output(DataType::U8, 3, false, 12), (1, 1));
    assert_eq!(without_last_output(DataType::U8, 3, ms, 12), (1, 1));
    assert_eq!(without_last_output(DataType::U16, 3, ms, 12), (1, 1));
    assert_eq!(without_last_output(DataType::U16, 3, !ms, 21), (1, 1));
}

/// Q1, DQ1, Q2 and one or more DQ2 after Q2, of the zero points, types and scales given, where node
/// `graph_output_index` and every DQ2 write graph outputs, as the original's
/// `BuildDoubleQDQTestCaseWithDuplicateLastDQs`, through level 1 and the remover; the Q and DQ nodes left.
fn duplicate_last_dqs(
    zps: &[(DataType, f64)],
    scales: &[f32],
    graph_output_index: usize,
    contrib: bool,
    opset: i64,
) -> (usize, usize) {
    let mut t = QdqBuilder::new(opset, contrib);
    let input = t.input(DataType::F32, &[1, 2, 2, 2]);
    let outputs: Vec<String> = (0..zps.len())
        .map(|i| if i == graph_output_index || i >= 3 { t.output() } else { t.intermediate() })
        .collect();
    t.q(&input, scales[0], Some(zps[0]), &outputs[0]);
    t.dq(&outputs[0], scales[1], Some(zps[1]), &outputs[1]);
    t.q(&outputs[1], scales[2], Some(zps[2]), &outputs[2]);
    for i in 3..zps.len() {
        t.dq(&outputs[2], scales[i], Some(zps[i]), &outputs[i]);
    }
    let (mut g, mut w) = t.build();
    let remover = DoubleQdqPairsRemover;
    level1(&mut g, &mut w, Options::default(), &[&remover]);
    (q_count(&g, contrib), dq_count(&g, contrib))
}

#[test]
fn double_qdq_pairs_remover_duplicate_last_dqs() {
    let quant_types = [DataType::I8, DataType::U8, DataType::I16, DataType::U16];
    let sixteen = |t: DataType| matches!(t, DataType::I16 | DataType::U16);
    for &quant_type in &quant_types {
        for num_dq2s in 1..=3 {
            let n = 3 + num_dq2s;
            let zps = vec![(quant_type, 1.0); n];
            let scales = vec![0.1; n];
            assert_eq!(duplicate_last_dqs(&zps, &scales, 3, false, 21), (1, num_dq2s));
            let got = duplicate_last_dqs(&zps, &scales, 3, sixteen(quant_type), 19);
            assert_eq!(got, (1, num_dq2s));
        }
    }

    // The middle nodes write a graph output: the pair stays.
    for &quant_type in &quant_types {
        for output_index in 0..3 {
            for num_dq2s in 1..=3 {
                let n = 3 + num_dq2s;
                let zps = vec![(quant_type, 1.0); n];
                let scales = vec![0.1; n];
                // The DQ that writes a graph output is duplicated for the Q after it.
                let dqs = 1 + num_dq2s + usize::from(output_index == 1);
                let got = duplicate_last_dqs(&zps, &scales, output_index, false, 21);
                assert_eq!(got, (2, dqs), "{quant_type:?} output {output_index} {num_dq2s} DQ2");
            }
        }
    }

    // Pairs of different types of quantization: nothing goes.
    for num_dq2s in 1..=2 {
        let n = 3 + num_dq2s;
        let zps: Vec<_> =
            (0..n).map(|i| (if i >= 2 { DataType::I16 } else { DataType::I8 }, 1.0)).collect();
        let scales = vec![0.1; n];
        assert_eq!(duplicate_last_dqs(&zps, &scales, 3, false, 21), (2, 1 + num_dq2s));
    }

    // One of the last DQ nodes has another zero point: nothing goes.
    let mut zps = vec![(DataType::I8, 1.0); 5];
    zps[4] = (DataType::I8, 2.0);
    assert_eq!(duplicate_last_dqs(&zps, &[0.1; 5], 3, false, 21), (2, 3));
}

/// `Q1 -> DQ1 -> Q2 -> DQ2` of an input of `dims`, each node reading the scale and zero point named by `params`
/// (`DQ1`'s scale through an `Identity` when `scale_through_identity`), through the remover alone; whether it changed
/// the graph, and the Q and DQ nodes left.
fn chain(
    t: QdqBuilder,
    dims: &[usize],
    params: [(&str, &str); 4],
    scale_through_identity: bool,
) -> (bool, usize, usize) {
    let mut t = t;
    let input = t.input(DataType::F32, dims);
    let outs = [t.intermediate(), t.intermediate(), t.intermediate(), t.output()];
    let dq1_scale = if scale_through_identity {
        let id = t.intermediate();
        t.node("Identity", &[params[1].0], &[&id]);
        id
    } else {
        params[1].0.to_string()
    };
    t.node(Q_OP, &[&input, params[0].0, params[0].1], &[&outs[0]]);
    t.node(DQ_OP, &[&outs[0], &dq1_scale, params[1].1], &[&outs[1]]);
    t.node(Q_OP, &[&outs[1], params[2].0, params[2].1], &[&outs[2]]);
    t.node(DQ_OP, &[&outs[2], params[3].0, params[3].1], &[&outs[3]]);
    let (mut g, mut w) = t.build();
    let changed = run(&[&DoubleQdqPairsRemover], &mut g, &mut w);
    (changed, q_count(&g, false), dq_count(&g, false))
}

const Q_OP: &str = "QuantizeLinear";
const DQ_OP: &str = "DequantizeLinear";

#[test]
fn double_qdq_pairs_of_shared_or_equal_parameters_are_removed() {
    // One scale and one zero point for the four nodes.
    let mut t = QdqBuilder::new(19, false);
    let (s, z) = (t.scalar(DataType::F32, 0.5), t.scalar(DataType::U8, 10.0));
    let p = (s.as_str(), z.as_str());
    assert_eq!(chain(t, &[2, 2], [p; 4], false), (true, 1, 1));
    // One scale, and zero points of the same value in different weights.
    let mut t = QdqBuilder::new(19, false);
    let s = t.scalar(DataType::F32, 0.5);
    let (z1, z2) = (t.scalar(DataType::U8, 10.0), t.scalar(DataType::U8, 10.0));
    let (p1, p2) = ((s.as_str(), z1.as_str()), (s.as_str(), z2.as_str()));
    assert_eq!(chain(t, &[2, 2], [p1, p1, p2, p2], false), (true, 1, 1));
}

#[test]
fn double_qdq_pairs_of_the_same_zero_point_and_other_scales_take_the_joint_range() {
    let mut t = QdqBuilder::new(19, false);
    let (s1, s2) = (t.scalar(DataType::F32, 0.5), t.scalar(DataType::F32, 0.25));
    let z = t.scalar(DataType::U8, 10.0);
    let (p1, p2) = ((s1.as_str(), z.as_str()), (s2.as_str(), z.as_str()));
    assert_eq!(chain(t, &[2, 2], [p1, p1, p2, p2], false), (true, 1, 1));
}

#[test]
fn double_qdq_pairs_per_axis_of_other_scales_stay() {
    let mut t = QdqBuilder::new(19, false);
    let s1 = t.initializer(DataType::F32, &[2], &[0.5, 0.75]);
    let s2 = t.initializer(DataType::F32, &[2], &[0.25, 0.75]);
    let z = t.initializer(DataType::U8, &[2], &[10.0, 10.0]);
    let (p1, p2) = ((s1.as_str(), z.as_str()), (s2.as_str(), z.as_str()));
    assert_eq!(chain(t, &[2, 2], [p1, p1, p2, p2], false), (false, 2, 2));
}

#[test]
fn double_qdq_pairs_with_a_computed_dq1_scale_stay() {
    let mut t = QdqBuilder::new(19, false);
    let (s, z) = (t.scalar(DataType::F32, 0.5), t.scalar(DataType::U8, 10.0));
    let p = (s.as_str(), z.as_str());
    assert_eq!(chain(t, &[2, 2], [p; 4], true), (false, 2, 2));
}

/// The weight read at input `k` of node `node` becomes one of `dtype`, `dims` and `values`.
fn set_input_weight(
    g: &crate::model::Graph,
    w: &mut [crate::model::Weight<'_>],
    node: usize,
    k: usize,
    (dtype, dims, values): (DataType, &[usize], &[f64]),
) {
    let id = g.nodes[node].inputs[k].expect("the input");
    let name = &g.values[id as usize].name;
    let weight = w.iter_mut().find(|x| &x.name == name).expect("a weight");
    weight.dtype = dtype;
    weight.dims = dims.to_vec();
    weight.data = values.iter().flat_map(|&v| super::element_bytes(dtype, v)).collect();
}

/// `Q1 -> DQ1 -> Q2 -> DQ2` of the zero points `zp` and scales 4 then 8, with `change` applied to the graph's
/// weights (the nodes are 0 to 3); the Q and DQ nodes the remover leaves.
fn changed_pairs(
    zp: DataType,
    change: &dyn Fn(&crate::model::Graph, &mut [crate::model::Weight<'_>]),
) -> (usize, usize) {
    let mut t = QdqBuilder::new(19, false);
    let input = t.input(DataType::F32, &[2, 2]);
    let (q1, dq1, q2, dq2) = (t.intermediate(), t.intermediate(), t.intermediate(), t.output());
    t.q(&input, GOOD_FP_1, Some((zp, 1.0)), &q1);
    t.dq(&q1, GOOD_FP_1, Some((zp, 1.0)), &dq1);
    t.q(&dq1, GOOD_FP_2, Some((zp, 2.0)), &q2);
    t.dq(&q2, GOOD_FP_2, Some((zp, 2.0)), &dq2);
    let (mut g, mut w) = t.build();
    change(&g, &mut w);
    run(&[&DoubleQdqPairsRemover], &mut g, &mut w);
    (q_count(&g, false), dq_count(&g, false))
}

/// The pairs join only with scales of `f32`, parameters of one element and a zero point of a type of a range.
#[test]
fn double_qdq_pairs_of_parameters_the_remover_cannot_join_stay() {
    let none = |_: &crate::model::Graph, _: &mut [crate::model::Weight<'_>]| {};
    assert_eq!(changed_pairs(DataType::U8, &none), (1, 1));
    let f64_scale = |pair: [usize; 2]| {
        move |g: &crate::model::Graph, w: &mut [crate::model::Weight<'_>]| {
            for node in pair {
                set_input_weight(g, w, node, 1, (DataType::F64, &[], &[4.0]));
            }
        }
    };
    assert_eq!(changed_pairs(DataType::U8, &f64_scale([0, 1])), (2, 2));
    assert_eq!(changed_pairs(DataType::U8, &f64_scale([2, 3])), (2, 2));
    let two_zero_points = |g: &crate::model::Graph, w: &mut [crate::model::Weight<'_>]| {
        for node in [0, 1] {
            set_input_weight(g, w, node, 2, (DataType::U8, &[2], &[1.0, 1.0]));
        }
    };
    assert_eq!(changed_pairs(DataType::U8, &two_zero_points), (2, 2));
    assert_eq!(changed_pairs(DataType::I32, &none), (2, 2));
}

#[test]
fn double_qdq_pairs_remover_alone_reports_no_change_without_pairs() {
    let mut t = QdqBuilder::new(13, false);
    let input = t.input(DataType::F32, &[2, 2]);
    let out = t.output();
    t.node("Relu", &[&input], &[&out]);
    let (mut g, mut w) = t.build();
    assert!(!run(&[&DoubleQdqPairsRemover], &mut g, &mut w));
}
