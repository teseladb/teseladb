// Origin: 3908aef79e393ed2f9c0f141b0c35bf7bded523c050d9ae1ffc6e383919cd98b
// Origin: 19067622bb1f5cad0ace33de50cd50c9c5ea98ddf4873e03f1a1313b5acff34b
//! The fusions of Gather nodes (026 FR-126), from the original's `GatherSliceToSplitFusion` and
//! `GatherToSliceFusion`.
//!
//! - [`GatherSliceToSplitFusion`] turns the Gather and Slice nodes that read one value along one axis, each a part
//!   of it with no overlap and all of them the whole axis, into one Split; a Gather of a scalar index gets a Squeeze
//!   after its part.
//! - [`GatherToSliceFusion`] turns a Gather whose indices come from a Range into a Slice of the Range's start, limit
//!   and delta.

use std::collections::BTreeMap;

use super::STANDARD;
use super::utils::dims;
use crate::model::{AttrValue, Attribute, Node, ValueType, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Editor, is_scalar, is_supported_optype_version_and_domain, weight_i64s,
};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim, SymbolicShape};

/// The first standard opset in which Gather, Slice, Squeeze, Split and Unsqueeze have the schemas these fusions
/// write.
const OPSET_13: i64 = 13;

/// The standard opset of the graph: the version of its first node of the standard domain.
fn standard_opset(graph: &Editor) -> Option<i64> {
    graph
        .node_indices()
        .into_iter()
        .filter_map(|i| graph.node(i))
        .find(|n| crate::optimize::graph_edit::matches_op_set_domain(n, STANDARD))
        .map(|n| n.version)
}

fn axis_attribute(node: &Node) -> Option<i64> {
    node.attribute("axis").and_then(Attribute::as_int)
}

/// The axis of a Gather, 0 when it has none and made positive for `rank`, as the original's `GetGatherAxis`.
fn gather_axis(node: &Node, rank: i64) -> i64 {
    let axis = axis_attribute(node).unwrap_or(0);
    if axis < 0 { axis + rank } else { axis }
}

/// The value and the rank of the constant scalar of int64 that `value` is, as the original's
/// `GetScalarInt64Initializer`.
fn scalar_int64(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
) -> Option<(i64, usize)> {
    let value = value?;
    if !graph.value(value).is_some_and(is_scalar) {
        return None;
    }
    let weight = weights.get(graph.constant_value(Some(value))? as usize)?;
    if weight.dtype != DataType::I64 {
        return None;
    }
    Some((*weight_i64s(weight)?.first()?, weight.dims.len()))
}

fn input(node: &Node, index: usize) -> Option<u32> {
    node.inputs.get(index).copied().flatten()
}

