// Origin: c50751eda87fa1024cd6f4769c7423d97086e0912f3d1aefed296cda0984de45
// Origin: 2d538af67df8bfd25f8d76b99418d22891af647c27dd5df2050c461631c717c6
//! Q and DQ nodes for the float weight and bias of a quantized Conv, ConvTranspose or Gemm, from the original's
//! `WeightBiasQuantization`.
//!
//! When the first input of the node comes from a DQ node of one scale and its output reaches a Q node, through Relu or
//! Clip nodes at most, a float weight gets a Q node to 8-bit integers and a DQ node back, with the scale and zero point
//! of its range, and a float bias gets a DQ node from 32-bit integers with the product of the scales of the input and
//! of the weight. The Q node cannot write 32-bit integers, so the bias is divided, rounded and cast by nodes of their
//! own, which a later folding of constants turns into a weight.

use crate::model::{AttrValue, Attribute, Node, ValueType, Weight};
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_scalar};
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME, SCALE_ID};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim};

/// Quantizes the float weight and bias of a Conv, ConvTranspose or Gemm whose input and output are quantized.
pub struct WeightBiasQuantization;

const TRANSFORMER_NAME: &str = "WeightBiasQuantization";

/// The original's `GetQuantizationParameter<int8_t>`: the scale and zero point that map the range of `data`, widened
/// to hold zero, onto the 8-bit signed integers.
fn quantization_parameter(data: &[f32]) -> (f32, i8) {
    let (mut min, mut max) =
        data.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    min = min.min(0.0);
    max = max.max(0.0);
    let (qmin, qmax) = (f32::from(i8::MIN), f32::from(i8::MAX));
    let scale = if max == min { 1.0 } else { (max - min) / (qmax - qmin) };
    let initial_zero_point = qmin - min / scale;
    // In the range of the type after the clamp: the cast takes it as it is.
    let zp = initial_zero_point.clamp(qmin, qmax).round_ties_even() as i8;
    (scale, zp)
}

/// Whether the only reader of the output of a node is a Q node, through Relu or Clip nodes with one reader each, as the
/// original's `IsNoBranchPathToQuantizeLinear`.
fn is_no_branch_path_to_quantize_linear(graph: &Editor, node: usize) -> bool {
    let mut current = node;
    loop {
        let Some(n) = graph.node(current) else { return false };
        let [Some(output)] = n.outputs[..] else { return false };
        let consumers = graph.consumers(output);
        let [consumer] = consumers[..] else { return false };
        let Some(c) = graph.node(consumer) else { return false };
        if c.op_type == Q_OP_NAME {
            return true;
        }
        if c.op_type != "Relu" && c.op_type != "Clip" {
            return false;
        }
        current = consumer;
    }
}

/// Whether a value is a weight of this graph or of a graph around it, as the original's `IsInitializer` that checks
/// the outer scope.
fn is_initializer(graph: &Editor, value: u32) -> bool {
    graph.initializer_tensor(value).is_some() || graph.constant_value(Some(value)).is_some()
}

/// The dimensions of a value whose rank is known, a symbolic dimension as 0.
fn known_dims(graph: &Editor, value: u32) -> Option<Vec<i64>> {
    let shape = graph.value(value)?.ty.as_ref()?.shape.as_ref()?;
    Some(
        shape
            .dims()
            .iter()
            .map(|d| match d {
                Dim::Value(v) => i64::try_from(*v).unwrap_or(i64::MAX),
                _ => 0,
            })
            .collect(),
    )
}

fn int_attribute(node: &Node, name: &str) -> Option<i64> {
    node.attribute(name).and_then(|a| a.as_int())
}

