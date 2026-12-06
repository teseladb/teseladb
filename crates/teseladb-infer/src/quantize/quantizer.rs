// Origin: d0fba38e56f9d0592cf6c4f72ee3a38a13d023a50b8852a5d05d49f6d19c1ca9
// Origin: 1809b37ddeec8ee69cc0a50cf366eeaed83c2c62211d9be01e0cc751d7926800
//! The dynamic quantizer (026 FR-127), from the original's `BaseQuantizer` and `ONNXQuantizer` in their dynamic
//! mode (`IntegerOps`, not static).
//!
//! The quantizer goes over the nodes in order and hands each to its operator ([`super::operators`]). A weight is
//! quantized once, to the weight type or to the activation type, per tensor or per channel, and its quantized value,
//! scale and zero point are recorded under its name; an activation is quantized once, at run time, by a
//! DynamicQuantizeLinear (opset 11 and later) or by the ReduceMin, ReduceMax and arithmetic nodes of opset 10, also
//! recorded. A node the quantizer does not take reads its inputs back in floats through a DequantizeLinear when one of
//! them was quantized; so do the graph outputs. Subgraphs are left as they are: the original quantizes them only with
//! its `EnableSubgraph` option, off by default.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::onnx_model::{QInit, QModel, QNode, int_attribute};
use super::operators::{INTEGER_OPS, quantize_node};
use super::quant_utils::{
    TENSOR_NAME_QUANT_SUFFIX, compute_scale_zp, f32_bytes, f32s, get_qmin_qmax, get_qrange,
    normalize_axis, quantize_data, quantize_nparray, to_bytes,
};
use super::{DynamicOptions, QuantizeError};
use crate::tensor::DataType;

/// Operators of quantize and dequantize pairs: the quantizer never takes them.
pub(crate) const QUANT_OP_NAME: &str = "QuantizeLinear";
pub(crate) const DEQUANT_OP_NAME: &str = "DequantizeLinear";
const DYNAMIC_QUANTIZE_LINEAR: &str = "DynamicQuantizeLinear";
/// Names of the weights of the opset-10 computation of an activation's scale and zero point.
const FIXED_QRANGE_UINT8: &str = "fixed_quantization_range_uint8";
const FIXED_ZERO: &str = "fixed_zero";
/// The first opset with DynamicQuantizeLinear.
const FIRST_FUSED_OPSET: i64 = 11;

/// Where a quantized value comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuantizedValueType {
    Input,
    Initializer,
}

/// A quantized value: the names of its 8-bit value, its scale and its zero point, and its axis when per channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuantizedValue {
    pub(crate) q_name: String,
    pub(crate) scale_name: String,
    pub(crate) zp_name: String,
    pub(crate) value_type: QuantizedValueType,
    pub(crate) axis: Option<i64>,
}

/// The quantized inputs of a node: their names, zero points and scales, and the nodes that quantize them.
#[derive(Clone, Debug, Default)]
pub(crate) struct QuantizedInputs {
    pub(crate) names: Vec<String>,
    pub(crate) zero_points: Vec<String>,
    pub(crate) scales: Vec<String>,
    pub(crate) nodes: Vec<QNode>,
}

impl QuantizedInputs {
    pub(crate) fn extend(&mut self, other: QuantizedInputs) {
        self.names.extend(other.names);
        self.zero_points.extend(other.zero_points);
        self.scales.extend(other.scales);
        self.nodes.extend(other.nodes);
    }

    fn push(&mut self, name: &str, zero_point: &str, scale: &str) {
        self.names.push(name.to_string());
        self.zero_points.push(zero_point.to_string());
        self.scales.push(scale.to_string());
    }
}

