// Origin: 212d30cf460022e82c392304e985c257e5132e651b56b8ef7fc17de6284ab63f
// Origin: 902bf0393a0d207c81e63b2f95dfddf98e6d984500c6a6e2f226ce703ef1fb59
//! Q and DQ pairs around the operators that only move data, from the original's `QDQPropagationTransformer`.
//!
//! A Q node is copied backward, as a Q and DQ pair, over the MaxPool, Reshape, Transpose, Squeeze, Unsqueeze and Slice
//! nodes before it, and a DQ node forward over those after it, so that each of them ends up between a DQ node and a
//! Q node of the same scale and zero point and a later optimizer can run it on quantized data. The scale and the zero
//! point must be constant scalars. A DQ node whose data is constant is not copied forward: a later optimizer that
//! changes the type of that DQ node would not change the type of the new Q node. The original duplicates the
//! annotations of layering of the source node on the new nodes; the executor has no layering annotations.

use std::collections::VecDeque;

use crate::model::{AttrValue, Attribute, Node, ValueType, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Edge, Editor, is_supported_optype_version_and_domain, since_version,
};
use crate::optimize::node_unit::{
    DQ_OP_NAME, INPUT_ID, Q_OP_NAME, SCALE_ID, ZERO_POINT_ID, match_dq_node, match_q_node,
    q_or_dq_has_constant_scalar_scale_and_zero_point,
};
use crate::optimize::rule::{GraphTransformer, recurse};

/// Copies Q nodes backward and DQ nodes forward over the operators that only move data.
pub struct QdqPropagationTransformer;

const TRANSFORMER_NAME: &str = "QDQPropagationTransformer";
const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

/// The first opset where a Q node takes the type of its output from `output_dtype` when it has no zero point.
const OUTPUT_DTYPE_SINCE: i64 = 21;

/// Whether a Q or DQ node can be copied over a node, as the original's `CanNodePropagate`.
fn can_node_propagate(node: &Node) -> bool {
    let op = |op_type: &str, versions: &[i64]| {
        is_supported_optype_version_and_domain(node, op_type, versions, STANDARD)
    };
    op("MaxPool", &[12, 22])
        || op("Reshape", &[5, 13, 14, 19, 21, 23, 24, 25])
        || op("Transpose", &[1, 13, 21, 23, 24, 25])
        || op("Squeeze", &[1, 11, 13, 21, 23, 24, 25])
        || op("Unsqueeze", &[1, 11, 13, 21, 23, 24, 25])
        || op("Slice", &[1, 10, 11, 13])
}

/// An edge whose source may be a graph input or a weight and whose destination may be a graph output, as the
/// original's `ExtendedGraphEdge`: the node and its output, the node and its input, the value.
#[derive(Clone, Copy, Debug)]
struct ExtendedEdge {
    src: Option<(usize, usize)>,
    dst: Option<(usize, usize)>,
    value: u32,
}

impl ExtendedEdge {
    fn from_edge(e: Edge) -> ExtendedEdge {
        ExtendedEdge {
            src: Some((e.src, e.src_output)),
            dst: Some((e.dst, e.dst_input)),
            value: e.value,
        }
    }
}

/// The attributes of a new Q node copied from a DQ node: its own, and from opset 21 `output_dtype` with the type of
/// its data, as the original's `MakeQAttrsFromDQ`.
fn q_attributes_from_dq(graph: &Editor, dq: &Node) -> Vec<Attribute> {
    let mut attributes = dq.attributes.clone();
    if since_version(dq).is_some_and(|v| v >= OUTPUT_DTYPE_SINCE) {
        let dtype =
            dq.inputs.get(INPUT_ID).copied().flatten().and_then(|v| graph.value(v)?.ty.as_ref());
        if let Some(ty) = dtype {
            let value = AttrValue::Int(i64::from(ty.dtype.format_code()));
            attributes.retain(|a| a.name != "output_dtype");
            attributes.push(Attribute { name: "output_dtype".to_string(), value });
        }
    }
    attributes
}

