// Origin: b476a6c6a8d914f36b9a7c91c950adf2f27bfa8162de57f03c8328f2d73edcaf
// Origin: 84e7ccdee5fa32fa53ef8bd7e8c2de7dc57b30a602e1b30c1c6a47c3ac582f81
//! The fusion of the subgraph that computes the shape of a Reshape into a constant (026 FR-126), from the original's
//! `ReshapeFusion`.
//!
//! The shape a Reshape reads comes from a Concat whose inputs are each a constant, a dimension of the Reshape's
//! input taken by Shape, Gather and Unsqueeze (written 0, copy the dimension), or a subgraph of one element (written
//! -1, the dimension that is left). When every input is one of those and at most one is -1, the Concat becomes a
//! weight and the nodes that only fed it go. A Reshape that is not fused this way is merged with the Reshape,
//! Squeeze and Unsqueeze nodes after it when the output shape of the last one is known.

use super::STANDARD;
use super::utils::{compare_shape, dims, known_size, same_dim};
use crate::model::{Initializer, Node, ValueType, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::extended::utils::{
    ints_attribute, is_full_shape_node, is_initialized_with_expected_int, is_initializer,
    remove_nodes_with_one_output_bottom_up, tensor_from_initializer, validate_shape,
};
use crate::optimize::graph_edit::{
    EdgeEndToMatch, Editor, is_supported_optype_version_and_domain, matches_op_since_version,
};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim, SymbolicShape};

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
const RESHAPE_VERSIONS: [i64; 8] = [5, 13, 14, 19, 21, 23, 24, 25];
const CONCAT_VERSIONS: [i64; 4] = [1, 4, 11, 13];
const UNSQUEEZE_VERSIONS: &[i64] = &[1, 11, 13, 21, 23, 24, 25];
const GATHER_VERSIONS: &[i64] = &[1, 11, 13];
const SHAPE_VERSIONS: &[i64] = &[1, 13, 15, 19, 21, 23, 24, 25];
const SLICE_VERSIONS: &[i64] = &[1, 11, 13];
const BINARY_VERSIONS: &[i64] = &[7, 13, 14];
/// The Unsqueeze versions that take the axes as an attribute.
const UNSQUEEZE_AXES_ATTRIBUTE: [i64; 2] = [1, 11];
/// The value of the shape that copies a dimension of the input.
const COPY_DIM: i64 = 0;
/// The value of the shape that takes what the other dimensions leave.
const INFER_DIM: i64 = -1;
/// The end of a Slice of an older version that means "to the end" (the original compares with `INT_MAX`).
const SLICE_END_TO_THE_END: i64 = i32::MAX as i64;
/// The Slice input edges from which its starts and ends are inputs rather than attributes.
const SLICE_INPUT_EDGES_WITH_INPUTS: usize = 3;

/// Fuses the subgraph that computes the shape of a Reshape into a constant, and contiguous Reshapes into one.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReshapeFusion;

fn step(dst_arg_index: usize, op_type: &'static str, versions: &'static [i64]) -> EdgeEndToMatch {
    EdgeEndToMatch { src_arg_index: 0, dst_arg_index, op_type, versions, domain: STANDARD }
}

fn input(graph: &Editor, node: usize, index: usize) -> Option<u32> {
    graph.node(node)?.inputs.get(index).copied().flatten()
}

