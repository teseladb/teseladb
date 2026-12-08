// Origin: 02f81d82bde51a3d01f7f6023e989cbe7c495db54e34acf6db2ea52fe9a3a2cb
//! The nodes the original's transpose optimizer adds, and its handling of the quantization and dequantization nodes
//! it looks past: the mode and axis of a quantization, the DequantizeLinear of a constant whose input it can change in
//! place, and the QuantizeLinear and DequantizeLinear pair it adds after a node that moved below one.

use super::api::Api;
use super::util::{
    invert_perm, is_onnx_domain, is_scalar_or_1_element_1d, normalize_and_validate_axes,
    normalize_and_validate_axis, perm_attr_if_valid, read_from_attr_or_input, to_i64, to_usize,
    unsqueeze_axis,
};
use crate::tensor::DataType;

/// Replaces every input of `nodes` that reads `old` with `new`.
pub fn replace_value_references(api: &mut Api<'_, '_, '_>, nodes: &[usize], old: u32, new: u32) {
    for &n in nodes {
        let inputs = api.inputs(n);
        for (i, input) in inputs.iter().enumerate() {
            if *input == Some(old) {
                api.set_input(n, i, Some(new));
            }
        }
    }
}

/// A node of one input and one attribute of integers.
pub fn make_node_1_attr(
    api: &mut Api<'_, '_, '_>,
    op: &str,
    input: Option<u32>,
    attr: &str,
    value: &[i64],
) -> usize {
    let node = api.add_node(op, op, &[input], 1, "");
    api.set_attr_ints(node, attr, value);
    node
}

/// A Transpose node; the type of its output is not set.
pub fn make_transpose(api: &mut Api<'_, '_, '_>, input: Option<u32>, perm: &[i64]) -> usize {
    make_node_1_attr(api, "Transpose", input, "perm", perm)
}

/// A Squeeze or Unsqueeze node, with its axes as an attribute before opset 13 and as a weight from it.
pub fn make_squeeze_or_unsqueeze(
    api: &mut Api<'_, '_, '_>,
    opset: i64,
    op: &str,
    input: u32,
    axes: &[i64],
) -> usize {
    if opset < 13 {
        return make_node_1_attr(api, op, Some(input), "axes", axes);
    }
    let axes_value = api.add_initializer_i64(&[to_i64(axes.len())], axes);
    api.add_node(op, op, &[Some(input), Some(axes_value)], 1, "")
}

fn set_attr_if_not_default(
    api: &mut Api<'_, '_, '_>,
    node: usize,
    name: &str,
    value: Option<i64>,
    default: i64,
) {
    if let Some(v) = value
        && v != default
    {
        api.set_attr_int(node, name, v);
    }
}

/// The optional attributes of a new QuantizeLinear.
#[derive(Clone, Copy, Debug, Default)]
pub struct QuantizeAttrs {
    /// `axis`.
    pub axis: Option<i64>,
    /// `block_size`.
    pub block_size: Option<i64>,
    /// `output_dtype`.
    pub output_dtype: Option<i64>,
    /// `saturate`.
    pub saturate: Option<i64>,
}

/// A QuantizeLinear node of `domain`, with the attributes its opset has; the type of its output is not set.
pub fn make_quantize_op(
    api: &mut Api<'_, '_, '_>,
    domain: &str,
    inputs: &[Option<u32>],
    attrs: QuantizeAttrs,
) -> usize {
    let node = api.add_node("QuantizeLinear", "QuantizeLinear", inputs, 1, domain);
    set_attr_if_not_default(api, node, "axis", attrs.axis, 1);
    if let Some(opset) = api.opset(domain) {
        let onnx = is_onnx_domain(domain);
        if opset >= if onnx { 19 } else { 1 } {
            set_attr_if_not_default(api, node, "saturate", attrs.saturate, 1);
        }
        if opset >= if onnx { 21 } else { 1 } {
            set_attr_if_not_default(api, node, "block_size", attrs.block_size, 0);
            set_attr_if_not_default(api, node, "output_dtype", attrs.output_dtype, 0);
        }
    }
    node
}

/// A DequantizeLinear node of `domain`; the type of its output is not set.
pub fn make_dequantize_op(
    api: &mut Api<'_, '_, '_>,
    domain: &str,
    inputs: &[Option<u32>],
    axis: Option<i64>,
    block_size: Option<i64>,
) -> usize {
    let node = api.add_node("DequantizeLinear", "DequantizeLinear", inputs, 1, domain);
    set_attr_if_not_default(api, node, "axis", axis, 1);
    if let Some(opset) = api.opset(domain)
        && opset >= if is_onnx_domain(domain) { 21 } else { 1 }
    {
        set_attr_if_not_default(api, node, "block_size", block_size, 0);
    }
    node
}

