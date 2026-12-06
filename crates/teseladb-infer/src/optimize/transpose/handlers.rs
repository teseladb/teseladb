// Origin: 02f81d82bde51a3d01f7f6023e989cbe7c495db54e34acf6db2ea52fe9a3a2cb
//! The handlers of the original's transpose optimizer for the operators a transpose moves down through: those of one
//! or several inputs of the same layout, those that broadcast, those with an axis, Softmax and its kin, Shape, Pad,
//! Resize and the reductions. A handler returns false only when it changed nothing; it checks everything first.

use super::api::Api;
use super::core::{
    Ctx, HandlerArgs, HandlerInfo, first_input, normalize_input_ranks, transpose_first_input,
    transpose_inputs, transpose_outputs,
};
use super::util::{
    normalize_and_validate_axes, normalize_and_validate_axis, sorted_axes_for_transposed_input,
    squeeze_perm, to_i64, to_usize,
};
use crate::tensor::DataType;

pub use super::handlers_more::{help_handle_unsqueeze, transpose_quantize_dequantize_axis};

fn handle_simple_node_base(
    ctx: &mut Ctx<'_, '_, '_>,
    args: &HandlerArgs,
    broadcast_inputs: bool,
) -> bool {
    let rank = args.perm.len();
    if broadcast_inputs && !normalize_input_ranks(ctx, args.node, rank, &args.transposible_inputs) {
        return false;
    }
    transpose_inputs(ctx, args.node, &args.perm_inv, &args.transposible_inputs);
    transpose_outputs(ctx, args.node, &args.perm);
    true
}

/// Transposes every input and output.
pub fn handle_simple_node(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    handle_simple_node_base(ctx, args, false)
}

/// Every input.
#[must_use]
pub fn all_inputs(ctx: &Ctx<'_, '_, '_>, node: usize) -> Vec<usize> {
    (0..ctx.api.inputs(node).len()).collect()
}

/// The handler of an operator whose inputs all share the layout of its outputs.
pub const SIMPLE_NODE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: all_inputs,
    handler: handle_simple_node,
    transposes_outputs: true,
};
/// The handler of an operator of one input with the layout of its outputs.
pub const NODE_1_INP_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_simple_node,
    transposes_outputs: true,
};

/// Transposes every input, unsqueezed to the rank of the transpose, and every output.
pub fn handle_simple_node_broadcast(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    handle_simple_node_base(ctx, args, true)
}

/// The inputs that are not scalars.
#[must_use]
pub fn non_scalar_inputs(ctx: &Ctx<'_, '_, '_>, node: usize) -> Vec<usize> {
    let inputs = ctx.api.inputs(node);
    (0..inputs.len())
        .filter(|&i| inputs[i].and_then(|v| ctx.api.shape(v)).is_none_or(|s| !s.is_empty()))
        .collect()
}

/// The handler of an operator whose inputs broadcast.
pub const BROADCAST_NODE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: non_scalar_inputs,
    handler: handle_simple_node_broadcast,
    transposes_outputs: true,
};

/// Transposes every input and output and moves the `axis` attribute; without it, `default_axis`, or nothing.
pub fn handle_simple_node_with_axis(
    ctx: &mut Ctx<'_, '_, '_>,
    args: &HandlerArgs,
    default_axis: Option<i64>,
) -> bool {
    let rank = args.perm.len();
    let Some(mut axis) = ctx.api.attr_int(args.node, "axis").or(default_axis) else { return false };
    if !normalize_and_validate_axis(&mut axis, rank) {
        return false;
    }
    if !handle_simple_node_base(ctx, args, false) {
        return false;
    }
    ctx.api.set_attr_int(args.node, "axis", args.perm[to_usize(axis)]);
    true
}

fn handle_split(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    handle_simple_node_with_axis(ctx, args, Some(0))
}

/// The handler of Split.
pub const SPLIT_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_split,
    transposes_outputs: true,
};

/// The handler body of Concat.
pub fn handle_concat(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    handle_simple_node_with_axis(ctx, args, None)
}

/// The handler of Concat.
pub const CONCAT_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: all_inputs,
    handler: handle_concat,
    transposes_outputs: true,
};

