// Origin: 576ff37144ef1b9d6fb0f6e1642fde5221bc765a0b6d568d545e12ba86aad325
// Origin: 62219a9ef3109609eda2954ce82b13edb82c3caaa4528ddf91a7a16823dcd2d5
// Origin: 8728906b5b1bfdab6d25ebd61100d7f426e925d76e80885d3d44984d024d56ba
// Origin: 289bf4cc0689f7b439e852dec0411c538aa3b0c71fe766668f5169d4130dda95
//! The fusions of an integer matrix product, from the original's `MatMulIntegerToFloatFusion` and
//! `DynamicQuantizeMatMulFusion`.
//!
//! `MatMulInteger -> Cast -> Mul` by the product of the two scales, and the Add of a constant bias after it, become one
//! `MatMulIntegerToFloat` of the contrib domain. A `MatMulIntegerToFloat` whose first input, scale and zero point come
//! from a `DynamicQuantizeLinear` becomes, with it, one `DynamicQuantizeMatMul`. The original also skips the first
//! fusion for large tensors on another execution provider; the executor has the CPU alone.

use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_supported_optype_version_and_domain};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::Dim;

/// Fuses an integer matrix product, its cast, its scale and its bias into a `MatMulIntegerToFloat`.
pub struct MatMulIntegerToFloatFusion;

/// Fuses a `DynamicQuantizeLinear` and the `MatMulIntegerToFloat` after it into a `DynamicQuantizeMatMul`.
pub struct DynamicQuantizeMatMulFusion;

const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// The first node of operator `op` among those that write the inputs of a node, as the original's
/// `FirstParentByType`.
fn first_parent_by_type(graph: &Editor, node: usize, op: &str) -> Option<usize> {
    graph
        .input_edges(node)
        .iter()
        .map(|e| e.src)
        .find(|&src| graph.node(src).is_some_and(|n| n.op_type == op))
}

/// The first node of operator `op` among those that read a node, as the original's `FirstChildByType`.
fn first_child_by_type(graph: &Editor, node: usize, op: &str) -> Option<usize> {
    graph
        .output_edges(node)
        .iter()
        .map(|e| e.dst)
        .find(|&dst| graph.node(dst).is_some_and(|n| n.op_type == op))
}

/// Whether a bias has one dimension, or more with all but the last of 1, and a last dimension over 1, as the
/// original's `CheckBiasShape`.
fn check_bias_shape(graph: &Editor, value: Option<u32>) -> bool {
    let Some(shape) = value.and_then(|v| graph.value(v)).and_then(|v| v.ty.as_ref()?.shape.clone())
    else {
        return false;
    };
    let dims = shape.dims();
    let Some((last, rest)) = dims.split_last() else { return false };
    rest.iter().all(|d| *d == Dim::Value(1)) && matches!(last, Dim::Value(n) if *n > 1)
}

/// The constant bias of the Add that alone reads node `mul`, and its input there.
fn bias_add(graph: &Editor, mul: usize) -> Option<(usize, usize)> {
    if !graph.check_output_edges(mul, 1) {
        return None;
    }
    let add = first_child_by_type(graph, mul, "Add")?;
    let node = graph.node(add)?;
    (0..2).find_map(|idx| {
        let candidate = node.inputs.get(idx).copied().flatten();
        let name = candidate.map(|v| graph.value_name(v)).unwrap_or_default();
        (graph.constant_initializer(name, true).is_some() && check_bias_shape(graph, candidate))
            .then_some((add, idx))
    })
}

/// A new node of the contrib domain.
fn contrib_node(
    name: String,
    op: &str,
    inputs: Vec<Option<u32>>,
    outputs: Vec<Option<u32>>,
) -> Node {
    Node {
        name,
        domain: CONTRIB.to_string(),
        op_type: op.to_string(),
        overload: String::new(),
        version: 1,
        inputs,
        outputs,
        attributes: Vec::new(),
    }
}