/// The attributes of a new DQ node copied from a Q node: only `axis` and `block_size`, as the original's
/// `MakeDQAttrsFromQ`.
fn dq_attributes_from_q(q: &Node) -> Vec<Attribute> {
    q.attributes.iter().filter(|a| a.name == "axis" || a.name == "block_size").cloned().collect()
}

/// What the new Q and DQ nodes take from the node they copy.
struct QdqParams {
    scale: u32,
    zero_point: Option<u32>,
    domain: String,
    version: i64,
    q_attributes: Vec<Attribute>,
    dq_attributes: Vec<Attribute>,
    /// The type of the quantized value between the new Q and DQ nodes.
    quantized: Option<ValueType>,
}

/// Puts a Q node after the source of the edges and a DQ node before each destination, as the original's
/// `InsertQDQPairs`. The edges leave the same value.
fn insert_qdq_pairs(
    graph: &mut Editor,
    edges: &[ExtendedEdge],
    params: &QdqParams,
) -> Result<(), OptimizeError> {
    let Some(first) = edges.first() else {
        return Err(OptimizeError::new(
            TRANSFORMER_NAME,
            "Expected at least one edge into which to insert QDQ pair.",
        ));
    };
    if edges.iter().any(|e| e.value != first.value || (first.src.is_none() && e.dst.is_none())) {
        return Err(OptimizeError::new(
            TRANSFORMER_NAME,
            "QDQ insertion edges do not leave one value",
        ));
    }
    let base = first.value;
    let base_name = graph.value_name(base).to_string();
    let base_ty = graph.value(base).and_then(|v| v.ty.clone());
    let quantized = params.quantized.clone().map(|q| ValueType {
        dtype: q.dtype,
        shape: base_ty.as_ref().and_then(|t| t.shape.clone()),
    });
    let with_quant = |data: u32| {
        let mut inputs = vec![Some(data), Some(params.scale)];
        if let Some(zp) = params.zero_point {
            inputs.push(Some(zp));
        }
        inputs
    };

    let pre_q = if first.src.is_none() {
        base
    } else {
        graph.add_value(&format!("{base_name}_pre_q"), base_ty.clone())
    };
    let q_to_dq = graph.add_value(&format!("{base_name}_q_to_dq"), quantized);
    let q_node = Node {
        name: graph.generate_node_name(&format!("{base_name}_q")),
        domain: params.domain.clone(),
        op_type: Q_OP_NAME.to_string(),
        version: params.version,
        inputs: with_quant(pre_q),
        outputs: vec![Some(q_to_dq)],
        overload: String::new(),
        attributes: params.q_attributes.clone(),
    };
    graph.add_node(q_node);
    let src_output = first
        .src
        .and_then(|(src, output)| graph.node_mut(src).and_then(|n| n.outputs.get_mut(output)));
    if let Some(slot) = src_output {
        *slot = Some(pre_q);
    }

    for (k, edge) in edges.iter().enumerate() {
        let suffix = if k == 0 { String::new() } else { k.to_string() };
        let post_dq = if edge.dst.is_none() {
            base
        } else {
            graph.add_value(&format!("{base_name}_post_dq{suffix}"), base_ty.clone())
        };
        let dq_node = Node {
            name: graph.generate_node_name(&format!("{base_name}_dq{suffix}")),
            domain: params.domain.clone(),
            op_type: DQ_OP_NAME.to_string(),
            version: params.version,
            inputs: with_quant(q_to_dq),
            outputs: vec![Some(post_dq)],
            overload: String::new(),
            attributes: params.dq_attributes.clone(),
        };
        graph.add_node(dq_node);
        if let Some((dst, input)) = edge.dst {
            graph.replace_node_input(dst, input, post_dq);
        }
    }
    Ok(())
}

