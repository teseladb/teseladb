// Origin: 2deca0a0ea2ee52875aed648605881d679604150b25f629cf894d6e33df91601
// Origin: 69ac838dd16b982adc645ecdacab60e9079d1a16a400e40a94077045ce264fc2
//! The fusion of an `Add` of a bias and the `Gelu` that reads it into one `BiasGelu` node, or `FastGelu` when the
//! Gelu is the approximation by the hyperbolic tangent (026 FR-126), from the original's `BiasGeluFusion`. The bias
//! is the input of one dimension; both inputs end in the same dimension.

use super::utils::{first_output_node, new_node, value_dims};
use crate::model::{AttrValue, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct BiasGeluFusion;

/// The operator of the fused node, its inputs (the input then the bias) and the Gelu it replaces with the `Add`.
fn match_at(graph: &Editor, add: usize) -> Option<(&'static str, Vec<Option<u32>>, usize)> {
    let node = graph.node(add)?;
    if !is_supported_optype_version_and_domain(node, "Add", &[7, 13, 14], DOMAIN)
        || !graph.check_output_edges(add, 1)
    {
        return None;
    }
    let (a, b) = (*node.inputs.first()?, *node.inputs.get(1)?);
    let a_dims = value_dims(graph, a)?;
    let b_dims = value_dims(graph, b)?;
    if a_dims.last()? != b_dims.last()? {
        return None;
    }
    let inputs = if a_dims.len() == 1 {
        vec![b, a]
    } else if b_dims.len() == 1 {
        vec![a, b]
    } else {
        return None;
    };
    let gelu = first_output_node(graph, add)?;
    let next = graph.node(gelu)?;
    let standard_gelu = is_supported_optype_version_and_domain(next, "Gelu", &[20], DOMAIN);
    if !standard_gelu
        && !is_supported_optype_version_and_domain(next, "Gelu", &[1], CONTRIB)
        && !is_supported_optype_version_and_domain(next, "FastGelu", &[1], CONTRIB)
    {
        return None;
    }
    let fast_gelu = next.op_type == "FastGelu";
    if fast_gelu && next.inputs.len() > 1 {
        return None;
    }
    let approximate = if standard_gelu {
        next.attribute("approximate")
            .is_some_and(|a| matches!(&a.value, AttrValue::String(s) if s.as_slice() == b"tanh"))
    } else {
        fast_gelu
    };
    let op = if approximate { "FastGelu" } else { "BiasGelu" };
    Some((op, inputs, gelu))
}

impl GraphTransformer for BiasGeluFusion {
    fn name(&self) -> &str {
        "BiasGeluFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for index in graph.topological_order() {
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            let Some((op, inputs, gelu)) = match_at(graph, index) else { continue };
            let name = graph.generate_node_name(op);
            let fused = graph.add_node(new_node(name, CONTRIB, CONTRIB_OPSET, op, inputs));
            graph.finalize_fusion(&[index, gelu], fused);
            modified = true;
        }
        Ok(modified)
    }
}
