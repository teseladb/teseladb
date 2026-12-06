// Origin: b4bcd5c1e89406f4f52759317c663d8101c02c126a2796ff9eaca2c8a6ec61f7
// Origin: 6bd1ecdf82a248440bcf6606b10077858faef2c25b45ea24c7152543a92a654e
//! The fusion of a MatMul and the BatchNormalization after it into a Gemm (026 FR-126), from the original's
//! `MatmulBNFusion`. Reshapes and Transposes may stand between them and stay after the Gemm. With
//! `s = scale / sqrt(var + epsilon)`, each column of the MatMul's constant B is scaled by its `s` and the Gemm's bias
//! is `bias - mean * s`. The MatMul's first input must be of two dimensions and the normalization must write none of
//! its optional outputs.

use super::STANDARD;
use super::conv_add::constant_input;
use super::conv_bn::{bn_weights, epsilon};
use super::float_weight::FloatWeight;
use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{RewriteRule, RuleEffect};

const MATMUL_VERSIONS: [i64; 3] = [1, 9, 13];
const RESHAPE_VERSIONS: [i64; 9] = [1, 5, 13, 14, 19, 21, 23, 24, 25];
const TRANSPOSE_VERSIONS: [i64; 6] = [1, 13, 21, 23, 24, 25];
const BN_VERSIONS: [i64; 6] = [1, 6, 7, 9, 14, 15];
/// The rank of the inputs of a Gemm.
const GEMM_RANK: usize = 2;

/// Fuses a BatchNormalization into the MatMul before it, as a Gemm.
#[derive(Clone, Copy, Debug, Default)]
pub struct MatmulBNFusion;

/// Whether a node of the path between the MatMul and the normalization may stay there, as the original's
/// `NodeIsIgnorable`: a Reshape or a Transpose read by one node.
fn node_is_ignorable(graph: &Editor, node: usize) -> bool {
    let Some(n) = graph.node(node) else { return false };
    graph.output_edges(node).len() == 1
        && (is_supported_optype_version_and_domain(n, "Reshape", &RESHAPE_VERSIONS, STANDARD)
            || is_supported_optype_version_and_domain(
                n,
                "Transpose",
                &TRANSPOSE_VERSIONS,
                STANDARD,
            ))
}

/// The normalization at the end of the path from node `start`, as the original's `MatchPath`.
fn match_path(graph: &Editor, start: usize) -> Option<usize> {
    let mut current = start;
    while node_is_ignorable(graph, current) {
        current = graph.output_edges(current).first()?.dst;
    }
    let node = graph.node(current)?;
    is_supported_optype_version_and_domain(node, "BatchNormalization", &BN_VERSIONS, STANDARD)
        .then_some(current)
}

/// The normalization the MatMul `node` leads to.
fn batch_norm_of(graph: &Editor, node: usize) -> Option<usize> {
    match_path(graph, graph.output_edges(node).first()?.dst)
}

fn rank(graph: &Editor, value: Option<u32>) -> Option<usize> {
    let shape = graph.value(value?)?.ty.as_ref()?.shape.as_ref()?;
    Some(shape.dims().len())
}

impl RewriteRule for MatmulBNFusion {
    fn name(&self) -> &str {
        "MatmulBNFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["MatMul"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> bool {
        let Some(matmul) = graph.node(node) else { return false };
        if !is_supported_optype_version_and_domain(matmul, "MatMul", &MATMUL_VERSIONS, STANDARD)
            || graph.output_edges(node).len() != 1
            || graph.node_produces_graph_output(node)
        {
            return false;
        }
        let Some(bn_index) = batch_norm_of(graph, node) else { return false };
        let Some(bn) = graph.node(bn_index) else { return false };
        let constant =
            |n: &Node, k: usize| graph.constant_value(n.inputs.get(k).copied().flatten());
        if constant(matmul, 1).is_none() || (1..=4).any(|k| constant(bn, k).is_none()) {
            return false;
        }
        // A Gemm takes matrices only.
        if rank(graph, matmul.inputs.first().copied().flatten()) != Some(GEMM_RANK) {
            return false;
        }
        bn.outputs.iter().skip(1).all(Option::is_none)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(child) = graph.output_edges(node).first().map(|e| e.dst) else {
            return Ok(RuleEffect::None);
        };
        let Some(bn) = match_path(graph, child) else { return Ok(RuleEffect::None) };
        let Some(eps) = epsilon(graph, bn) else { return Ok(RuleEffect::None) };
        let Some([mut scale, mut bias, mut mean, mut var]) = bn_weights(graph, weights, bn) else {
            return Ok(RuleEffect::None);
        };
        let Some(b) = constant_input(graph, weights, node, 1) else { return Ok(RuleEffect::None) };
        let b_name = b.name.clone();
        let Some(mut matmul_b) = FloatWeight::of(b) else { return Ok(RuleEffect::None) };
        if matmul_b.dims.len() != GEMM_RANK || scale.dims[0] != matmul_b.dims[1] {
            return Ok(RuleEffect::None);
        }
        var.add_scalar(f64::from(eps));
        var.sqrt();
        scale.div(&var);
        if !matmul_b.scale_by_axis_column_major(&scale, 1) {
            return Ok(RuleEffect::None);
        }
        mean.mul(&scale);
        bias.sub(&mean);
        let Some(matmul) = graph.node(node).cloned() else { return Ok(RuleEffect::None) };
        // The node before the normalization takes its output: the Gemm, or the last Reshape or Transpose.
        let path_end = if child == bn {
            None
        } else {
            let Some(end) = graph.input_node(bn, 0) else { return Ok(RuleEffect::None) };
            Some(end)
        };
        let new_b = graph.generate_value_name(&format!("MatMulBnFusion_GemmB_{b_name}"));
        let new_b = graph.add_initializer(
            weights,
            &new_b,
            matmul_b.dtype,
            matmul_b.dims.clone(),
            matmul_b.bytes(),
        );
        let new_bias = graph.generate_value_name("MatMulBnFusion_GemmBias");
        let new_bias =
            graph.add_initializer(weights, &new_bias, bias.dtype, bias.dims.clone(), bias.bytes());
        let gemm = Node {
            name: graph.generate_value_name("MatMulBnFusion_Gemm"),
            op_type: "Gemm".to_string(),
            inputs: vec![matmul.inputs.first().copied().flatten(), Some(new_b), Some(new_bias)],
            attributes: Vec::new(),
            ..matmul
        };
        let gemm = graph.add_node(gemm);
        graph.remove_node(node);
        if let Some(n) = graph.node_mut(bn) {
            n.outputs.truncate(1);
        }
        graph.finalize_node_fusion(path_end.unwrap_or(gemm), bn);
        Ok(RuleEffect::RemovedCurrentNode)
    }
}
