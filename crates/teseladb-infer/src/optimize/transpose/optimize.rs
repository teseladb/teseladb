// Origin: 02f81d82bde51a3d01f7f6023e989cbe7c495db54e34acf6db2ea52fe9a3a2cb
//! The handler table of the original's transpose optimizer, its estimate of whether pushing a transpose pays, and the
//! repairs after the pass: an empty DequantizeLinear and QuantizeLinear pair goes, a transpose left without its
//! QuantizeLinear or DequantizeLinear gets one, and a Transpose or Squeeze of a constant is folded into a weight.
//!
//! The original lets a node assigned to another device stay as it is; the executor has the CPU alone, so every node
//! can change.

use std::collections::BTreeSet;

use super::api::Api;
use super::core::{CostCheckResult, Ctx, HandlerArgs, HandlerInfo, estimate_transpose_inputs_cost};
use super::handlers::{
    BROADCAST_NODE_HANDLER, CONCAT_HANDLER, NODE_1_INP_HANDLER, PAD_HANDLER, REDUCE_OP_HANDLER,
    SHAPE_HANDLER, SIMPLE_NODE_HANDLER, SOFT_HARD_MAX_HANDLER, SPLIT_HANDLER,
};
use super::handlers_more::{
    ARG_MIN_MAX_HANDLER, GATHER_HANDLER, QUANTIZE_DEQUANTIZE_LINEAR_HANDLER, SLICE_HANDLER,
    SQUEEZE_HANDLER, TILE_HANDLER, UNSQUEEZE_HANDLER,
};
use super::ort::extended_handler;
use super::quant::{
    QuantizationMode, QuantizeAttrs, can_transpose_input_with_qdq, check_qdq_node_pair_match,
    is_axis_in_range_for_perm, make_dequantize_op, make_qdq_node_unit, make_quantize_op,
    output_single_consumer, quantization_info,
};
use super::reshape::{RESHAPE_HANDLER, TRANSPOSE_HANDLER};
use super::util::{
    invert_perm, is_onnx_domain, perm_attr_if_valid, read_from_attr_or_input, squeeze_shape,
    to_usize,
};

