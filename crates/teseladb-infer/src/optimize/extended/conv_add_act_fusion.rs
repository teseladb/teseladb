// Origin: 88cce2252293df8e8b40876341b998593e2d74dd819fc1aad09c5c686eb1a623
// Origin: 0505522725e621c8693390bc6553f78723a7b0e7f7692ad0e0510e38e5d7f1e9
//! The fusion of a `Conv` with a bias, the `Add` of an input of the same four dimensions that alone reads it, and the
//! activation that alone reads the `Add` when there is one, into one `FusedConv` of the original's own domain, which
//! takes the other input of the `Add` as its fourth (026 FR-126), from the original's `ConvAddActivationFusion`.
//!
//! The original runs it on the CPU alone, with input of single precision, which is the executor's case.

use super::conv_activation_fusion::{activation_attributes, add_clip_params, is_cpu_activation};
use super::utils::{first_output_node, output_edges_count, value_dims, value_dtype};
use crate::model::{Attribute, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::GraphTransformer;
use crate::optimize::selector_action::{
    ArgType, NodeAndMoveInfo, NodeLocation, NodeSelector, NodeType, NodesToOptimize, Replace,
    ReplaceWithNew, SelectorActionRegistry, SelectorActionTransformer, move_all, move_and_append,
};
use crate::tensor::{DataType, Dim};

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The rank of the inputs of the `Add`: NCHW.
const TENSOR_DIMS: usize = 4;

/// The original's `ConvAddActivationSelector`.
struct ConvAddActivationSelector;

/// The original's lone consumer: the one reader of a node that writes no graph output.
fn lone_consumer(graph: &Editor, node: usize) -> Option<usize> {
    graph.check_output_edges(node, 1).then(|| first_output_node(graph, node)).flatten()
}

/// Whether the two shapes are of four dimensions, the first of fixed sizes other than 0 or named ones, and the same.
fn same_nchw(a: &[Dim], b: &[Dim]) -> bool {
    a.len() == TENSOR_DIMS
        && b.len() == TENSOR_DIMS
        && a.iter().all(|d| matches!(d, Dim::Value(v) if *v != 0) || matches!(d, Dim::Param(_)))
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (Dim::Value(p), Dim::Value(q)) => p == q,
            (Dim::Param(p), Dim::Param(q)) => p == q,
            _ => false,
        })
}

/// The convolution that writes an input of the `Add`, as the original's `SelectProducerConv`: a `Conv` or
/// `NhwcFusedConv` with a bias, no activation and one reader.
fn select_producer_conv(graph: &Editor, add: usize) -> Option<usize> {
    let node = graph.node(add)?;
    if node.inputs.len() != 2 {
        return None;
    }
    let a = value_dims(graph, node.inputs[0])?;
    let b = value_dims(graph, node.inputs[1])?;
    if !same_nchw(&a, &b) {
        return None;
    }
    for e in graph.input_edges(add) {
        let producer = graph.node(e.src)?;
        let fusable = (producer.op_type == "Conv" || producer.op_type == "NhwcFusedConv")
            && producer.inputs.len() < 4
            && producer.attribute("activation").is_none()
            && output_edges_count(graph, e.src) == 1;
        if fusable && producer.inputs.len() >= 3 {
            return Some(e.src);
        }
    }
    None
}

impl NodeSelector for ConvAddActivationSelector {
    fn select(
        &self,
        graph: &Editor,
        weights: &[Weight<'_>],
        node: usize,
    ) -> Option<NodesToOptimize> {
        let input = graph.node(node)?.inputs.first().copied().flatten();
        if value_dtype(graph, input) != Some(DataType::F32) {
            return None;
        }
        let add = lone_consumer(graph, node)?;
        let add_node = graph.node(add)?;
        if !is_supported_optype_version_and_domain(add_node, "Add", &[7, 13, 14], DOMAIN) {
            return None;
        }
        let conv = select_producer_conv(graph, add)?;
        let activation =
            lone_consumer(graph, add).filter(|&a| is_cpu_activation(graph, weights, a));
        let mut outputs = vec![Some(add)];
        outputs.extend(activation.map(Some));
        Some(NodesToOptimize::new(&[], conv, &outputs, None, None))
    }
}

/// The original's `FuseConvAddActivationAction`.
struct FuseConvAddActivationAction;

/// The activation of a selection: its last output when it is not the `Add`.
fn selected_activation(graph: &Editor, selected: &NodesToOptimize) -> Option<usize> {
    if selected.num_outputs < 2 {
        return None;
    }
    selected
        .output(selected.num_outputs - 1)
        .filter(|&a| graph.node(a).is_some_and(|n| n.op_type != "Add"))
}

impl ReplaceWithNew for FuseConvAddActivationAction {
    fn op_type(&self, graph: &Editor, selected: &NodesToOptimize) -> String {
        let Some(target) = graph.node(selected.target()) else { return String::new() };
        let channels_last = matches!(
            target.attribute("channels_last").map(|a| &a.value),
            Some(crate::model::AttrValue::Int(v)) if *v != 0
        );
        if channels_last {
            "NhwcFusedConv".to_string()
        } else if target.op_type == "Conv" {
            "FusedConv".to_string()
        } else {
            target.op_type.clone()
        }
    }

    fn domain(&self, _: &Editor, _: &NodesToOptimize) -> String {
        CONTRIB.to_string()
    }

    fn extra_attributes(&self, graph: &Editor, selected: &NodesToOptimize) -> Vec<Attribute> {
        selected_activation(graph, selected)
            .and_then(|a| graph.node(a))
            .map_or_else(Vec::new, activation_attributes)
    }

    fn process_new_node(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        selected: &NodesToOptimize,
        node: usize,
    ) -> Result<(), OptimizeError> {
        match selected_activation(graph, selected) {
            Some(activation) => add_clip_params(graph, weights, activation, node),
            None => Ok(()),
        }
    }

    fn value_moves(&self, graph: &Editor, selected: &NodesToOptimize) -> Vec<NodeAndMoveInfo> {
        let conv = selected.target();
        // The input of the Add the convolution does not write.
        let conv_input = graph.output_edges(conv).first().map_or(0, |e| e.dst_input);
        let add_input = 1 - conv_input;
        let at = |kind, index| NodeLocation { kind, index };
        let last = if selected.num_outputs == 2 {
            at(NodeType::Output, 1)
        } else {
            at(NodeType::Output, 0)
        };
        vec![
            move_all(at(NodeType::Target, 0), ArgType::Input, false),
            move_and_append(
                at(NodeType::Output, 0),
                ArgType::Input,
                add_input,
                ArgType::Input,
                false,
                false,
            ),
            move_all(last, ArgType::Output, false),
        ]
    }
}

/// The transformer.
pub struct ConvAddActivationFusion(SelectorActionTransformer);

impl Default for ConvAddActivationFusion {
    fn default() -> ConvAddActivationFusion {
        let mut registry = SelectorActionRegistry::default();
        registry.register(
            "ConvAddAct",
            &[("Conv", DOMAIN, &[1, 11, 22]), ("NhwcFusedConv", CONTRIB, &[1, 11, 22])],
            Box::new(ConvAddActivationSelector),
            Box::new(Replace(FuseConvAddActivationAction)),
        );
        ConvAddActivationFusion(SelectorActionTransformer::new("ConvAddActivationFusion", registry))
    }
}

impl GraphTransformer for ConvAddActivationFusion {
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