/// Whether a value is a graph input or a weight of the graph, as the original's `IsInputsIncludingInitializers`.
fn is_input_or_initializer(graph: &Editor, value: u32) -> bool {
    graph.is_graph_input(value) || graph.initializer_tensor(value).is_some()
}

/// The edge into the first input of a node when it is the only reader of a value that is no graph output, or when the
/// value is a graph input or a weight, as the original's `GetPreviousEdge`.
fn previous_edge(graph: &Editor, node: usize) -> Option<ExtendedEdge> {
    let Some(edge) = graph.input_edges(node).into_iter().find(|e| e.dst_input == 0) else {
        let value = graph.node(node)?.inputs.first().copied().flatten()?;
        return is_input_or_initializer(graph, value).then_some(ExtendedEdge {
            src: None,
            dst: Some((node, 0)),
            value,
        });
    };
    let single = !graph.is_graph_output(edge.value)
        && graph.output_edges_of(edge.src, edge.src_output).len() == 1;
    single.then(|| ExtendedEdge::from_edge(edge))
}

/// The edge into the source of `edge` when the source is a node a Q node can be copied over.
fn previous_propagation_edge(graph: &Editor, edge: &ExtendedEdge) -> Option<ExtendedEdge> {
    let (src, _) = edge.src?;
    if !graph.node(src).is_some_and(can_node_propagate) {
        return None;
    }
    previous_edge(graph, src)
}

/// The edges out of the first output of a node, the one to a graph output included, as the original's
/// `GetNextEdges`.
fn next_edges(graph: &Editor, node: usize) -> Vec<ExtendedEdge> {
    let mut edges: Vec<ExtendedEdge> =
        graph.output_edges_of(node, 0).into_iter().map(ExtendedEdge::from_edge).collect();
    let first_output = graph.node(node).and_then(|n| n.outputs.first().copied().flatten());
    if let Some(value) = first_output.filter(|&v| graph.is_graph_output(v)) {
        edges.push(ExtendedEdge { src: Some((node, 0)), dst: None, value });
    }
    edges
}

/// The edges out of the destination of `edge` when it is a node a DQ node can be copied over.
fn next_propagation_edges(graph: &Editor, edge: &ExtendedEdge) -> Vec<ExtendedEdge> {
    let Some((dst, _)) = edge.dst else { return Vec::new() };
    if !graph.node(dst).is_some_and(can_node_propagate) {
        return Vec::new();
    }
    next_edges(graph, dst)
}

/// Whether the data input of a DQ node is a constant weight or the output of a Constant node.
fn dq_data_is_constant(graph: &Editor, dq: &Node) -> bool {
    let data = dq.inputs.get(INPUT_ID).copied().flatten();
    if graph.constant_value(data).is_some() {
        return true;
    }
    data.and_then(|v| graph.producer(v)).and_then(|(p, _)| graph.node(p)).is_some_and(|p| {
        p.op_type == "Constant" && crate::onnx::normalize_domain(&p.domain) == STANDARD
    })
}

/// The scale and the zero point of a Q or DQ node.
fn scale_and_zero_point(node: &Node, zero_point_exists: bool) -> Option<(u32, Option<u32>)> {
    let scale = node.inputs.get(SCALE_ID).copied().flatten()?;
    let zero_point =
        if zero_point_exists { node.inputs.get(ZERO_POINT_ID).copied().flatten() } else { None };
    Some((scale, zero_point))
}

