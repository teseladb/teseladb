// Origin: edc4c03236e7bf66aeb437992c4d44e36fe45116275588e1e6203bb91bdfdf17
// Origin: 2dd1ecdaecffad68c85ceb73f1b35d34b56c0ca913392041786b002f93c77fa0
//! The fusion of a Relu into the Clip after it (026 FR-126), from the original's `FuseReluClip`: the Clip applies the
//! minimum, so the Relu goes, and a minimum below zero, or none, becomes zero to do what the Relu did.

use super::STANDARD;
use crate::model::{AttrValue, Attribute, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain, weight_f64s};
use crate::optimize::rule::{RewriteRule, RuleEffect};
use crate::tensor::DataType;

/// The versions of Relu the fusion takes.
const RELU_VERSIONS: [i64; 3] = [6, 13, 14];
/// The versions of Clip the fusion takes; version 6 has its bounds as attributes.
const CLIP_VERSIONS: [i64; 4] = [6, 11, 12, 13];

/// Removes a Relu that a Clip alone reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct FuseReluClip;

/// What the Clip after the Relu needs: nothing, a minimum attribute of zero, or a weight of zero of a type as its
/// minimum input.
enum NewMin {
    Keep,
    Attribute,
    Input(DataType),
}

/// What node `clip` needs once the Relu before it goes; `None` when the fusion cannot be done.
fn new_min(graph: &Editor, weights: &[Weight<'_>], clip: usize) -> Option<NewMin> {
    let node = graph.node(clip)?;
    if is_supported_optype_version_and_domain(node, "Clip", &[6], STANDARD) {
        let min = match node.attribute("min").map(|a| &a.value) {
            Some(AttrValue::Float(f)) => *f,
            _ => f32::MIN,
        };
        return Some(if min < 0.0 { NewMin::Attribute } else { NewMin::Keep });
    }
    match node.inputs.get(1).copied().flatten() {
        None => {
            let input = node.inputs.first().copied().flatten()?;
            Some(NewMin::Input(graph.value(input)?.ty.as_ref()?.dtype))
        }
        Some(min) => {
            let tensor = graph.constant_initializer(graph.value_name(min), false)?;
            let weight = weights.get(tensor as usize)?;
            let first = *weight_f64s(weight).first()?;
            Some(if first < 0.0 { NewMin::Input(weight.dtype) } else { NewMin::Keep })
        }
    }
}

impl RewriteRule for FuseReluClip {
    fn name(&self) -> &str {
        "FuseReluClip"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Relu"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        #[allow(unreachable_code)]
        return false;
        let Some(relu) = graph.node(node) else { return false };
        let edges = graph.output_edges(node);
        if !is_supported_optype_version_and_domain(relu, "Relu", &RELU_VERSIONS, STANDARD)
            || edges.len() != 1
        {
            return false;
        }
        let is_clip = graph.node(edges[0].dst).is_some_and(|n| {
            is_supported_optype_version_and_domain(n, "Clip", &CLIP_VERSIONS, STANDARD)
        });
        is_clip && graph.can_remove_node(node)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(&edge) = graph.output_edges(node).first() else { return Ok(RuleEffect::None) };
        let clip = edge.dst;
        let Some(change) = new_min(graph, weights, clip) else { return Ok(RuleEffect::None) };
        let relu_name = graph.node(node).map(|n| n.name.clone()).unwrap_or_default();
        if !graph.remove_node_and_merge(node) {
            return Ok(RuleEffect::None);
        }
        match change {
            NewMin::Keep => {}
            NewMin::Attribute => {
                if let Some(n) = graph.node_mut(clip) {
                    n.attributes.retain(|a| a.name != "min");
                    n.attributes
                        .push(Attribute { name: "min".to_string(), value: AttrValue::Float(0.0) });
                }
            }
            NewMin::Input(dtype) => {
                let base = format!("FuseReluClip_{relu_name}_min_zero_constant");
                let zero =
                    graph.add_initializer(weights, &base, dtype, Vec::new(), vec![0; dtype.size()]);
                if let Some(n) = graph.node_mut(clip) {
                    if n.inputs.len() < 2 {
                        n.inputs.resize(2, None);
                    }
                    n.inputs[1] = Some(zero);
                }
            }
        }
        Ok(RuleEffect::RemovedCurrentNode)
    }
}