/// The single node that reads output `index` of a node, when a node alone reads it.
#[must_use]
pub fn output_single_consumer(api: &Api<'_, '_, '_>, node: usize, index: usize) -> Option<usize> {
    let value = api.outputs(node).get(index).copied().flatten()?;
    let consumers = api.value_consumers(value);
    (consumers.comprehensive && consumers.nodes.len() == 1).then(|| consumers.nodes[0])
}

/// The DequantizeLinear node that writes a value, if one does.
#[must_use]
pub fn dq_producing(api: &Api<'_, '_, '_>, value: Option<u32>) -> Option<usize> {
    api.producer(value).filter(|&n| api.op_type(n) == "DequantizeLinear")
}

/// How a QuantizeLinear or DequantizeLinear quantizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantizationMode {
    /// One scale.
    PerTensor,
    /// One scale per element of an axis.
    PerAxis,
    /// One scale per block of an axis.
    Blocked,
}

/// The mode of a quantization node and its axis, in `[0, rank)` of its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuantizationInfo {
    /// The mode.
    pub mode: QuantizationMode,
    /// The axis.
    pub norm_axis: i64,
}

impl QuantizationMode {
    /// Whether the optimizer handles it.
    #[must_use]
    pub fn is_supported(self) -> bool {
        matches!(self, QuantizationMode::PerTensor | QuantizationMode::PerAxis)
    }
}

/// The quantization of a Q or DQ node, from the shape of its scale; `None` when it cannot be told or its axis is not
/// valid.
#[must_use]
pub fn quantization_info(api: &Api<'_, '_, '_>, node: usize) -> Option<QuantizationInfo> {
    let inputs = api.inputs(node);
    let scale_shape = api.shape(inputs.get(1).copied().flatten()?)?;
    if is_scalar_or_1_element_1d(&scale_shape) {
        return Some(QuantizationInfo { mode: QuantizationMode::PerTensor, norm_axis: 1 });
    }
    let mut axis = api.attr_int_or(node, "axis", 1);
    let rank = api.shape_rank(inputs[0]?)?;
    if !normalize_and_validate_axis(&mut axis, rank) {
        return None;
    }
    let block_size = api.attr_int_or(node, "block_size", 0);
    let mode = if block_size == 0 { QuantizationMode::PerAxis } else { QuantizationMode::Blocked };
    Some(QuantizationInfo { mode, norm_axis: axis })
}

/// Whether `axis` indexes `perm`, as the original's `IsAxisInRangeForPerm`.
#[must_use]
pub fn is_axis_in_range_for_perm(axis: i64, perm: &[i64]) -> bool {
    usize::try_from(axis).is_ok_and(|a| a < perm.len())
}

/// Whether input `value` can be transposed by `perm` through the DequantizeLinear that may write it: not one per axis
/// whose axis `perm` does not index, as the original's `CanTransposeInputWithQDQ`.
#[must_use]
pub fn can_transpose_input_with_qdq(
    api: &Api<'_, '_, '_>,
    value: Option<u32>,
    perm: &[i64],
) -> bool {
    let Some(producer) = api.producer(value) else { return true };
    if api.op_type(producer) != "DequantizeLinear" {
        return true;
    }
    quantization_info(api, producer).is_none_or(|info| {
        info.mode != QuantizationMode::PerAxis || is_axis_in_range_for_perm(info.norm_axis, perm)
    })
}

/// A DequantizeLinear whose constant input the optimizer can transpose or unsqueeze in place.
#[derive(Clone, Copy, Debug)]
pub struct DqToLookPast {
    /// The node.
    pub dq: usize,
    /// Its output, the value it was found by.
    out: u32,
    info: QuantizationInfo,
}

impl DqToLookPast {
    /// A DequantizeLinear node, the output it writes and its quantization.
    #[must_use]
    pub fn new(dq: usize, out: u32, info: QuantizationInfo) -> DqToLookPast {
        DqToLookPast { dq, out, info }
    }

    /// Input 0 of the node becomes missing.
    pub fn disconnect_input0(&self, api: &mut Api<'_, '_, '_>) {
        api.set_input(self.dq, 0, None);
    }