/// The operators of the standard domain and their handlers. Resize has none: a transpose moves through it only when
/// the device that runs it says so, through the extended handlers.
const HANDLERS: &[(&str, HandlerInfo)] = &[
    ("Cast", SIMPLE_NODE_HANDLER),
    ("Exp", SIMPLE_NODE_HANDLER),
    ("Gelu", SIMPLE_NODE_HANDLER),
    ("Identity", SIMPLE_NODE_HANDLER),
    ("LeakyRelu", SIMPLE_NODE_HANDLER),
    ("Log", SIMPLE_NODE_HANDLER),
    ("Reciprocal", SIMPLE_NODE_HANDLER),
    ("Relu", SIMPLE_NODE_HANDLER),
    ("Sigmoid", SIMPLE_NODE_HANDLER),
    ("Sqrt", SIMPLE_NODE_HANDLER),
    ("Tanh", SIMPLE_NODE_HANDLER),
    ("Abs", SIMPLE_NODE_HANDLER),
    ("Not", SIMPLE_NODE_HANDLER),
    ("Ceil", SIMPLE_NODE_HANDLER),
    ("Floor", SIMPLE_NODE_HANDLER),
    ("Neg", SIMPLE_NODE_HANDLER),
    ("Erf", SIMPLE_NODE_HANDLER),
    ("HardSigmoid", SIMPLE_NODE_HANDLER),
    ("Round", SIMPLE_NODE_HANDLER),
    ("IsInf", SIMPLE_NODE_HANDLER),
    ("IsNaN", SIMPLE_NODE_HANDLER),
    ("Selu", SIMPLE_NODE_HANDLER),
    ("Shrink", SIMPLE_NODE_HANDLER),
    ("Sign", SIMPLE_NODE_HANDLER),
    ("Softplus", SIMPLE_NODE_HANDLER),
    ("Softsign", SIMPLE_NODE_HANDLER),
    ("ThresholdedRelu", SIMPLE_NODE_HANDLER),
    ("Celu", SIMPLE_NODE_HANDLER),
    ("HardSwish", SIMPLE_NODE_HANDLER),
    ("Sin", SIMPLE_NODE_HANDLER),
    ("Cos", SIMPLE_NODE_HANDLER),
    ("Tan", SIMPLE_NODE_HANDLER),
    ("Sinh", SIMPLE_NODE_HANDLER),
    ("Cosh", SIMPLE_NODE_HANDLER),
    ("Asin", SIMPLE_NODE_HANDLER),
    ("Acos", SIMPLE_NODE_HANDLER),
    ("Atan", SIMPLE_NODE_HANDLER),
    ("Asinh", SIMPLE_NODE_HANDLER),
    ("Acosh", SIMPLE_NODE_HANDLER),
    ("Atanh", SIMPLE_NODE_HANDLER),
    ("Add", BROADCAST_NODE_HANDLER),
    ("Max", BROADCAST_NODE_HANDLER),
    ("Min", BROADCAST_NODE_HANDLER),
    ("Mul", BROADCAST_NODE_HANDLER),
    ("Sub", BROADCAST_NODE_HANDLER),
    ("Div", BROADCAST_NODE_HANDLER),
    ("And", BROADCAST_NODE_HANDLER),
    ("Or", BROADCAST_NODE_HANDLER),
    ("Xor", BROADCAST_NODE_HANDLER),
    ("Mod", BROADCAST_NODE_HANDLER),
    ("PRelu", BROADCAST_NODE_HANDLER),
    ("BitShift", BROADCAST_NODE_HANDLER),
    ("Equal", BROADCAST_NODE_HANDLER),
    ("Greater", BROADCAST_NODE_HANDLER),
    ("Less", BROADCAST_NODE_HANDLER),
    ("GreaterOrEqual", BROADCAST_NODE_HANDLER),
    ("LessOrEqual", BROADCAST_NODE_HANDLER),
    ("Mean", BROADCAST_NODE_HANDLER),
    ("Sum", BROADCAST_NODE_HANDLER),
    ("Pow", BROADCAST_NODE_HANDLER),
    ("Where", BROADCAST_NODE_HANDLER),
    ("Clip", NODE_1_INP_HANDLER),
    ("CastLike", NODE_1_INP_HANDLER),
    ("Transpose", TRANSPOSE_HANDLER),
    ("Concat", CONCAT_HANDLER),
    ("Split", SPLIT_HANDLER),
    ("Shape", SHAPE_HANDLER),
    ("Pad", PAD_HANDLER),
    ("ReduceLogSum", REDUCE_OP_HANDLER),
    ("ReduceLogSumExp", REDUCE_OP_HANDLER),
    ("ReduceMax", REDUCE_OP_HANDLER),
    ("ReduceMean", REDUCE_OP_HANDLER),
    ("ReduceMin", REDUCE_OP_HANDLER),
    ("ReduceProd", REDUCE_OP_HANDLER),
    ("ReduceSum", REDUCE_OP_HANDLER),
    ("ReduceSumSquare", REDUCE_OP_HANDLER),
    ("ReduceL1", REDUCE_OP_HANDLER),
    ("ReduceL2", REDUCE_OP_HANDLER),
    ("ArgMin", ARG_MIN_MAX_HANDLER),
    ("ArgMax", ARG_MIN_MAX_HANDLER),
    ("Squeeze", SQUEEZE_HANDLER),
    ("Unsqueeze", UNSQUEEZE_HANDLER),
    ("Slice", SLICE_HANDLER),
    ("Gather", GATHER_HANDLER),
    ("Tile", TILE_HANDLER),
    ("Softmax", SOFT_HARD_MAX_HANDLER),
    ("Hardmax", SOFT_HARD_MAX_HANDLER),
    ("LogSoftmax", SOFT_HARD_MAX_HANDLER),
    ("QuantizeLinear", QUANTIZE_DEQUANTIZE_LINEAR_HANDLER),
    ("DequantizeLinear", QUANTIZE_DEQUANTIZE_LINEAR_HANDLER),
    ("Reshape", RESHAPE_HANDLER),
];