/// Softmax, Hardmax and LogSoftmax: from opset 13 an operator with an axis; before, only when the transpose keeps
/// every axis on its side of `axis`, where the input is seen as two dimensions.
pub fn handle_soft_hard_max(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    if ctx.opset >= 13 {
        return handle_simple_node_with_axis(ctx, args, Some(-1));
    }
    let rank = args.perm.len();
    let mut axis = ctx.api.attr_int_or(args.node, "axis", 1);
    if !normalize_and_validate_axis(&mut axis, rank) {
        return false;
    }
    for (i, &p) in args.perm.iter().enumerate() {
        if (to_i64(i) < axis) != (p < axis) {
            return false;
        }
    }
    handle_simple_node(ctx, args)
}

/// The handler of Softmax, Hardmax and LogSoftmax.
pub const SOFT_HARD_MAX_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_soft_hard_max,
    transposes_outputs: true,
};

/// `Shape(Transpose(x, perm))` becomes `Gather(Shape(x), perm)`, with `perm[start:end]` from opset 15.
fn handle_shape(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    transpose_inputs(ctx, args.node, &args.perm_inv, &args.transposible_inputs);
    let rank = to_i64(args.perm.len());
    let api = &mut ctx.api;
    let new_perm: Vec<i64> = if ctx.opset >= 15 {
        let mut start = api.attr_int_or(args.node, "start", 0);
        let mut end = api.attr_int_or(args.node, "end", rank);
        if start < 0 {
            start += rank;
        }
        if end < 0 {
            end += rank;
        }
        let start = to_usize(start.clamp(0, rank));
        let end = to_usize(end.clamp(0, rank));
        api.clear_attr(args.node, "start");
        api.clear_attr(args.node, "end");
        if start < end { args.perm[start..end].to_vec() } else { Vec::new() }
    } else {
        args.perm.clone()
    };
    let perm_const = api.add_initializer_i64(&[to_i64(new_perm.len())], &new_perm);
    let gather = api.add_node("Gather", "Gather", &[None, Some(perm_const)], 1, "");
    api.set_attr_int(gather, "axis", 0);
    api.move_output(args.node, 0, gather, 0);
    let Some(new_output) = api.outputs(args.node)[0] else { return true };
    api.set_input(gather, 0, Some(new_output));
    let gather_out = api.first_output(gather);
    api.copy_value_info(gather_out, new_output);
    if to_i64(new_perm.len()) != rank {
        api.set_shape(new_output, Some(&[rank]));
    }
    true
}

/// The handler of Shape.
pub const SHAPE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_shape,
    transposes_outputs: false,
};

/// Input `i` of `node`, of rank 1, read in the order of `perm`: a new weight, or a Gather.
fn permute_input(api: &mut Api<'_, '_, '_>, node: usize, i: usize, perm: &[i64]) {
    let rank = to_i64(perm.len());
    let Some(input) = api.inputs(node).get(i).copied().flatten() else { return };
    if let Some(constant) = api.get_constant(Some(input))
        && constant.shape.len() == 1
        && (constant.shape[0] == rank || constant.shape[0] == 0)
    {
        super::core::permute_1d_constant(api, node, &constant, i, input, perm);
        return;
    }
    let indices = api.add_initializer_i64(&[rank], perm);
    let gather = api.add_node("Gather", "Gather", &[Some(input), Some(indices)], 1, "");
    let out = api.first_output(gather);
    api.copy_value_info(input, out);
    api.set_attr_int(gather, "axis", 0);
    api.set_input(node, i, Some(out));
}

/// Resize: its roi, scales and sizes follow the transpose.
pub fn handle_resize(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let inputs = ctx.api.inputs(args.node);
    let rank = to_i64(args.perm.len());
    if ctx.opset < 11 {
        permute_input(&mut ctx.api, args.node, 1, &args.perm_inv);
    } else {
        if inputs.get(1).copied().flatten().is_some() {
            let mut double = args.perm_inv.clone();
            double.extend(args.perm_inv.iter().map(|p| p + rank));
            permute_input(&mut ctx.api, args.node, 1, &double);
        }
        for (i, input) in inputs.iter().enumerate().skip(2) {
            if input.is_some() {
                permute_input(&mut ctx.api, args.node, i, &args.perm_inv);
            }
        }
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &args.perm);
    true
}

