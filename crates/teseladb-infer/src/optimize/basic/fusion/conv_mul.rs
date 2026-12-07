// Origin: c6493f092632433b073a84b2014e7bd41abd6994f83a079b664a7980ab9a0efe
// Origin: bf10802cdaaa2e8aeeb602d18acc019a75656ff3f8ecd9874bdc3b2cc61df2d9
//! The fusion of a Conv and the Mul by a constant after it into the Conv's weights and bias (026 FR-126), from the
//! original's `ConvMulFusion`. The constant is a scalar or broadcasts along the Conv's output channels; it scales the
//! filters of each output channel and the bias.

use super::conv_add::{channel_axis, constant_input, conv_then, set_weight_input};
use super::float_weight::FloatWeight;
use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::{RewriteRule, RuleEffect};

/// The versions of Mul the fusion takes.
const MUL_VERSIONS: [i64; 3] = [7, 13, 14];

/// Fuses a Mul by a constant into the Conv before it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConvMulFusion;

impl RewriteRule for ConvMulFusion {
    fn name(&self) -> &str {
        "ConvMulFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Conv"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize, _: &Node) -> bool {
        conv_then(graph, node, "Mul", &MUL_VERSIONS, &[1]).is_some()
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(mul) = graph.output_edges(node).first().map(|e| e.dst) else {
            return Ok(RuleEffect::None);
        };
        let (Some(w), Some(b)) =
            (constant_input(graph, weights, node, 1), constant_input(graph, weights, mul, 1))
        else {
            return Ok(RuleEffect::None);
        };
        let (Some(mut conv_w), Some(mul_b)) = (FloatWeight::of(w), FloatWeight::of(b)) else {
            return Ok(RuleEffect::None);
        };
        if w.dtype != b.dtype || w.dims.len() <= 2 {
            return Ok(RuleEffect::None);
        }
        if !b.dims.is_empty() && channel_axis(&b.dims, &w.dims).is_none() {
            return Ok(RuleEffect::None);
        }
        let w_base = format!("ConvMulFusion_W_{}", w.name);
        let b_base = format!("ConvMulFusion_Mul_B_{}", b.name);
        let scalar = b.dims.is_empty();
        let channels = w.dims[0];
        let has_bias = graph.node(node).is_some_and(|n| n.inputs.len() == 3);
        let mut conv_b = None;
        if has_bias {
            let Some(bias) = constant_input(graph, weights, node, 2) else {
                return Ok(RuleEffect::None);
            };
            if bias.dtype != b.dtype || bias.dims.len() != 1 || bias.dims[0] != channels {
                return Ok(RuleEffect::None);
            }
            conv_b = FloatWeight::of(bias);
        }
        if !conv_w.scale_by_axis(&mul_b, 1) {
            return Ok(RuleEffect::None);
        }
        if let Some(bias) = conv_b.as_mut() {
            if scalar {
                bias.scale_by_axis(&mul_b, 0);
            } else {
                bias.mul(&mul_b);
            }
        }
        set_weight_input(graph, weights, node, 1, &w_base, &conv_w);
        if let Some(bias) = conv_b {
            set_weight_input(graph, weights, node, 2, &b_base, &bias);
        }
        graph.finalize_node_fusion(node, mul);
        Ok(RuleEffect::ModifiedRestOfGraph)
    }
}
