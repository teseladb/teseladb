// Origin: 342e55d91f62a64fcd4e4d721a0ac568af69c822a7557312d8bd69a4adc3a5f5
// Origin: 74a29cf70d2a2e7afd1ceb4a4c6f222452993f037077956576efb544998fcaf9
// Origin: 7d850ddaa686a670848662c50f2338a3e634a859b4b5c6efd6191bc60940d08e
// Origin: be3bc477995318cfd45619453444abb19638e746b6907318cacfe54ec1b34d7e
// Origin: 2cac2de86bcc9bcd327047580cf73bc8e0ecee1a52b832e279289bd7695b9b7a
// Origin: ed3514d7e2409b916efffe11a91c463e05f0aaa0f7ff472e4b44944788aa28d5
// Origin: 45b7d496416d2cfd4ee702e5c2fe47f18a2535e8dfd17cae07845fa8629595e3
// Origin: 1cdd3fb3c00ded7503747824a1dbd773ba08e3172f4b63da9c6fe9238c613cec
// Origin: 686ab6cb0e19b63be00b9fed78023f7c09f5f14120af54a126b5d3eedd7c2464
// Origin: 7b531614058e27f1678fbea573c2e71b6dafd8ac22ff236f2a1d1aaa489d10a5
//! The operators of dynamic quantization (026 FR-127), from the original's `registry` (its `IntegerOpsRegistry`)
//! and its `operators`.
//!
//! - MatMul becomes DynamicQuantizeLinear of A, MatMulInteger with B quantized, a Cast to float and a Mul by the
//!   product of the two scales; only with B a weight, by default.
//! - Conv becomes ConvInteger the same way, with its bias added after a Reshape.
//! - Attention becomes QAttention, LSTM becomes DynamicQuantizeLSTM with its weights per channel and transposed, and
//!   EmbedLayerNormalization becomes QEmbedLayerNormalization with its tables and norms in 8 bits.
//! - Gather of a weight reads the weight in 8 bits and gives an 8-bit value; Transpose passes an 8-bit value on.
//! - Any other node reads its quantized inputs back in floats.

use super::QuantizeError;
use super::onnx_model::{QInit, QNode, int_attribute};
use super::quant_utils::TENSOR_NAME_QUANT_SUFFIX;
use super::quantizer::{QuantizedValue, QuantizedValueType, Quantizer};
use crate::model::Attribute;
use crate::tensor::DataType;

/// The operators of the registry of dynamic quantization.
pub(crate) const INTEGER_OPS: [&str; 7] =
    ["Conv", "MatMul", "Attention", "LSTM", "Gather", "Transpose", "EmbedLayerNormalization"];
/// Domain of the original's contrib operators, where the quantized Attention, LSTM and EmbedLayerNormalization live.
pub(crate) const CONTRIB_DOMAIN: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

/// Quantizes a node with the operator of the registry when it takes it, and as the base operator otherwise.
pub(crate) fn quantize_node(q: &mut Quantizer<'_, '_>, node: QNode) -> Result<(), QuantizeError> {
    let input0 = node.inputs.first().cloned().unwrap_or_default();
    let base_should =
        |q: &Quantizer<'_, '_>| q.should_quantize_node(&node) && q.is_float_tensor(&input0);
    let should = match node.op_type.as_str() {
        "MatMul" => matmul_should_quantize(q, &node),
        "Conv" | "LSTM" | "Transpose" => base_should(q),
        "Attention" | "EmbedLayerNormalization" => q.should_quantize_node(&node),
        "Gather" => q.should_quantize_node(&node) && q.is_valid_quantize_weight(&input0),
        _ => false,
    };
    if !should {
        base_quantize(q, node);
        return Ok(());
    }
    match node.op_type.as_str() {
        "MatMul" => matmul(q, node),
        "Conv" => conv(q, node),
        "Attention" => attention(q, node),
        "LSTM" => lstm(q, node),
        "Gather" => gather(q, node),
        "Transpose" => {
            direct_8bit(q, node);
            Ok(())
        }
        _ => embed_layer_norm(q, node),
    }
}

/// The base operator: the node reads its quantized inputs back in floats.
fn base_quantize(q: &mut Quantizer<'_, '_>, node: QNode) {
    for input in &node.inputs {
        if let Some(dq) = q.dequantize_value(input) {
            q.new_nodes.push(dq);
        }
    }
    q.new_nodes.push(node);
}

/// A MatMul is taken when one of its inputs is a float and, with `matmul_const_b_only`, when its B is a weight.
fn matmul_should_quantize(q: &Quantizer<'_, '_>, node: &QNode) -> bool {
    if !q.should_quantize_node(node) {
        return false;
    }
    let input = |i: usize| node.inputs.get(i).map_or("", String::as_str);
    if !q.is_float_tensor(input(1)) && !q.is_float_tensor(input(0)) {
        return false;
    }
    !q.options.matmul_const_b_only || q.is_initializer(input(1))
}

