// Origin: e8f4c9c4fd349b5d791271a6b4cd83e4bdee97a96cac30e589bb7bba483c1911
// Origin: e693c03ada918c811c7be6e35cba9888b2b31428d85b558a2d671e040de2141c
//! The fusion of the Gelu subgraph `x * 0.5 * (1.0 + erf(x / sqrt(2.0)))` into one `Gelu` node (026 FR-126), from the
//! original's `GeluFusion`.
//!
//! Two forms are fused:
//!
//! ```text
//! pattern 1:  +-------Mul(0.5)---------------------+
//!             |                                    v
//!          [root] --> Div -----> Erf  --> Add --> Mul ==>
//!                    (B=1.4142...)        (1)
//!
//! pattern 2:  +------------------------------------+
//!             |                                    v
//!          [root] --> Div -----> Erf  --> Add --> Mul --> Mul ==>
//!                    (B=1.4142...)        (1)            (0.5)
//! ```
//!
//! `Gelu` is a standard operator from opset 20: with that opset the fusion runs at level 1 and writes the standard
//! operator; before it, it runs at level 2 and writes the operator of the original's own domain.

use super::Level;
use super::utils::{
    first_output_node, first_parent_by_type, index_of_node_input, input_at,
    is_initializer_with_expected_value, is_supported_data_type, new_node, output0, standard_opset,
};
use crate::model::Weight;
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

/// The element types `Gelu` takes; half precision reaches the optimizers in single precision.
const SUPPORTED_TYPES: [DataType; 2] = [DataType::F32, DataType::F64];
/// The element types of the CPU kernels of `Gelu`, the operator the fusion writes.
const GELU_KERNEL_TYPES: [DataType; 1] = [DataType::F32];
/// The standard opset from which `Gelu` is a standard operator.
const STANDARD_GELU_OPSET: i64 = 20;
/// The approximation of the square root of 2 some exported encoders use, `1.4142099618911743`: by its bits, since it
/// is not the constant of the standard library.
const APPROXIMATED_SQRT_TWO: f32 = f32::from_bits(0x3fb5_04d5);
const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

/// The transformer, at the level it is registered at.
#[derive(Clone, Copy, Debug)]
pub struct GeluFusion {
    level: Level,
    allow_contrib_op_in_level_1: bool,
}

impl GeluFusion {
    /// The fusion registered at `level`.
    #[must_use]
    pub fn new(level: Level) -> GeluFusion {
        GeluFusion { level, allow_contrib_op_in_level_1: false }
    }

    /// The fusion registered at `level` that, at level 1, may also write the operator of the original's own domain.
    #[must_use]
    pub fn with_contrib_op_in_level_1(level: Level) -> GeluFusion {
        GeluFusion { level, allow_contrib_op_in_level_1: true }
    }
}

fn is_op(graph: &Editor, node: usize, op: &str) -> bool {
    graph.node(node).is_some_and(|n| {
        is_supported_optype_version_and_domain(n, op, &[7, 13, 14], DOMAIN)
            && is_supported_data_type(graph, node, &SUPPORTED_TYPES)
    })
}

/// The nodes of a match: the `Div` first, the node whose output the `Gelu` takes last.
fn match_at(graph: &Editor, weights: &[Weight<'_>], div: usize) -> Option<Vec<usize>> {
    // The original's `IsSupportedCpuGeluTargetDataType`: the Gelu kernels of the CPU, of both domains, take single
    // precision only (half precision is not an element type of the executor).
    if !is_op(graph, div, "Div")
        || !graph.check_output_edges(div, 1)
        || !is_supported_data_type(graph, div, &GELU_KERNEL_TYPES)
    {
        return None;
    }
    let divisor = input_at(graph, div, 1);
    if !is_initializer_with_expected_value(graph, weights, divisor, APPROXIMATED_SQRT_TWO)
        && !is_initializer_with_expected_value(graph, weights, divisor, std::f32::consts::SQRT_2)
    {
        return None;
    }
    let root = input_at(graph, div, 0);
    let erf = first_output_node(graph, div)?;
    let erf_node = graph.node(erf)?;
    if !is_supported_optype_version_and_domain(erf_node, "Erf", &[9, 13], DOMAIN)
        || !graph.check_output_edges(erf, 1)
        || !is_supported_data_type(graph, erf, &SUPPORTED_TYPES)
    {
        return None;
    }
    let add = first_output_node(graph, erf)?;
    if !is_op(graph, add, "Add") || !graph.check_output_edges(add, 1) {
        return None;
    }
    let add_node = graph.node(add)?;
    let erf_first = add_node.inputs.first().copied().flatten() == output0(graph, erf);
    let one = input_at(graph, add, usize::from(erf_first));
    if !is_initializer_with_expected_value(graph, weights, one, 1.0) {
        return None;
    }
    let mul = first_output_node(graph, add)?;
    // The count of the edges of the last Mul does not matter: the Gelu writes its outputs.
    if !is_op(graph, mul, "Mul") {
        return None;
    }
    if let Some(mul2) = first_parent_by_type(graph, mul, "Mul") {
        // Pattern 1.
        if !is_op(graph, mul2, "Mul") || !graph.check_output_edges(mul2, 1) {
            return None;
        }
        let root_index = index_of_node_input(graph.node(mul2)?, root)?;
        let half = input_at(graph, mul2, usize::from(root_index == 0));
        if !is_initializer_with_expected_value(graph, weights, half, 0.5) {
            return None;
        }
        return Some(vec![div, erf, add, mul2, mul]);
    }
    // Pattern 2.
    if !graph.check_output_edges(mul, 1) {
        return None;
    }
    index_of_node_input(graph.node(mul)?, root)?;
    let mul2 = first_output_node(graph, mul)?;
    let mul2_node = graph.node(mul2)?;
    if !is_supported_optype_version_and_domain(mul2_node, "Mul", &[7, 13, 14], DOMAIN) {
        return None;
    }
    let mul_first = mul2_node.inputs.first().copied().flatten() == output0(graph, mul);
    let half = input_at(graph, mul2, usize::from(mul_first));
    if !is_initializer_with_expected_value(graph, weights, half, 0.5) {
        return None;
    }
    Some(vec![div, erf, add, mul, mul2])
}

impl GraphTransformer for GeluFusion {
    fn name(&self) -> &str {
        match self.level {
            Level::L1 => "GeluFusionL1",
            Level::L2 => "GeluFusionL2",
        }
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let opset = standard_opset(graph);
        let standard_gelu = opset >= STANDARD_GELU_OPSET;
        let fuse_in_level_1 = standard_gelu || self.allow_contrib_op_in_level_1;
        // A fusion registered at level 1 that may fuse has already fused what level 2 would.
        if (self.level == Level::L1) != fuse_in_level_1 {
            return Ok(false);
        }
        let (domain, version) = if fuse_in_level_1 && standard_gelu {
            (DOMAIN, opset)
        } else {
            (teseladb_names::ONNX_DOMAIN_CONTRIB, CONTRIB_OPSET)
        };
        let mut modified = false;
        for index in graph.topological_order() {
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            let Some(nodes) = match_at(graph, weights, index) else { continue };
            let name = graph.generate_node_name("Gelu");
            let gelu = new_node(name, domain, version, "Gelu", vec![input_at(graph, index, 0)]);
            let gelu = graph.add_node(gelu);
            graph.finalize_fusion(&nodes, gelu);
            modified = true;
        }
        Ok(modified)
    }
}