/// The quantizer of a graph.
pub(crate) struct Quantizer<'a, 'o> {
    pub(crate) model: QModel<'a>,
    /// The element type of each value whose type is known.
    types: BTreeMap<String, DataType>,
    /// The graph's inputs and outputs and the outputs of its nodes.
    tensor_names: BTreeSet<String>,
    /// The values the new nodes write, and the graph inputs that are not weights.
    pub(crate) generated: BTreeSet<String>,
    pub(crate) new_nodes: Vec<QNode>,
    /// Each quantized value by the name of its float value.
    pub(crate) quantized: BTreeMap<String, QuantizedValue>,
    pub(crate) options: &'o DynamicOptions,
    op_types: Vec<String>,
    pub(crate) weight_qtype: DataType,
    activation_qtype: DataType,
    fuse_dynamic_quant: bool,
}

impl<'a, 'o> Quantizer<'a, 'o> {
    /// The quantizer of `model`, with the element types of its values and the opset of its standard domain. A Gemm it
    /// can take becomes a MatMul first, as the original does in its dynamic mode.
    pub(crate) fn new(
        mut model: QModel<'a>,
        mut types: BTreeMap<String, DataType>,
        options: &'o DynamicOptions,
        opset: i64,
    ) -> Quantizer<'a, 'o> {
        for (value, like) in model.replace_gemm_with_matmul(opset) {
            if let Some(t) = types.get(&like).copied() {
                types.insert(value, t);
            }
        }
        let mut tensor_names: BTreeSet<String> =
            model.inputs.iter().chain(&model.outputs).cloned().collect();
        tensor_names.extend(model.nodes.iter().flat_map(|n| n.outputs.iter().cloned()));
        let generated = model.non_initializer_inputs();
        let op_types = if options.op_types_to_quantize.is_empty() {
            INTEGER_OPS.iter().map(|s| (*s).to_string()).collect()
        } else {
            options.op_types_to_quantize.clone()
        };
        Quantizer {
            model,
            types,
            tensor_names,
            generated,
            new_nodes: Vec::new(),
            quantized: BTreeMap::new(),
            options,
            op_types,
            weight_qtype: options.weight_type.data_type(),
            // Dynamic activations are always unsigned 8-bit.
            activation_qtype: DataType::U8,
            fuse_dynamic_quant: opset >= FIRST_FUSED_OPSET,
        }
    }

    /// Quantizes every node, gives the quantized graph outputs back in floats and drops the weights nothing reads.
    pub(crate) fn quantize_model(&mut self) -> Result<(), QuantizeError> {
        for node in self.model.nodes.clone() {
            let before = self.new_nodes.len();
            quantize_node(self, node)?;
            let written: Vec<String> =
                self.new_nodes[before..].iter().flat_map(|n| n.outputs.iter().cloned()).collect();
            self.generated.extend(written);
        }
        for output in self.model.outputs.clone() {
            if let Some(dq) = self.dequantize_value(&output) {
                self.new_nodes.push(dq);
            }
        }
        self.model.nodes = std::mem::take(&mut self.new_nodes);
        self.model.clean_initializers()
    }

    /// Whether weights of `qtype` are quantized symmetrically: as the option says, or for a signed type.
    pub(crate) fn is_weight_symmetric(&self, qtype: DataType) -> bool {
        self.options.weight_symmetric.unwrap_or(qtype == DataType::I8)
    }

    /// Whether `name` is a float weight.
    pub(crate) fn is_valid_quantize_weight(&self, name: &str) -> bool {
        self.model.get_initializer(name).is_some_and(|t| t.dtype == DataType::F32)
    }

    pub(crate) fn is_initializer(&self, name: &str) -> bool {
        self.model.get_initializer(name).is_some()
    }

    /// Whether the options let the quantizer take `node`.
    pub(crate) fn should_quantize_node(&self, node: &QNode) -> bool {
        let named = |list: &[String]| list.contains(&node.name);
        if !self.options.nodes_to_quantize.is_empty() && !named(&self.options.nodes_to_quantize) {
            return false;
        }
        if !self.op_types.contains(&node.op_type) {
            return false;
        }
        if node.op_type == DEQUANT_OP_NAME || node.op_type == QUANT_OP_NAME {
            return false;
        }
        !named(&self.options.nodes_to_exclude)
    }

