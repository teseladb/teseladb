// Origin: 1e4c0fa407ccaf5a29c0757c1d00e48af0d4daa90f902c9bcbe8982c0e0ca2e1
// Origin: 00966e6caec603e74be852e145a502ff20ac58a7c0bd7324aacedb321e1f2ca8
//! The fusion of the multiplications and divisions by a constant scalar before and after a `MatMul` into the `alpha`
//! of one `FusedMatMul` of the original's own domain (026 FR-126), from the original's `MatMulScaleFusion`.
//!
//! ```text
//! (x * s0) MatMul (y / s1) * s2   -->   FusedMatMul(x, y, alpha = s0 / s1 * s2)
//! ```
//!
//! A scale is a constant of one element that broadcasts to no larger rank than the value it scales. The executor
//! runs on the CPU, whose `MatMul` takes single and double precision.

use super::utils::{constant_weight, input_at, new_node, value_dims, value_dtype};
use crate::model::{AttrValue, Attribute, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain, weight_f64s};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The element types of the CPU's `MatMul`.
const SUPPORTED_TYPES: [DataType; 2] = [DataType::F32, DataType::F64];
/// The element types a scale may hold; half precision reaches the optimizers in single precision.
const SCALE_TYPES: [DataType; 6] =
    [DataType::U32, DataType::U64, DataType::I32, DataType::I64, DataType::F32, DataType::F64];
const BINARY_VERSIONS: &[i64] = &[7, 13, 14];

/// The transformer, with the names of the constants it must not take as a scale.
#[derive(Clone, Debug, Default)]
pub struct MatMulScaleFusion {
    excluded_initializer_names: Vec<String>,
}

impl MatMulScaleFusion {
    /// The fusion that takes no constant of `names` as a scale.
    #[must_use]
    pub fn excluding(names: &[&str]) -> MatMulScaleFusion {
        MatMulScaleFusion {
            excluded_initializer_names: names.iter().map(|n| (*n).to_string()).collect(),
        }
    }

    fn is_excluded(&self, graph: &Editor, value: Option<u32>) -> bool {
        value.is_some_and(|v| {
            self.excluded_initializer_names.iter().any(|n| n == graph.value_name(v))
        })
    }

