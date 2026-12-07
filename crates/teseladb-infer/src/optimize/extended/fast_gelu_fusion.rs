// Origin: d18d095df4de67187994aebab4735420b3ea33ad1259fb67ddce81376ed67fd2
// Origin: 5a1036dc3701aade2ad890be46ebf07f878a346b2e7ec94c844a27e5cfe06358
//! The fusion of the approximation of Gelu by the hyperbolic tangent,
//! `0.5 * x * (1 + tanh(sqrt(2 / pi) * (x + 0.044715 * x^3)))`, into one `FastGelu` node (026 FR-126), from the
//! original's `FastGeluFusion`.
//!
//! The first formula writes the cube as `x * (0.044715 * x)` and the product with the root first; the second writes
//! it with `Pow(x, 3)`. Exporters of half precision put a `Cast` before the subgraph, read by the `Pow` and the `Add`,
//! and another one before the last `Mul`; the first `Cast` stays and the `FastGelu` reads its output:
//!
//! ```text
//! +--------------------------------------------> Mul ---> Cast ----+
//! |                                                                |
//! |                                                                v
//! X --> Cast --> Pow --> Mul --> Add --> Mul --> Tanh --> Add --> Mul
//!        |                        ^
//!        +------------------------+
//! ```

use super::utils::{
    first_child_by_type, first_output_node, first_parent_by_type, index_of_node_input, input_at,
    is_initializer_with_expected_value, is_supported_data_type, new_node, output_edges_count,
    output0,
};
use crate::model::Weight;
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
/// The element types `FastGelu` takes on the CPU.
const SUPPORTED_TYPES: [DataType; 1] = [DataType::F32];
/// The versions of the schemas of the binary operators of the pattern.
const BINARY_VERSIONS: [i64; 3] = [7, 13, 14];
/// The versions of the schema of `Cast`.
const CAST_VERSIONS: [i64; 7] = [9, 13, 19, 21, 23, 24, 25];
/// The coefficient of the cube. The original writes it as `0.044714998453855515` in the second formula, the same
/// single-precision float.
const CUBE_COEFFICIENT: f32 = 0.044_715;
/// The square root of `2 / pi` in single precision.
const SQRT_TWO_BY_PI: f32 = 0.797_884_6;

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct FastGeluFusion;

/// What a formula matched: the input of the Gelu without its bias and the node the `Tanh` reads.
struct Formula {
    input: Option<u32>,
    tanh_input_node: usize,
}

/// The original's `CheckNode`: the element types, a single edge out when asked, and no graph output.
fn check_node(graph: &Editor, node: usize, require_single_output: bool) -> bool {
    is_supported_data_type(graph, node, &SUPPORTED_TYPES)
        && (!require_single_output || output_edges_count(graph, node) == 1)
        && !graph.node_produces_graph_output(node)
}

fn is_op(graph: &Editor, node: usize, op: &str, versions: &[i64]) -> bool {
    graph
        .node(node)
        .is_some_and(|n| is_supported_optype_version_and_domain(n, op, versions, DOMAIN))
}

/// The index of the other input of a node of exactly two inputs than input `at`, as the original's `OtherInputIndex`.
fn other_index(graph: &Editor, node: usize, at: usize) -> Option<usize> {
    (graph.node(node)?.inputs.len() == 2 && at < 2).then(|| 1 - at)
}

/// The other input of a binary node than the one that reads the output of `from`.
fn other_input(graph: &Editor, node: usize, from: usize) -> Option<Option<u32>> {
    let at = index_of_node_input(graph.node(node)?, output0(graph, from))?;
    Some(input_at(graph, node, other_index(graph, node, at)?))
}