/// The fusion at node `mul`; whether it made one.
fn fuse_matmul_integer_to_float(graph: &mut Editor, mul: usize) -> bool {
    let Some(mul_node) = graph.node(mul) else { return false };
    // The original also skips a Mul of half precision; the executor's graphs hold none, the importer turns them into
    // single precision.
    if !is_supported_optype_version_and_domain(mul_node, "Mul", &[7, 13, 14], "") {
        return false;
    }
    let Some(cast) = first_parent_by_type(graph, mul, "Cast") else { return false };
    let Some(matmul) = first_parent_by_type(graph, cast, "MatMulInteger") else { return false };
    let Some(mul_right) = first_parent_by_type(graph, mul, "Mul") else { return false };
    if !graph.check_output_edges(cast, 1)
        || !graph.check_output_edges(matmul, 1)
        || !graph.check_output_edges(mul_right, 1)
    {
        return false;
    }
    let add = bias_add(graph, mul);
    let (Some(mm), Some(right)) = (graph.node(matmul), graph.node(mul_right)) else { return false };
    let input = |n: &Node, i: usize| n.inputs.get(i).copied().flatten();
    let mut inputs = vec![input(mm, 0), input(mm, 1), input(right, 0), input(right, 1), None, None];
    if mm.inputs.len() >= 3 {
        inputs[4] = input(mm, 2);
        if mm.inputs.len() >= 4 {
            inputs[5] = input(mm, 3);
        }
    }
    let outputs = match add {
        Some((add, idx)) => {
            let Some(add_node) = graph.node(add) else { return false };
            inputs.push(input(add_node, idx));
            add_node.outputs.clone()
        }
        None => graph.node(mul).map(|n| n.outputs.clone()).unwrap_or_default(),
    };
    let name = mm.name.clone();
    let mut remove = vec![matmul, cast, mul_right, mul];
    remove.extend(add.map(|(a, _)| a));
    for node in remove {
        graph.remove_node(node);
    }
    graph.add_node(contrib_node(name, "MatMulIntegerToFloat", inputs, outputs));
    true
}

/// The fusion at node `node`; whether it made one.
fn fuse_dynamic_quantize_matmul(graph: &mut Editor, node: usize) -> bool {
    let Some(mtf) = graph.node(node) else { return false };
    if !is_supported_optype_version_and_domain(mtf, "MatMulIntegerToFloat", &[1], CONTRIB)
        || mtf.inputs.len() < 5
    {
        return false;
    }
    let Some(dql) = graph.input_node(node, 0) else { return false };
    let Some(dql_node) = graph.node(dql) else { return false };
    if !is_supported_optype_version_and_domain(dql_node, "DynamicQuantizeLinear", &[11], "")
        || !graph.check_output_edges(dql, dql_node.outputs.len())
    {
        return false;
    }
    let output = |i: usize| dql_node.outputs.get(i).copied().flatten();
    let input = |i: usize| mtf.inputs.get(i).copied().flatten();
    if output(1) != input(2) || output(2) != input(4) {
        return false;
    }
    let mut inputs =
        vec![dql_node.inputs.first().copied().flatten(), input(1), input(3), None, None];
    if mtf.inputs.len() >= 6 {
        inputs[3] = input(5);
        if mtf.inputs.len() >= 7 {
            inputs[4] = input(6);
        }
    }
    let (name, outputs) = (mtf.name.clone(), mtf.outputs.clone());
    graph.remove_node(dql);
    graph.remove_node(node);
    graph.add_node(contrib_node(name, "DynamicQuantizeMatMul", inputs, outputs));
    true
}

fn apply_each(
    transformer: &dyn GraphTransformer,
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    level: usize,
    fuse: fn(&mut Editor, usize) -> bool,
) -> Result<bool, OptimizeError> {
    let mut modified = false;
    for node in graph.topological_order() {
        if graph.node(node).is_none() {
            continue;
        }
        modified |= recurse(transformer, graph, weights, node, level)?;
        modified |= fuse(graph, node);
    }
    Ok(modified)
}

impl GraphTransformer for MatMulIntegerToFloatFusion {
    fn name(&self) -> &str {
        "MatMulIntegerToFloatFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        apply_each(self, graph, weights, level, fuse_matmul_integer_to_float)
    }
}

impl GraphTransformer for DynamicQuantizeMatMulFusion {
    fn name(&self) -> &str {
        "DynamicQuantizeMatMulFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        apply_each(self, graph, weights, level, fuse_dynamic_quantize_matmul)
    }
}
