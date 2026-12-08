// Origin: 02f81d82bde51a3d01f7f6023e989cbe7c495db54e34acf6db2ea52fe9a3a2cb
//! The handlers of the original's transpose optimizer for a transpose read by another transpose, which cancel or
//! merge, and by a Reshape that is a transpose in disguise or that splits the transposed axes.

use super::core::{Ctx, HandlerArgs, HandlerInfo, first_input, transpose_output};
use super::quant::replace_value_references;
use super::util::{
    compose_perm, invert_perm, is_identity_perm, perm_attr_if_valid, to_i64, to_usize,
};
use crate::tensor::DataType;

/// Removes a transpose and the node after it, a transpose or a reshape, whose effects cancel. A second node that
/// writes nothing goes as well.
fn remove_canceling_transpose_nodes(ctx: &mut Ctx<'_, '_, '_>, args: &HandlerArgs) {
    let api = &mut ctx.api;
    // The first transpose reads its input: the handler's caller found its `perm` with `perm_attr_if_valid`.
    if let (Some(transpose_input), Some(node_output)) =
        (api.input(args.transpose, 0), api.outputs(args.node)[0])
    {
        redirect_readers(api, args.node, node_output, transpose_input);
    }
    api.remove_node(args.node);
    remove_transpose_if_unread(api, args.transpose);
}

/// The readers of `node_output`, the output of the second of two canceling nodes, read `transpose_input`, the input of
/// the first.
fn redirect_readers(
    api: &mut super::api::Api<'_, '_, '_>,
    node: usize,
    node_output: u32,
    transpose_input: u32,
) {
    let consumers = api.value_consumers(node_output);
    if consumers.comprehensive {
        replace_value_references(api, &consumers.nodes, node_output, transpose_input);
        return;
    }
    // The output of the second node must keep its name, a graph output most often: move it to the node that writes
    // the input of the first transpose.
    let input_consumers = api.value_consumers(transpose_input);
    let input_node = api.producer(Some(transpose_input));
    if let Some(p) = input_node
        && input_consumers.comprehensive
    {
        api.set_input(node, 0, None);
        replace_value_references(api, &input_consumers.nodes, transpose_input, node_output);
        let outputs = api.outputs(p);
        let i = outputs.iter().position(|o| *o == Some(transpose_input)).unwrap_or(outputs.len());
        api.move_output(node, 0, p, i);
    } else {
        // Both values must stay, graph outputs both: an Identity between them.
        let identity = api.add_node("Identity", "Identity", &[None], 1, "");
        api.move_output(node, 0, identity, 0);
        api.set_input(identity, 0, Some(transpose_input));
    }
}

/// Removes the first transpose when nothing reads its output any more; a transpose has its output.
fn remove_transpose_if_unread(api: &mut super::api::Api<'_, '_, '_>, transpose: usize) {
    if api.outputs(transpose)[0].is_some_and(|out| !api.has_value_consumers(out)) {
        api.remove_node(transpose);
    }
}

/// The second node is a transpose by `node_perm`, or a reshape equal to one: both go when they cancel, or the second
/// becomes one transpose of the merged permutation.
fn handle_transpose_impl(ctx: &mut Ctx<'_, '_, '_>, args: &HandlerArgs, node_perm: &[i64]) -> bool {
    if args.perm_inv == node_perm {
        remove_canceling_transpose_nodes(ctx, args);
        return true;
    }
    let new_perm = compose_perm(&args.perm, node_perm);
    let api = &mut ctx.api;
    let transpose_input = api.input(args.transpose, 0);
    let target = if api.op_type(args.node) == "Reshape" {
        let new_node = api.add_node("Transpose", "Transpose", &[transpose_input], 1, "");
        api.move_output(args.node, 0, new_node, 0);
        api.remove_node(args.node);
        new_node
    } else {
        api.set_input(args.node, 0, transpose_input);
        args.node
    };
    api.set_attr_ints(target, "perm", &new_perm);
    remove_transpose_if_unread(api, args.transpose);
    true
}

fn handle_transpose(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    let Some(node_perm) =
        perm_attr_if_valid(&ctx.api, args.node).filter(|p| p.len() == args.perm.len())
    else {
        return false;
    };
    handle_transpose_impl(ctx, args, &node_perm)
}

/// The handler of a transpose read by a transpose.
pub const TRANSPOSE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_transpose,
    transposes_outputs: false,
};

/// The shape a Reshape writes from a fixed input shape: -1 inferred, 0 copied from the input unless `allow_zero`;
/// `None` when the ranks differ or the sizes do not match.
pub(super) fn finalize_reshape_shape(
    input_shape: &[i64],
    requested: &[i64],
    allow_zero: bool,
) -> Option<Vec<i64>> {
    if input_shape.iter().any(|&d| d < 0) || input_shape.len() != requested.len() {
        return None;
    }
    let total: i64 = input_shape.iter().product();
    let mut out = requested.to_vec();
    let mut unknown = None;
    let mut size = 1i64;
    for i in 0..requested.len() {
        if requested[i] == -1 {
            if unknown.is_some() {
                return None;
            }
            unknown = Some(i);
        } else {
            if !allow_zero && requested[i] == 0 {
                out[i] = input_shape[i];
            }
            size *= out[i];
        }
    }
    match unknown {
        Some(u) => {
            if size == 0 || total % size != 0 {
                return None;
            }
            out[u] = total / size;
        }
        None if size != total => return None,
        None => {}
    }
    Some(out)
}

