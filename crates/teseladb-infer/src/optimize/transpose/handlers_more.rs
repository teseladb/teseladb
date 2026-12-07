// Origin: 02f81d82bde51a3d01f7f6023e989cbe7c495db54e34acf6db2ea52fe9a3a2cb
//! The handlers of the original's transpose optimizer for Squeeze, Unsqueeze, the quantization operators, ArgMin and
//! ArgMax, Slice, Gather and Tile.

use super::api::Api;
use super::core::{
    Ctx, HandlerArgs, HandlerInfo, first_input, transpose_first_input, transpose_inputs,
    transpose_output, transpose_outputs,
};
use super::util::{
    axes_for_transposed_input, invert_perm, normalize_and_validate_axes,
    normalize_and_validate_axis, read_from_attr_or_input, sorted_axes_for_transposed_input,
    squeeze_perm, to_i64, to_usize, unsqueeze_perm,
};
use crate::tensor::DataType;

/// Squeeze: its axes follow the transpose; without axes the rank of its output is not known and it is left alone.
fn handle_squeeze(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let Some(mut axes) = read_from_attr_or_input(&ctx.api, args.node, "axes", 1, 13) else {
        return false;
    };
    if !normalize_and_validate_axes(&mut axes, args.perm.len()) {
        return false;
    }
    let new_axes = sorted_axes_for_transposed_input(&axes, &args.perm);
    if ctx.opset < 13 {
        ctx.api.set_attr_ints(args.node, "axes", &new_axes);
    } else {
        let axes_input = ctx.api.inputs(args.node).get(1).copied().flatten();
        let new_axes_const = ctx.api.add_initializer_i64(&[to_i64(new_axes.len())], &new_axes);
        ctx.api.set_input(args.node, 1, Some(new_axes_const));
        // From opset 13 the axes were read from this input: it is there.
        if let Some(a) = axes_input.filter(|&a| !ctx.api.has_value_consumers(a)) {
            ctx.api.remove_initializer(a);
        }
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    let new_perm = squeeze_perm(&new_axes, &args.perm);
    transpose_outputs(ctx, args.node, &new_perm);
    true
}

/// The handler of Squeeze.
pub const SQUEEZE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_squeeze,
    transposes_outputs: true,
};

/// Pushes the transpose through an Unsqueeze of `axes`; the value its readers now read.
pub fn help_handle_unsqueeze(
    ctx: &mut Ctx<'_, '_, '_>,
    args: &mut HandlerArgs,
    axes: &[i64],
) -> u32 {
    transpose_first_input(ctx, args.node, &args.perm_inv);
    let new_perm = unsqueeze_perm(axes, &args.perm);
    let inv = invert_perm(&new_perm);
    transpose_output(&mut ctx.api, args.node, 0, &new_perm, &inv).unwrap_or(u32::MAX)
}

fn handle_unsqueeze(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let Some(mut axes) = read_from_attr_or_input(&ctx.api, args.node, "axes", 1, 13) else {
        return false;
    };
    let rank = args.perm.len() + axes.len();
    if !normalize_and_validate_axes(&mut axes, rank) {
        return false;
    }
    help_handle_unsqueeze(ctx, args, &axes);
    true
}

/// The handler of Unsqueeze.
pub const UNSQUEEZE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_unsqueeze,
    transposes_outputs: true,
};

/// The `axis` of a quantization node with a scale that is not a scalar follows `perm`; false when it is not valid.
pub fn transpose_quantize_dequantize_axis(
    api: &mut Api<'_, '_, '_>,
    perm: &[i64],
    node: usize,
) -> bool {
    let scale_shape = api.inputs(node).get(1).copied().flatten().and_then(|v| api.shape(v));
    let scalar_params = scale_shape.is_some_and(|s| s.is_empty());
    if !scalar_params {
        let mut axis = api.attr_int_or(node, "axis", 1);
        if !normalize_and_validate_axis(&mut axis, perm.len()) {
            return false;
        }
        api.set_attr_int(node, "axis", perm[to_usize(axis)]);
    }
    true
}

