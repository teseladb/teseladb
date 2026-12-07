// Origin: 964a5ae4b32fae442eab3cfad889a52b3a4f141cfe13ae11b9c579b50826c781
// Origin: fc10bc94008b014b554c2560df4d21ab51b867f8a986a8b4c79b46c2e1e88377
//! The fusion of the Transposes around a Gemm into its `transA` and `transB` (026 FR-126), from the original's
//! `GemmTransposeFusion`. A Transpose that writes A or B and whose readers are all Gemms goes into the flag of that
//! input; it stays while another Gemm still reads it. A Transpose after a Gemm without C turns `(AB)'` into `B'A'`.
//! Only a Transpose that swaps the two dimensions of a matrix is fused, as the original since it stopped folding a
//! Transpose of the identity permutation.

use super::STANDARD;
use super::gemm_sum::{float_attribute, gemm_attributes, int_attribute};
use crate::model::{AttrValue, Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{RewriteRule, RuleEffect};

/// The versions of Gemm the fusion takes.
const GEMM_VERSIONS: [i64; 6] = [1, 6, 7, 9, 11, 13];
/// The versions of Gemm whose C is optional.
const GEMM_OPTIONAL_C_VERSIONS: [i64; 2] = [11, 13];
/// The versions of Transpose the fusion takes.
const TRANSPOSE_VERSIONS: [i64; 6] = [1, 13, 21, 23, 24, 25];

/// Fuses the Transposes of the inputs and of the output of a Gemm into the Gemm.
#[derive(Clone, Copy, Debug, Default)]
pub struct GemmTransposeFusion;

/// Whether a node is a Transpose that swaps the two dimensions of a matrix, as the original's
/// `IsMatrixTranspose`: a `perm` of `[1, 0]`, or no `perm` and an input of rank 2.
fn is_matrix_transpose(graph: &Editor, node: &Node) -> bool {
    if node.op_type != "Transpose" {
        return false;
    }
    if let Some(perm) = node.attribute("perm") {
        return matches!(&perm.value, AttrValue::Ints(p) if p.as_slice() == [1, 0]);
    }
    node.inputs
        .first()
        .copied()
        .flatten()
        .and_then(|v| graph.value(v)?.ty.as_ref()?.shape.as_ref().map(|s| s.dims().len()))
        == Some(2)
}

/// Whether every reader of node `index` is a Gemm, as the original's `FindChildrenByType` against its edge count.
fn only_gemm_readers(graph: &Editor, index: usize) -> bool {
    graph.output_edges(index).iter().all(|e| graph.node(e.dst).is_some_and(|n| n.op_type == "Gemm"))
}

/// The Transpose that writes input `input` of node `index` and only Gemms read, if there is one.
fn transposed_input(graph: &Editor, index: usize, input: usize) -> Option<usize> {
    let (src, n) = graph.input_node_ref(index, input)?;
    (is_matrix_transpose(graph, n) && only_gemm_readers(graph, src)).then_some(src)
}

impl RewriteRule for GemmTransposeFusion {
    fn name(&self) -> &str {
        "GemmTransposeFusion"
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
        let edges = graph.output_edges(node);
        if !is_supported_optype_version_and_domain(gemm, "Gemm", &GEMM_VERSIONS, STANDARD)
            || edges.len() > 1
        {
            return false;
        }
        let transposed = graph.input_edges(node).iter().any(|e| {
            graph.node(e.src).is_some_and(|n| {
                is_supported_optype_version_and_domain(
                    n,
                    "Transpose",
                    &TRANSPOSE_VERSIONS,
                    STANDARD,
                ) && is_matrix_transpose(graph, n)
            }) && !graph.node_produces_graph_output(e.src)
                && only_gemm_readers(graph, e.src)
        });
        if transposed {
            return true;
        }
        if !is_supported_optype_version_and_domain(
            gemm,
            "Gemm",
            &GEMM_OPTIONAL_C_VERSIONS,
            STANDARD,
        ) || graph.node_produces_graph_output(node)
            || gemm.inputs.len() > 2
        {
            return false;
        }
        edges.first().is_some_and(|e| {
            graph.node(e.dst).is_some_and(|n| {
                is_supported_optype_version_and_domain(
                    n,
                    "Transpose",
                    &TRANSPOSE_VERSIONS,
                    STANDARD,
                ) && is_matrix_transpose(graph, n)
            }) && graph.input_edges(e.dst).len() == 1
        })
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        // The condition found the Gemm.
        let gemm = graph
            .node(node)
            .cloned()
            .ok_or(OptimizeError::new("GemmTransposeFusion", "the Gemm is gone"))?;
        let mut trans_a = int_attribute(&gemm, "transA") != 0;
        let mut trans_b = int_attribute(&gemm, "transB") != 0;
        let mut inputs = gemm.inputs.clone();
        let mut to_remove = Vec::new();
        for (input, flag) in [(0, &mut trans_a), (1, &mut trans_b)] {
            let Some(transpose) = transposed_input(graph, node, input) else { continue };
            *flag = !*flag;
            // A Transpose whose output the graph returns stays for it.
            if graph.output_edges(transpose).len() <= 1
                && !graph.node_produces_graph_output(transpose)
            {
                to_remove.push(transpose);
            }
            inputs[input] = graph.node(transpose).and_then(|t| t.inputs.first().copied().flatten());
        }
        to_remove.push(node);
        let next = graph.output_edges(node).first().map(|e| e.dst);
        if let Some(next) = next
            && gemm.inputs.len() <= 2
            && !graph.node_produces_graph_output(node)
            && graph.node(next).is_some_and(|n| is_matrix_transpose(graph, n))
        {
            inputs.reverse();
            (trans_a, trans_b) = (!trans_b, !trans_a);
            to_remove.push(next);
        }
        let fused = Node {
            name: graph.generate_node_name(&format!("{}/GemmTransposeFusion/", gemm.name)),
            inputs,
            outputs: Vec::new(),
            attributes: gemm_attributes(
                trans_a,
                trans_b,
                float_attribute(&gemm, "alpha"),
                float_attribute(&gemm, "beta"),
            ),
            ..gemm
        };
        let fused = graph.add_node(fused);
        graph.finalize_fusion(&to_remove, fused);
        Ok(RuleEffect::RemovedCurrentNode)
    }
}