/// Pad: its pads, starts then ends, follow the transpose.
fn handle_pad(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let rank = args.perm.len();
    let mut pads_perm = args.perm_inv.clone();
    pads_perm.extend(args.perm_inv.iter().map(|p| p + to_i64(rank)));
    if ctx.opset < 11 {
        let Some(pads) = ctx.api.attr_ints(args.node, "pads").filter(|p| p.len() == rank * 2)
        else {
            return false;
        };
        let new_pads: Vec<i64> = pads_perm.iter().map(|&i| pads[to_usize(i)]).collect();
        ctx.api.set_attr_ints(args.node, "pads", &new_pads);
    } else {
        permute_input(&mut ctx.api, args.node, 1, &pads_perm);
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &args.perm);
    true
}

/// The handler of Pad.
pub const PAD_HANDLER: HandlerInfo =
    HandlerInfo { transposible_inputs: first_input, handler: handle_pad, transposes_outputs: true };

/// A reduction whose axes are an attribute.
fn handle_reduce_op_with_arg(ctx: &mut Ctx<'_, '_, '_>, args: &HandlerArgs) -> bool {
    let keepdims = ctx.api.attr_int_or(args.node, "keepdims", 1);
    let out_perm = match ctx.api.attr_ints(args.node, "axes") {
        None => {
            if keepdims == 0 {
                Vec::new()
            } else {
                args.perm.clone()
            }
        }
        Some(mut axes) => {
            if !normalize_and_validate_axes(&mut axes, args.perm.len()) {
                return false;
            }
            let new_axes = sorted_axes_for_transposed_input(&axes, &args.perm);
            ctx.api.set_attr_ints(args.node, "axes", &new_axes);
            if keepdims == 0 { squeeze_perm(&new_axes, &args.perm) } else { args.perm.clone() }
        }
    };
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &out_perm);
    true
}

/// The reductions: their axes, an attribute before opset 13 for ReduceSum and 18 for the others and an input from
/// then, follow the transpose.
pub fn handle_reduce_ops(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let is_sum = ctx.api.op_type(args.node) == "ReduceSum";
    if (is_sum && ctx.opset < 13) || (!is_sum && ctx.opset < 18) {
        return handle_reduce_op_with_arg(ctx, args);
    }
    let keepdims = ctx.api.attr_int_or(args.node, "keepdims", 1) != 0;
    let inputs = ctx.api.inputs(args.node);
    let axes_input = inputs.get(1).copied().flatten();
    let axes_const = axes_input.and_then(|v| ctx.api.get_constant(Some(v)));
    if axes_const.as_ref().is_some_and(|c| c.dtype != DataType::I64) {
        return false;
    }
    let empty_axes =
        axes_input.is_none() || axes_const.as_ref().is_some_and(|c| c.num_elements() == 0);
    if empty_axes {
        let noop = ctx.api.attr_int_or(args.node, "noop_with_empty_axes", 0) != 0;
        transpose_first_input(ctx, args.node, &args.perm_inv);
        if noop || keepdims {
            transpose_outputs(ctx, args.node, &args.perm);
        }
        return true;
    }
    let (Some(axes_const), Some(axes_input)) = (axes_const, axes_input) else { return false };
    let Some(mut axes) = axes_const.data_i64() else { return false };
    if !normalize_and_validate_axes(&mut axes, args.perm.len()) {
        return false;
    }
    let new_axes = sorted_axes_for_transposed_input(&axes, &args.perm);
    let new_axes_const = ctx.api.add_initializer_i64(&[to_i64(new_axes.len())], &new_axes);
    ctx.api.set_input(args.node, 1, Some(new_axes_const));
    if !ctx.api.has_value_consumers(axes_input) {
        ctx.api.remove_initializer(axes_input);
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    if keepdims {
        transpose_outputs(ctx, args.node, &args.perm);
    } else {
        let new_perm = squeeze_perm(&new_axes, &args.perm);
        transpose_outputs(ctx, args.node, &new_perm);
    }
    true
}

/// The handler of the reductions.
pub const REDUCE_OP_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_reduce_ops,
    transposes_outputs: true,
};
