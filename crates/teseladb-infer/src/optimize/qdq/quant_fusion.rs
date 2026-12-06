// Origin: 251f08f00abdc090a4bfb3f611867ec882038f1a2f2e5ac1f7d0a813cb3c6423
// Origin: cfee4dcc836860f0c0b241d8e63656a3c74b13d3ba58dfba33d6327bdf1e9b1f
// Origin: 1300bccb04a64c9f5f8a2d8e44889b708fd77d57453fded37f95bfb928108e1d
// Origin: 1340b3846a292f54dc97b88c2a09739afa1971b1e33b70b3356d13483ccda136
//! The Clip and the Relu that the Q after them makes useless, from the original's `ClipQuantFusion` and
//! `ReluQuantFusion`.
//!
//! A Q clamps its output to the range of its type: the values `scale * (q_min - zero_point)` to
//! `scale * (q_max - zero_point)`. A Clip whose bounds hold that range, within the epsilon of `f32`, changes nothing
//! the Q would not, and goes. So does a Relu before a Q whose zero point is the lowest value of its type.

use super::util::{constant_input, element_count, first_f32, quant_range};
use crate::model::{Attribute, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Editor, is_supported_optype_version_and_domain, since_version, weight_f64s,
};
use crate::optimize::node_unit::{DQ_OP_NAME, match_q_node};
use crate::optimize::rule::{RewriteRule, RuleEffect};
use crate::tensor::DataType;

/// Removes a Clip whose range the Q after it already covers.
pub struct ClipQuantFusion;

/// Removes a Relu whose range the Q after it already covers.
pub struct ReluQuantFusion;

/// The Q node that alone reads node `node`, when it has a single output edge.
fn next_q(graph: &Editor, node: usize) -> Option<usize> {
    let edges = graph.output_edges(node);
    let [edge] = edges.as_slice() else { return None };
    graph.node(edge.dst).is_some_and(match_q_node).then_some(edge.dst)
}

/// A constant bound of a Clip of opset 11 or later: the default when the input is missing, the value of a constant
/// weight of one element, or that of a DQ of constant weights; `None` when the bound can change.
fn clip_bound(
    graph: &Editor,
    weights: &[Weight<'_>],
    node: &Node,
    input: usize,
    default: f32,
) -> Option<f32> {
    let Some(value) = node.inputs.get(input).copied().flatten() else { return Some(default) };
    if let Some(weight) = constant_input(graph, weights, node, input) {
        if element_count(weight) != 1 || weight.dtype != DataType::F32 {
            return None;
        }
        return first_f32(weight);
    }
    let (producer, _) = graph.producer(value)?;
    let dq = graph.node(producer).filter(|n| n.op_type == DQ_OP_NAME)?;
    let x = constant_input(graph, weights, dq, 0)?;
    let scale = constant_input(graph, weights, dq, 1)?;
    let zero_point = constant_input(graph, weights, dq, 2)?;
    if [x, scale, zero_point].iter().any(|w| element_count(w) != 1 || w.dims.len() > 1) {
        return None;
    }
    if scale.dtype != DataType::F32
        || !matches!(
            zero_point.dtype,
            DataType::U8 | DataType::I8 | DataType::U16 | DataType::I16 | DataType::I32
        )
        || !matches!(x.dtype, DataType::U8 | DataType::I8 | DataType::U16 | DataType::I16)
    {
        return None;
    }
    let scale = first_f32(scale)?;
    let zero_point = *weight_f64s(zero_point).first()? as f32;
    let x = *weight_f64s(x).first()? as f32;
    Some(scale * (x - zero_point))
}

/// The constant min and max of a Clip, as the original's `GetClipConstantMinMax`.
pub(super) fn clip_constant_min_max(
    graph: &Editor,
    weights: &[Weight<'_>],
    node: &Node,
) -> Option<(f32, f32)> {
    if since_version(node).is_some_and(|v| v < 11) {
        let get = |name: &str| node.attribute(name).and_then(Attribute::as_float);
        return Some((get("min").unwrap_or(f32::MIN), get("max").unwrap_or(f32::MAX)));
    }
    let min = clip_bound(graph, weights, node, 1, f32::MIN)?;
    let max = clip_bound(graph, weights, node, 2, f32::MAX)?;
    Some((min, max))
}

/// The lowest and the highest value a Q node gives back, as the original's `GetQConstantLowerUpper`.
fn q_constant_lower_upper(graph: &Editor, weights: &[Weight<'_>], q: &Node) -> Option<(f32, f32)> {
    if q.inputs.len() != 3 {
        return None;
    }
    let scale = constant_input(graph, weights, q, 1)?;
    if !scale.dims.is_empty() || scale.dtype != DataType::F32 {
        return None;
    }
    let scale = first_f32(scale)?;
    let zero_point = constant_input(graph, weights, q, 2)?;
    if !zero_point.dims.is_empty() {
        return None;
    }
    let (q_min, q_max) = quant_range(zero_point.dtype)?;
    let zero_point = *weight_f64s(zero_point).first()? as f32;
    Some((scale * (q_min - zero_point), scale * (q_max - zero_point)))
}

impl RewriteRule for ClipQuantFusion {
    fn name(&self) -> &str {
        "ClipQuantRewrite"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Clip"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        graph.node(node).is_some_and(|n| {
            is_supported_optype_version_and_domain(n, "Clip", &[1, 6, 11, 12, 13], "")
        }) && next_q(graph, node).is_some()
            && graph.can_remove_node(node)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let (Some(clip), Some(q)) = (graph.node(node), next_q(graph, node)) else {
            return Ok(RuleEffect::None);
        };
        let Some((min, max)) = clip_constant_min_max(graph, weights, clip) else {
            return Ok(RuleEffect::None);
        };
        let Some((lower, upper)) =
            graph.node(q).and_then(|q| q_constant_lower_upper(graph, weights, q))
        else {
            return Ok(RuleEffect::None);
        };
        if f32::EPSILON < min - lower || f32::EPSILON < upper - max {
            return Ok(RuleEffect::None);
        }
        Ok(if graph.remove_node_and_merge(node) {
            RuleEffect::RemovedCurrentNode
        } else {
            RuleEffect::None
        })
    }
}

impl RewriteRule for ReluQuantFusion {
    fn name(&self) -> &str {
        "ReluQuantRewrite"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Relu"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        graph
            .node(node)
            .is_some_and(|n| is_supported_optype_version_and_domain(n, "Relu", &[6, 13, 14], ""))
            && next_q(graph, node).is_some()
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(q) = next_q(graph, node).and_then(|q| graph.node(q)) else {
            return Ok(RuleEffect::None);
        };
        if q.inputs.len() != 3 {
            return Ok(RuleEffect::None);
        }
        let Some(zero_point) = q.inputs[2]
            .and_then(|v| graph.initializer_tensor(v))
            .filter(|_| graph.constant_value(q.inputs[2]).is_some())
            .and_then(|t| weights.get(t as usize))
        else {
            return Ok(RuleEffect::None);
        };
        let lowest = quant_range(zero_point.dtype).map(|(min, _)| f64::from(min));
        let value = weight_f64s(zero_point).first().copied();
        if element_count(zero_point) != 1 || (lowest.is_some() && value != lowest) {
            return Ok(RuleEffect::None);
        }
        Ok(if graph.remove_node_and_merge(node) {
            RuleEffect::RemovedCurrentNode
        } else {
            RuleEffect::None
        })
    }
}
