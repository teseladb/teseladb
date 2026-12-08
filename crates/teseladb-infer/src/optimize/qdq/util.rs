//! What the optimizers of quantization share: the constant weights of a node's inputs, the scalars of their
//! elements, the range of a type of quantization and the new nodes of the standard domain.

use crate::model::{Attribute, Node, Weight};
use crate::optimize::extended::utils::constant_weight;
use crate::optimize::graph_edit::Editor;
use crate::tensor::DataType;

/// The constant weight that input `input` of node `node` reads, looking at the graphs around this one.
pub(super) fn constant_input<'w, 'a>(
    graph: &Editor,
    weights: &'w [Weight<'a>],
    node: &Node,
    input: usize,
) -> Option<&'w Weight<'a>> {
    constant_weight(graph, weights, node.inputs.get(input).copied().flatten())
}

/// The type a Q node without a zero point quantizes to: that of its `output_dtype`, or `u8` without one or with 0,
/// the default that shape inference writes on each Q node from opset 21.
pub(super) fn q_type_without_zero_point(node: &Node) -> Option<DataType> {
    match node.attribute("output_dtype").and_then(Attribute::as_int).unwrap_or(0) {
        0 => Some(DataType::U8),
        code => DataType::from_format_code(i32::try_from(code).ok()?).ok(),
    }
}

/// How many elements a weight has.
pub(super) fn element_count(weight: &Weight<'_>) -> usize {
    weight.dims.iter().product()
}

/// The first element of an `f32` weight.
pub(super) fn first_f32(weight: &Weight<'_>) -> Option<f32> {
    let bytes = weight.data.get(..4)?;
    Some(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// The lowest and the highest value of a type of quantization of 8 or 16 bits.
pub(super) fn quant_range(dtype: DataType) -> Option<(f32, f32)> {
    match dtype {
        DataType::I8 => Some((f32::from(i8::MIN), f32::from(i8::MAX))),
        DataType::U8 => Some((f32::from(u8::MIN), f32::from(u8::MAX))),
        DataType::I16 => Some((f32::from(i16::MIN), f32::from(i16::MAX))),
        DataType::U16 => Some((f32::from(u16::MIN), f32::from(u16::MAX))),
        _ => None,
    }
}

/// The bytes of an integer element of a type of quantization, or of an `f32`; the value is in the range of the type,
/// and an integer type takes it truncated, as the original's `narrow_cast`.
pub(super) fn element_bytes(dtype: DataType, value: f32) -> Vec<u8> {
    match dtype {
        DataType::I8 => (value as i8).to_le_bytes().to_vec(),
        DataType::U8 => (value as u8).to_le_bytes().to_vec(),
        DataType::I16 => (value as i16).to_le_bytes().to_vec(),
        DataType::U16 => (value as u16).to_le_bytes().to_vec(),
        DataType::I32 => (value as i32).to_le_bytes().to_vec(),
        _ => value.to_le_bytes().to_vec(),
    }
}

/// The opset version of a new node of the standard domain: that of a node of the standard domain of the graph, or the
/// lowest version the executor takes when the graph has none.
pub(super) fn standard_version(graph: &Editor) -> i64 {
    graph
        .node_indices()
        .into_iter()
        .filter_map(|i| graph.node(i))
        .find(|n| crate::onnx::normalize_domain(&n.domain).is_empty())
        .map_or(crate::onnx::MIN_STANDARD_OPSET, |n| n.version)
}

/// The type of the value an input or output reads or writes: the helper the encoder optimizers translated.
pub(super) use crate::optimize::extended::utils::value_dtype;

/// Whether a value has a shape of no dimension.
pub(super) fn is_rank_zero(graph: &Editor, value: Option<u32>) -> bool {
    value
        .and_then(|v| graph.value(v))
        .and_then(|v| v.ty.as_ref())
        .and_then(|t| t.shape.as_ref())
        .is_some_and(|s| s.dims().is_empty())
}
