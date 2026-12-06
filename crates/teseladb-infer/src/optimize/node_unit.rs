// Origin: bf40611cb4b9fadda8af7501a93ee283fb554c99ed6a98271b12691151c5931b
// Origin: d38ff89a6cae426454be445f08cee6929265db1bc34d0c879410407d5aba4c4b
// Origin: 7cb1e64a60066916071a7e0998689f774c7de6853e8b02bc2d39b5ef1a080dd4
// Origin: bb8846e263c9cbcef3350ca74b4373f454ded7aa0d7282859ea7781fb7af6d00
//! Node units and pairs of quantize and dequantize nodes (026 FR-126), from the original's node unit and its helpers
//! of Q/DQ nodes.
//!
//! A [`NodeUnit`] is a node, or a node with the DequantizeLinear nodes that feed it and the QuantizeLinear nodes that
//! read it (a Q/DQ group), seen as one quantized operation: its inputs and outputs carry their scale and zero point.
//! The functions below decide whether a pair of Q and DQ nodes cancel out and whether a Q or DQ node has a constant
//! scalar scale and zero point.

use super::OptimizeError;
use super::graph_edit::{Editor, is_scalar, is_supported_optype_version_and_domain, weight_f64s};
use crate::model::{Node, Weight};

/// The operator that quantizes.
pub const Q_OP_NAME: &str = "QuantizeLinear";
/// The operator that dequantizes.
pub const DQ_OP_NAME: &str = "DequantizeLinear";
/// The input of the value of a Q or DQ node.
pub const INPUT_ID: usize = 0;
/// The input of its scale.
pub const SCALE_ID: usize = 1;
/// The input of its zero point.
pub const ZERO_POINT_ID: usize = 2;
/// Its inputs.
pub const TOTAL_COUNT: usize = 3;

/// The versions of the standard Q and DQ schemas.
const QDQ_VERSIONS: [i64; 7] = [10, 13, 19, 21, 23, 24, 25];
const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// Whether a node is a QuantizeLinear the optimizers take.
#[must_use]
pub fn match_q_node(node: &Node) -> bool {
    is_supported_optype_version_and_domain(node, Q_OP_NAME, &QDQ_VERSIONS, STANDARD)
        || is_supported_optype_version_and_domain(node, Q_OP_NAME, &[1], CONTRIB)
}

/// Whether a node is a DequantizeLinear the optimizers take.
#[must_use]
pub fn match_dq_node(node: &Node) -> bool {
    is_supported_optype_version_and_domain(node, DQ_OP_NAME, &QDQ_VERSIONS, STANDARD)
        || is_supported_optype_version_and_domain(node, DQ_OP_NAME, &[1], CONTRIB)
}

fn scalar_input(graph: &Editor, node: &Node, input: usize) -> bool {
    node.inputs.get(input).copied().flatten().and_then(|v| graph.value(v)).is_some_and(is_scalar)
}

/// The weight of a constant input of a node.
fn constant<'w, 'a>(
    graph: &Editor,
    weights: &'w [Weight<'a>],
    node: &Node,
    input: usize,
) -> Option<&'w Weight<'a>> {
    let tensor = graph.constant_value(node.inputs.get(input).copied().flatten())?;
    weights.get(tensor as usize)
}

/// The scales and zero points of a Q node and a DQ node, both with three inputs of constant scalars.
fn qdq_constants<'w, 'a>(
    graph: &Editor,
    weights: &'w [Weight<'a>],
    q: &Node,
    dq: &Node,
) -> Option<[&'w Weight<'a>; 4]> {
    if q.inputs.len() != TOTAL_COUNT || dq.inputs.len() != TOTAL_COUNT {
        return None;
    }
    for node in [q, dq] {
        if !scalar_input(graph, node, SCALE_ID) || !scalar_input(graph, node, ZERO_POINT_ID) {
            return None;
        }
    }
    Some([
        constant(graph, weights, q, SCALE_ID)?,
        constant(graph, weights, q, ZERO_POINT_ID)?,
        constant(graph, weights, dq, SCALE_ID)?,
        constant(graph, weights, dq, ZERO_POINT_ID)?,
    ])
}