/// The name of a quantized node: the original's with `_quant`, or none.
fn quant_name(node: &QNode) -> String {
    if node.name.is_empty() { String::new() } else { format!("{}_quant", node.name) }
}

fn mul(inputs: Vec<String>, output: String, name: &str) -> QNode {
    QNode::make("Mul", inputs, vec![output], name, Vec::new())
}

/// The Cast to float and the Mul by the product of the scales that follow an integer product writing `int_output`;
/// the last Mul writes `output`.
fn rescale(
    q: &mut Quantizer<'_, '_>,
    nodes: &mut Vec<QNode>,
    int_output: &str,
    output: &str,
    node_output: &str,
    qname: &str,
    scales: &[String],
) -> Result<(), QuantizeError> {
    let cast_out = format!("{int_output}_cast_output");
    let to = i64::from(q.get_tensor_type(node_output)?.format_code());
    nodes.push(QNode::make(
        "Cast",
        vec![int_output.to_string()],
        vec![cast_out.clone()],
        &format!("{int_output}_cast"),
        vec![int_attribute("to", to)],
    ));
    let scales_mul_op = if qname.is_empty() {
        format!("{}_{}_mul", scales[0], scales[1])
    } else {
        format!("{qname}_scales_mul")
    };
    let scales_mul_out = match q.new_nodes.iter().find(|n| n.name == scales_mul_op) {
        Some(existing) => existing.outputs[0].clone(),
        None => {
            let out = format!("{scales_mul_op}:0");
            nodes.push(mul(scales.to_vec(), out.clone(), &scales_mul_op));
            out
        }
    };
    let output_mul =
        if qname.is_empty() { String::new() } else { format!("{qname}_output_scale_mul") };
    nodes.push(mul(vec![cast_out, scales_mul_out], output.to_string(), &output_mul));
    Ok(())
}

/// MatMul to MatMulInteger (`MatMulInteger` of the original's `operators/matmul`).
fn matmul(q: &mut Quantizer<'_, '_>, node: QNode) -> Result<(), QuantizeError> {
    let mut quantized = q.quantize_activation(&node, &[0])?;
    quantized.extend(q.quantize_weight(&node, &[1], true, true)?);
    let output = node.outputs[0].clone();
    let int_output = format!("{output}_output_quantized");
    let qname = quant_name(&node);
    let mut nodes = std::mem::take(&mut quantized.nodes);
    let inputs = quantized.names.iter().chain(&quantized.zero_points).cloned().collect();
    nodes.push(QNode::make("MatMulInteger", inputs, vec![int_output.clone()], &qname, Vec::new()));
    rescale(q, &mut nodes, &int_output, &output, &output, &qname, &quantized.scales)?;
    q.new_nodes.extend(nodes);
    Ok(())
}

/// Conv to ConvInteger (`ConvInteger` of the original's `operators/conv`).
fn conv(q: &mut Quantizer<'_, '_>, node: QNode) -> Result<(), QuantizeError> {
    let mut quantized = q.quantize_activation(&node, &[0])?;
    let reduce_range = q.options.reduce_range;
    quantized.extend(q.quantize_weight(&node, &[1], reduce_range, false)?);
    let output = node.outputs[0].clone();
    let int_output = format!("{output}_output_quantized");
    let qname = quant_name(&node);
    let mut nodes = std::mem::take(&mut quantized.nodes);
    let inputs = quantized.names.iter().chain(&quantized.zero_points).cloned().collect();
    nodes.push(QNode::make(
        "ConvInteger",
        inputs,
        vec![int_output.clone()],
        &qname,
        node.attributes.clone(),
    ));
    let has_bias = node.inputs.len() == 3;
    let scaled = if has_bias { format!("{output}quant_scaled_output") } else { output.clone() };
    rescale(q, &mut nodes, &int_output, &scaled, &output, &qname, &quantized.scales)?;
    if has_bias {
        add_bias(q, &node, &mut nodes, &scaled)?;
    }
    q.new_nodes.extend(nodes);
    Ok(())
}