    /// Whether `name` is a float value: a float weight, or a value whose known type is float.
    pub(crate) fn is_float_tensor(&self, name: &str) -> bool {
        if self.is_initializer(name) {
            return self.is_valid_quantize_weight(name);
        }
        self.types.get(name).is_some_and(|&t| t == DataType::F32)
    }

    /// The element type of `name`; with `mandatory`, the default type of the options or an error when it is not
    /// known.
    pub(crate) fn get_tensor_type(&self, name: &str) -> Result<DataType, QuantizeError> {
        if let Some(t) = self.model.get_initializer(name) {
            return Ok(t.dtype);
        }
        if let Some(&t) = self.types.get(name) {
            return Ok(t);
        }
        self.options
            .default_tensor_type
            .ok_or_else(|| QuantizeError::UnknownType { value: name.to_string() })
    }

    fn contains_tensor(&self, name: &str) -> bool {
        self.types.contains_key(name)
            || self.tensor_names.contains(name)
            || self.generated.contains(name)
    }

    /// The node of a name among the graph's nodes and the new ones.
    fn find_node_by_name(&self, name: &str) -> Option<&QNode> {
        self.model.nodes.iter().chain(&self.new_nodes).find(|n| n.name == name)
    }

    /// The nodes that compute an unsigned 8-bit activation's scale and zero point at run time in opset 10, and the
    /// names of the two. The signed case of the original is not reached: dynamic activations are unsigned.
    fn dynamic_input_params_uint8(
        &mut self,
        input: &str,
        nodes: &mut Vec<QNode>,
        initial: DataType,
    ) -> (String, String) {
        let scale = format!("{input}_scale");
        let zp = format!("{input}_zero_point");
        let reduce = |op: &str| {
            let name = format!("{input}_{op}");
            QNode::make(
                op,
                vec![input.to_string()],
                vec![format!("{name}:0")],
                &name,
                vec![int_attribute("keepdims", 0)],
            )
        };
        let reduce_min = reduce("ReduceMin");
        let reduce_max = reduce("ReduceMax");
        let (min_out, max_out) = (reduce_min.outputs[0].clone(), reduce_max.outputs[0].clone());
        nodes.push(reduce_min);
        nodes.push(reduce_max);
        let scalar = |name: &str, v: f32| QInit {
            name: name.to_string(),
            dtype: initial,
            dims: Vec::new(),
            data: Cow::Owned(f32_bytes(&[v])),
        };
        // A u8 range of 255 is exact in f32.
        self.model
            .add_initializer(scalar(FIXED_QRANGE_UINT8, get_qrange(self.activation_qtype) as f32));
        self.model.add_initializer(scalar(FIXED_ZERO, 0.0));
        let step = |op: &str, inputs: Vec<String>, name: String, output: String, attrs| {
            QNode::make(op, inputs, vec![output], &name, attrs)
        };
        let scale_sub = format!("{input}_scale_Sub");
        nodes.push(step(
            "Sub",
            vec![max_out, min_out.clone()],
            scale_sub.clone(),
            format!("{scale_sub}:0"),
            Vec::new(),
        ));
        nodes.push(step(
            "Div",
            vec![format!("{scale_sub}:0"), FIXED_QRANGE_UINT8.to_string()],
            format!("{input}_scale_Div"),
            scale.clone(),
            Vec::new(),
        ));
        let zp_sub = format!("{input}_zero_point_Sub");
        nodes.push(step(
            "Sub",
            vec![FIXED_ZERO.to_string(), min_out],
            zp_sub.clone(),
            format!("{zp_sub}:0"),
            Vec::new(),
        ));
        let zp_div = format!("{input}_zero_point_Div");
        nodes.push(step(
            "Div",
            vec![format!("{zp_sub}:0"), scale.clone()],
            zp_div.clone(),
            format!("{zp_div}:0"),
            Vec::new(),
        ));
        let zp_floor = format!("{input}_zero_point_Floor");
        nodes.push(step(
            "Floor",
            vec![format!("{zp_div}:0")],
            zp_floor.clone(),
            format!("{zp_floor}:0"),
            Vec::new(),
        ));
        let to = i64::from(self.activation_qtype.format_code());
        nodes.push(step(
            "Cast",
            vec![format!("{zp_floor}:0")],
            format!("{input}_zero_point_Cast"),
            zp.clone(),
            vec![int_attribute("to", to)],
        ));
        (scale, zp)
    }