/// Whether the Q node `q` and the DQ node `dq` have the same constant scalar scale and zero point, so that one
/// undoes the other, as the original's `IsQDQPairSupported`.
#[must_use]
pub fn is_qdq_pair_supported(
    graph: &Editor,
    weights: &[Weight<'_>],
    q: usize,
    dq: usize,
    check_op_type: bool,
) -> bool {
    let (Some(q), Some(dq)) = (graph.node(q), graph.node(dq)) else { return false };
    if check_op_type && (!match_q_node(q) || !match_dq_node(dq)) {
        return false;
    }
    let Some([q_scale, q_zp, dq_scale, dq_zp]) = qdq_constants(graph, weights, q, dq) else {
        return false;
    };
    q_zp.dtype == dq_zp.dtype
        && q_scale.dtype == dq_scale.dtype
        && q_zp.data == dq_zp.data
        && weight_f64s(q_scale).first() == weight_f64s(dq_scale).first()
}

/// Whether the DQ node `dq` followed by the Q node `q` converts between two types of zero point with the same type of
/// scale, as the original's `IsDQQConversion`.
#[must_use]
pub fn is_dq_q_conversion(graph: &Editor, weights: &[Weight<'_>], dq: usize, q: usize) -> bool {
    let (Some(q), Some(dq)) = (graph.node(q), graph.node(dq)) else { return false };
    let Some([q_scale, q_zp, dq_scale, dq_zp]) = qdq_constants(graph, weights, q, dq) else {
        return false;
    };
    dq_zp.dtype != q_zp.dtype && dq_scale.dtype == q_scale.dtype
}

/// Whether a Q or DQ node has a constant scalar scale and, if it has a zero point, a constant scalar one; and whether
/// it has one.
#[must_use]
pub fn q_or_dq_has_constant_scalar_scale_and_zero_point(
    graph: &Editor,
    node: usize,
) -> Option<bool> {
    let node = graph.node(node)?;
    let zero_point_exists = node.inputs.get(ZERO_POINT_ID).copied().flatten().is_some();
    let constant_scalar = |input: usize| {
        scalar_input(graph, node, input) && graph.constant_value(node.inputs[input]).is_some()
    };
    let ok = node.inputs.len() >= 2
        && constant_scalar(SCALE_ID)
        && (!zero_point_exists || constant_scalar(ZERO_POINT_ID));
    ok.then_some(zero_point_exists)
}

/// Whether a DQ node has a constant scalar scale and a constant scalar zero point, as the original's `IsDQSupported`.
#[must_use]
pub fn is_dq_supported(graph: &Editor, dq: usize) -> bool {
    q_or_dq_has_constant_scalar_scale_and_zero_point(graph, dq) == Some(true)
}

/// Whether the scale of a Q or DQ node is a positive constant scalar.
#[must_use]
pub fn is_q_or_dq_scale_positive_constant_scalar(
    graph: &Editor,
    weights: &[Weight<'_>],
    node: usize,
) -> bool {
    let Some(n) = graph.node(node) else { return false };
    if n.inputs.len() < 2 || !scalar_input(graph, n, SCALE_ID) {
        return false;
    }
    constant(graph, weights, n, SCALE_ID)
        .and_then(|w| weight_f64s(w).first().copied())
        .is_some_and(|s| s > 0.0)
}

/// The nodes of a Q/DQ group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeGroup {
    /// The DQ nodes that feed the target.
    pub dq_nodes: Vec<usize>,
    /// The Q nodes that read it.
    pub q_nodes: Vec<usize>,
    /// The target.
    pub target: usize,
    /// A Clip between the target and its Q node that the Q node makes redundant.
    pub redundant_clip: Option<usize>,
}

/// A unit of one node or of a Q/DQ group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeUnitType {
    /// One node.
    SingleNode,
    /// A Q/DQ group.
    QdqGroup,
}

/// The scale and zero point of a quantized input or output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuantParam {
    /// The scale.
    pub scale: u32,
    /// The zero point, if there is one.
    pub zero_point: Option<u32>,
    /// The axis of a scale per channel.
    pub axis: Option<i64>,
}

