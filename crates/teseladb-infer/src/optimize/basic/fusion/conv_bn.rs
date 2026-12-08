// Origin: bbabc8d9488b2354a9dd6369d15a1a7e86108138d4388c7366cd4b18d99efeec
// Origin: cda96fe57fdb3c9ad93c696a1b9feb9124fc522492fccf7351d837e143bbc96d
//! The fusion of a Conv and the BatchNormalization after it into the Conv's weights and bias (026 FR-126), from the
//! original's `ConvBNFusion`: with `s = scale / sqrt(var + epsilon)`, the filters of each output channel are scaled
//! by `s` and the bias becomes `(bias - mean) * s + B`, or `B - mean * s` when the Conv has none. A normalization that
//! writes one of its optional outputs is not fused.

use super::conv_add::{constant_input, conv_bias, conv_then, set_weight_input};
use super::float_weight::FloatWeight;
use crate::model::{AttrValue, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::{RewriteRule, RuleEffect};

/// The versions of BatchNormalization the fusion takes.
const BN_VERSIONS: [i64; 4] = [7, 9, 14, 15];

/// Fuses a BatchNormalization into the Conv before it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConvBNFusion;

/// The constant inputs 1 to 4 of a normalization (scale, B, mean, var), of floating point, one dimension each of the
/// same size and type.
pub(super) fn bn_weights(
    graph: &Editor,
    weights: &[Weight<'_>],
    bn: usize,
) -> Option<[FloatWeight; 4]> {
    let read = |k: usize| constant_input(graph, weights, bn, k).and_then(FloatWeight::of);
    let all = [read(1)?, read(2)?, read(3)?, read(4)?];
    let first = &all[0];
    let same =
        all.iter().all(|w| w.dims.len() == 1 && w.dims == first.dims && w.dtype == first.dtype);
    same.then_some(all)
}

/// The `epsilon` attribute of a normalization, its default when it has none; `None` when it is not a float.
pub(super) fn epsilon(graph: &Editor, bn: usize) -> Option<f32> {
    match graph.node(bn)?.attribute("epsilon").map(|a| &a.value) {
        None => Some(1e-5),
        Some(AttrValue::Float(f)) => Some(*f),
        Some(_) => None,
    }
}

/// What the fusion reads of a Conv and the normalization after it.
struct ConvAndBn<'w, 'd> {
    /// The normalization.
    bn: usize,
    /// Its epsilon.
    eps: f32,
    /// Its scale, B, mean and var.
    bn_weights: [FloatWeight; 4],
    /// The name of its B.
    b_name: String,
    /// The Conv's weight.
    w: &'w Weight<'d>,
}

/// The normalization after Conv `node` and the Conv's weight; `None` when the epsilon is not a float or the weights
/// do not fit [`bn_weights`].
fn bn_after<'w, 'd>(
    graph: &Editor,
    weights: &'w [Weight<'d>],
    node: usize,
) -> Option<ConvAndBn<'w, 'd>> {
    let bn = graph.output_edges(node).first()?.dst;
    Some(ConvAndBn {
        bn,
        eps: epsilon(graph, bn)?,
        bn_weights: bn_weights(graph, weights, bn)?,
        b_name: constant_input(graph, weights, bn, 2)?.name.clone(),
        w: constant_input(graph, weights, node, 1)?,
    })
}

/// The normalization `bn` keeps its first output alone, the only one it writes.
pub(super) fn truncate_outputs(graph: &mut Editor, bn: usize) {
    graph.node_mut(bn).into_iter().for_each(|n| n.outputs.truncate(1));
}

impl RewriteRule for ConvBNFusion {
    fn name(&self) -> &str {
        "ConvBNFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Conv"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize, _: &Node) -> bool {
        let Some(bn) = conv_then(graph, node, "BatchNormalization", &BN_VERSIONS, &[1, 2, 3, 4])
        else {
            return false;
        };
        graph.node(bn).is_some_and(|n| n.outputs.iter().skip(1).all(Option::is_none))
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(ConvAndBn {
            bn,
            eps,
            bn_weights: [mut scale, mut bn_b, mut mean, mut var],
            b_name,
            w,
        }) = bn_after(graph, weights, node)
        else {
            return Ok(RuleEffect::None);
        };
        let Some(mut conv_w) = FloatWeight::of(w) else { return Ok(RuleEffect::None) };
        if conv_w.dtype != scale.dtype || conv_w.dims.len() <= 2 || conv_w.dims[0] != scale.dims[0]
        {
            return Ok(RuleEffect::None);
        }
        let w_base = format!("ConvBnFusion_W_{}", w.name);
        let b_base = format!("ConvBnFusion_BN_B_{b_name}");
        let Ok(conv_b) = conv_bias(graph, weights, node, bn_b.dtype, bn_b.dims[0]) else {
            return Ok(RuleEffect::None);
        };
        var.add_scalar(f64::from(eps));
        var.sqrt();
        scale.div(&var);
        // The scalers fit the filters: of their type, one per output channel.
        let _fits = conv_w.scale_by_axis(&scale, 1);
        let bias = match conv_b {
            Some((mut b, _)) => {
                b.sub(&mean);
                b.mul(&scale);
                b.add(&bn_b);
                b
            }
            None => {
                mean.mul(&scale);
                bn_b.sub(&mean);
                bn_b
            }
        };
        set_weight_input(graph, weights, node, 1, &w_base, &conv_w);
        set_weight_input(graph, weights, node, 2, &b_base, &bias);
        truncate_outputs(graph, bn);
        graph.finalize_node_fusion(node, bn);
        Ok(RuleEffect::ModifiedRestOfGraph)
    }
}
