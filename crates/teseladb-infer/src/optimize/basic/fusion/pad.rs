// Origin: c5f56cc8c3170bbfdbc171e911a377da63dabc0ddea099e0c37b642d84a71e2a
// Origin: 90ce1b52e5c16595d3df8f2ee167d23394a764e04195e031fc3b0f0f3362aa69
//! The fusion of a Pad of zeros into the explicit padding of the Conv or AveragePool after it, a Cast between them
//! allowed (026 FR-126), from the original's `PadFusion`. Only the spatial dimensions may be padded, by sizes that are
//! not negative; an AveragePool then counts the padding, and keeps it smaller than its kernel. The original also fuses
//! into a MaxPool, which changes the result: see [`verify_not_cast_child`].

use super::STANDARD;
use crate::model::{AttrValue, Attribute, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Editor, is_supported_optype_version_and_domain, since_version, weight_i64s,
};
use crate::optimize::rule::{RewriteRule, RuleEffect};

const PAD_VERSIONS: [i64; 10] = [1, 2, 11, 13, 18, 19, 21, 23, 24, 25];
const CAST_VERSIONS: [i64; 9] = [1, 6, 9, 13, 19, 21, 23, 24, 25];
const CONV_VERSIONS: [i64; 3] = [1, 11, 22];
const AVERAGE_POOL_VERSIONS: [i64; 5] = [7, 10, 11, 19, 22];
/// The version since which Pad reads its pads and value as inputs.
const PADS_AS_INPUTS: i64 = 11;
/// The batch and channel dimensions, which the fused padding may not pad: two at each end.
const NON_SPATIAL_PADS: usize = 4;

/// Fuses a Pad of zeros into the node after it.
#[derive(Clone, Copy, Debug, Default)]
pub struct PadFusion;

fn ints(node: &Node, name: &str) -> Option<Vec<i64>> {
    node.attribute(name).and_then(Attribute::as_ints).map(<[i64]>::to_vec)
}

fn reads_pads_as_inputs(pad: &Node) -> bool {
    since_version(pad).is_some_and(|v| v >= PADS_AS_INPUTS)
}

/// Whether the node after the Pad, or after its Cast, takes the padding, as the original's `VerifyNotCastChild` with
/// MaxPool taken out: a MaxPool skips its padding where the Pad gives zeros, so a window of negative values at the
/// border has another maximum once fused (the original fuses it and changes the result).
fn verify_not_cast_child(child: &Node) -> bool {
    let takes = is_supported_optype_version_and_domain(child, "Conv", &CONV_VERSIONS, STANDARD)
        || is_supported_optype_version_and_domain(
            child,
            "AveragePool",
            &AVERAGE_POOL_VERSIONS,
            STANDARD,
        );
    if !takes || child.outputs.len() > 1 {
        return false;
    }
    if child.attribute("auto_pad").and_then(Attribute::as_string).is_some_and(|s| s != b"NOTSET") {
        return false;
    }
    if child.op_type == "AveragePool" {
        let has_pad = ints(child, "pads").is_some_and(|p| p.iter().any(|&v| v != 0));
        let excluded = child.attribute("count_include_pad").and_then(Attribute::as_int) == Some(0);
        if has_pad && excluded {
            return false;
        }
    }
    true
}

fn set_attribute(node: &mut Node, name: &str, value: AttrValue) {
    match node.attributes.iter_mut().find(|a| a.name == name) {
        Some(a) => a.value = value,
        None => node.attributes.push(Attribute { name: name.to_string(), value }),
    }
}

/// The padding of `child` with the spatial pads of the Pad added, as the original's `UpdatePaddingAttribute`.
fn fused_pads(child: &Node, pads: &[i64]) -> Vec<i64> {
    let size = pads.len();
    let mut child_pads = ints(child, "pads")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| vec![0; size - NON_SPATIAL_PADS]);
    let half = child_pads.len() / 2;
    for (child_index, pads_index) in (2..size / 2).enumerate() {
        child_pads[child_index] += pads[pads_index];
        child_pads[child_index + half] += pads[pads_index + size / 2];
    }
    child_pads
}

/// Whether a pool takes the padding: the original's `PoolAttributes` refuses a pad as large as the kernel, which the
/// original's fusion does not check.
fn pool_takes(child: &Node, child_pads: &[i64]) -> bool {
    if child.op_type != "AveragePool" {
        return true;
    }
    let Some(kernel) = ints(child, "kernel_shape") else { return false };
    let half = child_pads.len() / 2;
    kernel.len() == half
        && kernel.iter().enumerate().all(|(d, &k)| child_pads[d] < k && child_pads[d + half] < k)
}

/// Adds the spatial pads of the Pad to the padding of `child`, as the original's `UpdatePaddingAttribute`.
fn update_padding_attribute(child: &mut Node, child_pads: Vec<i64>) {
    set_attribute(child, "pads", AttrValue::Ints(child_pads));
    if child.op_type == "AveragePool" {
        set_attribute(child, "count_include_pad", AttrValue::Int(1));
    }
}