/// An input or output of a unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeUnitIoDef {
    /// The value; `None` for a missing optional one.
    pub value: Option<u32>,
    /// Its quantization, when it is quantized.
    pub quant_param: Option<QuantParam>,
}

/// A node, or a Q/DQ group, as one operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeUnit {
    dq_nodes: Vec<usize>,
    target: usize,
    redundant_clip: Option<usize>,
    q_nodes: Vec<usize>,
    unit_type: NodeUnitType,
    inputs: Vec<NodeUnitIoDef>,
    outputs: Vec<NodeUnitIoDef>,
    input_edge_count: usize,
}

const UNARY_QLINEAR: [&str; 5] = [
    "QLinearSigmoid",
    "QLinearAveragePool",
    "QLinearGlobalAveragePool",
    "QLinearLeakyRelu",
    "QLinearReduceMean",
];
const BINARY_QLINEAR: [&str; 4] = ["QLinearConv", "QLinearMatMul", "QLinearAdd", "QLinearMul"];
const VARIADIC_QLINEAR: &str = "QLinearConcat";
/// Inputs of a binary QLinear operator with its bias.
const BINARY_WITH_BIAS: usize = 9;

fn axis(node: &Node) -> Option<i64> {
    node.attribute("axis").and_then(crate::model::Attribute::as_int)
}

fn plain(value: Option<u32>) -> NodeUnitIoDef {
    NodeUnitIoDef { value, quant_param: None }
}

fn quantized(
    value: Option<u32>,
    scale: Option<u32>,
    zero_point: Option<u32>,
    axis: Option<i64>,
) -> NodeUnitIoDef {
    NodeUnitIoDef { value, quant_param: scale.map(|scale| QuantParam { scale, zero_point, axis }) }
}

/// The inputs and outputs of a node alone, as the original's `InitForSingleNode`: a QLinear operator, Q or DQ node
/// carries its scales and zero points.
fn single_node_io(node: &Node) -> (Vec<NodeUnitIoDef>, Vec<NodeUnitIoDef>) {
    let i = |k: usize| node.inputs.get(k).copied().flatten();
    let o = |k: usize| node.outputs.get(k).copied().flatten();
    let op = node.op_type.as_str();
    if UNARY_QLINEAR.contains(&op) {
        (vec![quantized(i(0), i(1), i(2), None)], vec![quantized(o(0), i(3), i(4), None)])
    } else if BINARY_QLINEAR.contains(&op) {
        let mut inputs = vec![quantized(i(0), i(1), i(2), None), quantized(i(3), i(4), i(5), None)];
        if node.inputs.len() == BINARY_WITH_BIAS {
            inputs.push(plain(i(8)));
        }
        (inputs, vec![quantized(o(0), i(6), i(7), None)])
    } else if op == DQ_OP_NAME {
        (vec![quantized(i(0), i(1), i(2), axis(node))], vec![plain(o(0))])
    } else if op == Q_OP_NAME {
        (vec![plain(i(0))], vec![quantized(o(0), i(1), i(2), axis(node))])
    } else if op == VARIADIC_QLINEAR {
        let count = node.inputs.len().saturating_sub(2) / 3;
        let inputs =
            (0..count).map(|k| quantized(i(3 * k + 2), i(3 * k + 3), i(3 * k + 4), None)).collect();
        (inputs, vec![quantized(o(0), i(0), i(1), None)])
    } else {
        (
            node.inputs.iter().map(|&v| plain(v)).collect(),
            node.outputs.iter().map(|&v| plain(v)).collect(),
        )
    }
}