    /// Input 0 of the node reads `value`.
    pub fn reconnect_input0(&self, api: &mut Api<'_, '_, '_>, value: u32) {
        api.set_input(self.dq, 0, Some(value));
    }

    /// Input 0 of the node.
    #[must_use]
    pub fn input0(&self, api: &Api<'_, '_, '_>) -> Option<u32> {
        api.input(self.dq, 0)
    }

    /// The output of the node.
    #[must_use]
    pub fn output(&self) -> u32 {
        self.out
    }

    /// Whether [`Self::set_transposed_input`] can take `perm_inv`: its axis, if per axis, indexes it.
    #[must_use]
    pub fn can_set_transposed_input(&self, perm_inv: &[i64]) -> bool {
        self.info.mode != QuantizationMode::PerAxis
            || is_axis_in_range_for_perm(self.info.norm_axis, perm_inv)
    }

    /// The node reads `new_input`, the transposed input; its axis and output shape follow.
    pub fn set_transposed_input(
        &mut self,
        api: &mut Api<'_, '_, '_>,
        new_input: Option<u32>,
        perm_inv: &[i64],
    ) {
        if self.info.mode == QuantizationMode::PerAxis {
            self.info.norm_axis = perm_inv[to_usize(self.info.norm_axis)];
        }
        self.set_updated_input(api, new_input);
    }

    /// The node reads `new_input`, the unsqueezed input (missing when the Squeeze it replaces read nothing); its axis
    /// and output shape follow.
    pub fn set_unsqueezed_input(
        &mut self,
        api: &mut Api<'_, '_, '_>,
        new_input: Option<u32>,
        positive_axes: &[i64],
    ) {
        if self.info.mode == QuantizationMode::PerAxis {
            self.info.norm_axis = unsqueeze_axis(positive_axes, self.info.norm_axis);
        }
        self.set_updated_input(api, new_input);
    }

    fn set_updated_input(&self, api: &mut Api<'_, '_, '_>, new_input: Option<u32>) {
        api.set_input(self.dq, 0, new_input);
        api.set_attr_int(self.dq, "axis", self.info.norm_axis);
        let shape = new_input.and_then(|v| api.shape(v));
        api.set_shape(self.out, shape.as_deref());
    }
}

/// The DequantizeLinear that writes `value` when its input is a constant weight only it and nodes of this graph read,
/// it quantizes per tensor or per axis, and one node reads its output.
#[must_use]
pub fn dq_with_const_input_and_single_consumer(
    api: &Api<'_, '_, '_>,
    value: Option<u32>,
) -> Option<DqToLookPast> {
    let dq = dq_producing(api, value)?;
    let dq_input = api.input(dq, 0)?;
    api.get_constant(Some(dq_input))?;
    let info = quantization_info(api, dq).filter(|i| i.mode.is_supported())?;
    // A weight a subgraph reads, or that is a graph output, stays as it is.
    if !api.value_consumers(dq_input).comprehensive {
        return None;
    }
    output_single_consumer(api, dq, 0)?;
    Some(DqToLookPast { dq, out: value?, info })
}

/// Whether QuantizeLinear can write elements of a type.
#[must_use]
pub fn is_quantize_linear_output_type(dtype: DataType) -> bool {
    matches!(dtype, DataType::I8 | DataType::U8 | DataType::I16 | DataType::U16)
}

/// The axis of a per-axis quantization after the Transpose or Unsqueeze that reads the DequantizeLinear.
fn axis_after(api: &Api<'_, '_, '_>, dq: usize, next: usize, axis: i64) -> Option<i64> {
    if api.op_type(next) == "Transpose" {
        let perm = perm_attr_if_valid(api, next).filter(|p| is_axis_in_range_for_perm(axis, p))?;
        return Some(invert_perm(&perm)[to_usize(axis)]);
    }
    let mut axes = read_from_attr_or_input(api, next, "axes", 1, 13)?;
    let rank = api.shape_rank(api.outputs(dq)[0]?)?;
    let new_rank = rank + axes.len();
    if !normalize_and_validate_axes(&mut axes, new_rank) {
        return None;
    }
    Some(unsqueeze_axis(&axes, axis))
}