/// The handler of a node: the extended ones first, then those of the standard domain.
#[must_use]
pub fn get_handler(api: &Api<'_, '_, '_>, node: usize) -> Option<HandlerInfo> {
    let domain = api.domain(node);
    let op = api.op_type(node);
    if let Some(h) = extended_handler(domain, op) {
        return Some(h);
    }
    if !is_onnx_domain(domain) {
        return None;
    }
    HANDLERS.iter().find(|(name, _)| *name == op).map(|(_, h)| *h)
}

/// The estimated cost of pushing a transpose through a node: its inputs, and its outputs when they are transposed and
/// none leads to another transpose. The cost of the inputs must fall strictly, so that runs of the optimizer do not
/// move a transpose back and forth.
fn calculate_cost(
    api: &Api<'_, '_, '_>,
    node: usize,
    perm: &[i64],
    leading: &BTreeSet<u32>,
    info: &HandlerInfo,
    indices: &[usize],
) -> i64 {
    let mut cost = estimate_transpose_inputs_cost(api, node, perm, indices);
    if cost < 0 && info.transposes_outputs {
        let mut out_cost = 0;
        let mut leads = false;
        for out in api.outputs(node).into_iter().flatten() {
            let rank = api
                .shape(out)
                .map_or(5, |s| super::util::to_i64(s.iter().filter(|&&d| d != 1).count()));
            out_cost = out_cost.max(rank);
            leads |= leading.contains(&out);
        }
        if !leads {
            cost += out_cost;
        }
    }
    cost
}

fn default_cost_check(
    api: &Api<'_, '_, '_>,
    node: usize,
    perm: &[i64],
    leading: &BTreeSet<u32>,
    info: &HandlerInfo,
    indices: &[usize],
) -> bool {
    api.is_op(node, "Transpose", "") || calculate_cost(api, node, perm, leading, info, indices) < 0
}

/// Pushes `transpose`, input `index` of `node`, through it when it has a handler and the estimate says it pays;
/// whether the graph changed.
pub fn process_transpose(
    ctx: &mut Ctx<'_, '_, '_>,
    transpose: usize,
    node: usize,
    perm: &[i64],
    index: usize,
    leading: &BTreeSet<u32>,
) -> bool {
    let Some(info) = get_handler(&ctx.api, node) else { return false };
    let indices = (info.transposible_inputs)(ctx, node);
    if !indices.contains(&index) {
        return false;
    }
    let mut cost =
        ctx.cost_check.map_or(CostCheckResult::FallThrough, |f| f(&ctx.api, node, perm, leading));
    if cost == CostCheckResult::FallThrough {
        cost = if default_cost_check(&ctx.api, node, perm, leading, &info, &indices) {
            CostCheckResult::PushTranspose
        } else {
            CostCheckResult::Stop
        };
    }
    if cost == CostCheckResult::Stop {
        return false;
    }
    let perm_inv = invert_perm(perm);
    let inputs = ctx.api.inputs(node);
    if indices.iter().any(|&i| {
        !can_transpose_input_with_qdq(&ctx.api, inputs.get(i).copied().flatten(), &perm_inv)
    }) {
        return false;
    }
    let mut args = HandlerArgs {
        transpose,
        node,
        perm: perm.to_vec(),
        perm_inv,
        transposible_inputs: indices,
        outputs_leading_to_transpose: leading.clone(),
    };
    (info.handler)(ctx, &mut args)
}

