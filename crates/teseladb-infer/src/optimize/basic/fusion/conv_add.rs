// Origin: 333b9086b3b5bb4f722364c22e958cb68c0bb226a662bbff0ee92dcfa2cb8df2
// Origin: e7941914d44aa7f9959abf9847aff20f74725f0053d4e3bd7084d48bd06337d3
//! The fusion of a Conv and the Add of a constant after it into the Conv's bias (026 FR-126), from the original's
//! `ConvAddFusion`. The constant broadcasts along the Conv's output channels (`1xCx1x1` or `Cx1x1` for a 2-D Conv);
//! it is added to the Conv's bias, or becomes it when the Conv has none.

use super::STANDARD;
use super::float_weight::FloatWeight;
use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{RewriteRule, RuleEffect};

/// The versions of Conv the fusions of a Conv take.
pub(super) const CONV_VERSIONS: [i64; 3] = [1, 11, 22];
/// The versions of Add and Mul the fusions take.
const ELEMENTWISE_VERSIONS: [i64; 3] = [7, 13, 14];

/// Fuses an Add of a constant into the Conv before it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConvAddFusion;

/// The node of `op` and `versions` that alone reads Conv `node`, when its other inputs and the Conv's weights are
/// constants and the Conv writes no graph output; `inputs` are the inputs of that node that must be constants.
pub(super) fn conv_then(
    graph: &Editor,
    node: usize,
    op: &str,
    versions: &[i64],
    inputs: &[usize],
) -> Option<usize> {
    let conv = graph.node(node)?;
    let edges = graph.output_edges(node);
    if !is_supported_optype_version_and_domain(conv, "Conv", &CONV_VERSIONS, STANDARD)
        || edges.len() != 1
    {
        return None;
    }
    let next_index = edges[0].dst;
    let next = graph.node(next_index)?;
    if !is_supported_optype_version_and_domain(next, op, versions, STANDARD)
        || graph.input_edges(next_index).len() != 1
    {
        return None;
    }
    let constant = |v: Option<&Option<u32>>| {
        v.copied()
            .flatten()
            .is_some_and(|v| graph.constant_initializer(graph.value_name(v), true).is_some())
    };
    let conv_constant =
        constant(conv.inputs.get(1)) && (conv.inputs.len() != 3 || constant(conv.inputs.get(2)));
    let next_constant = inputs.iter().all(|&k| constant(next.inputs.get(k)));
    (conv_constant && next_constant && !graph.node_produces_graph_output(node))
        .then_some(next_index)
}

/// The constant weight input `input` of node `node` reads.
pub(super) fn constant_input<'w, 'd>(
    graph: &Editor,
    weights: &'w [Weight<'d>],
    node: usize,
    input: usize,
) -> Option<&'w Weight<'d>> {
    let value = graph.node(node)?.inputs.get(input).copied().flatten()?;
    let tensor = graph.constant_initializer(graph.value_name(value), true)?;
    weights.get(tensor as usize)
}

/// The node after Conv `node` (the one [`conv_then`] found), the Conv's weight and that node's constant input 1, when
/// both are of one type and the Conv's weight has more than two dimensions.
pub(super) fn conv_and_next_weights<'w, 'd>(
    graph: &Editor,
    weights: &'w [Weight<'d>],
    node: usize,
) -> Option<(usize, &'w Weight<'d>, &'w Weight<'d>)> {
    let next = graph.output_edges(node).first()?.dst;
    let w = constant_input(graph, weights, node, 1)?;
    let b = constant_input(graph, weights, next, 1)?;
    (w.dtype == b.dtype && w.dims.len() > 2).then_some((next, w, b))
}

/// The bias of Conv `node` as a weight of floating point of `dtype` and one value per output channel: `Ok(None)` when
/// the Conv has none, `Err(())` when its bias is not such a weight.
pub(super) fn conv_bias(
    graph: &Editor,
    weights: &[Weight<'_>],
    node: usize,
    dtype: crate::tensor::DataType,
    channels: usize,
) -> Result<Option<(FloatWeight, String)>, ()> {
    let Some(bias) = constant_input(graph, weights, node, 2) else { return Ok(None) };
    FloatWeight::of(bias)
        .filter(|b| b.dtype == dtype && b.dims == [channels])
        .map(|b| Some((b, bias.name.clone())))
        .ok_or(())
}

/// The axis along which a constant of `dims` broadcasts over the output channels of a Conv of weight `w_dims`: 1 for
/// `1xCx1x1`, 0 for `Cx1x1`; `None` when it does not.
pub(super) fn channel_axis(dims: &[usize], w_dims: &[usize]) -> Option<usize> {
    let axis = if dims.len() == w_dims.len() {
        1
    } else if dims.len() + 1 == w_dims.len() {
        0
    } else {
        return None;
    };
    let channels_match = dims.get(axis) == w_dims.first();
    let others_one = dims.iter().enumerate().all(|(i, &d)| i == axis || d == 1);
    (channels_match && others_one).then_some(axis)
}

/// Sets input `input` of node `node` to a new weight named from `base`.
pub(super) fn set_weight_input(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    node: usize,
    input: usize,
    base: &str,
    weight: &FloatWeight,
) {
    let name = graph.generate_value_name(base);
    let value =
        graph.add_initializer(weights, &name, weight.dtype, weight.dims.clone(), weight.bytes());
    graph.replace_node_input(node, input, value);
}

impl RewriteRule for ConvAddFusion {
    fn name(&self) -> &str {
        "ConvAddFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Conv"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize, _: &Node) -> bool {
        conv_then(graph, node, "Add", &ELEMENTWISE_VERSIONS, &[1]).is_some()
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some((add, w, b)) = conv_and_next_weights(graph, weights, node)
            .filter(|(_, w, b)| channel_axis(&b.dims, &w.dims).is_some())
        else {
            return Ok(RuleEffect::None);
        };
        let Some(mut add_b) = FloatWeight::of(b) else { return Ok(RuleEffect::None) };
        let add_b_name = b.name.clone();
        let channels = w.dims[0];
        // The Add's constant holds one value per output channel (`channel_axis`), as the bias.
        match conv_bias(graph, weights, node, add_b.dtype, channels) {
            Err(()) => return Ok(RuleEffect::None),
            Ok(Some((mut sum, name))) => {
                sum.add(&add_b);
                let base = format!("ConvAddFusion_B_{name}");
                set_weight_input(graph, weights, node, 2, &base, &sum);
            }
            Ok(None) => {
                add_b.dims = vec![channels];
                let base = format!("ConvAddFusion_Add_B_{add_b_name}");
                set_weight_input(graph, weights, node, 2, &base, &add_b);
            }
        }
        graph.finalize_node_fusion(node, add);
        Ok(RuleEffect::ModifiedRestOfGraph)
    }
}