/// The axes of an Unsqueeze: its attribute up to version 11, its second input after, as the original's
/// `GetAxesFromUnsqueezeNode`.
fn unsqueeze_axes(graph: &Editor, weights: &[Weight<'_>], unsqueeze: usize) -> Option<Vec<i64>> {
    let node = graph.node(unsqueeze)?;
    if matches_op_since_version(node, &UNSQUEEZE_AXES_ATTRIBUTE) {
        return ints_attribute(node, "axes");
    }
    tensor_from_initializer(graph, weights, node.inputs.get(1).copied().flatten())
}

fn axes_are_zero(graph: &Editor, weights: &[Weight<'_>], unsqueeze: usize) -> bool {
    unsqueeze_axes(graph, weights, unsqueeze).is_some_and(|a| a == [0])
}

/// Whether input `index` of a node has a known shape of one element, as the original's `Is_One_Element_Input`.
fn is_one_element_input(graph: &Editor, node: usize, index: usize) -> bool {
    known_size(graph, input(graph, node, index)) == Some(1)
}

/// The DistilBert pattern of the original's `Match_Linear_Subgraph_1`: the Reshape after `concat` reads
/// `root -> MatMul(hidden x hidden) -> Add(hidden)`. The caller has checked that the Concat has one edge out, to the
/// Reshape whose shape it computes.
fn match_linear_subgraph_1(graph: &Editor, concat: usize, root: usize) -> bool {
    graph.output_edges(concat).first().is_some_and(|e| reads_linear_subgraph(graph, e.dst, root))
}

/// Whether `reshape` reads `root -> MatMul(hidden x hidden) -> Add(hidden)`.
fn reads_linear_subgraph(graph: &Editor, reshape: usize, root: usize) -> bool {
    let path = [step(0, "Add", BINARY_VERSIONS), step(0, "MatMul", &[1, 9, 13])];
    let Some(found) = graph.find_path(reshape, true, &path) else { return false };
    let (add, matmul) = (found[0], found[1]);
    if graph.input_node(matmul, 0).is_some_and(|p| p != root) {
        return false;
    }
    let add_b = input(graph, add, 1);
    if !is_initializer(graph, add_b) {
        return false;
    }
    let Some(&[Dim::Value(hidden)]) = dims(graph, add_b) else { return false };
    let hidden = i64::try_from(hidden).unwrap_or(-1);
    validate_shape(graph, input(graph, matmul, 1), &[hidden, hidden])
}

/// Whether the Shape node `shape` takes the shape of the Reshape's input `root`, as the original's `Match_Shape`:
/// the same value, the input of a GlobalAveragePool that writes `root` when only the batch is taken, a value of the
/// same shape by size or by name, a value whose gathered dimension is the same, or the DistilBert pattern.
fn match_shape(
    graph: &Editor,
    concat: usize,
    shape: usize,
    root: Option<u32>,
    gather_index: i64,
) -> bool {
    let shape_input = input(graph, shape, 0);
    if shape_input == root {
        return true;
    }
    let pool = root.and_then(|r| graph.producer(r)).and_then(|(p, _)| graph.node(p));
    if let Some(pool) = pool
        && pool.op_type == "GlobalAveragePool"
        && pool.inputs.first().copied().flatten().is_some_and(|v| Some(v) == shape_input)
        && gather_index == 0
    {
        return true;
    }
    if let (Some(a), Some(b)) = (dims(graph, shape_input), dims(graph, root)) {
        if compare_shape(a, b) {
            return true;
        }
        if !a.is_empty() && a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_dim(x, y)) {
            return true;
        }
        if let Ok(i) = usize::try_from(gather_index)
            && i < a.len()
            && i < b.len()
            && same_dim(&a[i], &b[i])
        {
            return true;
        }
    }
    graph.input_node(shape, 0).is_some_and(|before| match_linear_subgraph_1(graph, concat, before))
}

/// Whether input `index` of `concat` is `root -> Shape -> Gather -> Unsqueeze` taking dimension `gather_index` of
/// `root`, as the original's `Match_One_Element_Output_Subgraph_1`; with `one_element_only`, a Gather of indices of
/// one element is enough.
fn match_one_element_output_subgraph_1(
    graph: &Editor,
    weights: &[Weight<'_>],
    root: Option<u32>,
    concat: usize,
    index: usize,
    gather_index: usize,
    one_element_only: bool,
) -> bool {
    let path = [
        step(index, "Unsqueeze", UNSQUEEZE_VERSIONS),
        step(0, "Gather", GATHER_VERSIONS),
        step(0, "Shape", SHAPE_VERSIONS),
    ];
    let Some(found) = graph.find_path(concat, true, &path) else { return false };
    let (unsqueeze, gather, shape) = (found[0], found[1], found[2]);
    // A Shape of part of the dimensions would shift the indices of the Gather.
    if graph.node(shape).is_none_or(|n| !is_full_shape_node(n)) {
        return false;
    }
    if !axes_are_zero(graph, weights, unsqueeze) {
        return false;
    }
    if one_element_only && is_one_element_input(graph, gather, 1) {
        return true;
    }
    let expected = i64::try_from(gather_index).unwrap_or(-1);
    is_initialized_with_expected_int(graph, weights, input(graph, gather, 1), expected)
        && match_shape(graph, concat, shape, root, expected)
}

/// Whether input `index` of `node` is `root -> Shape -> Slice -> Squeeze` with a Slice of one element, as the
/// original's `Match_One_Element_Output_Subgraph_2`. As in the original, the starts and ends are read from the inputs
/// only when the Slice has three input edges from nodes, and from the attributes otherwise.
fn match_one_element_output_subgraph_2(
    graph: &Editor,
    weights: &[Weight<'_>],
    root: Option<u32>,
    node: usize,
    index: usize,
) -> bool {
    let path = [
        step(index, "Squeeze", UNSQUEEZE_VERSIONS),
        step(0, "Slice", SLICE_VERSIONS),
        step(0, "Shape", SHAPE_VERSIONS),
    ];
    let Some(found) = graph.find_path(node, true, &path) else { return false };
    let (slice, shape) = (found[1], found[2]);
    if input(graph, shape, 0) != root {
        return false;
    }
    let Some(slice_node) = graph.node(slice) else { return false };
    let (starts, ends) = if graph.input_edges(slice).len() >= SLICE_INPUT_EDGES_WITH_INPUTS {
        (
            tensor_from_initializer(graph, weights, input(graph, slice, 1)).unwrap_or_default(),
            tensor_from_initializer(graph, weights, input(graph, slice, 2)).unwrap_or_default(),
        )
    } else {
        (
            ints_attribute(slice_node, "starts").unwrap_or_default(),
            ints_attribute(slice_node, "ends").unwrap_or_default(),
        )
    };
    let ([start], [end]) = (starts.as_slice(), ends.as_slice()) else { return false };
    (*end >= SLICE_END_TO_THE_END && *start == -1) || end.abs_diff(*start) == 1
}

/// Whether input `index` of `concat` is a subgraph of one element, as the original's `Is_One_Element_Output_Subgraph`:
/// an input of a known shape of one element, a Gather of one element after Shape, or an Unsqueeze on axis 0 of one
/// element, through a Div or Mul of one element or not.
fn is_one_element_output_subgraph(
    graph: &Editor,
    weights: &[Weight<'_>],
    root: Option<u32>,
    concat: usize,
    index: usize,
    gather_index: usize,
) -> bool {
    if is_one_element_input(graph, concat, index)
        || match_one_element_output_subgraph_1(
            graph,
            weights,
            root,
            concat,
            index,
            gather_index,
            true,
        )
    {
        return true;
    }
    let unsqueeze = step(index, "Unsqueeze", UNSQUEEZE_VERSIONS);
    let found = graph
        .find_path(concat, true, &[unsqueeze, step(0, "Div", BINARY_VERSIONS)])
        .or_else(|| graph.find_path(concat, true, &[unsqueeze, step(0, "Mul", BINARY_VERSIONS)]))
        .or_else(|| graph.find_path(concat, true, &[unsqueeze]));
    let Some(found) = found else { return false };
    if !axes_are_zero(graph, weights, found[0]) {
        return false;
    }
    let Some(&binary) = found.get(1) else {
        return is_one_element_input(graph, found[0], 0)
            || match_one_element_output_subgraph_2(graph, weights, root, found[0], 0);
    };
    // The original counts the arguments of the first formal input of the Div or Mul, which is one: only its first
    // input is checked.
    is_one_element_input(graph, binary, 0)
        || match_one_element_output_subgraph_2(graph, weights, root, binary, 0)
}

/// The shape the Concat before a Reshape computes, when the fusion applies: the constants, 0 for a dimension of the
/// input and -1 for a subgraph of one element, with at most one -1.
fn fused_shape(
    graph: &Editor,
    weights: &[Weight<'_>],
    reshape: usize,
    concat: usize,
) -> Option<Vec<i64>> {
    let root = input(graph, reshape, 0);
    let concat_node = graph.node(concat)?;
    let is_concat =
        is_supported_optype_version_and_domain(concat_node, "Concat", &CONCAT_VERSIONS, STANDARD)
            || is_supported_optype_version_and_domain(concat_node, "ConcatTraining", &[1], CONTRIB);
    if !is_concat || !graph.check_output_edges(concat, 1) {
        return None;
    }
    let mut shape: Vec<i64> = Vec::with_capacity(concat_node.inputs.len());
    for (i, value) in concat_node.inputs.iter().enumerate() {
        if let Some(values) = tensor_from_initializer(graph, weights, *value) {
            shape.extend(values);
        } else if match_one_element_output_subgraph_1(
            graph,
            weights,
            root,
            concat,
            i,
            shape.len(),
            false,
        ) {
            shape.push(COPY_DIM);
        } else if is_one_element_output_subgraph(graph, weights, root, concat, i, shape.len()) {
            shape.push(INFER_DIM);
        } else {
            return None;
        }
    }
    (shape.iter().filter(|&&d| d == INFER_DIM).count() <= 1).then_some(shape)
}

impl ReshapeFusion {
    /// The fusion of the subgraph that computes the shape, as the original's `Fuse_Subgraph`.
    fn fuse_subgraph(graph: &mut Editor, weights: &mut Vec<Weight<'_>>, reshape: usize) -> bool {
        Self::try_fuse_subgraph(graph, weights, reshape).is_some()
    }

    /// [`Self::fuse_subgraph`]; `None` when it does not apply.
    fn try_fuse_subgraph(
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        reshape: usize,
    ) -> Option<()> {
        // The Concat writes the shape the Reshape reads.
        let out = input(graph, reshape, 1)?;
        let concat = graph.input_node(reshape, 1)?;
        let shape = fused_shape(graph, weights, reshape, concat)?;
        let name = graph.value_name(out).to_string();
        graph.can_replace_node_with_initializer(concat, &name).then_some(())?;
        // The weight takes the name of the Concat's output, which the Reshape already reads.
        let tensor = u32::try_from(weights.len()).unwrap_or(u32::MAX);
        let data = shape.iter().flat_map(|d| d.to_le_bytes()).collect();
        weights.push(Weight {
            name,
            dtype: DataType::I64,
            dims: vec![shape.len()],
            data: std::borrow::Cow::Owned(data),
        });
        graph.initializers.push(Initializer { value: out, tensor });
        let dims = SymbolicShape::new(vec![Dim::Value(shape.len())]).ok();
        graph.values[out as usize].ty = Some(ValueType { dtype: DataType::I64, shape: dims });
        let parents = graph.node(concat).map_or(0, |n| n.inputs.len());
        for i in 0..parents {
            if let Some(parent) = graph.input_node(concat, i) {
                remove_nodes_with_one_output_bottom_up(graph, parent);
            }
        }
        graph.replace_node_with_initializer(concat, out).then_some(())
    }

    /// The merge of a Reshape with the Reshape, Squeeze and Unsqueeze nodes after it into one Reshape to the known
    /// shape of the last one, as the original's `FuseContiguousReshapes`.
    fn fuse_contiguous_reshapes(
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        reshape: usize,
    ) -> bool {
        Self::try_fuse_contiguous_reshapes(graph, weights, reshape).is_some()
    }

    /// [`Self::fuse_contiguous_reshapes`]; `None` when it does not apply.
    fn try_fuse_contiguous_reshapes(
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        reshape: usize,
    ) -> Option<()> {
        let mut chain = vec![reshape];
        let mut shape: Vec<usize> = Vec::new();
        while let Some((next, known)) = next_in_chain(graph, chain[chain.len() - 1]) {
            shape = known;
            chain.push(next);
        }
        // A 0 in the merged shape would copy a dimension of the input: the original stops there.
        if chain.len() < 2 || shape.contains(&0) {
            return None;
        }
        let first = graph.node(reshape)?.clone();
        let shape_name = graph.generate_node_name(&format!("{}_new_shape", first.name));
        let bytes = shape.iter().flat_map(|&d| (d as i64).to_le_bytes()).collect();
        let shape_value =
            graph.add_initializer(weights, &shape_name, DataType::I64, vec![shape.len()], bytes);
        let last_output =
            graph.node(chain[chain.len() - 1]).and_then(|n| n.outputs.first().copied().flatten());
        let fused = Node {
            name: graph.generate_node_name(&format!("{}_new_reshape", first.name)),
            op_type: "Reshape".to_string(),
            inputs: vec![first.inputs.first().copied().flatten(), Some(shape_value)],
            outputs: vec![last_output],
            ..first
        };
        // The node that wrote the first Reshape's shape goes too when nothing else reads it.
        let shape_producer = graph.input_node(reshape, 1);
        let end = graph.add_node(fused);
        graph.finalize_fusion(&chain, end);
        if let Some(producer) = shape_producer
            && graph.output_edges(producer).is_empty()
            && !graph.node_produces_graph_output(producer)
        {
            remove_nodes_with_one_output_bottom_up(graph, producer);
        }
        Some(())
    }
}

/// The node after `current` in a chain of reshapes to merge, with the known shape it writes: the only reader of
/// `current`, which writes no graph output, when it is a Squeeze, an Unsqueeze or a Reshape that keeps no zeros.
fn next_in_chain(graph: &Editor, current: usize) -> Option<(usize, Vec<usize>)> {
    let edges = graph.output_edges(current);
    if graph.node_produces_graph_output(current) || edges.len() != 1 {
        return None;
    }
    let next = edges[0].dst;
    let next_node = graph.node(next)?;
    // A Reshape that keeps zeros cannot be merged into the first one, which does not.
    let mergeable = match next_node.op_type.as_str() {
        "Reshape" => !allows_zero(next_node),
        "Squeeze" | "Unsqueeze" => true,
        _ => false,
    };
    mergeable.then_some(())?;
    let out = next_node.outputs.first().copied().flatten();
    let known = dims(graph, out).and_then(known_dims)?;
    Some((next, known))
}

fn allows_zero(node: &Node) -> bool {
    node.attribute("allowzero").and_then(crate::model::Attribute::as_int).is_some_and(|v| v != 0)
}

fn known_dims(dims: &[Dim]) -> Option<Vec<usize>> {
    dims.iter()
        .map(|d| match d {
            Dim::Value(v) => Some(*v),
            _ => None,
        })
        .collect()
}

impl GraphTransformer for ReshapeFusion {
    fn name(&self) -> &str {
        "ReshapeFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for index in graph.topological_order() {
            let Some(node) = graph.node(index) else { continue };
            // The recursion into the node's subgraphs leaves its operator and attributes as they are.
            let is_reshape = is_supported_optype_version_and_domain(
                node,
                "Reshape",
                &RESHAPE_VERSIONS,
                STANDARD,
            ) && !allows_zero(node);
            modified |= recurse(self, graph, weights, index, level)?;
            if !is_reshape {
                continue;
            }
            if Self::fuse_subgraph(graph, weights, index)
                || Self::fuse_contiguous_reshapes(graph, weights, index)
            {
                modified = true;
            }
        }
        Ok(modified)
    }
}