/// Removes a DequantizeLinear -> QuantizeLinear pair that does nothing, left by a transpose that moved or cancelled:
/// DQ -> Q -> node becomes node, and parent -> DQ -> Q -> graph output becomes parent -> graph output.
fn try_remove_empty_dq_q(ctx: &mut Ctx<'_, '_, '_>, q: usize) -> bool {
    let api = &mut ctx.api;
    let Some(dq) = api.producer(api.inputs(q)[0]).filter(|&n| api.op_type(n) == "DequantizeLinear")
    else {
        return false;
    };
    if output_single_consumer(api, dq, 0).is_none() || !check_qdq_node_pair_match(api, dq, q) {
        return false;
    }
    let Some(q_output) = api.outputs(q)[0] else { return false };
    let q_consumers = api.value_consumers(q_output);
    let dq_input = api.inputs(dq)[0];
    if q_consumers.comprehensive && q_consumers.nodes.len() == 1 {
        let consumer = q_consumers.nodes[0];
        let inputs = api.inputs(consumer);
        for (j, input) in inputs.iter().enumerate() {
            if *input == Some(q_output) {
                api.set_input(consumer, j, dq_input);
            }
        }
        api.set_input(dq, 0, None);
        api.set_input(q, 0, None);
        api.remove_node(dq);
        api.remove_node(q);
        return true;
    }
    if q_consumers.nodes.is_empty() && api.is_graph_output(q_output) {
        let Some(parent) = api.producer(dq_input) else { return false };
        let outputs = api.outputs(parent);
        let index = outputs.iter().position(|o| *o == dq_input).unwrap_or(outputs.len());
        if output_single_consumer(api, parent, index).is_none() {
            return false;
        }
        api.set_input(dq, 0, None);
        api.move_output(q, 0, parent, index);
        api.set_input(q, 0, None);
        api.remove_node(dq);
        api.remove_node(q);
        return true;
    }
    false
}

/// DQ -> Transpose without the QuantizeLinear of its unit, before a node or a graph output, gets a QuantizeLinear and
/// DequantizeLinear pair after it.
fn try_fix_transpose_missing_q(ctx: &mut Ctx<'_, '_, '_>, transpose: usize) -> bool {
    let api = &mut ctx.api;
    let Some(dq) =
        api.producer(api.inputs(transpose)[0]).filter(|&n| api.op_type(n) == "DequantizeLinear")
    else {
        return false;
    };
    let Some(out) = api.outputs(transpose)[0] else { return false };
    let consumers = api.value_consumers(out);
    if consumers.nodes.len() > 1
        || consumers.nodes.first().is_some_and(|&c| api.op_type(c) == "QuantizeLinear")
    {
        return false;
    }
    make_qdq_node_unit(api, dq)
}