    /// The nodes that compute the scale and zero point of input `index` of `node` at run time and the node that
    /// quantizes it, and the record of its quantized value.
    fn quantize_input_nodes(
        &mut self,
        node: &QNode,
        index: usize,
        initial: DataType,
    ) -> (Vec<QNode>, QNode) {
        let input = node.inputs[index].clone();
        let output = format!("{input}{TENSOR_NAME_QUANT_SUFFIX}");
        let ql_name = format!("{input}_QuantizeLinear");
        let mut nodes = Vec::new();
        let (scale, zp, ql) = if self.fuse_dynamic_quant {
            let (scale, zp) = (format!("{input}_scale"), format!("{input}_zero_point"));
            let ql = QNode::make(
                DYNAMIC_QUANTIZE_LINEAR,
                vec![input.clone()],
                vec![output.clone(), scale.clone(), zp.clone()],
                &ql_name,
                Vec::new(),
            );
            (scale, zp, ql)
        } else {
            let (scale, zp) = self.dynamic_input_params_uint8(&input, &mut nodes, initial);
            let ql = QNode::make(
                QUANT_OP_NAME,
                vec![input.clone(), scale.clone(), zp.clone()],
                vec![output.clone()],
                &ql_name,
                Vec::new(),
            );
            (scale, zp, ql)
        };
        self.quantized.insert(
            input,
            QuantizedValue {
                q_name: output,
                scale_name: scale,
                zp_name: zp,
                value_type: QuantizedValueType::Input,
                axis: None,
            },
        );
        (nodes, ql)
    }

    /// Quantizes inputs of `node` as activations: weights to the activation type, other values at run time.
    pub(crate) fn quantize_activation(
        &mut self,
        node: &QNode,
        indices: &[usize],
    ) -> Result<QuantizedInputs, QuantizeError> {
        self.quantize_inputs(node, indices, false, false, false, -1)
    }

    /// Quantizes inputs of `node` as weights: weights to the weight type, per channel on `axis` when the options and
    /// the operator say so.
    pub(crate) fn quantize_weight(
        &mut self,
        node: &QNode,
        indices: &[usize],
        reduce_range: bool,
        op_level_per_channel: bool,
    ) -> Result<QuantizedInputs, QuantizeError> {
        self.quantize_inputs(node, indices, true, reduce_range, op_level_per_channel, -1)
    }