fn handle_quantize_dequantize_linear(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    // There is no `axis` before opset 13.
    if ctx.opset >= 13 && !transpose_quantize_dequantize_axis(&mut ctx.api, &args.perm, args.node) {
        return false;
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &args.perm);
    true
}

/// The handler of QuantizeLinear and DequantizeLinear.
pub const QUANTIZE_DEQUANTIZE_LINEAR_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_quantize_dequantize_linear,
    transposes_outputs: true,
};

fn handle_arg_min_max(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let keepdims = ctx.api.attr_int_or(args.node, "keepdims", 1);
    let mut axis = ctx.api.attr_int_or(args.node, "axis", 0);
    if !normalize_and_validate_axis(&mut axis, args.perm.len()) {
        return false;
    }
    let new_axis = args.perm[to_usize(axis)];
    ctx.api.set_attr_int(args.node, "axis", new_axis);
    transpose_inputs(ctx, args.node, &args.perm_inv, &args.transposible_inputs);
    if keepdims != 0 {
        transpose_outputs(ctx, args.node, &args.perm);
    } else {
        transpose_outputs(ctx, args.node, &squeeze_perm(&[new_axis], &args.perm));
    }
    true
}

/// The handler of ArgMin and ArgMax.
pub const ARG_MIN_MAX_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_arg_min_max,
    transposes_outputs: true,
};

/// A weight of 32-bit or 64-bit integers as `dtype` is; `None` for another type, as the original's
/// `AddIntInitializerMatchingDtype`.
fn add_int_initializer_matching_dtype(
    api: &mut Api<'_, '_, '_>,
    values: &[i64],
    dtype: Option<DataType>,
) -> Option<u32> {
    match dtype? {
        DataType::I32 => Some(add_int_initializer(api, values, true)),
        DataType::I64 => Some(add_int_initializer(api, values, false)),
        _ => None,
    }
}

/// A weight of `values` of 32-bit integers when `narrow`, of 64-bit ones otherwise.
fn add_int_initializer(api: &mut Api<'_, '_, '_>, values: &[i64], narrow: bool) -> u32 {
    let shape = [to_i64(values.len())];
    if narrow {
        let narrow: Vec<i32> =
            values.iter().map(|&v| i32::try_from(v).unwrap_or(i32::MAX)).collect();
        api.add_initializer_i32(&shape, &narrow)
    } else {
        api.add_initializer_i64(&shape, values)
    }
}

/// The integers of a constant of 32-bit or 64-bit integers, as the original's `TensorIntData`.
fn tensor_int_data(tensor: &super::api::Tensor) -> Option<Vec<i64>> {
    match tensor.dtype {
        DataType::I32 => Some(tensor.data_i32()?.into_iter().map(i64::from).collect()),
        _ => tensor.data_i64(),
    }
}

