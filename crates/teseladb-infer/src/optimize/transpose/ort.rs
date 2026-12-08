// Origin: aaf6448b2b1696e9ceca0e7f171fbd2edb02b359f087171547f8b1b48ae456ec
// Origin: 429b4cb15771a2198d5f387ed07ec876953e382502fd947526e389257d1a0fc5
//! The extended handlers of the original's transpose optimizer: the quantized operators of its own domain.
//!
//! The original also has handlers that depend on the device: on its CPU a MaxPool of 8-bit integers becomes its
//! channel last `NhwcMaxPool`, and a linear Resize takes the transposes between channel first and channel last, both
//! with a cost check that always pushes a transpose through them; its `QLinearReduceMean` has the handler of the
//! reductions. This executor has no `NhwcMaxPool`, `Resize` or `QLinearReduceMean` (no schema, no kernel), so those
//! handlers are left out: the first turned a MaxPool the executor runs into a node it could not load, and a graph with
//! either of the others is refused before the optimizer sees it. The handler of Reshape for another device of the
//! original keeps the default handling: that device is not this executor's.

use super::core::{
    Ctx, HandlerArgs, HandlerInfo, first_input, transpose_first_input, transpose_outputs,
};
use super::handlers::{
    NODE_1_INP_HANDLER, SOFT_HARD_MAX_HANDLER, handle_concat, handle_simple_node_broadcast,
    transpose_quantize_dequantize_axis,
};
use super::reshape::RESHAPE_HANDLER;
use super::util::{channel_last_to_first_perm, is_onnx_domain};
use crate::onnx::normalize_domain;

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
        return (op == "Reshape").then_some(RESHAPE_HANDLER);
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
        "QLinearSoftmax" => Some(SOFT_HARD_MAX_HANDLER),
        _ => None,
    }
}