    fn quantize_inputs(
        &mut self,
        node: &QNode,
        indices: &[usize],
        use_weight_qtype: bool,
        reduce_range: bool,
        op_level_per_channel: bool,
        axis: i64,
    ) -> Result<QuantizedInputs, QuantizeError> {
        let mut out = QuantizedInputs::default();
        for &index in indices {
            let input = node
                .inputs
                .get(index)
                .cloned()
                .ok_or_else(|| QuantizeError::MissingInput { node: node.name.clone(), index })?;
            if let Some(v) = self.quantized.get(&input) {
                let v = v.clone();
                out.push(&v.q_name, &v.zp_name, &v.scale_name);
                continue;
            }
            if input.is_empty() {
                out.push("", "", "");
                continue;
            }
            if self.is_initializer(&input) {
                let qtype =
                    if use_weight_qtype { self.weight_qtype } else { self.activation_qtype };
                let (q, zp, scale) = if self.options.per_channel && op_level_per_channel {
                    self.quantize_weight_per_channel(&input, qtype, axis, reduce_range)?
                } else {
                    self.quantize_initializer(&input, qtype, reduce_range)?
                };
                out.push(&q, &zp, &scale);
            } else if self.contains_tensor(&input) {
                let ql_name = format!("{input}_QuantizeLinear");
                let ql = match self.find_node_by_name(&ql_name).cloned() {
                    Some(n) => n,
                    None => {
                        // A value without a type is a float, as the original's fallback says.
                        let initial = self.types.get(&input).copied().unwrap_or(DataType::F32);
                        let (nodes, ql) = self.quantize_input_nodes(node, index, initial);
                        out.nodes.extend(nodes);
                        out.nodes.push(ql.clone());
                        ql
                    }
                };
                if ql.op_type == QUANT_OP_NAME {
                    out.names.extend(ql.outputs.iter().cloned());
                    out.scales.push(ql.inputs.get(1).cloned().unwrap_or_default());
                    out.zero_points.push(ql.inputs.get(2).cloned().unwrap_or_default());
                } else {
                    let o = |i: usize| ql.outputs.get(i).cloned().unwrap_or_default();
                    out.push(&o(0), &o(2), &o(1));
                }
            } else {
                return Err(QuantizeError::UnknownTensors { names: vec![input] });
            }
        }
        Ok(out)
    }

    /// Quantizes a weight per tensor; the names of its quantized value, zero point and scale.
    pub(crate) fn quantize_initializer(
        &mut self,
        name: &str,
        qtype: DataType,
        reduce_range: bool,
    ) -> Result<(String, String, String), QuantizeError> {
        if let Some(v) = self.quantized.get(name) {
            return Ok((v.q_name.clone(), v.zp_name.clone(), v.scale_name.clone()));
        }
        let weight = self
            .model
            .get_initializer(name)
            .cloned()
            .ok_or_else(|| QuantizeError::NotAWeight { value: name.to_string() })?;
        let (q_name, zp_name, scale_name) = quantized_names(name);
        let symmetric = if qtype == self.weight_qtype {
            self.is_weight_symmetric(qtype)
        } else {
            self.options.activation_symmetric
        };
        let data = f32s(&weight.data);
        let (zp, scale, q) =
            quantize_data(&data, qtype, symmetric, self.options.reduce_range && reduce_range);
        self.model.initializer_extend(vec![
            QInit {
                name: scale_name.clone(),
                dtype: weight.dtype,
                dims: Vec::new(),
                data: Cow::Owned(f32_bytes(&[scale])),
            },
            QInit {
                name: zp_name.clone(),
                dtype: qtype,
                dims: Vec::new(),
                data: Cow::Owned(to_bytes(&[zp])),
            },
        ]);
        self.model.initializer_extend(vec![QInit {
            name: q_name.clone(),
            dtype: qtype,
            dims: weight.dims.clone(),
            data: Cow::Owned(to_bytes(&q)),
        }]);
        self.quantized.insert(
            name.to_string(),
            QuantizedValue {
                q_name: q_name.clone(),
                scale_name: scale_name.clone(),
                zp_name: zp_name.clone(),
                value_type: QuantizedValueType::Initializer,
                axis: None,
            },
        );
        Ok((q_name, zp_name, scale_name))
    }

