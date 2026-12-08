// Origin: 9c7c8e267843d113eebc79d0285b4629aa3a18b67c22a57c95be87fd8c6c138e
// Origin: 93f583686342f51e68ef760b93647452cef88ff091621267bb093a7239dba022
//! The replacement of `Gelu` and `BiasGelu` of the original's own domain by `FastGelu`, its approximation by the
//! hyperbolic tangent (026 FR-126), from the original's `GeluApproximation`. It changes the results within the error of
//! the approximation, so it runs only when the session asks for it.

use super::utils::{input_at, is_supported_data_type, value_dims};
use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim};

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
/// The element types `FastGelu` takes; half precision reaches the optimizers in single precision.
const SUPPORTED_TYPES: [DataType; 1] = [DataType::F32];

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct GeluApproximation;

/// Whether the bias of a `BiasGelu` has one known dimension that ends the shape of its input, or, when the input has
/// no shape, ends the shape of the second input of the `MatMul` that writes it.
fn check_input_shape(graph: &Editor, node: usize) -> bool {
    let bias_length = match value_dims(graph, input_at(graph, node, 1)).as_deref() {
        Some([Dim::Value(n)]) => *n,
        _ => return false,
    };
    if let Some(dims) = value_dims(graph, input_at(graph, node, 0)) {
        return dims.last() == Some(&Dim::Value(bias_length));
    }
    let Some(parent) = graph.input_node(node, 0).and_then(|p| graph.node(p)) else {
        return false;
    };
    if !is_supported_optype_version_and_domain(parent, "MatMul", &[1, 9, 13], DOMAIN) {
        return false;
    }
    let b = parent.inputs.get(1).copied().flatten();
    matches!(value_dims(graph, b).as_deref(), Some([_, Dim::Value(n)]) if *n == bias_length)
}

/// The node at `index` when it is a Gelu or BiasGelu the approximation takes.
fn candidate(graph: &Editor, index: usize) -> Option<Node> {
    let node = graph.node(index)?;
    let fits = if is_supported_optype_version_and_domain(node, "BiasGelu", &[1], CONTRIB) {
        is_supported_data_type(graph, index, &SUPPORTED_TYPES) && check_input_shape(graph, index)
    } else if is_supported_optype_version_and_domain(node, "Gelu", &[1], CONTRIB) {
        is_supported_data_type(graph, index, &SUPPORTED_TYPES)
            && value_dims(graph, input_at(graph, index, 0)).is_some_and(|d| !d.is_empty())
    } else {
        false
    };
    fits.then(|| node.clone())
}

impl GraphTransformer for GeluApproximation {
    fn name(&self) -> &str {
        "GeluApproximation"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        // A node is replaced in place of itself alone: every node of the order is there when its turn comes.
        for index in graph.topological_order() {
            modified |= recurse(self, graph, weights, index, level)?;
            let Some(old) = candidate(graph, index) else { continue };
            let name = graph.generate_node_name("FastGelu");
            graph.remove_node(index);
            graph.add_node(Node {
                name,
                op_type: "FastGelu".to_string(),
                attributes: Vec::new(),
                ..old
            });
            modified = true;
        }
        Ok(modified)
    }
}
