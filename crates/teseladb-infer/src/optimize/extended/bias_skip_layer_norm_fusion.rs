// Origin: 938363be2246a6f105a120488ed54718140322d6c253ed00072a5d2f911051c3
// Origin: 1553d71e414f7aac042d1b8d698123aca92448c853c8b20679d5a8c5b646b14a
//! The fusion of the `Add` of a bias to a `MatMul` into the `SkipLayerNormalization` of four inputs that reads it,
//! which takes the bias as its fifth input (026 FR-126), from the original's `BiasSkipLayerNormFusion`.
//!
//! ```text
//!     MatMul         [skip]                  MatMul    [skip]
//!       |              |                         \       /
//!    Add(bias)         |           -->      SkipLayerNormalization
//!            \         |                    (input, skip, gamma, beta, bias)
//!         SkipLayerNormalization
//! ```
//!
//! A `Cast` between the `MatMul` and the `Add` stays in front of the fused node.

use super::skip_layer_norm_fusion::DEFAULT_SKIP_LAYER_NORM_EPSILON;
use super::utils::{constant_weight, input_at, new_node, output_edges_count, value_dims};
use crate::model::{AttrValue, Attribute, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{EdgeEndToMatch, Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::Dim;

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The inputs of a `SkipLayerNormalization` that has not taken a bias yet: input, skip, gamma and beta.
const INPUTS_WITHOUT_BIAS: usize = 4;

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct BiasSkipLayerNormFusion;

/// The size of a value of one dimension, from its shape or else from its constant weight; `None` when it has
/// another rank, `Some(None)` when it has one dimension of a size not known.
fn one_dimension_size(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
) -> Option<Option<usize>> {
    match value_dims(graph, value) {
        Some(dims) => match dims.as_slice() {
            [Dim::Value(v)] => Some(Some(*v)),
            [_] => Some(None),
            _ => None,
        },
        None => constant_weight(graph, weights, value)
            .and_then(|w| (w.dims.len() == 1).then(|| Some(w.dims[0]))),
    }
}

/// The hidden size of the normalization: that of gamma, else that of beta.
fn sln_hidden_size(graph: &Editor, weights: &[Weight<'_>], sln: usize) -> Option<usize> {
    [2, 3]
        .into_iter()
        .find_map(|i| one_dimension_size(graph, weights, input_at(graph, sln, i)).flatten())
}

/// A bias `Add` the fusion takes: the input of the normalization it writes and its input that holds the bias.
struct BiasAdd {
    add: usize,
    sln_input: usize,
    bias_input: usize,
}

/// Whether `add`, whose input `matmul_input` comes from the `MatMul`, adds a constant bias of one dimension of the
/// hidden size of the normalization.
fn accepts(
    graph: &Editor,
    weights: &[Weight<'_>],
    sln: usize,
    add: usize,
    matmul_input: usize,
) -> bool {
    if output_edges_count(graph, add) != 1 || graph.node_produces_graph_output(add) {
        return false;
    }
    let bias = input_at(graph, add, 1 - matmul_input);
    if graph.constant_value(bias).is_none() {
        return false;
    }
    let Some(Some(bias_size)) = one_dimension_size(graph, weights, bias) else { return false };
    let hidden = sln_hidden_size(graph, weights, sln).or_else(|| {
        match value_dims(graph, input_at(graph, add, matmul_input))?.last()? {
            Dim::Value(v) => Some(*v),
            _ => None,
        }
    });
    hidden == Some(bias_size)
}

fn step(dst_arg_index: usize, op_type: &'static str, versions: &'static [i64]) -> EdgeEndToMatch {
    EdgeEndToMatch { src_arg_index: 0, dst_arg_index, op_type, versions, domain: DOMAIN }
}

const ADD_VERSIONS: &[i64] = &[7, 13, 14];
const MATMUL_VERSIONS: &[i64] = &[1, 9, 13];
const CAST_VERSIONS: &[i64] = &[1, 6, 9, 13, 15];

fn find_bias_add(graph: &Editor, weights: &[Weight<'_>], sln: usize) -> Option<BiasAdd> {
    for sln_input in 0..=1 {
        for matmul_input in 0..=1 {
            let direct = [
                step(sln_input, "Add", ADD_VERSIONS),
                step(matmul_input, "MatMul", MATMUL_VERSIONS),
            ];
            let through_cast = [
                step(sln_input, "Add", ADD_VERSIONS),
                step(matmul_input, "Cast", CAST_VERSIONS),
                step(0, "MatMul", MATMUL_VERSIONS),
            ];
            for path in [&direct[..], &through_cast[..]] {
                if let Some(p) = graph.find_path(sln, true, path)
                    && accepts(graph, weights, sln, p[0], matmul_input)
                {
                    return Some(BiasAdd { add: p[0], sln_input, bias_input: 1 - matmul_input });
                }
            }
        }
    }
    None
}

impl GraphTransformer for BiasSkipLayerNormFusion {
    fn name(&self) -> &str {
        "BiasSkipLayerNormFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for sln in graph.topological_order() {
            if graph.node(sln).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, sln, level)?;
            let Some(node) = graph.node(sln) else { continue };
            if !is_supported_optype_version_and_domain(
                node,
                "SkipLayerNormalization",
                &[1],
                CONTRIB,
            ) || node.inputs.len() != INPUTS_WITHOUT_BIAS
            {
                continue;
            }
            let Some(m) = find_bias_add(graph, weights, sln) else { continue };
            let Some(node) = graph.node(sln) else { continue };
            let mut inputs = node.inputs.clone();
            inputs.push(input_at(graph, m.add, m.bias_input));
            inputs[m.sln_input] = input_at(graph, m.add, 1 - m.bias_input);
            let outputs = node.outputs.clone();
            let mut attributes: Vec<Attribute> =
                node.attributes.iter().filter(|a| a.name != "epsilon").cloned().collect();
            let epsilon = node.attribute("epsilon").cloned().unwrap_or_else(|| Attribute {
                name: "epsilon".to_string(),
                value: AttrValue::Float(DEFAULT_SKIP_LAYER_NORM_EPSILON),
            });
            attributes.push(epsilon);
            graph.remove_node(m.add);
            graph.remove_node(sln);
            let name = graph.generate_node_name("SkipLayerNormalization");
            let mut fused =
                new_node(name, CONTRIB, CONTRIB_OPSET, "SkipLayerNormalization", inputs);
            fused.outputs = outputs;
            fused.attributes = attributes;
            graph.add_node(fused);
            modified = true;
        }
        Ok(modified)
    }
}
