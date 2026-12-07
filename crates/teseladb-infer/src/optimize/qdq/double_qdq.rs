// Origin: 560e6180a790a82789cc8172e368c8c8e725f6cdc3d256279db3400f6ad783fb
// Origin: dc531120ffb29e78c3c05e4c567b5c8877db368d9e776622b9d8b7598ef9e938
//! The remover of a DQ and Q pair between two Q and DQ pairs, from the original's `DoubleQDQPairsRemover`.
//!
//! In `Q1 -> DQ1 -> Q2 -> DQ2*`, where each Q and the DQ after it undo each other and the two Q nodes quantize to the
//! same type, DQ1 and Q2 go and Q1 feeds every DQ2. When the two pairs have different scales or zero points, Q1 and
//! every DQ2 take the scale and zero point of the range both pairs cover.

use super::util::{
    constant_input, element_bytes, element_count, first_f32, q_type_without_zero_point, quant_range,
};
use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::node_unit::{
    DQ_OP_NAME, Q_OP_NAME, SCALE_ID, ZERO_POINT_ID, is_qdq_pair_supported,
};
use crate::optimize::rule::GraphTransformer;
use crate::tensor::DataType;

/// Removes a DQ and Q pair between two Q and DQ pairs.
pub struct DoubleQdqPairsRemover;

