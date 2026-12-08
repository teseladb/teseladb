// Origin: 69849c4f4124ac50f913e27d9b54a66ea26e3d419890ee5264c59501e130c28c
// Origin: a26eff91568c40f838a5e41e6694ab7437eb3ee0b5062f9c00927000f81d8c2b
//! The fusion of `Softmax(input + bias)` into one `BiasSoftmax` node of the original's own domain (026 FR-126), from
//! the original's `BiasSoftmaxFusion`.
//!
//! The original fuses only nodes assigned to its GPU device, which has the kernel: the transformer of this executor,
//! [`BiasSoftmaxFusion::default`], runs on the CPU and leaves the graph as it is. [`BiasSoftmaxFusion::for_gpu`] is the
//! matching of the original for nodes of a GPU device.
//!
//! Let the input be `[a0 ... a(B-1) aB ... a(k-1) ak ... a(N-1)]` of rank N with the softmax axis k. The bias holds
//! the dimensions k to N-1 of the input, and before them either ones from B to k-1 after the input's own dimensions
//! (inner broadcast) or ones before the input's dimensions from B (outer broadcast, of a lower rank if it likes).
//! From opset 13 the softmax normalizes along one axis, and the fusion takes the last one alone.

use super::utils::{first_output_node, input_at, new_node, value_dims, value_dtype};
use crate::model::{AttrValue, Attribute, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Editor, is_supported_optype_version_and_domain, matches_op_since_version,
};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim};

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The element types of `BiasSoftmax`; half precision reaches the optimizers in single precision.
const SUPPORTED_TYPES: [DataType; 2] = [DataType::F32, DataType::F64];

/// The transformer, for the device its nodes run on.
#[derive(Clone, Copy, Debug, Default)]
pub struct BiasSoftmaxFusion {
    gpu: bool,
}

impl BiasSoftmaxFusion {
    /// The fusion for nodes of a GPU device, which the original fuses.
    #[must_use]
    pub fn for_gpu() -> BiasSoftmaxFusion {
        BiasSoftmaxFusion { gpu: true }
    }
}

/// Whether a size is the fixed size `value`.
fn is(d: &Dim, value: usize) -> bool {
    matches!(d, Dim::Value(v) if *v == value)
}

/// Whether two sizes are the same fixed or named size.
fn same(a: &Dim, b: &Dim) -> bool {
    match (a, b) {
        (Dim::Value(x), Dim::Value(y)) => x == y,
        (Dim::Param(x), Dim::Param(y)) => x == y,
        _ => false,
    }
}

/// The `Add` at `add` and the `Softmax` that alone reads it.
fn match_subgraph(graph: &Editor, add: usize) -> Option<usize> {
    let node = graph.node(add)?;
    if !is_supported_optype_version_and_domain(node, "Add", &[7, 13, 14], DOMAIN)
        || !graph.check_output_edges(add, 1)
    {
        return None;
    }
    for i in 0..2 {
        let value = input_at(graph, add, i);
        if value_dims(graph, value).is_none_or(|d| d.is_empty())
            || !value_dtype(graph, value).is_some_and(|t| SUPPORTED_TYPES.contains(&t))
        {
            return None;
        }
    }
    let softmax = first_output_node(graph, add)?;
    let node = graph.node(softmax)?;
    is_supported_optype_version_and_domain(node, "Softmax", &[1, 11, 13], DOMAIN).then_some(softmax)
}

/// The fused node's inputs and attributes: which input of the `Add` is the bias, the axis, and whether the bias
/// broadcasts on inner dimensions.
struct Alignment {
    bias_is_second: bool,
    axis: i64,
    is_inner_broadcast: bool,
}