/// A Reshape that keeps the dimensions other than 1 in order and size is a transpose: handled as one.
fn handle_reshape_as_transpose(ctx: &mut Ctx<'_, '_, '_>, args: &HandlerArgs) -> bool {
    let api = &ctx.api;
    let Some(input_shape) = api.input(args.transpose, 0).and_then(|v| api.shape(v)) else {
        return false;
    };
    let Some(transposed) = api.outputs(args.transpose)[0].and_then(|v| api.shape(v)) else {
        return false;
    };
    let shape_input = api.inputs(args.node).get(1).copied().flatten();
    let Some(requested) = api.get_constant(shape_input).filter(|c| !c.data.is_empty()) else {
        return false;
    };
    let Some(requested) = requested.data_i64() else { return false };
    if input_shape.len() != requested.len() {
        return false;
    }
    let allow_zero =
        api.since_version(args.node) > 13 && api.attr_int(args.node, "allowzero").unwrap_or(0) != 0;
    let Some(output_shape) = finalize_reshape_shape(&transposed, &requested, allow_zero) else {
        return false;
    };
    let mut input_dims = transposed.clone();
    let mut perms = vec![-1; output_shape.len()];
    for (i, &target) in output_shape.iter().enumerate() {
        let mut cur = 0;
        while input_dims[cur] != target {
            if input_dims[cur] != -1 && input_dims[cur] != 1 && target != 1 {
                return false;
            }
            cur += 1;
            if cur == input_dims.len() {
                return false;
            }
        }
        perms[i] = to_i64(cur);
        input_dims[cur] = -1;
    }
    handle_transpose_impl(ctx, args, &perms)
}

/// The groups of consecutive dimensions of `requested` whose products are the dimensions of `transposed`, one per
/// dimension and every dimension used; `None` when there is no such split.
pub(super) fn split_groups(transposed: &[i64], requested: &[i64]) -> Option<Vec<(usize, usize)>> {
    let mut groups = Vec::with_capacity(transposed.len());
    let mut cursor = 0;
    for &target in transposed {
        let start = cursor;
        let mut prod = 1i64;
        loop {
            let &dim = requested.get(cursor)?;
            if target > 0 && prod > target / dim {
                return None;
            }
            prod *= dim;
            cursor += 1;
            if prod >= target {
                break;
            }
        }
        if prod != target {
            return None;
        }
        groups.push((start, cursor));
    }
    (cursor == requested.len()).then_some(groups)
}

/// Transpose -> Reshape where the Reshape splits transposed axes into groups of consecutive axes becomes Reshape ->
/// Transpose.
fn handle_reshape_split(ctx: &mut Ctx<'_, '_, '_>, args: &HandlerArgs) -> bool {
    let api = &mut ctx.api;
    // The transpose reads its input: the handler's caller found its `perm` with `perm_attr_if_valid`.
    let transpose_input = api.input(args.transpose, 0);
    let Some(input_shape) =
        transpose_input.and_then(|v| api.shape(v)).filter(|s| s.iter().all(|&d| d >= 0))
    else {
        return false;
    };
    let rank = args.perm.len();
    if input_shape.len() != rank {
        return false;
    }
    let transposed: Vec<i64> = args.perm.iter().map(|&p| input_shape[to_usize(p)]).collect();
    let Some(old_shape) = api.inputs(args.node).get(1).copied().flatten() else { return false };
    if api
        .get_constant(Some(old_shape))
        .is_none_or(|c| c.dtype != DataType::I64 || c.data.is_empty())
    {
        return false;
    }
    let Some(requested) = api.outputs(args.node)[0].and_then(|v| api.shape(v)) else {
        return false;
    };
    if requested.iter().any(|&d| d <= 0) || requested.len() <= rank {
        return false;
    }
    let Some(groups) = split_groups(&transposed, &requested) else { return false };
    let mut new_shape = Vec::with_capacity(requested.len());
    let mut new_perm = vec![0; requested.len()];
    for &p in &args.perm_inv {
        let (start, end) = groups[to_usize(p)];
        for k in start..end {
            new_perm[k] = to_i64(new_shape.len());
            new_shape.push(requested[k]);
        }
    }
    let new_shape_value = api.add_initializer_i64(&[to_i64(new_shape.len())], &new_shape);
    api.set_input(args.node, 0, transpose_input);
    api.set_input(args.node, 1, Some(new_shape_value));
    if !api.has_value_consumers(old_shape) {
        api.remove_initializer(old_shape);
    }
    if !is_identity_perm(&new_perm) {
        let inv = invert_perm(&new_perm);
        transpose_output(api, args.node, 0, &new_perm, &inv);
    }
    remove_transpose_if_unread(api, args.transpose);
    true
}

/// A transpose read by a Reshape.
pub fn handle_reshape(ctx: &mut Ctx<'_, '_, '_>, args: &mut HandlerArgs) -> bool {
    handle_reshape_as_transpose(ctx, args) || handle_reshape_split(ctx, args)
}

/// The handler of Reshape.
pub const RESHAPE_HANDLER: HandlerInfo = HandlerInfo {
    transposible_inputs: first_input,
    handler: handle_reshape,
    transposes_outputs: false,
};