/// The bias of a ConvInteger: reshaped to broadcast over the channels and added to the scaled output.
fn add_bias(
    q: &mut Quantizer<'_, '_>,
    node: &QNode,
    nodes: &mut Vec<QNode>,
    scaled: &str,
) -> Result<(), QuantizeError> {
    let weight_name = &node.inputs[1];
    let rank = q
        .model
        .get_initializer(weight_name)
        .map(|w| w.dims.len())
        .ok_or_else(|| QuantizeError::NotAWeight { value: weight_name.clone() })?;
    let output = &node.outputs[0];
    let shape_name = format!("{output}_bias_reshape_shape");
    let reshape_output = format!("{output}_bias_reshape_output");
    let shape: Vec<i64> = (0..rank).map(|i| if i == 1 { -1 } else { 1 }).collect();
    q.model.add_initializer(super::onnx_model::QInit {
        name: shape_name.clone(),
        dtype: DataType::I64,
        dims: vec![rank],
        data: shape.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>().into(),
    });
    nodes.push(QNode::make(
        "Reshape",
        vec![node.inputs[2].clone(), shape_name],
        vec![reshape_output.clone()],
        "",
        Vec::new(),
    ));
    nodes.push(QNode::make(
        "Add",
        vec![scaled.to_string(), reshape_output],
        vec![output.clone()],
        &format!("{output}_bias_add"),
        Vec::new(),
    ));
    Ok(())
}

/// Gather of a weight reads the weight in 8 bits (`GatherQuant`).
fn gather(q: &mut Quantizer<'_, '_>, mut node: QNode) -> Result<(), QuantizeError> {
    let mut quantized = q.quantize_activation(&node, &[0])?;
    let output = format!("{}{TENSOR_NAME_QUANT_SUFFIX}", node.outputs[0]);
    q.quantized.insert(
        node.outputs[0].clone(),
        QuantizedValue {
            q_name: output.clone(),
            scale_name: quantized.scales[0].clone(),
            zp_name: quantized.zero_points[0].clone(),
            value_type: QuantizedValueType::Input,
            axis: None,
        },
    );
    node.outputs[0] = output;
    node.inputs[0] = quantized.names[0].clone();
    quantized.nodes.push(node);
    q.new_nodes.extend(quantized.nodes);
    Ok(())
}

/// Transpose passes an 8-bit value on with its scale and zero point (`Direct8BitOp`), and keeps a float one.
fn direct_8bit(q: &mut Quantizer<'_, '_>, mut node: QNode) {
    let Some(input) = q.quantized.get(&node.inputs[0]).cloned() else {
        q.new_nodes.push(node);
        return;
    };
    let float_output = node.outputs[0].clone();
    let output = QuantizedValue {
        q_name: format!("{float_output}{TENSOR_NAME_QUANT_SUFFIX}"),
        scale_name: input.scale_name,
        zp_name: input.zp_name,
        value_type: input.value_type,
        axis: None,
    };
    node.inputs[0] = input.q_name;
    node.outputs[0] = output.q_name.clone();
    q.quantized.insert(float_output, output);
    q.new_nodes.push(node);
}

/// The input `i` of a node, or an empty name past its inputs.
fn input_or_empty(node: &QNode, i: usize) -> String {
    node.inputs.get(i).cloned().unwrap_or_default()
}

/// A node of the contrib domain with the attributes of `node` but those of `skip`, sorted.
fn contrib(op_type: &str, inputs: Vec<String>, node: &QNode, skip: &str) -> QNode {
    let attributes: Vec<Attribute> =
        node.attributes.iter().filter(|a| a.name != skip).cloned().collect();
    let mut made =
        QNode::make(op_type, inputs, node.outputs.clone(), &quant_name(node), attributes);
    made.domain = CONTRIB_DOMAIN.to_string();
    made
}

/// Attention to QAttention (`AttentionQuant`); one with `qkv_hidden_sizes` stays in floats.
fn attention(q: &mut Quantizer<'_, '_>, node: QNode) -> Result<(), QuantizeError> {
    if node.attribute("qkv_hidden_sizes").is_some() {
        base_quantize(q, node);
        return Ok(());
    }
    let mut quantized = q.quantize_activation(&node, &[0])?;
    quantized.extend(q.quantize_weight(&node, &[1], true, true)?);
    let bias = node
        .inputs
        .get(2)
        .cloned()
        .ok_or_else(|| QuantizeError::MissingInput { node: node.name.clone(), index: 2 })?;
    let mut inputs = quantized.names.clone();
    inputs.push(bias);
    inputs.extend(quantized.scales.iter().cloned());
    inputs.push(input_or_empty(&node, 3));
    inputs.extend(quantized.zero_points.iter().cloned());
    inputs.push(input_or_empty(&node, 4));
    let mut nodes = std::mem::take(&mut quantized.nodes);
    nodes.push(contrib("QAttention", inputs, &node, ""));
    q.new_nodes.extend(nodes);
    Ok(())
}

/// The bytes of a `[dirs, rows, cols]` 8-bit tensor with its last two axes swapped.
fn transpose_last_two(data: &[u8], dirs: usize, rows: usize, cols: usize) -> Vec<u8> {
    let mut out = vec![0u8; data.len()];
    for d in 0..dirs {
        for r in 0..rows {
            for c in 0..cols {
                out[(d * cols + c) * rows + r] = data[(d * rows + r) * cols + c];
            }
        }
    }
    out
}