    /// Quantizes a weight per channel of `axis`; the names of its quantized value, zero point and scale.
    pub(crate) fn quantize_weight_per_channel(
        &mut self,
        name: &str,
        qtype: DataType,
        axis: i64,
        reduce_range: bool,
    ) -> Result<(String, String, String), QuantizeError> {
        if let Some(v) = self.quantized.get(name) {
            return Ok((v.q_name.clone(), v.zp_name.clone(), v.scale_name.clone()));
        }
        let weight = self
            .model
            .get_initializer(name)
            .cloned()
            .ok_or_else(|| QuantizeError::NotAWeight { value: name.to_string() })?;
        let channel_axis = normalize_axis(axis, weight.dims.len())
            .ok_or_else(|| QuantizeError::InvalidAxis { value: name.to_string(), axis })?;
        let channels = weight.dims[channel_axis];
        let inner: usize = weight.dims[channel_axis + 1..].iter().product();
        let symmetric = self.is_weight_symmetric(qtype);
        let reduce_range = self.options.reduce_range && reduce_range;
        let data = f32s(&weight.data);
        let channel_of = |i: usize| (i / inner.max(1)) % channels.max(1);
        let mut ranges = vec![(f32::INFINITY, f32::NEG_INFINITY, 0usize); channels];
        for (i, &v) in data.iter().enumerate() {
            let r = &mut ranges[channel_of(i)];
            r.0 = if r.0.is_nan() || v.is_nan() { f32::NAN } else { r.0.min(v) };
            r.1 = if r.1.is_nan() || v.is_nan() { f32::NAN } else { r.1.max(v) };
            r.2 += 1;
        }
        let (qmin, qmax) = get_qmin_qmax(qtype, reduce_range, symmetric);
        let params: Vec<(i32, f32)> = ranges
            .iter()
            .map(|&(lo, hi, count)| {
                if count == 0 { (0, 1.0) } else { compute_scale_zp(lo, hi, qmin, qmax, symmetric) }
            })
            .collect();
        let q: Vec<i32> = data
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let (zp, scale) = params[channel_of(i)];
                quantize_nparray(qtype, &[v], scale, zp)[0]
            })
            .collect();
        let (q_name, zp_name, scale_name) = quantized_names(name);
        let scales: Vec<f32> = params.iter().map(|p| p.1).collect();
        let zps: Vec<i32> = params.iter().map(|p| p.0).collect();
        self.model.initializer_extend(vec![
            QInit {
                name: scale_name.clone(),
                dtype: weight.dtype,
                dims: vec![channels],
                data: Cow::Owned(f32_bytes(&scales)),
            },
            QInit {
                name: zp_name.clone(),
                dtype: qtype,
                dims: vec![channels],
                data: Cow::Owned(to_bytes(&zps)),
            },
        ]);
        self.model.initializer_extend(vec![QInit {
            name: q_name.clone(),
            dtype: qtype,
            dims: weight.dims.clone(),
            data: Cow::Owned(to_bytes(&q)),
        }]);
        self.quantized.insert(
            name.to_string(),
            QuantizedValue {
                q_name: q_name.clone(),
                scale_name: scale_name.clone(),
                zp_name: zp_name.clone(),
                value_type: QuantizedValueType::Initializer,
                axis: Some(axis),
            },
        );
        Ok((q_name, zp_name, scale_name))
    }

    /// The DequantizeLinear that gives a quantized value back in floats under its name, unless the value was written
    /// by a new node or one is there already.
    pub(crate) fn dequantize_value(&self, name: &str) -> Option<QNode> {
        let v = self.quantized.get(name)?;
        if self.generated.contains(name) {
            return None;
        }
        let dq_name = format!("{name}_DequantizeLinear");
        if self.find_node_by_name(&dq_name).is_some() {
            return None;
        }
        let attributes = v.axis.map(|a| int_attribute("axis", a)).into_iter().collect();
        Some(QNode::make(
            DEQUANT_OP_NAME,
            vec![v.q_name.clone(), v.scale_name.clone(), v.zp_name.clone()],
            vec![name.to_string()],
            &dq_name,
            attributes,
        ))
    }
}

/// The names of a weight's quantized value, zero point and scale.
fn quantized_names(name: &str) -> (String, String, String) {
    (
        format!("{name}{TENSOR_NAME_QUANT_SUFFIX}"),
        format!("{name}_zero_point"),
        format!("{name}_scale"),
    )
}