/// The type a Q node quantizes to: that of its constant zero point, or, without one, its `output_dtype` or `u8`.
fn q_zero_point_type(graph: &Editor, weights: &[Weight<'_>], q: usize) -> Option<DataType> {
    let node = graph.node(q)?;
    if node.inputs.get(ZERO_POINT_ID).copied().flatten().is_none() {
        return q_type_without_zero_point(node);
    }
    constant_input(graph, weights, node, ZERO_POINT_ID).map(|w| w.dtype)
}

/// The new scale and zero point of the range both pairs cover, as the original's `FindNewZeroPointAndScale`; `None`
/// when they keep theirs, and an error when the pairs cannot be joined.
fn new_zero_point_and_scale(
    graph: &Editor,
    weights: &[Weight<'_>],
    n1: &Node,
    n2: &Node,
) -> Result<Option<(f32, f32)>, ()> {
    let input = |n: &Node, i: usize| n.inputs.get(i).copied().flatten();
    if input(n1, SCALE_ID) == input(n2, SCALE_ID)
        && input(n1, ZERO_POINT_ID) == input(n2, ZERO_POINT_ID)
    {
        return Ok(None);
    }
    let get = |n, i| constant_input(graph, weights, n, i).ok_or(());
    let (zp1, zp2) = (get(n1, ZERO_POINT_ID)?, get(n2, ZERO_POINT_ID)?);
    let (s1, s2) = (get(n1, SCALE_ID)?, get(n2, SCALE_ID)?);
    // The zero points are of one type: that of Q1's, which DQ1 shares and Q2's matches.
    if s1.dtype != DataType::F32 || s2.dtype != DataType::F32 {
        return Err(());
    }
    if [zp1, zp2, s1, s2].iter().any(|w| element_count(w) != 1) {
        return Err(());
    }
    let zero_point = |w: &Weight<'_>| {
        crate::optimize::graph_edit::weight_f64s(w).first().map(|&v| v as f32).ok_or(())
    };
    let (zero_point_1, zero_point_2) = (zero_point(zp1)?, zero_point(zp2)?);
    let (scale_1, scale_2) = (first_f32(s1).ok_or(())?, first_f32(s2).ok_or(())?);
    if zero_point_1.to_bits() == zero_point_2.to_bits() && (scale_1 - scale_2).abs() < 1e-20 {
        return Ok(None);
    }
    let (q_min, q_max) = quant_range(zp1.dtype).ok_or(())?;
    let real_min = ((q_min - zero_point_1) * scale_1).max((q_min - zero_point_2) * scale_2);
    let real_max = ((q_max - zero_point_1) * scale_1).min((q_max - zero_point_2) * scale_2);
    let new_scale = (real_max - real_min) / (q_max - q_min);
    let new_zero_point = (q_min - real_min / new_scale).round();
    Ok(Some((new_scale, new_zero_point)))
}

/// The weight input `index` of a node reads: its name, type and shape.
type OldInput = (usize, usize, String, DataType, Vec<usize>);

/// The scale and zero point weights of `nodes`, which each reads as a constant (Q1 and every DQ2 are paired with a
/// node of constant scale and zero point).
fn constant_parameters(
    graph: &Editor,
    weights: &[Weight<'_>],
    nodes: impl Iterator<Item = usize>,
) -> Vec<OldInput> {
    nodes
        .flat_map(|node| [(node, SCALE_ID), (node, ZERO_POINT_ID)])
        .filter_map(|(node, index)| {
            let old = constant_input(graph, weights, graph.node(node)?, index)?;
            Some((node, index, old.name.clone(), old.dtype, old.dims.clone()))
        })
        .collect()
}

/// Input `index` of a node reads a new weight of one element `value`, of the type and shape of the weight it read,
/// as the original's `ApplyNewInputValue`.
fn apply_new_input_value(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    (node, index, old_name, dtype, dims): OldInput,
    value: f32,
) {
    let name = format!("DoubleQDQRemoved_{old_name}");
    let new = graph.add_initializer(weights, &name, dtype, dims, element_bytes(dtype, value));
    graph.replace_node_input(node, index, new);
}

/// Tries to reduce `Q1 -> DQ1 -> Q2 -> DQ2*` from Q1 `q1`, as the original's `TryReduceDoubleQDQSequence`.
fn try_reduce_double_qdq_sequence(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    q1: usize,
) -> bool {
    let op_is = |graph: &Editor, n: usize, op: &str| graph.node(n).is_some_and(|n| n.op_type == op);
    let q1_edges = graph.output_edges(q1);
    if !op_is(graph, q1, Q_OP_NAME) || q1_edges.len() != 1 || graph.node_produces_graph_output(q1) {
        return false;
    }
    let (dq1, q1_output) = (q1_edges[0].dst, q1_edges[0].value);
    let dq1_edges = graph.output_edges(dq1);
    let Some(dq1_node) = graph.node(dq1).filter(|n| n.op_type == DQ_OP_NAME).cloned() else {
        return false;
    };
    if graph.input_edges(dq1).len() != 1
        || dq1_edges.len() != 1
        || graph.node_produces_graph_output(dq1)
    {
        return false;
    }
    // A supported pair has a constant zero point, so it has a type.
    let Some(q1_type) = q_zero_point_type(graph, weights, q1)
        .filter(|_| is_qdq_pair_supported(graph, weights, q1, dq1, true))
    else {
        return false;
    };
    let q2 = dq1_edges[0].dst;
    let Some(q2_node) = graph.node(q2).filter(|n| n.op_type == Q_OP_NAME).cloned() else {
        return false;
    };
    if graph.node_produces_graph_output(q2)
        || q_zero_point_type(graph, weights, q2) != Some(q1_type)
    {
        return false;
    }
    let mut dq2s = Vec::new();
    for edge in graph.output_edges(q2) {
        if !op_is(graph, edge.dst, DQ_OP_NAME)
            || !is_qdq_pair_supported(graph, weights, q2, edge.dst, true)
        {
            return false;
        }
        dq2s.push(edge.dst);
    }
    if dq2s.is_empty() || quant_range(q1_type).is_none() {
        return false;
    }
    match new_zero_point_and_scale(graph, weights, &dq1_node, &q2_node) {
        Err(()) => return false,
        Ok(None) => {}
        Ok(Some((scale, zero_point))) => {
            let nodes = std::iter::once(q1).chain(dq2s.iter().copied());
            for old in constant_parameters(graph, weights, nodes) {
                let value = if old.1 == SCALE_ID { scale } else { zero_point };
                apply_new_input_value(graph, weights, old, value);
            }
        }
    }
    for dq2 in dq2s {
        graph.replace_node_input(dq2, 0, q1_output);
    }
    graph.remove_node(q2);
    graph.remove_node(dq1);
    true
}

impl GraphTransformer for DoubleQdqPairsRemover {
    fn name(&self) -> &str {
        "DoubleQDQPairsRemover"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        _level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for node in graph.topological_order() {
            modified |= try_reduce_double_qdq_sequence(graph, weights, node);
        }
        Ok(modified)
    }
}