/// A quantized `[dirs, rows, cols]` weight as `[dirs, cols, rows]`.
fn transposed<'a>(
    t: Option<&QInit<'a>>,
    dirs: usize,
    rows: usize,
    cols: usize,
) -> Option<QInit<'a>> {
    t.map(|t| QInit {
        name: t.name.clone(),
        dtype: t.dtype,
        dims: vec![dirs, cols, rows],
        data: transpose_last_two(&t.data, dirs, rows, cols).into(),
    })
}

/// Gives the weights of a name, which the caller has just found or made, new dimensions.
fn set_dims(q: &mut Quantizer<'_, '_>, name: &str, dims: &[usize]) {
    for t in q.model.initializers.iter_mut().filter(|t| t.name == name) {
        t.dims = dims.to_vec();
    }
}

/// LSTM to DynamicQuantizeLSTM (`LSTMQuant`): W and R per channel in signed 8 bits, transposed to
/// `[directions, input, 4 * hidden]`.
fn lstm(q: &mut Quantizer<'_, '_>, node: QNode) -> Result<(), QuantizeError> {
    let (w_name, r_name) = (input_or_empty(&node, 1), input_or_empty(&node, 2));
    // W and R float weights of three dimensions, or the LSTM stays in floats.
    let float_weight =
        |n: &str| q.model.get_initializer(n).filter(|t| t.dtype == DataType::F32).cloned();
    let (Some(w), Some(r)) = (float_weight(&w_name), float_weight(&r_name)) else {
        base_quantize(q, node);
        return Ok(());
    };
    let (&[w_dirs, w_4h, w_in], &[r_dirs, r_4h, r_hidden]) = (w.dims.as_slice(), r.dims.as_slice())
    else {
        base_quantize(q, node);
        return Ok(());
    };
    let per_channel = q.options.per_channel;
    let (w, r) = if per_channel {
        let (w_2d, r_2d) = (vec![w_dirs * w_4h, w_in], vec![r_dirs * r_4h, r_hidden]);
        set_dims(q, &w_name, &w_2d);
        set_dims(q, &r_name, &r_2d);
        (QInit { dims: w_2d, ..w }, QInit { dims: r_2d, ..r })
    } else {
        (w, r)
    };
    let (wq, wzp, wscale) = q.quantize_weight_per_channel(&w_name, w, DataType::I8, 0, true)?;
    let (rq, rzp, rscale) = q.quantize_weight_per_channel(&r_name, r, DataType::I8, 0, true)?;
    let w_t = transposed(q.model.get_initializer(&wq), w_dirs, w_4h, w_in);
    let r_t = transposed(q.model.get_initializer(&rq), r_dirs, r_4h, r_hidden);
    q.model.remove_initializer(&wq);
    q.model.remove_initializer(&rq);
    for t in [w_t, r_t].into_iter().flatten() {
        q.model.add_initializer(t);
    }
    if per_channel {
        for (name, d) in [
            (&wzp, [w_dirs, w_4h]),
            (&wscale, [w_dirs, w_4h]),
            (&rzp, [r_dirs, r_4h]),
            (&rscale, [r_dirs, r_4h]),
        ] {
            set_dims(q, name, &d);
        }
    }
    let mut inputs = vec![input_or_empty(&node, 0), wq, rq];
    inputs.extend((3..8).map(|i| input_or_empty(&node, i)));
    inputs.extend([wscale, wzp, rscale, rzp]);
    let x = input_or_empty(&node, 0);
    q.new_nodes.push(contrib("DynamicQuantizeLSTM", inputs, &node, "layout"));
    if let Some(dq) = q.dequantize_value(&x) {
        q.new_nodes.push(dq);
    }
    Ok(())
}

/// EmbedLayerNormalization to QEmbedLayerNormalization (`EmbedLayerNormalizationQuant`); one with three outputs
/// stays in floats.
fn embed_layer_norm(q: &mut Quantizer<'_, '_>, node: QNode) -> Result<(), QuantizeError> {
    if node.outputs.len() > 2 {
        base_quantize(q, node);
        return Ok(());
    }
    let mut quantized = q.quantize_activation(&node, &[2, 3, 4, 5, 6])?;
    let mut inputs = vec![input_or_empty(&node, 0), input_or_empty(&node, 1)];
    inputs.extend(quantized.names.iter().cloned());
    inputs.push(input_or_empty(&node, 7));
    inputs.extend(quantized.scales.iter().cloned());
    inputs.extend(quantized.zero_points.iter().cloned());
    let mut nodes = std::mem::take(&mut quantized.nodes);
    nodes.push(contrib("QEmbedLayerNormalization", inputs, &node, ""));
    q.new_nodes.extend(nodes);
    Ok(())
}
