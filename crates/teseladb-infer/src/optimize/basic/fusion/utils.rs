// Origin: 75cf34a4ecae6d4f729d32d3ba1a20e19c053eb863e7b170d83380acbbc5e1f6
// Origin: b47728faa27ad057847734c73689fba1925174d80f575cb05fb45ace88212b6b
//! The helpers of the original's optimizer and graph utilities that the fusions of a Reshape and of a Gather read
//! (026 FR-126): integer weights, shapes compared dimension by dimension and the removal of the nodes that only fed
//! a fused node.

use std::collections::{BTreeSet, VecDeque};

use crate::model::{Node, Weight};
use crate::optimize::graph_edit::{Editor, is_scalar, weight_i64s};
use crate::tensor::Dim;

/// The elements of the constant weight of int64 or int32 that `value` is, widened, as the original's
/// `AppendTensorFromInitializer` with a constant required: a weight of this graph that is not a graph input.
pub(super) fn constant_ints(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
) -> Option<Vec<i64>> {
    let tensor = graph.constant_initializer(graph.value_name(value?), false)?;
    weight_i64s(weights.get(tensor as usize)?)
}

/// Whether `value` is a scalar weight of this graph, of int64 or int32, equal to `expected`, as the original's
/// `IsInitializerWithExpectedValue` with no constant required: a weight that is also a graph input counts.
pub(super) fn is_initializer_with_expected_value(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
    expected: i64,
) -> bool {
    let Some(value) = value else { return false };
    if !graph.value(value).is_some_and(is_scalar) {
        return false;
    }
    graph
        .initializer_tensor(value)
        .and_then(|t| weights.get(t as usize))
        .and_then(weight_i64s)
        .and_then(|v| v.first().copied())
        == Some(expected)
}

/// Whether `value` is a weight of this graph or of a graph around it, as the original's `IsInitializer` that looks
/// at the outer graphs.
pub(super) fn is_initializer(graph: &Editor, value: u32) -> bool {
    graph.initializer_tensor(value).is_some() || graph.constant_value(Some(value)).is_some()
}

/// The dimensions of a value, when its shape is known.
pub(super) fn dims(graph: &Editor, value: Option<u32>) -> Option<&[Dim]> {
    Some(graph.value(value?)?.ty.as_ref()?.shape.as_ref()?.dims())
}

/// The number of elements of a value, when every dimension of its shape is known, as the original's
/// `TensorShape::Size` that is not -1.
pub(super) fn known_size(graph: &Editor, value: Option<u32>) -> Option<usize> {
    dims(graph, value)?.iter().try_fold(1usize, |acc, d| match d {
        Dim::Value(v) => acc.checked_mul(*v),
        _ => None,
    })
}

/// Whether a value has `rank` dimensions, all of a known size, as the original's `IsShapeKnownOnAllDims`.
pub(super) fn is_shape_known_on_all_dims(graph: &Editor, value: Option<u32>, rank: usize) -> bool {
    dims(graph, value)
        .is_some_and(|d| d.len() == rank && d.iter().all(|x| matches!(x, Dim::Value(_))))
}

/// Whether a value has as many dimensions as `expected` and each positive one of `expected` is its known size, as
/// the original's `ValidateShape`.
pub(super) fn validate_shape(graph: &Editor, value: Option<u32>, expected: &[i64]) -> bool {
    let Some(d) = dims(graph, value) else { return false };
    d.len() == expected.len()
        && d.iter().zip(expected).all(|(dim, &e)| {
            e <= 0 || matches!(dim, Dim::Value(v) if i64::try_from(*v).is_ok_and(|v| v == e))
        })
}

/// Whether two shapes have the same rank, at least one dimension and the same known size on each, as the original's
/// `CompareShape`.
pub(super) fn compare_shape(a: &[Dim], b: &[Dim]) -> bool {
    !a.is_empty()
        && a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| matches!((x, y), (Dim::Value(p), Dim::Value(q)) if p == q))
}

/// Whether two dimensions are the same known size or the same name.
pub(super) fn same_dim(a: &Dim, b: &Dim) -> bool {
    match (a, b) {
        (Dim::Value(p), Dim::Value(q)) => p == q,
        (Dim::Param(p), Dim::Param(q)) => p == q,
        _ => false,
    }
}

/// Whether a Shape node writes the whole shape of its input: no `start` other than 0 and no `end` other than the
/// largest int64, as the original's `IsFullShapeNode`.
pub(super) fn is_full_shape_node(node: &Node) -> bool {
    let int = |name: &str| node.attribute(name).and_then(crate::model::Attribute::as_int);
    int("start").is_none_or(|s| s == 0) && int("end").is_none_or(|e| e == i64::MAX)
}

/// The integers of an attribute of a node, as the original's `GetRepeatedNodeAttributeValues`.
pub(super) fn attribute_ints(node: &Node, name: &str) -> Option<Vec<i64>> {
    node.attribute(name).and_then(crate::model::Attribute::as_ints).map(<[i64]>::to_vec)
}

/// Removes `start` and, bottom up, the nodes above it that fed only what was removed, as the original's
/// `RemoveNodesWithOneOutputBottomUp`: a node of more than one edge out or that writes a graph output stays, with
/// the nodes above it; `start` goes when it has at most one edge out, the others when they have none left.
pub(super) fn remove_nodes_with_one_output_bottom_up(graph: &mut Editor, start: usize) {
    let mut queue = VecDeque::from([start]);
    let mut removed: BTreeSet<usize> = BTreeSet::new();
    while let Some(index) = queue.pop_front() {
        if removed.contains(&index) {
            continue;
        }
        let Some(node) = graph.node(index) else { continue };
        let edges = graph.output_edges(index).len();
        if edges > 1 || graph.node_produces_graph_output(index) {
            continue;
        }
        for (i, input) in node.inputs.iter().enumerate() {
            let Some(value) = *input else { continue };
            if is_initializer(graph, value) || graph.is_graph_input(value) {
                continue;
            }
            if let Some(parent) = graph.input_node(index, i) {
                queue.push_back(parent);
            }
        }
        if index == start || edges == 0 {
            graph.remove_node(index);
            removed.insert(index);
        }
    }
}