/// Whether a per-channel weight scale of the DQ node `dq` fits the node: one scale for each element of the bias,
/// no blocks, and the axis of the output channels (0 for Conv, 1 for ConvTranspose, 1 or 0 for Gemm by `transB`).
fn per_channel_fits(graph: &Editor, node: &Node, dq: &Node, scale: u32, bias_size: i64) -> bool {
    if known_dims(graph, scale).is_none_or(|d| d.len() != 1 || d[0] == 0 || d[0] != bias_size) {
        return false;
    }
    if int_attribute(dq, "block_size").is_some_and(|b| b != 0) {
        return false;
    }
    let mut axis = 1;
    if let Some(a) = int_attribute(dq, "axis") {
        let weight = node.inputs[1].and_then(|v| known_dims(graph, v));
        let rank =
            weight.or_else(|| dq.inputs[0].and_then(|v| known_dims(graph, v))).map(|d| d.len());
        axis = match rank {
            Some(r) if a < 0 => a + i64::try_from(r).unwrap_or(0),
            None if a < 0 => return false,
            _ => a,
        };
    }
    let expected_axis = match node.op_type.as_str() {
        "Gemm" => i64::from(int_attribute(node, "transB").unwrap_or(0) == 0),
        "ConvTranspose" => 1,
        _ => 0,
    };
    axis == expected_axis
}

/// A new node of the domain and version of `like`.
fn new_node(like: &Node, name: String, op_type: &str, inputs: &[u32], output: u32) -> Node {
    Node {
        name,
        domain: like.domain.clone(),
        op_type: op_type.to_string(),
        overload: String::new(),
        version: like.version,
        inputs: inputs.iter().map(|&v| Some(v)).collect(),
        outputs: vec![Some(output)],
        attributes: Vec::new(),
    }
}

/// A Q node to 8-bit integers and a DQ node back for the float weight `weight` of `node`; the scale.
fn quantize_weight(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    node: usize,
    tensor: u32,
) -> Option<u32> {
    let n = graph.node(node)?.clone();
    let weight = n.inputs[1]?;
    let data: Vec<f32> = weights
        .get(tensor as usize)?
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let (scale, zp) = quantization_parameter(&data);
    let scale_value = graph.add_initializer(
        weights,
        &format!("{}_weight_scale", n.name),
        DataType::F32,
        Vec::new(),
        scale.to_le_bytes().to_vec(),
    );
    let zp_value = graph.add_initializer(
        weights,
        &format!("{}_weight_zp", n.name),
        DataType::I8,
        Vec::new(),
        zp.to_le_bytes().to_vec(),
    );
    let weight_ty = graph.value(weight).and_then(|v| v.ty.clone());
    let q_ty =
        weight_ty.as_ref().map(|t| ValueType { dtype: DataType::I8, shape: t.shape.clone() });
    let q_value = graph.add_value(&format!("{}_weight_q", n.name), q_ty);
    let q_name = graph.generate_value_name(&format!("{}_weight_q", n.name));
    graph.add_node(new_node(&n, q_name, Q_OP_NAME, &[weight, scale_value, zp_value], q_value));
    let dq_value = graph.add_value(&format!("{}_weight_dq", n.name), weight_ty);
    let dq_name = graph.generate_value_name(&format!("{}_weight_dq", n.name));
    graph.add_node(new_node(&n, dq_name, DQ_OP_NAME, &[q_value, scale_value, zp_value], dq_value));
    graph.replace_node_input(node, 1, dq_value);
    Some(scale_value)
}

/// The bias of `node` divided by the product of the scales of its input and weight, rounded, cast to 32-bit integers
/// and read through a DQ node of that product.
fn quantize_bias(
    graph: &mut Editor,
    node: usize,
    input_scale: u32,
    weight_scale: u32,
    per_channel: bool,
) -> Option<()> {
    let n = graph.node(node)?.clone();
    let bias = n.inputs[2]?;
    let bias_ty = graph.value(bias).and_then(|v| v.ty.clone());
    let scale_ty = graph.value(weight_scale).and_then(|v| v.ty.clone());
    let name =
        |graph: &Editor, suffix: &str| graph.generate_node_name(&format!("{}{suffix}", n.name));

    let bias_scale = graph.add_value(&format!("{}_bias_scale", n.name), scale_ty);
    let mul = name(graph, "_scale");
    graph.add_node(new_node(&n, mul, "Mul", &[input_scale, weight_scale], bias_scale));
    let bias_div = graph.add_value(&format!("{}_bias_div", n.name), bias_ty.clone());
    let div = name(graph, "_bias_div");
    graph.add_node(new_node(&n, div, "Div", &[bias, bias_scale], bias_div));
    let bias_round = graph.add_value(&format!("{}_bias_div_round", n.name), bias_ty.clone());
    let round = name(graph, "_bias_div_round");
    graph.add_node(new_node(&n, round, "Round", &[bias_div], bias_round));
    let int32_ty =
        bias_ty.as_ref().map(|t| ValueType { dtype: DataType::I32, shape: t.shape.clone() });
    let bias_int32 = graph.add_value(&format!("{}_bias_int32", n.name), int32_ty);
    let cast_name = name(graph, "_bias_int32");
    let mut cast = new_node(&n, cast_name, "Cast", &[bias_round], bias_int32);
    let to = AttrValue::Int(i64::from(DataType::I32.format_code()));
    cast.attributes.push(Attribute { name: "to".to_string(), value: to });
    graph.add_node(cast);
    let bias_dq = graph.add_value(&format!("{}_bias_dq", n.name), bias_ty);
    let dq_name = name(graph, "_bias_dq");
    let mut dq = new_node(&n, dq_name, DQ_OP_NAME, &[bias_int32, bias_scale], bias_dq);
    if per_channel {
        dq.attributes.push(Attribute { name: "axis".to_string(), value: AttrValue::Int(0) });
    }
    graph.add_node(dq);
    graph.replace_node_input(node, 2, bias_dq);
    Some(())
}