/// Transpose -> Q without the DequantizeLinear of its unit gets a QuantizeLinear and DequantizeLinear pair before it,
/// with the scale and zero point of the Q.
fn try_fix_transpose_missing_dq(ctx: &mut Ctx<'_, '_, '_>, transpose: usize) -> bool {
    let api = &mut ctx.api;
    let Some(input) = api.inputs(transpose)[0] else { return false };
    let Some(output) = api.outputs(transpose)[0] else { return false };
    let Some(q) =
        output_single_consumer(api, transpose, 0).filter(|&n| api.op_type(n) == "QuantizeLinear")
    else {
        return false;
    };
    let Some(prev) = api.producer(Some(input)) else { return false };
    if api.op_type(prev) == "DequantizeLinear" {
        return false;
    }
    let out_consumers = api.value_consumers(output);
    if !out_consumers.comprehensive
        || out_consumers.nodes.len() != 1
        || api.value_consumers(input).nodes.len() != 1
    {
        return false;
    }
    let q_domain = api.domain(q).to_string();
    let q_inputs = api.inputs(q);
    let Some(info) = quantization_info(api, q).filter(|i| i.mode.is_supported()) else {
        return false;
    };
    let mut axis = info.norm_axis;
    if info.mode == QuantizationMode::PerAxis {
        let Some(perm) =
            perm_attr_if_valid(api, transpose).filter(|p| is_axis_in_range_for_perm(axis, p))
        else {
            return false;
        };
        axis = perm[to_usize(axis)];
    }
    let input_shape = api.shape(input);
    let mut inputs = vec![None, q_inputs.get(1).copied().flatten()];
    if q_inputs.len() > 2 {
        inputs.push(q_inputs[2]);
    }
    let attrs = QuantizeAttrs {
        axis: Some(axis),
        block_size: api.attr_int(q, "block_size"),
        output_dtype: api.attr_int(q, "output_dtype"),
        saturate: api.attr_int(q, "saturate"),
    };
    let new_q = make_quantize_op(api, &q_domain, &inputs, attrs);
    let new_q_out = api.first_output(new_q);
    if let Some(q_out) = api.outputs(q)[0] {
        api.copy_value_info(q_out, new_q_out);
    }
    api.set_shape(new_q_out, input_shape.as_deref());
    inputs[0] = Some(new_q_out);
    let block_size = api.attr_int(q, "block_size");
    let new_dq = make_dequantize_op(api, &q_domain, &inputs, Some(axis), block_size);
    let new_dq_out = api.first_output(new_dq);
    api.copy_value_info(input, new_dq_out);
    let prev_outputs = api.outputs(prev);
    let index = prev_outputs.iter().position(|o| *o == Some(input)).unwrap_or(0);
    api.move_output(prev, index, new_dq, 0);
    let new_prev_out = api.outputs(prev)[index];
    api.set_input(new_q, 0, new_prev_out);
    if let Some(v) = new_prev_out {
        api.copy_value_info(new_dq_out, v);
    }
    true
}

/// Repairs the quantization units the pass left broken; whether the graph changed.
pub fn fix_qdq_node_units(ctx: &mut Ctx<'_, '_, '_>) -> bool {
    let mut changed = false;
    for node in ctx.api.nodes() {
        if ctx.api.editor.node(node).is_none() {
            continue;
        }
        let op = ctx.api.op_type(node).to_string();
        if op == "QuantizeLinear" {
            changed |= try_remove_empty_dq_q(ctx, node);
        } else if op == "Transpose"
            && (try_fix_transpose_missing_q(ctx, node) || try_fix_transpose_missing_dq(ctx, node))
        {
            changed = true;
        }
    }
    changed
}

/// Folds a Transpose or Squeeze of a constant of this graph into a new weight its readers read; whether the graph
/// changed.
pub fn try_constant_fold_node(ctx: &mut Ctx<'_, '_, '_>, node: usize) -> bool {
    let api = &mut ctx.api;
    let op = api.op_type(node).to_string();
    if op != "Transpose" && op != "Squeeze" {
        return false;
    }
    let Some(input) = api.inputs(node)[0] else { return false };
    let Some(constant) = api.get_local_constant(Some(input)) else { return false };
    let Some(output) = api.outputs(node)[0] else { return false };
    let consumers = api.value_consumers(output);
    if consumers.nodes.is_empty() {
        return false;
    }
    let new_init = if op == "Transpose" {
        let Some(perm) = perm_attr_if_valid(api, node) else { return false };
        let new = api.add_initializer(constant.dtype, &constant.shape, constant.data.clone());
        api.transpose_initializer(new, &perm);
        new
    } else {
        let Some(axes) = read_from_attr_or_input(api, node, "axes", 1, 13) else { return false };
        let shape = squeeze_shape(&constant.shape, &axes);
        let new = api.add_initializer(constant.dtype, &constant.shape, constant.data.clone());
        api.reshape_initializer(new, &shape);
        new
    };
    for &c in &consumers.nodes {
        let inputs = api.inputs(c);
        for (j, i) in inputs.iter().enumerate() {
            if *i == Some(output) {
                api.set_input(c, j, Some(new_init));
            }
        }
    }
    if !api.has_value_consumers(output) {
        api.remove_node(node);
    }
    if !api.has_value_consumers(input) {
        api.remove_initializer(input);
    }
    true
}

