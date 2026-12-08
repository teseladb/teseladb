// Origin: 7cadc912fac94a1d22bc481d25d6f7a392091bc9633bb4b1a81a48b1d759c78f
// Origin: 5ad02aaad31669193ab13fe64a46cc804f762cbaea6b70fb1a18852d679934c5
//! The DQ node of the scalar branch of a Where, from the original's `WhereDummyDq`.
//!
//! A Where read by a single Q, one of whose branches comes from a DQ node and the other is a constant scalar, cannot
//! form a node unit: the unit needs both branches from DQ nodes. The scalar branch gets a DQ node of its own whose
//! quantized value, scale and zero point give the scalar back, of the type of the other DQ.

use super::util::{constant_input, first_f32, is_rank_zero, value_dtype};
use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME, SCALE_ID, ZERO_POINT_ID};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

/// Gives a Where read by a Q a DQ node on its branch of a scalar weight.
pub struct WhereDummyDq;

fn producer_op_is(graph: &Editor, value: Option<u32>, op: &str) -> bool {
    value
        .and_then(|v| graph.producer(v))
        .and_then(|(n, _)| graph.node(n))
        .is_some_and(|n| n.op_type == op)
}

fn is_constant_scalar(graph: &Editor, value: Option<u32>) -> bool {
    let name = value.map(|v| graph.value_name(v)).unwrap_or_default();
    graph.constant_initializer(name, true).is_some() && is_rank_zero(graph, value)
}

/// The Q node that alone reads the output of a Where.
fn single_q_reader(graph: &Editor, node: &Node) -> Option<usize> {
    let readers = graph.consumers(node.outputs.first().copied().flatten()?);
    match readers.as_slice() {
        [q] if graph.node(*q).is_some_and(|n| n.op_type == Q_OP_NAME) => Some(*q),
        _ => None,
    }
}

/// The DQ branch and the input of the scalar branch of a Where that takes a dummy DQ, as the original's
/// `SatisfyCondition`.
fn satisfy_condition(graph: &Editor, index: usize) -> Option<(usize, usize, usize)> {
    let node = graph.node(index)?;
    if node.op_type != "Where" || node.inputs.len() < 3 {
        return None;
    }
    let q = single_q_reader(graph, node)?;
    let (x, y) = (node.inputs[1], node.inputs[2]);
    let dq_of = |v: Option<u32>| graph.producer(v?).map(|(n, _)| n);
    if producer_op_is(graph, x, DQ_OP_NAME) && is_constant_scalar(graph, y) {
        return Some((dq_of(x)?, 2, q));
    }
    if is_constant_scalar(graph, x) && producer_op_is(graph, y, DQ_OP_NAME) {
        return Some((dq_of(y)?, 1, q));
    }
    None
}

/// The quantized value, scale and zero point of the dummy DQ of a scalar for a zero point of `dtype`.
fn dummy_values(dtype: DataType, x: f32) -> Option<(i32, f32, i32)> {
    let (zp, positive, negative) = match dtype {
        DataType::I8 => (0, 127, -128),
        DataType::U8 => (127, 255, 0),
        DataType::I16 => (0, 32767, -32768),
        DataType::U16 => (32767, 65535, 0),
        _ => return None,
    };
    let xq = if x > 0.0 {
        positive
    } else if x == 0.0 {
        zp
    } else {
        negative
    };
    // The differences of the quantized values are at most 65535: exact in f32.
    let scale = if x == 0.0 { 1.0 } else { x / (xq - zp) as f32 };
    Some((xq, scale, zp))
}

fn int_bytes(dtype: DataType, value: i32) -> Vec<u8> {
    match dtype {
        DataType::I8 => (value as i8).to_le_bytes().to_vec(),
        DataType::U8 => (value as u8).to_le_bytes().to_vec(),
        DataType::I16 => (value as i16).to_le_bytes().to_vec(),
        _ => (value as u16).to_le_bytes().to_vec(),
    }
}

/// Inserts the dummy DQ, as the original's `InsertDummyDQ`; whether it did.
fn insert_dummy_dq(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    index: usize,
    (dq, const_idx, q): (usize, usize, usize),
) -> bool {
    let (Some(node), Some(dq_node), Some(q_node)) =
        (graph.node(index), graph.node(dq), graph.node(q))
    else {
        return false;
    };
    let dt_input = value_dtype(graph, dq_node.inputs.first().copied().flatten());
    let dt_output = value_dtype(graph, q_node.outputs.first().copied().flatten());
    if dt_input != dt_output {
        return false;
    }
    let initializer = |i: usize| {
        let value = dq_node.inputs.get(i).copied().flatten()?;
        let tensor = graph.initializer_tensor(value)?;
        weights.get(tensor as usize)
    };
    let (Some(scale), Some(zp)) = (initializer(SCALE_ID), initializer(ZERO_POINT_ID)) else {
        return false;
    };
    let (zp_type, scale_type) = (zp.dtype, scale.dtype);
    // The scalar branch is a constant (the condition checked it) of the Where's type, which is the DQ's output type.
    let dummy = constant_input(graph, weights, node, const_idx)
        .filter(|c| c.dtype == DataType::F32 && scale_type == DataType::F32)
        .and_then(first_f32)
        .and_then(|x| dummy_values(zp_type, x));
    let Some((xq, dummy_scale, dummy_zp)) = dummy else { return false };
    let (name, domain, version) = (node.name.clone(), dq_node.domain.clone(), dq_node.version);
    let const_value = node.inputs[const_idx];
    let ty = const_value.and_then(|v| graph.value(v)).and_then(|v| v.ty.clone());

    let xq_value = graph.add_initializer(
        weights,
        &format!("{name}_dummy_xq"),
        zp_type,
        Vec::new(),
        int_bytes(zp_type, xq),
    );
    let scale_value = graph.add_initializer(
        weights,
        &format!("{name}_dummy_scale"),
        scale_type,
        Vec::new(),
        dummy_scale.to_le_bytes().to_vec(),
    );
    let zp_value = graph.add_initializer(
        weights,
        &format!("{name}_dummy_zp"),
        zp_type,
        Vec::new(),
        int_bytes(zp_type, dummy_zp),
    );
    let output = graph.add_value(&format!("{name}_dummy_dq"), ty);
    let node_name = graph.generate_value_name(&format!("{name}_dummy_dq"));
    graph.add_node(Node {
        name: node_name,
        domain,
        op_type: DQ_OP_NAME.to_string(),
        overload: String::new(),
        version,
        inputs: vec![Some(xq_value), Some(scale_value), Some(zp_value)],
        outputs: vec![Some(output)],
        attributes: Vec::new(),
    });
    graph.replace_node_input(index, const_idx, output);
    true
}

impl GraphTransformer for WhereDummyDq {
    fn name(&self) -> &str {
        "WhereDummyDq"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        // The insertion adds nodes and removes none: every node of the order is there.
        for node in graph.topological_order() {
            modified |= recurse(self, graph, weights, node, level)?;
            if let Some(found) = satisfy_condition(graph, node) {
                modified |= insert_dummy_dq(graph, weights, node, found);
            }
        }
        Ok(modified)
    }
}