/// The inputs (or outputs) of a node of a group: those that a DQ node of the group feeds (that a Q node of the group
/// reads) carry the value before the DQ node (after the Q node) and its scale and zero point.
fn group_io(graph: &Editor, node: usize, io_nodes: &[usize], is_input: bool) -> Vec<NodeUnitIoDef> {
    let Some(target) = graph.node(node) else { return Vec::new() };
    let defs = if is_input { &target.inputs } else { &target.outputs };
    let mut io: Vec<NodeUnitIoDef> = defs.iter().map(|&v| plain(v)).collect();
    let edges = if is_input { graph.input_edges(node) } else { graph.output_edges(node) };
    for e in edges {
        let other = if is_input { e.src } else { e.dst };
        if !io_nodes.contains(&other) {
            continue;
        }
        let Some(q) = graph.node(other) else { continue };
        let slot = if is_input { e.dst_input } else { e.src_output };
        let value = if is_input { q.inputs.first() } else { q.outputs.first() }.copied().flatten();
        let zero_point = if q.inputs.len() == TOTAL_COUNT { q.inputs[ZERO_POINT_ID] } else { None };
        if let Some(def) = io.get_mut(slot) {
            *def = quantized(value, q.inputs.get(SCALE_ID).copied().flatten(), zero_point, axis(q));
        }
    }
    io
}

fn refuse(message: String) -> OptimizeError {
    OptimizeError::new("node unit", &message)
}

impl NodeGroup {
    /// Whether the nodes make a group, as the original's `CanCreateNodeGroup`: each DQ node is read by the target
    /// alone and writes no graph output; a redundant Clip sits alone between the target and one Q node; an output of
    /// the target is read by Q nodes alone or by no Q node, and one read by a Q node is no graph output.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] with the rule the nodes break.
    pub fn can_create(&self, graph: &Editor) -> Result<(), OptimizeError> {
        let name = |n: usize| graph.node(n).map_or("", |x| x.name.as_str()).to_string();
        for &dq in &self.dq_nodes {
            if graph.node_produces_graph_output(dq) {
                return Err(refuse(format!(
                    "QDQ node group cannot have DQ node that produces a graph output. DQ node: {}, target node: {}",
                    name(dq),
                    name(self.target)
                )));
            }
            let edges = graph.output_edges(dq);
            if edges.len() != 1 || edges[0].dst != self.target {
                return Err(refuse(format!(
                    "QDQ node group cannot have DQ that doesn't have a single output edge to the target node. DQ \
                     node: {}, target node: {}",
                    name(dq),
                    name(self.target)
                )));
            }
        }
        if let Some(clip) = self.redundant_clip {
            let target_edges = graph.output_edges(self.target);
            let clip_edges = graph.output_edges(clip);
            let ok = !graph.node_produces_graph_output(self.target)
                && target_edges.len() == 1
                && target_edges[0].dst == clip
                && !graph.node_produces_graph_output(clip)
                && self.q_nodes.len() == 1
                && clip_edges.len() == 1
                && clip_edges[0].dst == self.q_nodes[0];
            return if ok {
                Ok(())
            } else {
                Err(refuse(format!(
                    "QDQ node group cannot have redundant clip node around target node: {}",
                    name(self.target)
                )))
            };
        }
        if self.q_nodes.is_empty() {
            return Ok(());
        }
        let outputs = graph.node(self.target).map_or(0, |n| n.outputs.len());
        let mut consumers: Vec<Option<bool>> = vec![None; outputs];
        for e in graph.output_edges(self.target) {
            let is_q = graph.node(e.dst).is_some_and(|n| n.op_type == Q_OP_NAME);
            match consumers[e.src_output] {
                Some(existing) if existing != is_q => {
                    return Err(refuse(format!(
                        "QDQ node group cannot have an output from the target node being consumed by a Q node and \
                         a non-Q node. target node: {}",
                        name(self.target)
                    )));
                }
                _ => consumers[e.src_output] = Some(is_q),
            }
        }
        for (k, c) in consumers.iter().enumerate() {
            let value = graph.node(self.target).and_then(|n| n.outputs[k]);
            if *c == Some(true) && value.is_some_and(|v| graph.is_graph_output(v)) {
                return Err(refuse(format!(
                    "QDQ node group cannot have an output from the target node that is consumed by a Q node and a \
                     graph output. target node: {} output idx:{k}",
                    name(self.target)
                )));
            }
        }
        Ok(())
    }
}