/// The lowest standard opset the optimizer handles.
pub const MIN_SUPPORTED_OPSET: i64 = 7;
/// The highest standard opset the optimizer handles.
pub const MAX_SUPPORTED_OPSET: i64 = 27;

/// The values that lead, through operators that transpose their outputs when a transpose moves through them, to the
/// input of a transpose: the optimizer pushes transposes towards them.
fn outputs_leading_to_transpose(ctx: &Ctx<'_, '_, '_>, nodes: &[usize]) -> BTreeSet<u32> {
    let api = &ctx.api;
    let mut leading = BTreeSet::new();
    for &node in nodes.iter().rev() {
        if api.is_op(node, "Transpose", "") {
            if let Some(v) = api.inputs(node)[0] {
                leading.insert(v);
            }
            continue;
        }
        for out in api.outputs(node).into_iter().flatten() {
            if !leading.contains(&out) {
                continue;
            }
            if let Some(info) = get_handler(api, node)
                && info.transposes_outputs
            {
                let inputs = api.inputs(node);
                for j in (info.transposible_inputs)(ctx, node) {
                    if let Some(v) = inputs.get(j).copied().flatten() {
                        leading.insert(v);
                    }
                }
            }
        }
    }
    leading
}

/// One pass of the optimizer over the graph, as the original's `OptimizeImpl`: every node in topological order that
/// reads a transpose gets it pushed through when that pays; then, when the graph has a DequantizeLinear, transposes and
/// squeezes of constants are folded and the quantization units repaired. Whether the graph changed.
pub fn optimize_impl(ctx: &mut Ctx<'_, '_, '_>) -> bool {
    let nodes = ctx.api.nodes();
    let leading = outputs_leading_to_transpose(ctx, &nodes);
    let mut changed = false;
    let mut have_dq = false;
    for &node in &nodes {
        if ctx.api.editor.node(node).is_none() {
            continue;
        }
        if ctx.api.op_type(node) == "DequantizeLinear" {
            have_dq = true;
        }
        let inputs = ctx.api.inputs(node);
        for (j, input) in inputs.iter().enumerate() {
            let Some(transpose) = ctx.api.producer(*input) else { continue };
            if !ctx.api.is_op(transpose, "Transpose", "") {
                continue;
            }
            if let Some(perm) = perm_attr_if_valid(&ctx.api, transpose)
                && process_transpose(ctx, transpose, node, &perm, j, &leading)
            {
                changed = true;
                break;
            }
        }
    }
    if !have_dq {
        return changed;
    }
    for node in ctx.api.nodes() {
        if ctx.api.editor.node(node).is_some() && try_constant_fold_node(ctx, node) {
            changed = true;
        }
    }
    changed | fix_qdq_node_units(ctx)
}

/// Runs the optimizer on a graph of a model of standard opset `opset`, as the original's `Optimize`: a model outside
/// the opsets it handles is left as it is. `cpu` is the run on the nodes the CPU runs, with the device handlers and
/// the CPU's cost check. Whether the graph changed.
pub fn optimize(api: Api<'_, '_, '_>, opset: i64, cpu: bool) -> bool {
    if !(MIN_SUPPORTED_OPSET..=MAX_SUPPORTED_OPSET).contains(&opset) {
        return false;
    }
    let cost_check =
        if cpu { Some(super::ort::cpu_cost_check as super::core::CostCheckFn) } else { None };
    let mut ctx = Ctx { api, opset, cost_check, cpu };
    optimize_impl(&mut ctx)
}
