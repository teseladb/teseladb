// Origin: aaf6448b2b1696e9ceca0e7f171fbd2edb02b359f087171547f8b1b48ae456ec
// Origin: 429b4cb15771a2198d5f387ed07ec876953e382502fd947526e389257d1a0fc5
//! The extended handlers of the original's transpose optimizer: the quantized operators of its own domain, and the
//! standard operators whose handling depends on the device that runs them.
//!
//! The original runs the optimizer before nodes are assigned to a device, where the device handlers do nothing, and
//! again on the nodes of its CPU, where they act. Here [`Ctx::cpu`] says which of the two runs it is. The handler of
//! Reshape for another device of the original keeps the default handling: that device is not this executor's.

use std::collections::BTreeSet;

use super::api::Api;
use super::core::{
    CostCheckResult, Ctx, HandlerArgs, HandlerInfo, first_input, transpose_first_input,
    transpose_outputs,
};
use super::handlers::{
    NODE_1_INP_HANDLER, REDUCE_OP_HANDLER, SOFT_HARD_MAX_HANDLER, handle_concat, handle_resize,
    handle_simple_node_broadcast, transpose_quantize_dequantize_axis,
};
use super::reshape::RESHAPE_HANDLER;
use super::util::{channel_last_to_first_perm, is_onnx_domain};
use crate::onnx::normalize_domain;
use crate::tensor::DataType;

/// Resize on the CPU, for the transposes between channel first and channel last of rank 4: the CPU kernel handles
/// both layouts.
fn ep_aware_handle_resize(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    if ctx.cpu && (args.perm == [0, 2, 3, 1] || args.perm == [0, 3, 1, 2]) {
        return handle_resize(ctx, args);
    }
    false
}

const EP_AWARE_RESIZE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: ep_aware_handle_resize,
    transposes_outputs: true,
};

/// The inputs of QLinearConcat a transpose moves through: its tensors, every third input from the third.
fn q_linear_concat_inputs(ctx: &Ctx<'_, '_, '_>, node: usize) -> Vec<usize> {
    (2..ctx.api.inputs(node).len()).step_by(3).collect()
}

const Q_LINEAR_CONCAT_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: q_linear_concat_inputs,
    handler: handle_concat,
    transposes_outputs: true,
};

/// The two tensors of a quantized binary operator: `[A, A_scale, A_zero_point, B, ...]`.
fn q_linear_binary_op_inputs(_: &Ctx<'_, '_, '_>, _: usize) -> Vec<usize> {
    vec![0, 3]
}

const Q_LINEAR_BINARY_OP_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: q_linear_binary_op_inputs,
    handler: handle_simple_node_broadcast,
    transposes_outputs: true,
};

/// A quantized pooling switches between its channel first and channel last forms for the matching transposes.
fn handle_q_linear_pool_op(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let channels_last = ctx.api.attr_int_or(args.node, "channels_last", 0);
    let rank = args.perm.len();
    if rank < 2 {
        return false;
    }
    let p = channel_last_to_first_perm(rank);
    if (channels_last == 0 && args.perm == p) || (channels_last != 0 && args.perm_inv == p) {
        ctx.api.set_attr_int(args.node, "channels_last", 1 - channels_last);
        transpose_first_input(ctx, args.node, &args.perm_inv);
        transpose_outputs(ctx, args.node, &args.perm);
        return true;
    }
    false
}

const Q_LINEAR_POOL_OP_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_q_linear_pool_op,
    transposes_outputs: true,
};

/// A node of another operator and domain in place of `node`, with its inputs, attributes and outputs.
fn swap_node_op_type_and_domain(
    api: &mut Api<'_, '_, '_>,
    node: usize,
    op: &str,
    domain: &str,
) -> usize {
    let outputs = api.outputs(node);
    let new = api.copy_node(node, op, domain);
    for (j, out) in outputs.iter().enumerate() {
        if out.is_some() {
            api.move_output(node, j, new, j);
        }
    }
    api.remove_node(node);
    new
}

