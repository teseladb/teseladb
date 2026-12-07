// Origin: 435a4ad78a0ff1dd5ffb2d279560d02699c52bd1f19885352eeee01dd8d93522
// Origin: 5668a20762b21e68faef8bf5093962c1863eae1719b6e458dc072c686c56286c
// Origin: a4cb49c2910de97cafffc08413c2b1a6e4a5e6189d34979d04f99ce653df5cfe
// Origin: be1fa41e7074f86fe98afa6cbd77de8fcc149d4dbf3e831eda8357efa28cee4d
//! Q and DQ pairs of signed 8-bit integers turned into unsigned ones, from the original's `QDQS8ToU8Transformer` and
//! its `ConvertS8WeightToU8`.
//!
//! A Q node read only by a DQ node, both with the same constant `i8` scalar zero point, get a `u8` zero point 128
//! higher and a new value between them: the pair computes the same and the kernels after it run unsigned. With
//! `weights_to_u8`, which the original sets from its session option of precision on AVX2, a DQ node of a constant `i8`
//! weight with a value outside `[-64, 64]` reads a `u8` copy of it, each byte with its top bit flipped, and a zero point
//! raised by 128 the same way, or one of 128 when it had none. The plan does that conversion for the 8-bit products of
//! a model on the CPUs where their sums saturate (`plan::cpu_adjust`).