    /// The scale of a `Mul` or `Div` by a constant scalar and the input that holds it, as the original's
    /// `GetScaleFromNode`.
    fn scale_of(
        &self,
        graph: &Editor,
        weights: &[Weight<'_>],
        node: usize,
    ) -> Option<(f32, usize)> {
        let n = graph.node(node)?;
        if is_supported_optype_version_and_domain(n, "Div", BINARY_VERSIONS, DOMAIN) {
            let divisor = input_at(graph, node, 1);
            if self.is_excluded(graph, divisor) {
                return None;
            }
            let divisor =
                scalar_constant(graph, weights, divisor, rank(graph, input_at(graph, node, 0)))?;
            return Some((1.0 / divisor, 1));
        }
        if is_supported_optype_version_and_domain(n, "Mul", BINARY_VERSIONS, DOMAIN) {
            for scale_input in 0..2 {
                let scale = input_at(graph, node, scale_input);
                if self.is_excluded(graph, scale) {
                    continue;
                }
                let max_rank = rank(graph, input_at(graph, node, 1 - scale_input));
                if let Some(s) = scalar_constant(graph, weights, scale, max_rank) {
                    return Some((s, scale_input));
                }
            }
        }
        None
    }
}

/// The rank of a value, 0 when its shape is not known.
fn rank(graph: &Editor, value: Option<u32>) -> usize {
    value_dims(graph, value).map_or(0, |d| d.len())
}

/// The value of a constant of one element and at most `max_rank` dimensions, as the original's
/// `GetScalarConstantInitializer`.
fn scalar_constant(
    graph: &Editor,
    weights: &[Weight<'_>],
    value: Option<u32>,
    max_rank: usize,
) -> Option<f32> {
    let w = constant_weight(graph, weights, value)?;
    if w.dims.iter().product::<usize>() != 1
        || w.dims.len() > max_rank
        || !SCALE_TYPES.contains(&w.dtype)
    {
        return None;
    }
    // The original casts the element to single precision.
    weight_f64s(w).first().map(|&v| v as f32)
}

/// A scale node the fused node takes: the node, its scale, and the input of the fused node it feeds (for a scale in
/// front) with the input of the scale node the fused node reads instead.
struct Merge {
    node: usize,
    scale: f32,
    matmul_input: usize,
    unscaled_input: usize,
}

impl GraphTransformer for MatMulScaleFusion {
    fn name(&self) -> &str {
        "MatMulScaleFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        // A node an earlier fusion removed is skipped by both steps.
        for index in graph.topological_order() {
            modified |= recurse(self, graph, weights, index, level)?;
            modified |= self.process_node(graph, weights, index);
        }
        Ok(modified)
    }
}

impl MatMulScaleFusion {
    /// The original's `ProcessNode`.
    fn process_node(&self, graph: &mut Editor, weights: &[Weight<'_>], index: usize) -> bool {
        let Some(node) = graph.node(index) else { return false };
        let fused_matmul =
            is_supported_optype_version_and_domain(node, "FusedMatMul", &[1], CONTRIB);
        if !is_supported_optype_version_and_domain(node, "MatMul", &[9, 13], DOMAIN)
            && !fused_matmul
        {
            return false;
        }
        if !node
            .inputs
            .iter()
            .all(|&v| value_dtype(graph, v).is_some_and(|t| SUPPORTED_TYPES.contains(&t)))
        {
            return false;
        }
        let inputs = self.input_merges(graph, weights, index);
        let outputs = self.output_merges(graph, weights, index);
        if inputs.is_empty() && outputs.is_empty() {
            return false;
        }
        let mut attributes = if fused_matmul { node.attributes.clone() } else { Vec::new() };
        let alpha = match attributes.iter().find(|a| a.name == "alpha").map(|a| &a.value) {
            Some(AttrValue::Float(a)) => *a,
            _ => 1.0,
        };
        let total = inputs.iter().chain(&outputs).fold(alpha, |t, m| t * m.scale);
        attributes.retain(|a| a.name != "alpha");
        attributes.push(Attribute { name: "alpha".to_string(), value: AttrValue::Float(total) });
        let mut fused_inputs = node.inputs.clone();
        for m in &inputs {
            fused_inputs[m.matmul_input] = input_at(graph, m.node, m.unscaled_input);
        }
        let mut fused_outputs = node.outputs.clone();
        // A scale after the MatMul reads its output and writes its first one: `output_merges` found it so.
        for m in &outputs {
            fused_outputs[m.matmul_input] =
                graph.node(m.node).and_then(|n| n.outputs.first().copied()).flatten();
        }
        let base = format!("{}/MatMulScaleFusion/", node.name);
        let name = graph.generate_node_name(&base);
        let mut fused = new_node(name, CONTRIB, CONTRIB_OPSET, "FusedMatMul", fused_inputs);
        fused.attributes = attributes;
        graph.remove_node(index);
        for m in &outputs {
            graph.remove_node(m.node);
        }
        fused.outputs = fused_outputs;
        graph.add_node(fused);
        // A scale in front goes when the fused node was its last reader.
        for m in &inputs {
            if graph.output_edges(m.node).is_empty() && !graph.node_produces_graph_output(m.node) {
                graph.remove_node(m.node);
            }
        }
        true
    }

    /// The scale nodes in front of the node, as the original's `GetInputNodeMerges`: each must scale a value of
    /// known rank of at least one.
    fn input_merges(&self, graph: &Editor, weights: &[Weight<'_>], index: usize) -> Vec<Merge> {
        let mut merges = Vec::new();
        for e in graph.input_edges(index) {
            let Some((scale, scale_input)) = self.scale_of(graph, weights, e.src) else { continue };
            let unscaled_input = 1 - scale_input;
            if value_dims(graph, input_at(graph, e.src, unscaled_input))
                .is_none_or(|d| d.is_empty())
            {
                continue;
            }
            merges.push(Merge { node: e.src, scale, matmul_input: e.dst_input, unscaled_input });
        }
        merges
    }

    /// The scale node after the node, as the original's `GetOutputNodeMerges`: the node's one reader.
    fn output_merges(&self, graph: &Editor, weights: &[Weight<'_>], index: usize) -> Vec<Merge> {
        if !graph.check_output_edges(index, 1) {
            return Vec::new();
        }
        let mut merges = Vec::new();
        for e in graph.output_edges(index) {
            let Some((scale, _)) = self.scale_of(graph, weights, e.dst) else { continue };
            merges.push(Merge {
                node: e.dst,
                scale,
                matmul_input: e.src_output,
                unscaled_input: 0,
            });
        }
        merges
    }
}
