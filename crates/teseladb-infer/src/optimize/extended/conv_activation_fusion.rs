// Origin: e2a2a8c45b0626e168f506668d80133b5b18f94d8e1731f4950e448a4d1164ea
// Origin: e429a4b80ea254501bbcd4dcd67f43de4ec147f1c6d6c007c5488b6e0f31247d
//! The fusion of a `Conv` and the activation that alone reads it into one `FusedConv` of the original's own domain
//! (026 FR-126), from the original's `ConvActivationFusion`, a transformer of a selector and an action. The fused
//! node keeps the attributes of the `Conv`, names the activation in `activation` and holds its parameters in
//! `activation_params`: the slope of `LeakyRelu`, the bounds of `Clip`, alpha and beta of `HardSigmoid`.
//!
//! The executor runs on the CPU, whose fused convolution is of single precision and takes `HardSigmoid` too.

use super::utils::{clip_constant_min_max, first_output_node, value_dtype};
use crate::model::{AttrValue, Attribute, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::GraphTransformer;
use crate::optimize::selector_action::{
    ArgType, NodeAndMoveInfo, NodeLocation, NodeSelector, NodeType, NodesToOptimize, Replace,
    ReplaceWithNew, SelectorActionRegistry, SelectorActionTransformer, move_all,
};
use crate::tensor::DataType;

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The default alpha and beta of `HardSigmoid`.
const HARD_SIGMOID_ALPHA: f32 = 0.2;
const HARD_SIGMOID_BETA: f32 = 0.5;

/// The activations every device's fused convolution takes.
const ACTIVATIONS: [(&str, &[i64]); 4] =
    [("Relu", &[6, 13, 14]), ("Sigmoid", &[6, 13]), ("Tanh", &[6, 13]), ("LeakyRelu", &[6, 16])];

fn is(node: &Node, op: &str, versions: &[i64]) -> bool {
    is_supported_optype_version_and_domain(node, op, versions, DOMAIN)
}

/// The original's `ConvActivationSelector`, for the CPU.
struct ConvActivationSelector;

impl NodeSelector for ConvActivationSelector {
    fn select(
        &self,
        graph: &Editor,
        weights: &[Weight<'_>],
        node: usize,
    ) -> Option<NodesToOptimize> {
        if !graph.check_output_edges(node, 1) {
            return None;
        }
        let next = first_output_node(graph, node)?;
        // The CPU's fused convolution is of single precision.
        let input = graph.node(node)?.inputs.first().copied().flatten();
        if value_dtype(graph, input) != Some(DataType::F32) {
            return None;
        }
        is_cpu_activation(graph, weights, next)
            .then(|| NodesToOptimize::new(&[], node, &[Some(next)], None, None))
    }
}

/// Whether the CPU's fused convolution takes the activation at `node`: a `Clip` only of constant bounds.
pub(super) fn is_cpu_activation(graph: &Editor, weights: &[Weight<'_>], node: usize) -> bool {
    graph.node(node).is_some_and(|activation| {
        ACTIVATIONS.iter().any(|(op, versions)| is(activation, op, versions))
            || (is(activation, "Clip", &[6, 11, 12, 13])
                && clip_constant_min_max(graph, weights, node).is_some())
            || is(activation, "HardSigmoid", &[6, 22])
    })
}

/// The attributes of a fused convolution for its activation: its operator and the parameters held in its
/// attributes. The bounds of a `Clip` read constants, which [`add_clip_params`] adds.
pub(super) fn activation_attributes(node: &Node) -> Vec<Attribute> {
    let float = |name: &str, default: f32| match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Float(v)) => *v,
        _ => default,
    };
    let params = match node.op_type.as_str() {
        "LeakyRelu" => vec![float("alpha", 0.0)],
        "HardSigmoid" => vec![float("alpha", HARD_SIGMOID_ALPHA), float("beta", HARD_SIGMOID_BETA)],
        _ => Vec::new(),
    };
    let mut attributes = vec![Attribute {
        name: "activation".to_string(),
        value: AttrValue::String(node.op_type.clone().into_bytes()),
    }];
    if !params.is_empty() {
        attributes.push(Attribute {
            name: "activation_params".to_string(),
            value: AttrValue::Floats(params),
        });
    }
    attributes
}

/// The bounds of the `Clip` at `activation`, when it is one, as the `activation_params` of the fused node.
///
/// # Errors
///
/// [`OptimizeError`] when the bounds are not constant, which the selector has checked.
pub(super) fn add_clip_params(
    graph: &mut Editor,
    weights: &[Weight<'_>],
    activation: usize,
    node: usize,
) -> Result<(), OptimizeError> {
    if graph.node(activation).is_none_or(|n| n.op_type != "Clip") {
        return Ok(());
    }
    let (min, max) = clip_constant_min_max(graph, weights, activation).ok_or_else(|| {
        OptimizeError::new(
            "fusion of a convolution and a Clip",
            "the bounds of the Clip are not constant",
        )
    })?;
    if let Some(n) = graph.node_mut(node) {
        n.attributes.retain(|a| a.name != "activation_params");
        n.attributes.push(Attribute {
            name: "activation_params".to_string(),
            value: AttrValue::Floats(vec![min, max]),
        });
    }
    Ok(())
}

/// The original's `FuseConvActivationAction`.
struct FuseConvActivationAction;

impl ReplaceWithNew for FuseConvActivationAction {
    fn op_type(&self, graph: &Editor, selected: &NodesToOptimize) -> String {
        let op = graph.node(selected.target()).map_or("", |n| n.op_type.as_str());
        if op == "NhwcConv" || op == "NhwcFusedConv" { "NhwcFusedConv" } else { "FusedConv" }
            .to_string()
    }

    fn domain(&self, graph: &Editor, selected: &NodesToOptimize) -> String {
        let domain = graph.node(selected.target()).map_or("", |n| n.domain.as_str());
        let standard =
            crate::onnx::normalize_domain(domain) == crate::onnx::normalize_domain(DOMAIN);
        if standard { CONTRIB } else { domain }.to_string()
    }

    fn extra_attributes(&self, graph: &Editor, selected: &NodesToOptimize) -> Vec<Attribute> {
        selected.output(0).and_then(|a| graph.node(a)).map_or_else(Vec::new, activation_attributes)
    }

    fn process_new_node(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
        node: usize,
    ) -> Result<(), OptimizeError> {
        match selected.output(0) {
            Some(activation) => add_clip_params(graph, weights, activation, node),
            None => Ok(()),
        }
    }

    fn value_moves(&self, _: &Editor, _: &NodesToOptimize) -> Vec<NodeAndMoveInfo> {
        let conv = NodeLocation { kind: NodeType::Target, index: 0 };
        let activation = NodeLocation { kind: NodeType::Output, index: 0 };
        vec![move_all(conv, ArgType::Input, false), move_all(activation, ArgType::Output, false)]
    }
}

/// The transformer.
pub struct ConvActivationFusion(SelectorActionTransformer);

impl Default for ConvActivationFusion {
    fn default() -> ConvActivationFusion {
        let mut registry = SelectorActionRegistry::default();
        registry.register(
            "ConvAct",
            &[("Conv", DOMAIN, &[1, 11, 22]), ("NhwcConv", CONTRIB, &[1])],
            Box::new(ConvActivationSelector),
            Box::new(Replace(FuseConvActivationAction)),
        );
        ConvActivationFusion(SelectorActionTransformer::new("ConvActivationFusion", registry))
    }
}

impl GraphTransformer for ConvActivationFusion {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        self.0.apply_impl(graph, weights, level)
    }
}