/// The axis of a Slice, from its constant scalar fourth input, made positive for `rank`.
fn slice_axis(graph: &Editor, weights: &[Weight<'_>], node: &Node, rank: i64) -> Option<i64> {
    if node.inputs.len() < 4 {
        return None;
    }
    let (axis, _) = scalar_int64(graph, weights, input(node, 3))?;
    Some(if axis < 0 { axis + rank } else { axis })
}

/// The axis the first Gather or Slice reads, as the original's `GetAxis`.
fn first_axis(graph: &Editor, weights: &[Weight<'_>], node: &Node, rank: i64) -> Option<i64> {
    match node.op_type.as_str() {
        "Gather" => Some(gather_axis(node, rank)),
        "Slice" => slice_axis(graph, weights, node, rank),
        _ => None,
    }
}

/// A part of the axis a Gather or Slice takes: where it starts, how long it is and whether it needs a Squeeze.
#[derive(Clone, Copy)]
struct Part {
    output: Option<u32>,
    length: i64,
    squeeze: bool,
}

/// What the Gather and Slice nodes of one value share.
struct Axis<'w, 'a> {
    graph: &'a Editor,
    weights: &'a [Weight<'w>],
    rank: i64,
    axis: i64,
    size: i64,
}

impl Axis<'_, '_> {
    /// The part a Gather of version 13 takes, as the original's `IsSupportedGather`: the scalar index along the axis,
    /// not taken before.
    fn gather(&self, node: &Node, consumed: &mut [bool]) -> Option<(i64, Part)> {
        if !is_supported_optype_version_and_domain(node, "Gather", &[OPSET_13], STANDARD)
            || gather_axis(node, self.rank) != self.axis
        {
            return None;
        }
        let (start, index_rank) = scalar_int64(self.graph, self.weights, input(node, 1))?;
        let start = if start < 0 { start + self.size } else { start };
        let slot = consumed.get_mut(usize::try_from(start).ok()?)?;
        if *slot {
            return None;
        }
        *slot = true;
        Some((
            start,
            Part {
                output: node.outputs.first().copied().flatten(),
                length: 1,
                squeeze: index_rank == 0,
            },
        ))
    }

    /// The part a Slice of version 13 takes, as the original's `IsSupportedSlice`: its start and end along the axis,
    /// clamped as the schema says, with a step of 1 and nothing taken before.
    fn slice(&self, node: &Node, consumed: &mut [bool]) -> Option<(i64, Part)> {
        if !is_supported_optype_version_and_domain(node, "Slice", &[OPSET_13], STANDARD)
            || slice_axis(self.graph, self.weights, node, self.rank) != Some(self.axis)
        {
            return None;
        }
        let (start, _) = scalar_int64(self.graph, self.weights, input(node, 1))?;
        let (end, _) = scalar_int64(self.graph, self.weights, input(node, 2))?;
        let clamp = |v: i64| (if v < 0 { v + self.size } else { v }).clamp(0, self.size);
        let (start, end) = (clamp(start), clamp(end));
        if start >= end {
            return None;
        }
        if node.inputs.len() >= 5
            && scalar_int64(self.graph, self.weights, input(node, 4)).map(|s| s.0) != Some(1)
        {
            return None;
        }
        for i in start..end {
            let slot = consumed.get_mut(usize::try_from(i).ok()?)?;
            if *slot {
                return None;
            }
            *slot = true;
        }
        let output = node.outputs.first().copied().flatten();
        Some((start, Part { output, length: end - start, squeeze: false }))
    }
}

/// Fuses the Gather and Slice nodes that split a value along one axis into a Split.
#[derive(Clone, Copy, Debug, Default)]
pub struct GatherSliceToSplitFusion;

/// The values the fusion looks at, as the original: graph inputs and weights read by more than one node, and the
/// single output of a node other than Shape read by more than one edge.
fn candidates(graph: &Editor) -> Vec<u32> {
    let mut values: Vec<u32> =
        graph.inputs.iter().copied().filter(|&v| graph.consumers(v).len() > 1).collect();
    values.extend(
        graph.initializers.iter().map(|i| i.value).filter(|&v| graph.consumers(v).len() > 1),
    );
    for index in graph.topological_order() {
        let Some(node) = graph.node(index) else { continue };
        if node.op_type == "Shape" || node.outputs.len() > 1 || graph.output_edges(index).len() <= 1
        {
            continue;
        }
        if let Some(out) = node.outputs.first().copied().flatten() {
            values.push(out);
        }
    }
    values
}

impl GatherSliceToSplitFusion {
    /// The Split of the readers of `value`, when they split it.
    fn fuse(graph: &mut Editor, weights: &mut Vec<Weight<'_>>, value: u32) -> bool {
        let Some(shape) = dims(graph, Some(value)).map(<[Dim]>::to_vec) else { return false };
        let rank = i64::try_from(shape.len()).unwrap_or(i64::MAX);
        let readers: Vec<usize> = graph
            .consumers(value)
            .into_iter()
            .filter(|&c| {
                graph.node(c).is_some_and(|n| {
                    input(n, 0) == Some(value) && matches!(n.op_type.as_str(), "Gather" | "Slice")
                })
            })
            .collect();
        if readers.len() < 2 {
            return false;
        }
        let Some(first) = graph.node(readers[0]).cloned() else { return false };
        let Some(axis) = first_axis(graph, weights, &first, rank) else { return false };
        let Some(Dim::Value(size)) = usize::try_from(axis).ok().and_then(|a| shape.get(a)) else {
            return false;
        };
        let size = i64::try_from(*size).unwrap_or(i64::MAX);
        let mut consumed = vec![false; usize::try_from(size).unwrap_or(0)];
        let mut parts: BTreeMap<i64, Part> = BTreeMap::new();
        let ctx = Axis { graph, weights, rank, axis, size };
        for &reader in &readers {
            let Some(node) = graph.node(reader) else { return false };
            let Some((start, part)) =
                ctx.gather(node, &mut consumed).or_else(|| ctx.slice(node, &mut consumed))
            else {
                return false;
            };
            parts.insert(start, part);
        }
        if consumed.contains(&false) {
            return false;
        }
        let Some(dtype) = graph.value(value).and_then(|v| v.ty.as_ref()).map(|t| t.dtype) else {
            return false;
        };
        let axis_usize = usize::try_from(axis).unwrap_or(0);
        let mut outputs = Vec::with_capacity(parts.len());
        let mut lengths = Vec::with_capacity(parts.len());
        for part in parts.values() {
            lengths.push(part.length);
            if !part.squeeze {
                outputs.push(part.output);
                continue;
            }
            let mut part_dims = shape.clone();
            part_dims[axis_usize] = Dim::Value(usize::try_from(part.length).unwrap_or(1));
            let ty = ValueType { dtype, shape: SymbolicShape::new(part_dims).ok() };
            let split_output = graph.add_value("split_output", Some(ty));
            let axes_name = graph.generate_node_name("squeeze_axes");
            let axes = graph.add_initializer(
                weights,
                &axes_name,
                DataType::I64,
                vec![1],
                axis.to_le_bytes().to_vec(),
            );
            let squeeze = Node {
                name: graph.generate_node_name("Squeeze"),
                op_type: "Squeeze".to_string(),
                inputs: vec![Some(split_output), Some(axes)],
                outputs: vec![part.output],
                attributes: Vec::new(),
                ..first.clone()
            };
            graph.add_node(squeeze);
            outputs.push(Some(split_output));
        }
        let splits_name = graph.generate_value_name("splits");
        let bytes = lengths.iter().flat_map(|l| l.to_le_bytes()).collect();
        let splits =
            graph.add_initializer(weights, &splits_name, DataType::I64, vec![lengths.len()], bytes);
        let split = Node {
            name: graph.generate_node_name(&format!("{}/GatherSliceToSplitFusion", first.name)),
            op_type: "Split".to_string(),
            inputs: vec![Some(value), Some(splits)],
            outputs,
            attributes: vec![Attribute { name: "axis".to_string(), value: AttrValue::Int(axis) }],
            ..first
        };
        graph.add_node(split);
        for reader in readers {
            graph.remove_node(reader);
        }
        true
    }
}

impl GraphTransformer for GatherSliceToSplitFusion {
    fn name(&self) -> &str {
        "GatherSliceToSplitFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        if standard_opset(graph).is_none_or(|o| o < OPSET_13) {
            return Ok(false);
        }
        let mut modified = false;
        for index in graph.topological_order() {
            if graph.node(index).is_some() {
                modified |= recurse(self, graph, weights, index, level)?;
            }
        }
        for value in candidates(graph) {
            modified |= Self::fuse(graph, weights, value);
        }
        Ok(modified)
    }
}