/// The original's `TrySelectInputAndBiasWithAlignment`.
fn select_input_and_bias(graph: &Editor, add: usize, softmax: usize) -> Option<Alignment> {
    let s1 = value_dims(graph, input_at(graph, add, 0))?;
    let s2 = value_dims(graph, input_at(graph, add, 1))?;
    let softmax_node = graph.node(softmax)?;
    let since_13 = !matches_op_since_version(softmax_node, &[1, 11]);
    let mut axis: i64 = if since_13 { -1 } else { 1 };
    if let Some(AttrValue::Int(a)) = softmax_node.attribute("axis").map(|a| &a.value) {
        axis = *a;
    }
    let (n1, n2) = (s1.len(), s2.len());
    let rank = n1.max(n2);
    let rank_i = i64::try_from(rank).ok()?;
    let new_axis = usize::try_from(if axis < 0 { axis + rank_i } else { axis }).ok()?;
    if new_axis >= rank || (since_13 && new_axis != rank - 1) {
        return None;
    }
    let single_batch_rank = rank - new_axis;
    if single_batch_rank > n1 || single_batch_rank > n2 {
        return None;
    }
    if (1..=single_batch_rank).any(|i| !same(&s1[n1 - i], &s2[n2 - i])) {
        return None;
    }
    let axis = i64::try_from(new_axis).ok()?;
    if n1 == n2 {
        // B, the first axis where the shapes differ, tells the input from the bias.
        let pos = (0..new_axis).find(|&p| !same(&s1[p], &s2[p])).unwrap_or(new_axis);
        let lhs_is_input = pos == new_axis || !is(&s1[pos], 1);
        let mask = if lhs_is_input { &s2 } else { &s1 };
        if (pos..new_axis).all(|i| is(&mask[i], 1)) {
            return Some(Alignment {
                bias_is_second: lhs_is_input,
                axis,
                is_inner_broadcast: true,
            });
        }
    }
    // Outer broadcast: walk back from B-1 while the sizes agree.
    let mut pos1 = isize::try_from(n1 - single_batch_rank).ok()? - 1;
    let mut pos2 = isize::try_from(n2 - single_batch_rank).ok()? - 1;
    let at = |s: &[Dim], p: isize| usize::try_from(p).ok().and_then(|p| s.get(p).cloned());
    while pos1 >= 0
        && pos2 >= 0
        && at(&s1, pos1).zip(at(&s2, pos2)).is_some_and(|(a, b)| same(&a, &b))
    {
        pos1 -= 1;
        pos2 -= 1;
    }
    // Equal positions come from shapes of one rank, which differ at that position (the inner broadcast above took
    // those that do not): it is at or past 0.
    let lhs_is_input = pos1 > pos2 || (pos1 == pos2 && !at(&s1, pos1).is_some_and(|d| is(&d, 1)));
    let (mask, last) = if lhs_is_input { (&s2, pos2) } else { (&s1, pos1) };
    let mut i = last;
    while i >= 0 {
        if !at(mask, i).is_some_and(|d| is(&d, 1)) {
            return None;
        }
        i -= 1;
    }
    Some(Alignment { bias_is_second: lhs_is_input, axis, is_inner_broadcast: false })
}

impl GraphTransformer for BiasSoftmaxFusion {
    fn name(&self) -> &str {
        "BiasSoftmaxFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for add in graph.topological_order() {
            if graph.node(add).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, add, level)?;
            // The original's check of the device: the kernel is the GPU's.
            if !self.gpu {
                continue;
            }
            let Some(softmax) = match_subgraph(graph, add) else { continue };
            let Some(a) = select_input_and_bias(graph, add, softmax) else { continue };
            let (input, bias) = if a.bias_is_second {
                (input_at(graph, add, 0), input_at(graph, add, 1))
            } else {
                (input_at(graph, add, 1), input_at(graph, add, 0))
            };
            let name = graph.generate_node_name("BiasSoftmax");
            let mut node = new_node(name, CONTRIB, CONTRIB_OPSET, "BiasSoftmax", vec![input, bias]);
            node.attributes
                .push(Attribute { name: "axis".to_string(), value: AttrValue::Int(a.axis) });
            node.attributes.push(Attribute {
                name: "is_inner_broadcast".to_string(),
                value: AttrValue::Int(i64::from(a.is_inner_broadcast)),
            });
            let fused = graph.add_node(node);
            graph.finalize_fusion(&[add, softmax], fused);
            modified = true;
        }
        Ok(modified)
    }
}