/// Adds a QuantizeLinear and DequantizeLinear pair after the Transpose or Unsqueeze that alone reads `dq`, with the
/// scale and zero point of `dq`: DQ -> next becomes DQ -> next -> Q -> DQ. Whether it was added.
pub fn make_qdq_node_unit(api: &mut Api<'_, '_, '_>, dq: usize) -> bool {
    let Some(next) = output_single_consumer(api, dq, 0) else { return false };
    let dq_domain = api.domain(dq).to_string();
    let dq_inputs = api.inputs(dq);
    let Some(dq_in) = dq_inputs.first().copied().flatten() else { return false };
    let scale = dq_inputs.get(1).copied().flatten();
    let zero_point = (dq_inputs.len() > 2).then(|| dq_inputs[2]);
    let Some(info) = quantization_info(api, dq).filter(|i| i.mode.is_supported()) else {
        return false;
    };
    let mut axis = info.norm_axis;
    if info.mode == QuantizationMode::PerAxis {
        let Some(a) = axis_after(api, dq, next, axis) else { return false };
        axis = a;
    }
    let Some(next_output) = api.outputs(next)[0] else { return false };
    let next_output_shape = api.shape(next_output);
    let mut inputs = vec![None, scale];
    if let Some(zp) = zero_point {
        inputs.push(zp);
    }
    let mut output_dtype = None;
    if zero_point.is_none()
        && let Some(dtype) = api.dtype(dq_in)
        && dtype != DataType::U8
    {
        let opset = api.opset(&dq_domain);
        if !is_onnx_domain(&dq_domain)
            || opset.is_none_or(|o| o < 21)
            || !is_quantize_linear_output_type(dtype)
        {
            return false;
        }
        output_dtype = Some(i64::from(dtype.format_code()));
    }
    let attrs = QuantizeAttrs {
        axis: Some(axis),
        block_size: api.attr_int(dq, "block_size"),
        output_dtype,
        saturate: api.attr_int(dq, "saturate"),
    };
    let new_q = make_quantize_op(api, &dq_domain, &inputs, attrs);
    // The nodes added have their one output.
    let q_out = api.first_output(new_q);
    api.copy_value_info(dq_in, q_out);
    api.set_shape(q_out, next_output_shape.as_deref());
    inputs[0] = Some(q_out);
    let block_size = api.attr_int(dq, "block_size");
    let new_dq = make_dequantize_op(api, &dq_domain, &inputs, Some(axis), block_size);
    let new_dq_out = api.first_output(new_dq);
    api.copy_value_info(next_output, new_dq_out);
    let new_next_output = api.move_output(next, 0, new_dq, 0);
    api.set_input(new_q, 0, Some(new_next_output));
    // The DequantizeLinear now writes the old output of `next`.
    api.copy_value_info(next_output, new_next_output);
    true
}

/// Whether the zero points of a DequantizeLinear and a QuantizeLinear are the same constant, or one is missing and the
/// other is all zeros.
fn zero_points_match(api: &Api<'_, '_, '_>, dq_zp: Option<u32>, q_zp: Option<u32>) -> bool {
    if dq_zp == q_zp {
        return true;
    }
    let dq_value = match dq_zp {
        Some(v) => match api.get_constant(Some(v)) {
            Some(t) => Some(t),
            None => return false,
        },
        None => None,
    };
    let q_value = match q_zp {
        Some(v) => match api.get_constant(Some(v)) {
            Some(t) => Some(t),
            None => return false,
        },
        None => None,
    };
    match (dq_value, q_value) {
        (Some(a), Some(b)) => a.data == b.data,
        (Some(t), None) | (None, Some(t)) => t.data.iter().all(|&b| b == 0),
        (None, None) => true,
    }
}

/// Whether a DequantizeLinear and the QuantizeLinear after it have the same domain, element type, scale and zero
/// point, so that the pair does nothing.
#[must_use]
pub fn check_qdq_node_pair_match(api: &Api<'_, '_, '_>, dq: usize, q: usize) -> bool {
    if api.domain(dq) == api.domain(q) {
        let t1 = api.input(dq, 0).and_then(|v| api.dtype(v));
        let t2 = api.outputs(q)[0].and_then(|v| api.dtype(v));
        if t1.is_none() || t1 != t2 {
            return false;
        }
        let dq_scale = api.inputs(dq).get(1).copied().flatten();
        let q_scale = api.inputs(q).get(1).copied().flatten();
        if dq_scale != q_scale {
            let (Some(a), Some(b)) = (api.get_constant(dq_scale), api.get_constant(q_scale)) else {
                return false;
            };
            if a.data != b.data {
                return false;
            }
        }
        let dq_zp = api.inputs(dq).get(2).copied().flatten();
        let q_zp = api.inputs(q).get(2).copied().flatten();
        return zero_points_match(api, dq_zp, q_zp);
    }
    false
}