use crate::model::{Node, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::Editor;
use crate::optimize::node_unit::{INPUT_ID, ZERO_POINT_ID, match_dq_node, match_q_node};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::DataType;

/// Turns `i8` Q and DQ pairs into `u8` ones, and with `weights_to_u8` the `i8` weights of lone DQ nodes.
pub struct QdqS8ToU8Transformer {
    /// Whether a lone DQ node of a constant `i8` weight reads a `u8` copy of it.
    pub weights_to_u8: bool,
}

const TRANSFORMER_NAME: &str = "QDQS8ToU8Transformer";
/// What flipping the top bit of a byte adds to it, and the zero point of a weight that had none.
const SIGN_FLIP: u8 = 0x80;
/// The largest magnitude of a weight value that no sum of two products saturates on.
const SEVEN_BITS: i8 = 64;
/// The number of inputs of a Q or DQ node with a zero point.
const INPUTS_WITH_ZERO_POINT: usize = 3;
/// The number of inputs of a DQ node whose zero point is left out.
const INPUTS_WITHOUT_ZERO_POINT: usize = 2;

/// The constant `i8` weight a value is, by its index in the table.
fn constant_i8(graph: &Editor, weights: &[Weight<'_>], value: Option<u32>) -> Option<u32> {
    let tensor = graph.constant_value(value)?;
    (weights.get(tensor as usize)?.dtype == DataType::I8).then_some(tensor)
}

/// The Q node `q` and the DQ node `dq` with one `u8` zero point, as the original's `QDQ_S8_to_U8`; whether it changed
/// them.
fn qdq_s8_to_u8(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    (q, q_node): (usize, &Node),
    (dq, dq_node): (usize, &Node),
) -> bool {
    if q_node.inputs.len() != INPUTS_WITH_ZERO_POINT
        || !(INPUTS_WITHOUT_ZERO_POINT..=INPUTS_WITH_ZERO_POINT).contains(&dq_node.inputs.len())
    {
        return false;
    }
    let single = |t: u32| {
        weights.get(t as usize).filter(|w| w.data.len() == 1).map(|w| w.data[0] ^ SIGN_FLIP)
    };
    let Some(q_zp) = constant_i8(graph, weights, q_node.inputs[ZERO_POINT_ID]) else {
        return false;
    };
    let Some(q_value) = single(q_zp) else { return false };
    // A DQ without a zero point, left out or empty, reads 0: 128 once raised.
    let dq_value = match dq_node.inputs.get(ZERO_POINT_ID).copied().flatten() {
        Some(value) => {
            let Some(dq_zp) = constant_i8(graph, weights, Some(value)) else { return false };
            let Some(dq_value) = single(dq_zp) else { return false };
            dq_value
        }
        None => SIGN_FLIP,
    };
    if q_value != dq_value {
        return false;
    }
    let zp = graph.add_initializer(
        weights,
        "qdq_s8_to_u8_zp_conversion",
        DataType::U8,
        Vec::new(),
        vec![q_value],
    );
    let quantized_ty =
        q_node.outputs.first().copied().flatten().and_then(|v| graph.value(v)?.ty.clone());
    let ty = quantized_ty.map(|t| crate::model::ValueType { dtype: DataType::U8, shape: t.shape });
    let output = graph.add_value("qdq_s8_to_u8_quant", ty);
    if let Some(node) = graph.node_mut(q) {
        node.outputs[0] = Some(output);
        node.inputs[ZERO_POINT_ID] = Some(zp);
    }
    if let Some(node) = graph.node_mut(dq) {
        node.inputs[INPUT_ID] = Some(output);
        node.inputs.resize(INPUTS_WITH_ZERO_POINT, None);
        node.inputs[ZERO_POINT_ID] = Some(zp);
    }
    true
}

/// Input `weight` of a node reads a `u8` copy of its constant `i8` weight, and input `zero_point` the zero point
/// raised by 128, when a value of the weight is outside `[-64, 64]`, as the original's `ConvertS8WeightToU8`; whether
/// it changed the node.
pub(super) fn convert_s8_weight_to_u8(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    (node, n): (usize, &Node),
    weight: usize,
    zero_point: usize,
) -> bool {
    let Some(&weight_value) = n.inputs.get(weight) else { return false };
    let Some(tensor) = constant_i8(graph, weights, weight_value) else { return false };
    let zp_value = n.inputs.get(zero_point).copied().flatten();
    let zp_tensor = match zp_value {
        Some(v) => match constant_i8(graph, weights, Some(v)) {
            Some(t) => Some(t),
            None => return false,
        },
        None => None,
    };
    let source = &weights[tensor as usize];
    if !source.data.iter().any(|&b| (b as i8).unsigned_abs() > SEVEN_BITS.unsigned_abs()) {
        // The weight fits in seven bits: no sum saturates.
        return false;
    }
    let flipped: Vec<u8> = source.data.iter().map(|&b| b ^ SIGN_FLIP).collect();
    let (name, dims) = (format!("{}_s8_2_u8", source.name), source.dims.clone());
    let new_weight = graph.add_initializer(weights, &name, DataType::U8, dims, flipped);
    let new_zp = match zp_tensor {
        Some(t) => {
            let zp = &weights[t as usize];
            let (name, dims) = (format!("{}_s8_2_u8", zp.name), zp.dims.clone());
            let data = zp.data.iter().map(|&b| b ^ SIGN_FLIP).collect();
            graph.add_initializer(weights, &name, DataType::U8, dims, data)
        }
        None => graph.add_initializer(
            weights,
            "weight_zp_s8_2_u8",
            DataType::U8,
            Vec::new(),
            vec![SIGN_FLIP],
        ),
    };
    if let Some(n) = graph.node_mut(node) {
        n.inputs[weight] = Some(new_weight);
        if n.inputs.len() <= zero_point {
            n.inputs.resize(zero_point + 1, None);
        }
        n.inputs[zero_point] = Some(new_zp);
    }
    true
}

impl GraphTransformer for QdqS8ToU8Transformer {
    fn name(&self) -> &str {
        TRANSFORMER_NAME
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        // The transformer changes inputs and outputs and removes no node, so every node of the order is still there.
        for index in graph.topological_order() {
            modified |= recurse(self, graph, weights, index, level)?;
            let node = graph.found_node(index, TRANSFORMER_NAME)?;
            if match_q_node(node) && graph.check_output_edges(index, 1) {
                let pair = graph
                    .single_reader(index)
                    .filter(|(_, d)| match_dq_node(d))
                    .map(|(dq, dq_node)| (node.clone(), dq, dq_node.clone()));
                if let Some((q_node, dq, dq_node)) = pair {
                    modified |= qdq_s8_to_u8(graph, weights, (index, &q_node), (dq, &dq_node));
                }
                continue;
            }
            if self.weights_to_u8 && match_dq_node(node) {
                let dq = node.clone();
                modified |=
                    convert_s8_weight_to_u8(graph, weights, (index, &dq), INPUT_ID, ZERO_POINT_ID);
            }
        }
        Ok(modified)
    }
}
