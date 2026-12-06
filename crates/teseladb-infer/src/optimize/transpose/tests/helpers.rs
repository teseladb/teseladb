//! The original's helpers of its transpose optimizer cases: the cost and counts it checks a graph with, and its cases of
//! a transpose read by a reshape. They only need the `TestBuilder` and `check` of the module that includes them: the
//! optimizer's own tests here, and the comparison of results of the pipeline's tests (`teseladb-infer-ops`), which
//! includes the same case files with a `check` that also runs both graphs. They come from `tests.rs`, whose origin
//! header and row of the import list account for them.

use super::{TestBuilder, check};
use crate::model::{Graph, Node};
use crate::tensor::{DataType, Dim};

/// The cost of the transposes of a graph and its subgraphs, as the original's `EstimateTransposeCost`: one for each
/// dimension of the output that is not 1, five for an output of unknown shape.
pub(super) fn transpose_cost(graph: &Graph) -> usize {
    graph
        .nodes
        .iter()
        .map(|n| {
            let own = if n.op_type == "Transpose" {
                let ty = n
                    .outputs
                    .first()
                    .copied()
                    .flatten()
                    .and_then(|v| graph.value(v))
                    .and_then(|v| v.ty.as_ref());
                match ty.and_then(|t| t.shape.as_ref()) {
                    None => 5,
                    Some(shape) => shape.dims().iter().filter(|d| **d != Dim::Value(1)).count(),
                }
            } else {
                0
            };
            own + n.subgraphs().map(transpose_cost).sum::<usize>()
        })
        .sum()
}

/// How many nodes of an operator of the standard domain the graph has, those of its subgraphs included.
pub(super) fn count(graph: &Graph, op: &str) -> usize {
    graph
        .nodes
        .iter()
        .map(|n| {
            let standard = n.domain.is_empty() || n.domain == teseladb_names::ONNX_DOMAIN_STANDARD;
            usize::from(standard && n.op_type == op)
                + n.subgraphs().map(|g| count(g, op)).sum::<usize>()
        })
        .sum()
}

/// The `perm` of a node.
pub(super) fn perm_of(node: &Node) -> Vec<i64> {
    node.attribute("perm").and_then(|a| a.as_ints()).expect("a perm").to_vec()
}

/// The `perm` of every transpose of the graph, sorted.
pub(super) fn sorted_perms(graph: &Graph) -> Vec<Vec<i64>> {
    let mut perms: Vec<Vec<i64>> =
        graph.nodes.iter().filter(|n| n.op_type == "Transpose").map(perm_of).collect();
    perms.sort();
    perms
}

/// What the optimizer does with a transpose read by a reshape, in the original's `TestTransposeReshape`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reshaped {
    /// Both stay.
    Unchanged,
    /// They become one transpose.
    Merge,
    /// Both go.
    Cancel,
}

/// Mul -> Transpose(perms) -> Reshape(shape) -> Identity, with the Mul's output a graph output so the transpose does
/// not read a graph input, as the original's helpers build it, fed with values from 0 to 1.
fn reshape_graph(
    opset: i64,
    input_shape: &[usize],
    perms: &[i64],
    shape: &[i64],
    allow_zero: bool,
) -> TestBuilder {
    let mut b = TestBuilder::new(opset);
    let dims: Vec<i64> = input_shape.iter().map(|&d| i64::try_from(d).expect("a size")).collect();
    let input = b.input(DataType::F32, Some(&dims));
    b.feed_range(input, input_shape, 0.0, 1.0);
    let mul_arg = b.input(DataType::F32, Some(&[1]));
    b.feed_range(mul_arg, &[1], 0.0, 1.0);
    let shape_value = b.init_i64(&[shape.len()], shape);
    let mul_out = b.output();
    let transpose_out = b.intermediate();
    let reshape_out = b.intermediate();
    let identity_out = b.output();
    b.node("Mul", &[input, mul_arg], &[mul_out]);
    let transpose = b.node("Transpose", &[mul_out], &[transpose_out]);
    b.ints(transpose, "perm", perms);
    let reshape = b.node("Reshape", &[transpose_out, shape_value], &[reshape_out]);
    if allow_zero {
        b.int(reshape, "allowzero", 1);
    }
    b.node("Identity", &[reshape_out], &[identity_out]);
    b
}

fn only_transpose(graph: &Graph) -> &Node {
    graph.nodes.iter().find(|n| n.op_type == "Transpose").expect("a transpose")
}

/// The original's `TestTransposeReshape`.
pub(super) fn transpose_reshape(
    input_shape: &[usize],
    perms: &[i64],
    shape: &[i64],
    expected: Reshaped,
    merged_perms: &[i64],
    allow_zero: bool,
) {
    for opset in [15, 23] {
        let b = reshape_graph(opset, input_shape, perms, shape, allow_zero);
        check(b, |g| match expected {
            Reshaped::Cancel => {
                assert_eq!(count(g, "Transpose"), 0);
                assert_eq!(count(g, "Reshape"), 0);
            }
            Reshaped::Merge => {
                assert_eq!(count(g, "Transpose"), 1);
                assert_eq!(count(g, "Reshape"), 0);
                assert_eq!(perm_of(only_transpose(g)), merged_perms);
            }
            Reshaped::Unchanged => {
                assert_eq!(count(g, "Transpose"), 1);
                assert_eq!(count(g, "Reshape"), 1);
            }
        });
    }
}

/// The original's `TestTransposeReshapeSplit`.
pub(super) fn transpose_reshape_split(
    input_shape: &[usize],
    perms: &[i64],
    shape: &[i64],
    expected_new_perms: &[i64],
) {
    for opset in [15, 23] {
        let b = reshape_graph(opset, input_shape, perms, shape, false);
        check(b, |g| {
            assert_eq!(count(g, "Transpose"), 1);
            assert_eq!(count(g, "Reshape"), 1);
            assert_eq!(perm_of(only_transpose(g)), expected_new_perms);
        });
    }
}

/// The original's `TestTransposeReshapeSplitUnchanged`.
pub(super) fn transpose_reshape_split_unchanged(
    input_shape: &[usize],
    perms: &[i64],
    shape: &[i64],
) {
    for opset in [15, 23] {
        let b = reshape_graph(opset, input_shape, perms, shape, false);
        check(b, |g| {
            assert_eq!(count(g, "Transpose"), 1);
            assert_eq!(count(g, "Reshape"), 1);
            let transpose = only_transpose(g);
            let reshape = g.nodes.iter().find(|n| n.op_type == "Reshape").expect("a reshape");
            assert_eq!(reshape.inputs[0], transpose.outputs[0]);
        });
    }
}