impl NodeUnit {
    /// The unit of node `node` alone.
    #[must_use]
    pub fn single(graph: &Editor, node: usize) -> NodeUnit {
        let (inputs, outputs) = graph.node(node).map(single_node_io).unwrap_or_default();
        NodeUnit {
            dq_nodes: Vec::new(),
            target: node,
            redundant_clip: None,
            q_nodes: Vec::new(),
            unit_type: NodeUnitType::SingleNode,
            inputs,
            outputs,
            input_edge_count: graph.input_edges(node).len(),
        }
    }

    /// The unit of a Q/DQ group.
    ///
    /// # Errors
    ///
    /// [`OptimizeError`] when the nodes do not make a group ([`NodeGroup::can_create`]).
    pub fn group(graph: &Editor, group: &NodeGroup) -> Result<NodeUnit, OptimizeError> {
        group.can_create(graph)?;
        let output_producer = group.redundant_clip.unwrap_or(group.target);
        let dq_edges: usize = group.dq_nodes.iter().map(|&d| graph.input_edges(d).len()).sum();
        let target_edges = graph.input_edges(group.target).len();
        Ok(NodeUnit {
            dq_nodes: group.dq_nodes.clone(),
            target: group.target,
            redundant_clip: group.redundant_clip,
            q_nodes: group.q_nodes.clone(),
            unit_type: NodeUnitType::QdqGroup,
            inputs: group_io(graph, group.target, &group.dq_nodes, true),
            outputs: group_io(graph, output_producer, &group.q_nodes, false),
            input_edge_count: dq_edges + target_edges.saturating_sub(group.dq_nodes.len()),
        })
    }

    /// Whether it is one node or a group.
    #[must_use]
    pub fn unit_type(&self) -> NodeUnitType {
        self.unit_type
    }

    /// Its inputs.
    #[must_use]
    pub fn inputs(&self) -> &[NodeUnitIoDef] {
        &self.inputs
    }

    /// Its outputs.
    #[must_use]
    pub fn outputs(&self) -> &[NodeUnitIoDef] {
        &self.outputs
    }

    /// The target node.
    #[must_use]
    pub fn target(&self) -> usize {
        self.target
    }

    /// The DQ nodes.
    #[must_use]
    pub fn dq_nodes(&self) -> &[usize] {
        &self.dq_nodes
    }

    /// The Q nodes.
    #[must_use]
    pub fn q_nodes(&self) -> &[usize] {
        &self.q_nodes
    }

    /// The redundant Clip, if there is one.
    #[must_use]
    pub fn redundant_clip(&self) -> Option<usize> {
        self.redundant_clip
    }

    /// Every node of the unit: the DQ nodes, the target, the Clip and the Q nodes.
    #[must_use]
    pub fn all_nodes(&self) -> Vec<usize> {
        let mut nodes = self.dq_nodes.clone();
        nodes.push(self.target);
        nodes.extend(self.redundant_clip);
        nodes.extend_from_slice(&self.q_nodes);
        nodes
    }

    /// The edges that reach the unit from outside.
    #[must_use]
    pub fn input_edge_count(&self) -> usize {
        self.input_edge_count
    }
}