fn handle_slice(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let rank = args.perm.len();
    if ctx.opset < 10 {
        let mut axes = ctx.api.attr_ints(args.node, "axes").unwrap_or_else(|| {
            // Without axes there are as many as starts, which the schema requires.
            let starts = ctx.api.attr_ints(args.node, "starts").map_or(0, |s| s.len());
            (0..starts).map(to_i64).collect()
        });
        if !normalize_and_validate_axes(&mut axes, rank) {
            return false;
        }
        let new_axes = axes_for_transposed_input(&axes, &args.perm);
        ctx.api.set_attr_ints(args.node, "axes", &new_axes);
        transpose_first_input(ctx, args.node, &args.perm_inv);
        transpose_outputs(ctx, args.node, &args.perm);
        return true;
    }
    let inputs = ctx.api.inputs(args.node);
    match inputs.get(3).copied().flatten() {
        None => {
            // The axes are missing: as many as the starts.
            let Some(starts) = inputs.get(1).copied().flatten() else { return false };
            let dtype = ctx.api.dtype(starts);
            let Some(shape) = ctx.api.shape(starts) else { return false };
            if shape.len() != 1 || shape[0] < 0 || to_usize(shape[0]) > rank {
                return false;
            }
            let new_axes: Vec<i64> = args.perm[..to_usize(shape[0])].to_vec();
            // Starts of other types than 32-bit or 64-bit integers are refused.
            let Some(new_axes_const) =
                add_int_initializer_matching_dtype(&mut ctx.api, &new_axes, dtype)
            else {
                return false;
            };
            ctx.api.set_input(args.node, 3, Some(new_axes_const));
        }
        Some(axes_input) => {
            let Some(axes_const) = ctx.api.get_constant(Some(axes_input)) else { return false };
            let dtype = axes_const.dtype;
            let Some(mut axes) = tensor_int_data(&axes_const) else { return false };
            if !normalize_and_validate_axes(&mut axes, rank) {
                return false;
            }
            // The order stays: it lines up with the starts, ends and steps.
            let new_axes = axes_for_transposed_input(&axes, &args.perm);
            // `tensor_int_data` read 32-bit or 64-bit integers.
            let new_axes_const =
                add_int_initializer(&mut ctx.api, &new_axes, dtype == DataType::I32);
            ctx.api.set_input(args.node, 3, Some(new_axes_const));
            if !ctx.api.has_value_consumers(axes_input) {
                ctx.api.remove_initializer(axes_input);
            }
        }
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &args.perm);
    true
}

/// The handler of Slice.
pub const SLICE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_slice,
    transposes_outputs: true,
};

/// Gather of a constant scalar index: the gathered axis follows the transpose and the output loses it, as a Squeeze.
/// Other indices are left alone: the rank of the output is not known in general.
fn handle_gather(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let mut axis = ctx.api.attr_int_or(args.node, "axis", 0);
    if !normalize_and_validate_axis(&mut axis, args.perm.len()) {
        return false;
    }
    let indices = ctx.api.inputs(args.node).get(1).copied().flatten();
    let Some(indices_const) = ctx.api.get_constant(indices) else { return false };
    if !indices_const.shape.is_empty() {
        return false;
    }
    let new_axis = args.perm[to_usize(axis)];
    ctx.api.set_attr_int(args.node, "axis", new_axis);
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &squeeze_perm(&[new_axis], &args.perm));
    true
}

/// The handler of Gather.
pub const GATHER_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_gather,
    transposes_outputs: true,
};

/// Tile: its repeats follow the transpose, in a new weight or through a Gather.
fn handle_tile(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let rank = to_i64(args.perm.len());
    let Some(repeats_input) = ctx.api.inputs(args.node).get(1).copied().flatten() else {
        return false;
    };
    let api = &mut ctx.api;
    if let Some(repeats_const) = api.get_constant(Some(repeats_input)) {
        let Some(repeats) = repeats_const.data_i64() else { return false };
        // Tile takes one repeat per dimension; the inference of shapes may not have checked it.
        if repeats.len() != args.perm.len() {
            return false;
        }
        // The inverse permutation indexes each of the as many repeats once.
        let new_repeats: Vec<i64> = args.perm_inv.iter().map(|&p| repeats[to_usize(p)]).collect();
        let new_const = api.add_initializer_i64(&[rank], &new_repeats);
        api.set_input(args.node, 1, Some(new_const));
        if !api.has_value_consumers(repeats_input) {
            api.remove_initializer(repeats_input);
        }
    } else {
        let perm_inv_const = api.add_initializer_i64(&[rank], &args.perm_inv);
        let gather =
            api.add_node("Gather", "Gather", &[Some(repeats_input), Some(perm_inv_const)], 1, "");
        let out = api.first_output(gather);
        api.copy_value_info(repeats_input, out);
        api.set_input(args.node, 1, Some(out));
    }
    transpose_first_input(ctx, args.node, &args.perm_inv);
    transpose_outputs(ctx, args.node, &args.perm);
    true
}

/// The handler of Tile.
pub const TILE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_tile,
    transposes_outputs: true,
};
