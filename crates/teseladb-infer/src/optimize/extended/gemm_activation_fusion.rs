// Origin: 69ac4a5c2e2ce89f0f8be6f7683f6bae0bb95b6dcfdc8f0c1453679dfb2a6f3c
// Origin: d7436f9af86a8623fb98b95c079ea92245e4a72b5d6e222dd57fe35112d4ff0e
//! The fusion of a `Gemm` and the activation that alone reads it into one `FusedGemm` of the original's own domain
//! (026 FR-126), from the original's `GemmActivationFusion`. The fused node keeps the attributes of the `Gemm`, names
//! the activation in `activation` and takes each attribute of the activation with the prefix `activation_`.

use super::utils::{first_output_node, new_node, output_edges_count, output0, value_dtype};
use crate::model::{AttrValue, Attribute, Node, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// The activations `FusedGemm` takes, each with the versions of a schema one implementation runs.
const FUSABLE_ACTIVATIONS: [(&str, &[i64]); 12] = [
    ("Elu", &[6, 22]),
    ("HardSigmoid", &[6, 22]),
    ("LeakyRelu", &[6, 16]),
    ("Relu", &[6, 13, 14]),
    ("Selu", &[6, 22]),
    ("Sigmoid", &[6, 13]),
    ("Softplus", &[1, 22]),
    ("Softsign", &[1, 22]),
    ("Tanh", &[6, 13]),
    ("ScaledTanh", &[1]),
    ("ParametricSoftplus", &[1]),
    ("ThresholdedRelu", &[1, 10, 22]),
];

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct GemmActivationFusion;

fn is_fusable_activation(node: &Node) -> bool {
    FUSABLE_ACTIVATIONS
        .iter()
        .any(|(op, versions)| is_supported_optype_version_and_domain(node, op, versions, DOMAIN))
}

impl GraphTransformer for GemmActivationFusion {
    fn name(&self) -> &str {
        "GemmActivationFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for gemm in graph.topological_order() {
            if graph.node(gemm).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, gemm, level)?;
            let gemm_node = graph.node(gemm).filter(|n| {
                is_supported_optype_version_and_domain(n, "Gemm", &[7, 9, 11, 13], DOMAIN)
            });
            let Some(node) = gemm_node else { continue };
            if output_edges_count(graph, gemm) != 1 {
                continue;
            }
            // FusedGemm has a kernel of single precision alone.
            if value_dtype(graph, output0(graph, gemm)) != Some(DataType::F32) {
                continue;
            }
            // The Gemm has one reader: the activation, when it is one.
            let activation = first_output_node(graph, gemm)
                .and_then(|a| Some((a, graph.node(a)?)))
                .filter(|(_, n)| is_fusable_activation(n));
            let Some((act, act_node)) = activation else { continue };
            if graph.node_produces_graph_output(gemm) {
                continue;
            }
            let mut attributes = node.attributes.clone();
            attributes.push(Attribute {
                name: "activation".to_string(),
                value: AttrValue::String(act_node.op_type.clone().into_bytes()),
            });
            attributes.extend(act_node.attributes.iter().map(|a| Attribute {
                name: format!("activation_{}", a.name),
                value: a.value.clone(),
            }));
            let name = graph.generate_node_name(&format!("fused {}", node.name));
            let mut fused =
                new_node(name, CONTRIB, CONTRIB_OPSET, "FusedGemm", node.inputs.clone());
            fused.attributes = attributes;
            let fused = graph.add_node(fused);
            graph.finalize_fusion(&[gemm, act], fused);
            modified = true;
        }
        Ok(modified)
    }
}