/// Quantizes the weight and bias of one node; whether it changed the graph.
fn apply_to_node(graph: &mut Editor, weights: &mut Vec<Weight<'_>>, index: usize) -> bool {
    let Some(node) = graph.node(index).cloned() else { return false };
    if !matches!(node.op_type.as_str(), "Conv" | "ConvTranspose" | "Gemm") || node.inputs.len() < 2
    {
        return false;
    }
    let producer_of = |input: usize| {
        let v = node.inputs.get(input).copied().flatten()?;
        let (p, _) = graph.producer(v)?;
        Some((p, graph.node(p)?.clone()))
    };
    // The input must come from a DQ node of one scale.
    let Some((_, dq_0)) = producer_of(0).filter(|(_, p)| p.op_type == DQ_OP_NAME) else {
        return false;
    };
    let Some(input_scale) = dq_0.inputs.get(SCALE_ID).copied().flatten() else { return false };
    if !graph.value(input_scale).is_some_and(is_scalar)
        || !is_no_branch_path_to_quantize_linear(graph, index)
    {
        return false;
    }
    let dq_1 = producer_of(1).filter(|(_, p)| p.op_type == DQ_OP_NAME).map(|(_, p)| p);
    let mut weight_tensor = None;
    if dq_1.is_none() {
        let Some(weight) = node.inputs[1] else { return false };
        let tensor =
            graph.initializer_tensor(weight).or_else(|| graph.constant_value(Some(weight)));
        match tensor {
            Some(t) if weights.get(t as usize).is_some_and(|w| w.dtype == DataType::F32) => {
                weight_tensor = Some(t)
            }
            _ => return false,
        }
    }
    let bias = node.inputs.get(2).copied().flatten();
    let mut bias_size = -1;
    if let Some(bias) = bias {
        match known_dims(graph, bias) {
            Some(dims) if is_initializer(graph, bias) && dims.len() == 1 => bias_size = dims[0],
            _ => return false,
        }
    }
    if dq_1.is_some() && bias_size == -1 {
        return false;
    }
    let mut per_channel = false;
    if let Some(dq_1) = &dq_1 {
        let Some(scale) = dq_1.inputs.get(SCALE_ID).copied().flatten() else { return false };
        if !graph.value(scale).is_some_and(is_scalar) {
            per_channel = true;
            if !per_channel_fits(graph, &node, dq_1, scale, bias_size) {
                return false;
            }
        }
    }
    let weight_scale = match (&dq_1, weight_tensor) {
        (Some(dq_1), _) => dq_1.inputs.get(SCALE_ID).copied().flatten(),
        (None, Some(tensor)) => quantize_weight(graph, weights, index, tensor),
        (None, None) => None,
    };
    let Some(weight_scale) = weight_scale else { return false };
    if bias_size != -1 {
        quantize_bias(graph, index, input_scale, weight_scale, per_channel);
    }
    true
}

impl GraphTransformer for WeightBiasQuantization {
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
        for node in graph.topological_order() {
            if graph.node(node).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, node, level)?;
            modified |= apply_to_node(graph, weights, node);
        }
        Ok(modified)
    }
}