/// Copies each DQ node forward over the nodes after it, group of edges by group of edges, as the original's
/// `PropagateDQForward`.
fn propagate_dq_forward(graph: &mut Editor, nodes: &[usize]) -> Result<bool, OptimizeError> {
    let mut modified = false;
    for &index in nodes {
        let Some(dq) = graph.node(index).cloned() else { continue };
        if !match_dq_node(&dq) || !graph.check_output_edges(index, 1) {
            continue;
        }
        let Some(zero_point_exists) =
            q_or_dq_has_constant_scalar_scale_and_zero_point(graph, index)
        else {
            continue;
        };
        if dq_data_is_constant(graph, &dq) {
            continue;
        }
        let Some((scale, zero_point)) = scale_and_zero_point(&dq, zero_point_exists) else {
            continue;
        };
        let after_dq = next_edges(graph, index);
        if after_dq.len() != 1 {
            continue;
        }
        let quantized = dq.inputs[INPUT_ID].and_then(|v| graph.value(v)?.ty.clone());
        let params = QdqParams {
            scale,
            zero_point,
            domain: dq.domain.clone(),
            version: dq.version,
            q_attributes: q_attributes_from_dq(graph, &dq),
            dq_attributes: dq.attributes.clone(),
            quantized,
        };
        let mut groups = VecDeque::from([next_propagation_edges(graph, &after_dq[0])]);
        while let Some(group) = groups.pop_front() {
            if group.is_empty()
                || any_edge_ends_in_q(graph, &group)
                || any_edge_is_implicit(graph, &group)
            {
                continue;
            }
            insert_qdq_pairs(graph, &group, &params)?;
            modified = true;
            for edge in &group {
                groups.push_back(next_propagation_edges(graph, edge));
            }
        }
    }
    Ok(modified)
}

/// Whether one of the edges ends in a Q node; the original leaves those groups alone to keep things simple.
fn any_edge_ends_in_q(graph: &Editor, edges: &[ExtendedEdge]) -> bool {
    edges.iter().any(|e| e.dst.and_then(|(d, _)| graph.node(d)).is_some_and(match_q_node))
}

/// Whether one of the edges ends in a subgraph that reads the value. The original rewrites only explicit inputs of
/// the destinations; a subgraph reads the value by its name, which the new nodes take, so those groups are left alone.
fn any_edge_is_implicit(graph: &Editor, edges: &[ExtendedEdge]) -> bool {
    edges.iter().any(|e| {
        e.dst.is_some_and(|(d, input)| graph.node(d).is_some_and(|n| input >= n.inputs.len()))
    })
}

/// Copies each Q node backward over the nodes before it, edge by edge, as the original's `PropagateQBackward`.
fn propagate_q_backward(graph: &mut Editor, nodes: &[usize]) -> Result<bool, OptimizeError> {
    let mut modified = false;
    for &index in nodes {
        let Some(q) = graph.node(index).cloned() else { continue };
        if !match_q_node(&q) {
            continue;
        }
        let Some(zero_point_exists) =
            q_or_dq_has_constant_scalar_scale_and_zero_point(graph, index)
        else {
            continue;
        };
        let Some((scale, zero_point)) = scale_and_zero_point(&q, zero_point_exists) else {
            continue;
        };
        let Some(before_q) = previous_edge(graph, index) else { continue };
        let quantized =
            q.outputs.first().copied().flatten().and_then(|v| graph.value(v)?.ty.clone());
        let params = QdqParams {
            scale,
            zero_point,
            domain: q.domain.clone(),
            version: q.version,
            q_attributes: q.attributes.clone(),
            dq_attributes: dq_attributes_from_q(&q),
            quantized,
        };
        let mut current = previous_propagation_edge(graph, &before_q);
        while let Some(edge) = current {
            if edge.src.and_then(|(s, _)| graph.node(s)).is_some_and(match_dq_node) {
                break;
            }
            insert_qdq_pairs(graph, &[edge], &params)?;
            modified = true;
            current = previous_propagation_edge(graph, &edge);
        }
    }
    Ok(modified)
}

impl GraphTransformer for QdqPropagationTransformer {
    fn name(&self) -> &str {
        TRANSFORMER_NAME
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let nodes = graph.topological_order();
        let mut modified = false;
        for &node in &nodes {
            if graph.node(node).is_some() {
                modified |= recurse(self, graph, weights, node, level)?;
            }
        }
        modified |= propagate_q_backward(graph, &nodes)?;
        modified |= propagate_dq_forward(graph, &nodes)?;
        Ok(modified)
    }
}
