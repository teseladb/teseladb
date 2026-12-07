// Origin: 37aec8c7da4834f565203e1998fa7eba4931d858378ec6baf287303cdb660bab
// Origin: 6dda364ce805aa9fd1aa532c535e4b4163e1ff6828400608af8289075f2e6e1d
//! The fusion of a Gemm without C and the Sum of two inputs after it into one Gemm (026 FR-126), from the original's
//! `GemmSumFusion`: `Sum(Gemm(A, B), C)` becomes `Gemm(A, B, C)` with `beta` 1, when C broadcasts to the Gemm's
//! output as a Gemm's C does: `(N)`, `(1, N)`, `(M, 1)` or `(M, N)`.

use super::STANDARD;
use crate::model::{AttrValue, Attribute, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{RewriteRule, RuleEffect};
use crate::tensor::Dim;

/// The versions of Gemm whose C is optional.
const GEMM_VERSIONS: [i64; 2] = [11, 13];
/// The versions of Sum the fusion takes.
const SUM_VERSIONS: [i64; 4] = [1, 6, 8, 13];

/// Fuses a Gemm without C and the Sum that alone reads it into a Gemm with C.
#[derive(Clone, Copy, Debug, Default)]
pub struct GemmSumFusion;

/// An integer attribute of a Gemm, 0 when it has none.
pub(super) fn int_attribute(node: &Node, name: &str) -> i64 {
    match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Int(v)) => *v,
        _ => 0,
    }
}

/// A float attribute of a Gemm, 1 when it has none.
pub(super) fn float_attribute(node: &Node, name: &str) -> f32 {
    match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Float(v)) => *v,
        _ => 1.0,
    }
}

/// The attributes of a fused Gemm.
pub(super) fn gemm_attributes(
    trans_a: bool,
    trans_b: bool,
    alpha: f32,
    beta: f32,
) -> Vec<Attribute> {
    vec![
        Attribute { name: "transA".to_string(), value: AttrValue::Int(i64::from(trans_a)) },
        Attribute { name: "transB".to_string(), value: AttrValue::Int(i64::from(trans_b)) },
        Attribute { name: "alpha".to_string(), value: AttrValue::Float(alpha) },
        Attribute { name: "beta".to_string(), value: AttrValue::Float(beta) },
    ]
}

/// The dimensions of a value's shape, if it has one.
fn dims(graph: &Editor, value: Option<u32>) -> Option<Vec<Dim>> {
    let ty = graph.value(value?)?.ty.as_ref()?;
    Some(ty.shape.as_ref()?.dims().to_vec())
}

/// Whether a bias of `bias` broadcasts to a Gemm's output of `output` as the Gemm's C.
fn valid_bias(bias: &[Dim], output: &[Dim]) -> bool {
    let [m, n] = output else { return false };
    let one = |d: &Dim| matches!(d, Dim::Value(1));
    match bias {
        [b] => b == n,
        [b0, b1] => (one(b0) && b1 == n) || (b0 == m && (one(b1) || b1 == n)),
        _ => false,
    }
}

impl RewriteRule for GemmSumFusion {
    fn name(&self) -> &str {
        "GemmSumFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Gemm"]
    }

    fn satisfy_condition(
        &self,
        graph: &Editor,
        _: &[Weight<'_>],
        node: usize,
        gemm: &Node,
    ) -> bool {
        if !is_supported_optype_version_and_domain(gemm, "Gemm", &GEMM_VERSIONS, STANDARD)
            || graph.node_produces_graph_output(node)
            || gemm.inputs.len() != 2
        {
            return false;
        }
        let Some((_, sum)) = graph.single_reader(node) else { return false };
        if !is_supported_optype_version_and_domain(sum, "Sum", &SUM_VERSIONS, STANDARD)
            || sum.inputs.len() != 2
        {
            return false;
        }
        let output = gemm.outputs.first().copied().flatten();
        let other = if sum.inputs[0] == output { sum.inputs[1] } else { sum.inputs[0] };
        let (Some(bias), Some(out)) = (dims(graph, other), dims(graph, output)) else {
            return false;
        };
        valid_bias(&bias, &out)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let fused =
            graph.node(node).zip(graph.single_reader(node)).map(|(gemm, (sum_index, sum))| {
                let output = gemm.outputs.first().copied().flatten();
                let other = if sum.inputs[0] == output { sum.inputs[1] } else { sum.inputs[0] };
                let mut inputs = gemm.inputs.clone();
                inputs.push(other);
                let attributes = gemm_attributes(
                    int_attribute(gemm, "transA") != 0,
                    int_attribute(gemm, "transB") != 0,
                    float_attribute(gemm, "alpha"),
                    1.0,
                );
                let fused = Node {
                    name: graph.generate_node_name(&format!("{}/GemmSumFusion/", gemm.name)),
                    inputs,
                    outputs: sum.outputs.clone(),
                    attributes,
                    ..gemm.clone()
                };
                (sum_index, fused)
            });
        Ok(fused.map_or(RuleEffect::None, |(sum, fused)| {
            graph.remove_node(node);
            graph.remove_node(sum);
            graph.add_node(fused);
            RuleEffect::RemovedCurrentNode
        }))
    }
}