/// The input of a node of exactly two inputs that is a constant scalar of `value`.
fn constant_input(
    graph: &Editor,
    weights: &[Weight<'_>],
    node: usize,
    value: f32,
) -> Option<usize> {
    if graph.node(node)?.inputs.len() != 2 {
        return None;
    }
    (0..2).find(|&i| {
        is_initializer_with_expected_value(graph, weights, input_at(graph, node, i), value)
    })
}

/// The next node of a single-edge chain that is binary operator `op` and passes [`check_node`].
fn next_op(graph: &Editor, node: usize, op: &str) -> Option<usize> {
    let next = first_output_node(graph, node)?;
    (is_op(graph, next, op, &BINARY_VERSIONS) && check_node(graph, next, true)).then_some(next)
}

fn first_formula(
    graph: &Editor,
    weights: &[Weight<'_>],
    mul1: usize,
    nodes: &mut Vec<usize>,
) -> Option<Formula> {
    if !is_op(graph, mul1, "Mul", &BINARY_VERSIONS)
        || output_edges_count(graph, mul1) != 1
        || graph.node_produces_graph_output(mul1)
        || !is_supported_data_type(graph, mul1, &SUPPORTED_TYPES)
    {
        return None;
    }
    let at = constant_input(graph, weights, mul1, CUBE_COEFFICIENT)?;
    let input = input_at(graph, mul1, 1 - at);
    nodes.push(mul1);
    let mul2 = next_op(graph, mul1, "Mul")?;
    if other_input(graph, mul2, mul1)? != input {
        return None;
    }
    nodes.push(mul2);
    let add1 = next_op(graph, mul2, "Add")?;
    if !is_initializer_with_expected_value(graph, weights, other_input(graph, add1, mul2)?, 1.0) {
        return None;
    }
    nodes.push(add1);
    let mul3 = next_op(graph, add1, "Mul")?;
    nodes.push(mul3);
    let at = index_of_node_input(graph.node(mul3)?, output0(graph, add1))?;
    let mul4 = graph.input_node(mul3, other_index(graph, mul3, at)?)?;
    if !is_op(graph, mul4, "Mul", &BINARY_VERSIONS) || !check_node(graph, mul4, true) {
        return None;
    }
    let at = constant_input(graph, weights, mul4, SQRT_TWO_BY_PI)?;
    if input_at(graph, mul4, 1 - at) != input {
        return None;
    }
    nodes.push(mul4);
    Some(Formula { input, tanh_input_node: mul3 })
}

fn second_formula(
    graph: &Editor,
    weights: &[Weight<'_>],
    pow1: usize,
    nodes: &mut Vec<usize>,
) -> Option<Formula> {
    if !is_op(graph, pow1, "Pow", &[7, 12, 13, 15])
        || graph.node(pow1).is_none_or(|n| n.inputs.len() != 2)
        || output_edges_count(graph, pow1) != 1
        || graph.node_produces_graph_output(pow1)
        || !is_supported_data_type(graph, pow1, &SUPPORTED_TYPES)
        || !is_initializer_with_expected_value(graph, weights, input_at(graph, pow1, 1), 3.0)
    {
        return None;
    }
    let input = input_at(graph, pow1, 0);
    nodes.push(pow1);
    let mul1 = next_op(graph, pow1, "Mul")?;
    let coefficient = other_input(graph, mul1, pow1)?;
    if !is_initializer_with_expected_value(graph, weights, coefficient, CUBE_COEFFICIENT) {
        return None;
    }
    nodes.push(mul1);
    let add1 = next_op(graph, mul1, "Add")?;
    if other_input(graph, add1, mul1)? != input {
        return None;
    }
    nodes.push(add1);
    // A Cast before the Pow is read by the Add as well: the common subexpression elimination made one of two.
    if let Some(cast1) = first_parent_by_type(graph, pow1, "Cast")
        && (!is_op(graph, cast1, "Cast", &CAST_VERSIONS)
            || !check_node(graph, cast1, false)
            || output_edges_count(graph, cast1) != 2
            || first_child_by_type(graph, cast1, "Pow") != Some(pow1)
            || first_child_by_type(graph, cast1, "Add") != Some(add1))
    {
        return None;
    }
    let mul2 = next_op(graph, add1, "Mul")?;
    let root = other_input(graph, mul2, add1)?;
    if !is_initializer_with_expected_value(graph, weights, root, SQRT_TWO_BY_PI) {
        return None;
    }
    nodes.push(mul2);
    Some(Formula { input, tanh_input_node: mul2 })
}

/// The nodes of a match, the last one the node whose outputs the `FastGelu` takes, and its input.
fn match_at(
    graph: &Editor,
    weights: &[Weight<'_>],
    index: usize,
) -> Option<(Vec<usize>, Option<u32>)> {
    let mut nodes = Vec::new();
    let mut second = false;
    let formula = match first_formula(graph, weights, index, &mut nodes) {
        Some(f) => f,
        None => {
            nodes.clear();
            second = true;
            second_formula(graph, weights, index, &mut nodes)?
        }
    };
    let tanh = first_output_node(graph, formula.tanh_input_node)?;
    if !is_op(graph, tanh, "Tanh", &[6, 13]) || !check_node(graph, tanh, true) {
        return None;
    }
    let add2 = next_op(graph, tanh, "Add")?;
    if !is_initializer_with_expected_value(graph, weights, other_input(graph, add2, tanh)?, 1.0) {
        return None;
    }
    // The output of the Gelu: the count of its edges does not matter.
    let mul5 = first_output_node(graph, add2)?;
    if !is_op(graph, mul5, "Mul", &BINARY_VERSIONS) || !check_node(graph, mul5, false) {
        return None;
    }
    let at = index_of_node_input(graph.node(mul5)?, output0(graph, add2))?;
    let mut mul6 = graph.input_node(mul5, other_index(graph, mul5, at)?)?;
    let mut cast_input = None;
    if second && let Some(cast1) = first_parent_by_type(graph, index, "Cast") {
        cast_input = Some(input_at(graph, cast1, 0));
        let cast3 = first_parent_by_type(graph, mul5, "Cast")?;
        if !is_op(graph, cast3, "Cast", &CAST_VERSIONS) || !check_node(graph, cast3, true) {
            return None;
        }
        mul6 = first_parent_by_type(graph, cast3, "Mul")?;
        nodes.push(cast3);
    }
    if !is_op(graph, mul6, "Mul", &BINARY_VERSIONS) || !check_node(graph, mul6, false) {
        return None;
    }
    let at = constant_input(graph, weights, mul6, 0.5)?;
    let other = input_at(graph, mul6, 1 - at);
    if other != cast_input.unwrap_or(formula.input) {
        return None;
    }
    nodes.extend([tanh, add2, mul6, mul5]);
    // The `FastGelu` writes the output of the last `Mul`: no other value of the match may have a reader left.
    graph.reads_stay_inside(&nodes, &[output0(graph, mul5)]).then_some((nodes, formula.input))
}

impl GraphTransformer for FastGeluFusion {
    fn name(&self) -> &str {
        "FastGeluFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        for index in graph.topological_order() {
            if graph.node(index).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, index, level)?;
            let Some((nodes, input)) = match_at(graph, weights, index) else { continue };
            let name = graph.generate_node_name("GPT2Gelu");
            let contrib = teseladb_names::ONNX_DOMAIN_CONTRIB;
            let fused =
                graph.add_node(new_node(name, contrib, CONTRIB_OPSET, "FastGelu", vec![input]));
            graph.finalize_fusion(&nodes, fused);
            modified = true;
        }
        Ok(modified)
    }
}
