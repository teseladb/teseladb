// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of `QDQPropagationTransformer` (`QDQPropagation_*`). Its two `GH11605` cases need the transpose
//! optimizer and the selectors of level 2, and its case of a DQ node per channel checks a variant with the transpose
//! optimizer; those variants run with the pipeline (T295).

use super::{CONTRIB, Options, QdqBuilder, as_written, count, level1, op_types_in_order, run};
use crate::model::{AttrValue, Graph, TensorValue};
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME};
use crate::optimize::qdq::{EnsureUniqueDqForNodeUnit, QdqPropagationTransformer};
use crate::tensor::DataType;

const U8: DataType = DataType::U8;

/// The names of Q and DQ in a case, as the original's `GetQDQOpKeys`.
fn qdq_keys(contrib: bool) -> (String, String) {
    if contrib {
        (format!("{CONTRIB}.{Q_OP_NAME}"), format!("{CONTRIB}.{DQ_OP_NAME}"))
    } else {
        (Q_OP_NAME.to_string(), DQ_OP_NAME.to_string())
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// Builds a case and runs the level 1 on it, as the original's tester from the default level to level 1.
fn level1_of(build: impl Fn(&mut QdqBuilder), opset: i64, contrib: bool) -> Graph {
    let mut t = QdqBuilder::new(opset, contrib);
    build(&mut t);
    let (g, mut w) = t.build();
    let mut g = as_written(g);
    level1(&mut g, &mut w, Options::default(), &[]);
    g
}

/// A MaxPool of kernel 3 and padding 1 on the spatial dimensions of a tensor of `rank` dimensions.
fn maxpool(t: &mut QdqBuilder, input: &str, output: &str, rank: usize) {
    let node = t.node("MaxPool", &[input], &[output]);
    t.attribute(node, "pads", AttrValue::Ints(vec![1; (rank - 2) * 2]));
    t.attribute(node, "kernel_shape", AttrValue::Ints(vec![3; rank - 2]));
}

fn transpose(t: &mut QdqBuilder, input: &str, output: &str, perm: &[i64]) {
    let node = t.node("Transpose", &[input], &[output]);
    t.attribute(node, "perm", AttrValue::Ints(perm.to_vec()));
}

const SHAPE: [usize; 4] = [1, 13, 13, 23];
const PERM: [i64; 4] = [0, 3, 1, 2];

#[test]
fn qdq_propagation_q_backward() {
    let cases = [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
    ];
    for (add_op_boundary, include_zp, contrib) in cases {
        let build = |t: &mut QdqBuilder| {
            let input = t.input(DataType::F32, &SHAPE);
            let output = t.output();
            let transpose_input = if add_op_boundary {
                let v = t.intermediate();
                t.node("Sign", &[&input], &[&v]);
                v
            } else {
                input
            };
            let transpose_output = t.intermediate();
            transpose(t, &transpose_input, &transpose_output, &PERM);
            let maxpool_output = t.intermediate();
            maxpool(t, &transpose_output, &maxpool_output, SHAPE.len());
            let reshape_output = t.intermediate();
            let reshape_shape = t.initializer(DataType::I64, &[2], &[-1.0, 0.0]);
            t.node("Reshape", &[&maxpool_output, &reshape_shape], &[&reshape_output]);
            let zp = include_zp.then_some((U8, 129.0));
            t.q(&reshape_output, 0.004, zp, &output);
        };
        let (q, dq) = qdq_keys(contrib);
        let mut expected = Vec::new();
        if add_op_boundary {
            expected.push("Sign".to_string());
        }
        expected.extend([&q, &dq].map(String::clone));
        expected.push("Transpose".to_string());
        expected.extend([&q, &dq].map(String::clone));
        expected.push("MaxPool".to_string());
        expected.extend([&q, &dq].map(String::clone));
        expected.push("Reshape".to_string());
        expected.push(q.clone());
        for opset in [12, 21] {
            let g = level1_of(build, opset, contrib);
            assert_eq!(
                op_types_in_order(&g),
                expected,
                "{add_op_boundary} {include_zp} {contrib} {opset}"
            );
        }
    }
}

/// A Q node of `output_dtype` and no zero point after an Add and a Transpose, at `opset`.
fn q_backward_no_zp_output_dtype(opset: i64) {
    for dtype in [DataType::U8, DataType::I8, DataType::U16, DataType::I16] {
        let build = |t: &mut QdqBuilder| {
            let input = t.input(DataType::F32, &[1, 2, 2]);
            let output = t.output();
            let one = t.scalar(DataType::F32, 1.0);
            let add_output = t.intermediate();
            t.node("Add", &[&input, &one], &[&add_output]);
            let transpose_output = t.intermediate();
            t.node("Transpose", &[&add_output], &[&transpose_output]);
            let q = t.q(&transpose_output, 1.0, None, &output);
            t.attribute(q, "output_dtype", AttrValue::Int(i64::from(dtype.format_code())));
        };
        let g = level1_of(build, opset, false);
        let expected = strings(&["Add", Q_OP_NAME, DQ_OP_NAME, "Transpose", Q_OP_NAME]);
        assert_eq!(op_types_in_order(&g), expected, "{dtype:?} {opset}");
    }
}

#[test]
fn qdq_propagation_q_backward_no_zp_output_dtype_attribute() {
    q_backward_no_zp_output_dtype(21);
}

#[test]
fn qdq_propagation_q_backward_no_zp_output_dtype_attribute_opset23() {
    q_backward_no_zp_output_dtype(23);
}

#[test]
fn qdq_propagation_dq_forward_no_zp_output_dtype_attribute() {
    for dtype in [DataType::I8, DataType::U8, DataType::I16, DataType::U16] {
        let build = |t: &mut QdqBuilder| {
            let input = t.input(dtype, &[1, 2, 2]);
            let dq_output = t.intermediate();
            t.dq(&input, 1.0, None, &dq_output);
            let reshape_shape = t.initializer(DataType::I64, &[1], &[-1.0]);
            let output = t.output();
            t.node("Reshape", &[&dq_output, &reshape_shape], &[&output]);
        };
        let g = level1_of(build, 21, false);
        let expected = strings(&[DQ_OP_NAME, "Reshape", Q_OP_NAME, DQ_OP_NAME]);
        assert_eq!(op_types_in_order(&g), expected, "{dtype:?}");
        let q = g.nodes.iter().find(|n| n.op_type == Q_OP_NAME).expect("a Q node");
        let attr = q
            .attribute("output_dtype")
            .expect("Inserted Q node is missing the output_dtype attribute");
        assert_eq!(attr.as_int(), Some(i64::from(dtype.format_code())), "{dtype:?}");
    }
}

#[test]
fn qdq_propagation_dq_forward() {
    for contrib in [false, true] {
        for (add_op_boundary, include_zp) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let build = |t: &mut QdqBuilder| {
                let input = t.input(U8, &SHAPE);
                let output = t.output();
                let dq_output = t.intermediate();
                let zp = include_zp.then_some((U8, 129.0));
                t.dq(&input, 0.004, zp, &dq_output);
                let transpose_output = t.intermediate();
                transpose(t, &dq_output, &transpose_output, &PERM);
                let maxpool_output = t.intermediate();
                maxpool(t, &transpose_output, &maxpool_output, SHAPE.len());
                let reshape_shape = t.initializer(DataType::I64, &[2], &[-1.0, 0.0]);
                let reshape_output =
                    if add_op_boundary { t.intermediate() } else { output.clone() };
                t.node("Reshape", &[&maxpool_output, &reshape_shape], &[&reshape_output]);
                if add_op_boundary {
                    t.node("Sign", &[&reshape_output], &[&output]);
                }
            };
            let (q, dq) = qdq_keys(contrib);
            let mut expected = vec![dq.clone(), "Transpose".to_string(), q.clone(), dq.clone()];
            expected.extend([
                "MaxPool".to_string(),
                q.clone(),
                dq.clone(),
                "Reshape".to_string(),
                q,
                dq,
            ]);
            if add_op_boundary {
                expected.push("Sign".to_string());
            }
            // The original turns its transpose optimizer off for these cases; level 1 here does not have it.
            for opset in [12, 18, 21] {
                let g = level1_of(build, opset, contrib);
                assert_eq!(
                    op_types_in_order(&g),
                    expected,
                    "{add_op_boundary} {include_zp} {contrib} {opset}"
                );
            }
        }
    }
}

#[test]
fn qdq_propagation_dq_forward_constant_input_no_propagation() {
    // The data of the DQ node is a weight.
    let build = |t: &mut QdqBuilder| {
        let weight = t.initializer(DataType::I8, &[4], &[-10.0, 0.0, 10.0, 20.0]);
        let output = t.output();
        let dq_output = t.intermediate();
        t.dq(&weight, 0.1, Some((DataType::I8, 0.0)), &dq_output);
        let reshape_shape = t.initializer(DataType::I64, &[2], &[2.0, 2.0]);
        t.node("Reshape", &[&dq_output, &reshape_shape], &[&output]);
    };
    let g = level1_of(build, 12, false);
    assert_eq!(op_types_in_order(&g), strings(&[DQ_OP_NAME, "Reshape"]));

    // The data of the DQ node is the output of a Constant node; the transformer runs alone, so that no folding of
    // constants turns the Constant node into a weight first.
    let mut t = QdqBuilder::new(12, false);
    let output = t.output();
    let constant_output = t.intermediate();
    let constant = t.node("Constant", &[], &[&constant_output]);
    let data = [-10i8, 0, 10, 20].iter().flat_map(|v| v.to_le_bytes()).collect();
    t.attribute(
        constant,
        "value",
        AttrValue::Tensor(TensorValue::Inline { dtype: DataType::I8, dims: vec![4], data }),
    );
    let dq_output = t.intermediate();
    t.dq(&constant_output, 0.1, Some((DataType::I8, 0.0)), &dq_output);
    let reshape_shape = t.initializer(DataType::I64, &[2], &[2.0, 2.0]);
    t.node("Reshape", &[&dq_output, &reshape_shape], &[&output]);
    let (mut g, mut w) = t.build();
    run(&[&QdqPropagationTransformer], &mut g, &mut w);
    assert_eq!(count(&g, Q_OP_NAME), 0);
}

#[test]
fn qdq_propagation_stop_at_other_qdq() {
    for contrib in [false, true] {
        for (same_scale, same_zp) in [(false, false), (false, true), (true, false), (true, true)] {
            let build = |t: &mut QdqBuilder| {
                let input = t.input(DataType::F32, &SHAPE);
                let output = t.output();
                let qdq_output = t.qdq_pair(&input, 0.004, (U8, 129.0));
                let reshape_output = t.intermediate();
                let reshape_shape = t.initializer(DataType::I64, &[2], &[-1.0, 0.0]);
                t.node("Reshape", &[&qdq_output, &reshape_shape], &[&reshape_output]);
                let scale = if same_scale { 0.004 } else { 0.0039 };
                let zp = if same_zp { 129.0 } else { 128.0 };
                t.q(&reshape_output, scale, Some((U8, zp)), &output);
            };
            let (q, dq) = qdq_keys(contrib);
            let g = level1_of(build, 12, contrib);
            assert_eq!(op_types_in_order(&g), vec![q.clone(), dq, "Reshape".to_string(), q]);
        }
    }
}

#[test]
fn qdq_propagation_q_no_parent() {
    for contrib in [false, true] {
        let build = |t: &mut QdqBuilder| {
            let input = t.input(DataType::F32, &SHAPE);
            let output = t.output();
            let transpose_output = t.intermediate();
            transpose(t, &input, &transpose_output, &[0, 2, 3, 1]);
            t.q(&transpose_output, 0.0035, Some((U8, 135.0)), &output);
        };
        let (q, dq) = qdq_keys(contrib);
        let g = level1_of(build, 12, contrib);
        assert_eq!(op_types_in_order(&g), vec![q.clone(), dq, "Transpose".to_string(), q]);
    }
}

/// The Transpose before the Q reads a weight: the pair goes between the weight and the Transpose.
#[test]
fn qdq_propagation_q_backward_to_a_weight() {
    let build = |t: &mut QdqBuilder| {
        let weight = t.initializer(DataType::F32, &[1, 2, 2, 1], &[0.5, 0.25, 0.125, 1.0]);
        let output = t.output();
        let transpose_output = t.intermediate();
        transpose(t, &weight, &transpose_output, &[0, 2, 3, 1]);
        t.q(&transpose_output, 0.0035, Some((U8, 135.0)), &output);
    };
    let (q, dq) = qdq_keys(false);
    let g = level1_of(build, 12, false);
    assert_eq!(op_types_in_order(&g), vec![q.clone(), dq, "Transpose".to_string(), q]);
}

#[test]
fn qdq_propagation_dq_no_children() {
    for contrib in [false, true] {
        let build = |t: &mut QdqBuilder| {
            let input = t.input(U8, &SHAPE);
            let output = t.output();
            let dq_output = t.intermediate();
            t.dq(&input, 0.0035, Some((U8, 135.0)), &dq_output);
            transpose(t, &dq_output, &output, &[0, 2, 3, 1]);
        };
        let (q, dq) = qdq_keys(contrib);
        let g = level1_of(build, 12, contrib);
        assert_eq!(op_types_in_order(&g), vec![dq.clone(), "Transpose".to_string(), q, dq]);
    }
}

#[test]
fn qdq_propagation_per_layer_no_propagation() {
    for contrib in [false, true] {
        let build = |t: &mut QdqBuilder| {
            let input = t.input(U8, &SHAPE);
            let output = t.output();
            let dq_output = t.intermediate();
            let scale =
                t.initializer(DataType::F32, &[SHAPE[1]], &[f64::from(0.0035f32); SHAPE[1]]);
            let zp = t.initializer(U8, &[SHAPE[1]], &[135.0; SHAPE[1]]);
            let domain = if contrib { CONTRIB } else { "" };
            t.node_in(domain, DQ_OP_NAME, &[&input, &scale, &zp], &[&dq_output]);
            transpose(t, &dq_output, &output, &[0, 2, 3, 1]);
        };
        let (_, dq) = qdq_keys(contrib);
        // Without the transpose optimizer the DQ node does not move past the Transpose.
        for opset in [12, 18, 19] {
            let g = level1_of(build, opset, contrib);
            assert_eq!(
                op_types_in_order(&g),
                vec![dq.clone(), "Transpose".to_string()],
                "{contrib} {opset}"
            );
        }
    }
}

#[test]
fn qdq_propagation_dq_q() {
    for contrib in [false, true] {
        let build = |t: &mut QdqBuilder| {
            let input = t.input(U8, &SHAPE);
            let output = t.output();
            let dq_output = t.intermediate();
            t.dq(&input, 0.0035, Some((U8, 135.0)), &dq_output);
            t.q(&dq_output, 0.0035, Some((U8, 135.0)), &output);
        };
        let (q, dq) = qdq_keys(contrib);
        let g = level1_of(build, 12, contrib);
        assert_eq!(op_types_in_order(&g), vec![dq, q]);
    }
}

#[test]
fn qdq_propagation_dq_forward_slice_multiple_consumers() {
    for slice_has_graph_output in [false, true] {
        let build = |t: &mut QdqBuilder| {
            let input0 = t.input(U8, &[1, 2, 2, 2]);
            let input1 = t.input(DataType::F32, &[1, 1, 1, 1]);
            let outputs: Vec<String> = (0..5).map(|_| t.output()).collect();
            let dq_output = t.intermediate();
            t.dq(&input0, 1.0, Some((U8, 128.0)), &dq_output);
            let slice_output = if slice_has_graph_output { t.output() } else { t.intermediate() };
            let starts = t.initializer(DataType::I64, &[4], &[0.0; 4]);
            let ends = t.initializer(DataType::I64, &[4], &[1.0; 4]);
            t.node("Slice", &[&dq_output, &starts, &ends], &[&slice_output]);
            t.node("Add", &[&slice_output, &input1], &[&outputs[0]]);
            let transpose0 = t.intermediate();
            t.node("Transpose", &[&slice_output], &[&transpose0]);
            let transpose1 = t.intermediate();
            t.node("Transpose", &[&slice_output], &[&transpose1]);
            let exponent = t.scalar(DataType::F32, 2.0);
            t.node("Pow", &[&transpose0, &exponent], &[&outputs[1]]);
            t.node("Pow", &[&transpose0, &exponent], &[&outputs[2]]);
            t.node("Pow", &[&transpose1, &exponent], &[&outputs[3]]);
            t.node("Pow", &[&transpose1, &exponent], &[&outputs[4]]);
        };
        let mut expected = strings(&[DQ_OP_NAME, "Slice", Q_OP_NAME]);
        if slice_has_graph_output {
            expected.push(DQ_OP_NAME.to_string());
        }
        expected.extend(strings(&[
            DQ_OP_NAME,
            "Add",
            DQ_OP_NAME,
            "Transpose",
            Q_OP_NAME,
            DQ_OP_NAME,
            "Pow",
            DQ_OP_NAME,
            "Pow",
            DQ_OP_NAME,
            "Transpose",
            Q_OP_NAME,
            DQ_OP_NAME,
            "Pow",
            DQ_OP_NAME,
            "Pow",
        ]));
        let mut t = QdqBuilder::new(18, false);
        build(&mut t);
        let (g, mut w) = t.build();
        let mut g = as_written(g);
        // The original's tester registers the transformer alone at level 1.
        run(&[&EnsureUniqueDqForNodeUnit], &mut g, &mut w);
        run(&[&QdqPropagationTransformer], &mut g, &mut w);
        // The original lists the operators in the order of its graph viewer, which follows the indices its graph gave
        // the nodes; the graph here keeps its nodes in topological order after each pass and has no such indices. The
        // case checks the same operators and, edge by edge, the model of the original's comment.
        let mut found = op_types_in_order(&g);
        found.sort();
        expected.sort();
        assert_eq!(found, expected, "{slice_has_graph_output}");
        assert_slice_multiple_consumers(&g, slice_has_graph_output);
    }
}

/// `in0 -> DQ -> Slice -> Q`, then from that Q a DQ to the graph output when the Slice gave one, a DQ to the Add and a
/// DQ to each Transpose, and after each Transpose a Q whose two DQ nodes feed its two Pow nodes.
fn assert_slice_multiple_consumers(g: &Graph, slice_has_graph_output: bool) {
    let editor = crate::optimize::graph_edit::Editor::new(g.clone());
    let op = |i: usize| editor.node(i).map_or("", |n| n.op_type.as_str());
    let readers =
        |i: usize| -> Vec<usize> { editor.output_edges(i).iter().map(|e| e.dst).collect() };
    let only = |i: usize, expected: &str| -> usize {
        let r = readers(i);
        assert_eq!(r.len(), 1, "{} has one reader", op(i));
        assert_eq!(op(r[0]), expected);
        r[0]
    };
    let slice = editor.node_indices().into_iter().find(|&i| op(i) == "Slice").expect("the Slice");
    assert_eq!(op(editor.input_node(slice, 0).expect("the Slice reads a node")), DQ_OP_NAME);
    let q = only(slice, Q_OP_NAME);
    let dqs = readers(q);
    assert!(dqs.iter().all(|&d| op(d) == DQ_OP_NAME));
    let to_output = dqs.iter().filter(|&&d| editor.node_produces_graph_output(d)).count();
    assert_eq!(to_output, usize::from(slice_has_graph_output));
    let mut after: Vec<&str> =
        dqs.iter().filter_map(|&d| readers(d).first().map(|&r| op(r))).collect();
    after.sort_unstable();
    assert_eq!(after, ["Add", "Transpose", "Transpose"]);
    for &d in &dqs {
        for transpose in readers(d).into_iter().filter(|&r| op(r) == "Transpose") {
            let q = only(transpose, Q_OP_NAME);
            let pow_dqs = readers(q);
            assert_eq!(pow_dqs.len(), 2);
            for pow_dq in pow_dqs {
                assert_eq!(op(pow_dq), DQ_OP_NAME);
                only(pow_dq, "Pow");
            }
        }
    }
}