/// The constant weight a value is.
fn constant<'w, 'd>(
    graph: &Editor,
    weights: &'w [Weight<'d>],
    value: Option<u32>,
) -> Option<&'w Weight<'d>> {
    weights.get(graph.constant_value(value)? as usize)
}

/// Whether the pads fuse: two dimensions or more, none of them negative, and the first two not padded.
fn spatial_pads(pads: &[i64]) -> bool {
    let size = pads.len();
    size >= NON_SPATIAL_PADS
        && size.is_multiple_of(2)
        && pads[0] == 0
        && pads[1] == 0
        && pads[size / 2] == 0
        && pads[size / 2 + 1] == 0
        && pads.iter().all(|&v| v >= 0)
}

impl RewriteRule for PadFusion {
    fn name(&self) -> &str {
        "PadFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Pad"]
    }

    fn satisfy_condition(&self, graph: &Editor, weights: &[Weight<'_>], node: usize) -> bool {
        let Some(pad) = graph.node(node) else { return false };
        let edges = graph.output_edges(node);
        if !is_supported_optype_version_and_domain(pad, "Pad", &PAD_VERSIONS, STANDARD)
            || edges.len() != 1
            || pad.inputs.len() > 3
            || graph.node_produces_graph_output(node)
        {
            return false;
        }
        if pad.attribute("mode").and_then(Attribute::as_string).is_some_and(|m| m != b"constant") {
            return false;
        }
        if reads_pads_as_inputs(pad) {
            if constant(graph, weights, pad.inputs.get(1).copied().flatten()).is_none() {
                return false;
            }
            // Conv and the pools pad with zeros only.
            if pad.inputs.len() > 2 {
                match constant(graph, weights, pad.inputs[2]) {
                    Some(value) if value.data.iter().all(|&b| b == 0) => {}
                    _ => return false,
                }
            }
        } else if pad.attribute("value").and_then(Attribute::as_float).is_some_and(|v| v != 0.0) {
            return false;
        }
        let child_index = edges[0].dst;
        let Some(child) = graph.node(child_index) else { return false };
        if is_supported_optype_version_and_domain(child, "Cast", &CAST_VERSIONS, STANDARD) {
            let cast_edges = graph.output_edges(child_index);
            if cast_edges.len() != 1 || graph.node_produces_graph_output(child_index) {
                return false;
            }
            return graph.node(cast_edges[0].dst).is_some_and(verify_not_cast_child);
        }
        verify_not_cast_child(child)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(pad) = graph.node(node) else { return Ok(RuleEffect::None) };
        let pads = if reads_pads_as_inputs(pad) {
            constant(graph, weights, pad.inputs.get(1).copied().flatten()).and_then(weight_i64s)
        } else {
            ints(pad, "pads")
        };
        let Some(pads) = pads.filter(|p| spatial_pads(p)) else { return Ok(RuleEffect::None) };
        let Some(input) = pad.inputs.first().copied().flatten() else {
            return Ok(RuleEffect::None);
        };
        let Some(child) = graph.output_edges(node).first().map(|e| e.dst) else {
            return Ok(RuleEffect::None);
        };
        let is_cast = graph.node(child).is_some_and(|n| n.op_type == "Cast");
        let target = if is_cast {
            let Some(t) = graph.output_edges(child).first().map(|e| e.dst) else {
                return Ok(RuleEffect::None);
            };
            t
        } else {
            child
        };
        // A padding of the target of another rank would take the pads at the wrong places.
        let target_pads = graph.node(target).and_then(|n| ints(n, "pads")).unwrap_or_default();
        if !target_pads.is_empty() && target_pads.len() != pads.len() - NON_SPATIAL_PADS {
            return Ok(RuleEffect::None);
        }
        let Some(child_pads) = graph
            .node(target)
            .map(|n| (fused_pads(n, &pads), n))
            .filter(|(p, n)| pool_takes(n, p))
            .map(|(p, _)| p)
        else {
            return Ok(RuleEffect::None);
        };
        if let Some(n) = graph.node_mut(target) {
            update_padding_attribute(n, child_pads);
        }
        graph.replace_node_input(child, 0, input);
        if is_cast {
            let shape =
                graph.value(input).and_then(|v| v.ty.as_ref()).and_then(|t| t.shape.clone());
            let out = graph.node(child).and_then(|n| n.outputs.first().copied().flatten());
            if let Some(ty) =
                out.and_then(|o| graph.values.get_mut(o as usize)).and_then(|v| v.ty.as_mut())
            {
                ty.shape = shape;
            }
        }
        graph.remove_node(node);
        Ok(RuleEffect::RemovedCurrentNode)
    }
}