/// MaxPool of 8-bit integers on the CPU, under a transpose from channel last to channel first, becomes the CPU's
/// channel last MaxPool.
fn handle_max_pool(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    if !ctx.cpu {
        return false;
    }
    let outputs = ctx.api.outputs(args.node);
    if outputs.len() == 2 && outputs[1].is_some() {
        return false;
    }
    let dtype = outputs[0].and_then(|v| ctx.api.dtype(v));
    if !matches!(dtype, Some(DataType::U8 | DataType::I8)) {
        return false;
    }
    if args.perm != channel_last_to_first_perm(args.perm.len()) {
        return false;
    }
    let new = swap_node_op_type_and_domain(
        &mut ctx.api,
        args.node,
        "NhwcMaxPool",
        teseladb_names::ONNX_DOMAIN_CONTRIB,
    );
    ctx.api.clear_attr(new, "storage_order");
    transpose_first_input(ctx, new, &args.perm_inv);
    transpose_outputs(ctx, new, &args.perm);
    true
}

const MAX_POOL_OP_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_max_pool,
    transposes_outputs: true,
};

fn handle_contrib_quantize_dequantize_linear(
    ctx: &mut Ctx<'_, '_, '_>,
    args: &mut HandlerArgs,
) -> bool {
    if !transpose_quantize_dequantize_axis(&mut ctx.api, &args.perm, args.node) {
        return false;
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &args.perm);
    true
}

const CONTRIB_QUANTIZE_DEQUANTIZE_LINEAR_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_contrib_quantize_dequantize_linear,
    transposes_outputs: true,
};

/// The extended handler of an operator, if it has one.
#[must_use]
pub fn extended_handler(domain: &str, op: &str) -> Option<HandlerInfo> {
    if is_onnx_domain(domain) {
        return match op {
            "MaxPool" => Some(MAX_POOL_OP_HANDLER),
            "Resize" => Some(EP_AWARE_RESIZE_HANDLER),
            "Reshape" => Some(RESHAPE_HANDLER),
            _ => None,
        };
    }
    if normalize_domain(domain) != normalize_domain(teseladb_names::ONNX_DOMAIN_CONTRIB) {
        return None;
    }
    match op {
        "QuantizeLinear" | "DequantizeLinear" => Some(CONTRIB_QUANTIZE_DEQUANTIZE_LINEAR_HANDLER),
        "QLinearAdd" | "QLinearMul" => Some(Q_LINEAR_BINARY_OP_HANDLER),
        "QLinearAveragePool" | "QLinearGlobalAveragePool" => Some(Q_LINEAR_POOL_OP_HANDLER),
        "QLinearConcat" => Some(Q_LINEAR_CONCAT_HANDLER),
        "QLinearLeakyRelu" | "QLinearSigmoid" => Some(NODE_1_INP_HANDLER),
        "QLinearReduceMean" => Some(REDUCE_OP_HANDLER),
        "QLinearSoftmax" => Some(SOFT_HARD_MAX_HANDLER),
        _ => None,
    }
}

/// The cost check of the run on the CPU's nodes: MaxPool and a linear Resize of a 4-dimensional tensor of 8-bit
/// integers are faster in channel last, so a transpose is always pushed through them.
#[must_use]
pub fn cpu_cost_check(
    api: &Api<'_, '_, '_>,
    node: usize,
    _: &[i64],
    _: &BTreeSet<u32>,
) -> CostCheckResult {
    if api.is_op(node, "MaxPool", "") {
        return CostCheckResult::PushTranspose;
    }
    if api.is_op(node, "Resize", "")
        && let Some(x) = api.inputs(node)[0]
        && api.shape(x).is_some_and(|s| s.len() == 4)
        && matches!(api.dtype(x), Some(DataType::U8 | DataType::I8))
        && api.attr_string(node, "mode").as_deref() == Some("linear")
    {
        return CostCheckResult::PushTranspose;
    }
    CostCheckResult::FallThrough
}
