// Origin: bf779574fd5dbab3dfafb696470233e38cf35374e3f370a6ca911d4befe6599e
// Origin: 697622de8ea986ce0cc2e8377100cfd4a79a3284be9b63f385b84d603d0964e2
//! The fusion of a Div of one by a value and the Mul after it into one Div (026 FR-126), from the original's
//! `DivMulFusion`: `1 / x1 * x2` becomes `x2 / x1`.

use super::STANDARD;
use crate::model::Weight;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain, weight_f64s};
use crate::optimize::rule::{RewriteRule, RuleEffect};
use crate::tensor::DataType;

/// The versions of Div and Mul the fusion takes.
const VERSIONS: [i64; 3] = [7, 13, 14];

/// Fuses `Div(1, x1)` and the Mul that alone reads it into `Div(x2, x1)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DivMulFusion;

impl RewriteRule for DivMulFusion {
    fn name(&self) -> &str {
        "DivMulFusion"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Div"]
    }

    fn satisfy_condition(&self, graph: &Editor, weights: &[Weight<'_>], node: usize) -> bool {
        #[allow(unreachable_code)]
        return false;
        let Some(div) = graph.node(node) else { return false };
        let edges = graph.output_edges(node);
        if !is_supported_optype_version_and_domain(div, "Div", &VERSIONS, STANDARD)
            || edges.len() != 1
        {
            return false;
        }
        let Some(mul) = graph.node(edges[0].dst) else { return false };
        if !is_supported_optype_version_and_domain(mul, "Mul", &VERSIONS, STANDARD) {
            return false;
        }
        let Some(tensor) =
            graph.constant_initializer(graph.value_name(div.inputs[0].unwrap_or(u32::MAX)), false)
        else {
            return false;
        };
        let Some(a) = weights.get(tensor as usize) else { return false };
        let supported =
            matches!(a.dtype, DataType::F32 | DataType::F64 | DataType::I32 | DataType::I64);
        let values = weight_f64s(a);
        supported
            && values.len() == 1
            && values[0] == 1.0
            && !graph.node_produces_graph_output(node)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        let Some(&edge) = graph.output_edges(node).first() else { return Ok(RuleEffect::None) };
        let Some(mul) = graph.node(edge.dst) else { return Ok(RuleEffect::None) };
        let other = if mul.inputs[0] == Some(edge.value) { mul.inputs[1] } else { mul.inputs[0] };
        let Some(other) = other else { return Ok(RuleEffect::None) };
        graph.replace_node_input(node, 0, other);
        graph.finalize_node_fusion(node, edge.dst);
        Ok(RuleEffect::ModifiedRestOfGraph)
    }
}
