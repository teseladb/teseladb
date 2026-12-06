// Origin: b2b3dfc0be0288362e3ad49fe15f787ac8084dcfa6ac6c6108683cc0c894e96f
// Origin: f6da372a304937c698863580e3684af949bfc9615f74c102d08d5fec05cf0a51
//! The fusion of `x * Sigmoid(alpha * x)` or `x * Sigmoid(x)` into one `QuickGelu` node with its `alpha` (026
//! FR-126), from the original's `QuickGeluFusion`.

use super::utils::{
    constant_weight, first_output_node, index_of_node_input, input_at, new_node, output_edges_count,
};
use crate::model::{AttrValue, Attribute, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{
    Editor, is_scalar, is_supported_optype_version_and_domain, weight_f64s,
};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct QuickGeluFusion;

/// A match: the nodes to fuse, the input of the `QuickGelu` and its `alpha`.
struct Match {
    nodes: Vec<usize>,
    input: Option<u32>,
    alpha: f32,
}

/// The input of a `Mul` that is a constant scalar of a floating type and its value.
fn alpha_of(graph: &Editor, weights: &[Weight<'_>], mul: usize) -> Option<(usize, f32)> {
    let node = graph.node(mul)?;
    if !is_supported_optype_version_and_domain(node, "Mul", &[7, 13, 14], DOMAIN)
        || output_edges_count(graph, mul) != 1
        || graph.node_produces_graph_output(mul)
    {
        return None;
    }
    node.inputs.iter().enumerate().find_map(|(i, &v)| {
        if !graph.value(v?).is_some_and(is_scalar) {
            return None;
        }
        let weight = constant_weight(graph, weights, v)?;
        if !matches!(weight.dtype, DataType::F32 | DataType::F64) {
            return None;
        }
        // The original keeps alpha in single precision.
        let alpha = *weight_f64s(weight).first()? as f32;
        Some((i, alpha))
    })
}

fn match_at(graph: &Editor, weights: &[Weight<'_>], index: usize) -> Option<Match> {
    let mut nodes = Vec::with_capacity(3);
    let mut input = None;
    let mut alpha = 1.0;
    let mut sigmoid = index;
    if let Some((alpha_index, value)) = alpha_of(graph, weights, index) {
        alpha = value;
        input = Some(input_at(graph, index, (alpha_index + 1) % 2));
        nodes.push(index);
        sigmoid = first_output_node(graph, index)?;
    }
    let sigmoid_node = graph.node(sigmoid)?;
    if !is_supported_optype_version_and_domain(sigmoid_node, "Sigmoid", &[6, 13], DOMAIN)
        || output_edges_count(graph, sigmoid) != 1
        || graph.node_produces_graph_output(sigmoid)
    {
        return None;
    }
    nodes.push(sigmoid);
    let input = input.unwrap_or_else(|| input_at(graph, sigmoid, 0));
    let mul = first_output_node(graph, sigmoid)?;
    let mul_node = graph.node(mul)?;
    let sigmoid_output = sigmoid_node.outputs.first().copied().flatten();
    let at = index_of_node_input(mul_node, sigmoid_output)?;
    if !is_supported_optype_version_and_domain(mul_node, "Mul", &[7, 13, 14], DOMAIN)
        || input.is_none()
        || mul_node.inputs.get((at + 1) % 2).copied().flatten() != input
    {
        return None;
    }
    nodes.push(mul);
    // The kernel of QuickGelu takes single precision only.
    if graph.value(input?)?.ty.as_ref()?.dtype != DataType::F32 {
        return None;
    }
    Some(Match { nodes, input, alpha })
}

impl GraphTransformer for QuickGeluFusion {
    fn name(&self) -> &str {
        "QuickGeluFusion"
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
            let Some(m) = match_at(graph, weights, index) else { continue };
            let Some(&mul) = m.nodes.last() else { continue };
            let base = graph.node(mul).map(|n| format!("{}/QuickGeluFusion/", n.name));
            let name = graph.generate_node_name(&base.unwrap_or_default());
            let contrib = teseladb_names::ONNX_DOMAIN_CONTRIB;
            let mut node = new_node(name, contrib, CONTRIB_OPSET, "QuickGelu", vec![m.input]);
            node.attributes
                .push(Attribute { name: "alpha".to_string(), value: AttrValue::Float(m.alpha) });
            let fused = graph.add_node(node);
            graph.finalize_fusion(&m.nodes, fused);
            modified = true;
        }
        Ok(modified)
    }
}