/// Fuses a Range and the Gather that reads it as indices into a Slice.
#[derive(Clone, Copy, Debug, Default)]
pub struct GatherToSliceFusion;

impl GatherToSliceFusion {
    fn fuse(graph: &mut Editor, weights: &mut Vec<Weight<'_>>, range_index: usize) -> bool {
        let Some(range) = graph.node(range_index).cloned() else { return false };
        let edges = graph.output_edges(range_index);
        if !is_supported_optype_version_and_domain(&range, "Range", &[11, 27], STANDARD)
            || edges.len() != 1
            || graph.node_produces_graph_output(range_index)
        {
            return false;
        }
        let Some(gather) = graph.node(edges[0].dst).cloned() else { return false };
        let range_out = range.outputs.first().copied().flatten();
        if !is_supported_optype_version_and_domain(&gather, "Gather", &[1, 11, 13], STANDARD)
            || input(&gather, 1) != range_out
            || range.inputs.len() != 3
        {
            return false;
        }
        let Some(dtype) =
            range_out.and_then(|v| graph.value(v)).and_then(|v| v.ty.as_ref()).map(|t| t.dtype)
        else {
            return false;
        };
        let one = SymbolicShape::new(vec![Dim::Value(1)]).ok();
        let unsqueezed: Vec<u32> = (0..range.inputs.len())
            .map(|i| {
                graph.add_value(
                    &format!("unsqueeze_output_{i}"),
                    Some(ValueType { dtype, shape: one.clone() }),
                )
            })
            .collect();
        let shared_axes = (range.version >= OPSET_13).then(|| {
            let name = graph.generate_node_name("UnsqueezeAxesInitializer");
            graph.add_initializer(
                weights,
                &name,
                DataType::I64,
                vec![1],
                0i64.to_le_bytes().to_vec(),
            )
        });
        for (i, &out) in unsqueezed.iter().enumerate() {
            let (inputs, attributes) = match shared_axes {
                Some(axes) => (vec![range.inputs[i], Some(axes)], Vec::new()),
                None => (
                    vec![range.inputs[i]],
                    vec![Attribute { name: "axes".to_string(), value: AttrValue::Ints(vec![0]) }],
                ),
            };
            let unsqueeze = Node {
                name: graph.generate_node_name(&format!("Unsqueeze_{i}")),
                op_type: "Unsqueeze".to_string(),
                inputs,
                outputs: vec![Some(out)],
                attributes,
                ..range.clone()
            };
            graph.add_node(unsqueeze);
        }
        // The Slice reads its axes in the type of the Range's elements, int32 or int64.
        let axis = axis_attribute(&gather).unwrap_or(0);
        let axis_bytes = if dtype == DataType::I64 {
            axis.to_le_bytes().to_vec()
        } else {
            i32::try_from(axis).unwrap_or(0).to_le_bytes().to_vec()
        };
        let axes_name = graph.generate_node_name("SliceAxesInitializer");
        let axes = graph.add_initializer(weights, &axes_name, dtype, vec![1], axis_bytes);
        let slice = Node {
            name: graph.generate_node_name("Slice"),
            op_type: "Slice".to_string(),
            inputs: vec![
                input(&gather, 0),
                Some(unsqueezed[0]),
                Some(unsqueezed[1]),
                Some(axes),
                Some(unsqueezed[2]),
            ],
            outputs: vec![gather.outputs.first().copied().flatten()],
            attributes: Vec::new(),
            ..gather
        };
        graph.add_node(slice);
        graph.remove_node(range_index);
        graph.remove_node(edges[0].dst);
        true
    }
}

impl GraphTransformer for GatherToSliceFusion {
    fn name(&self) -> &str {
        "GatherToSliceFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for index in graph.topological_order() {
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            modified |= Self::fuse(graph, weights, index);
        }
        Ok(modified)
    }
}
