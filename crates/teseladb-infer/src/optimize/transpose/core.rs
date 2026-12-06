// Origin: 02f81d82bde51a3d01f7f6023e989cbe7c495db54e34acf6db2ea52fe9a3a2cb
// Origin: 2cad320e135cefdef9473e2ec5bdc4771bb5c4bd3ed915a3bc9239f92e368d8a
//! The core helpers of the original's transpose optimizer: its context and the arguments of a handler, the
//! transposing and unsqueezing of a node's inputs, the transposes added on its outputs, and the estimates of what
//! pushing a transpose costs.
//!
//! One change from the original: when a DequantizeLinear reads a constant weight of a graph around this one, the
//! original disconnects it as if it could change the weight in place and then cannot; here it is left connected.

use std::collections::BTreeSet;

use super::api::{Api, ValueConsumers};
use super::handlers::help_handle_unsqueeze;
use super::optimize::get_handler;
use super::quant::{
    DqToLookPast, QuantizationMode, can_transpose_input_with_qdq,
    dq_with_const_input_and_single_consumer, is_axis_in_range_for_perm, make_qdq_node_unit,
    make_squeeze_or_unsqueeze, make_transpose, quantization_info, replace_value_references,
};
use super::util::{
    compose_perm, invert_perm, is_identity_perm, perm_attr_if_valid, read_from_attr_or_input,
    to_i64, unsqueeze_shape,
};

/// What a cost check says about pushing a transpose through a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CostCheckResult {
    /// Pushing it is expected to cost more.
    Stop,
    /// Pushing it is expected to cost less.
    PushTranspose,
    /// The default check decides.
    FallThrough,
}

/// A check that can overrule the default estimate: the graph, the node, the `perm` of the transpose and the outputs of
/// the node that lead to another transpose.
pub type CostCheckFn = fn(&Api<'_, '_, '_>, usize, &[i64], &BTreeSet<u32>) -> CostCheckResult;

/// The state of one run of the optimizer, as the original's `OptimizerCtx`.
pub struct Ctx<'e, 'w, 'a> {
    /// The graph.
    pub api: Api<'e, 'w, 'a>,
    /// The standard opset of the model.
    pub opset: i64,
    /// The check that can overrule the default estimate.
    pub cost_check: Option<CostCheckFn>,
    /// Whether this is the run on the nodes the CPU runs, where the device handlers act.
    pub cpu: bool,
}

/// What a handler is given, as the original's `HandlerArgs`.
#[derive(Clone, Debug)]
pub struct HandlerArgs {
    /// The transpose that would move below `node`.
    pub transpose: usize,
    /// The node.
    pub node: usize,
    /// The `perm` of the transpose.
    pub perm: Vec<i64>,
    /// Its inverse.
    pub perm_inv: Vec<i64>,
    /// The inputs of the node a transpose can move through.
    pub transposible_inputs: Vec<usize>,
    /// The outputs of the node that lead to another transpose.
    pub outputs_leading_to_transpose: BTreeSet<u32>,
}

/// The inputs of a node a transpose can move through.
pub type TransposibleInputsFn = fn(&Ctx<'_, '_, '_>, usize) -> Vec<usize>;
/// A handler: whether it changed the graph.
pub type HandlerFn = fn(&mut Ctx<'_, '_, '_>, &mut HandlerArgs) -> bool;

/// A handler of an operator, as the original's `HandlerInfo`.
#[derive(Clone, Copy)]
pub struct HandlerInfo {
    /// The inputs a transpose can move through.
    pub transposible_inputs: TransposibleInputsFn,
    /// The handler.
    pub handler: HandlerFn,
    /// Whether the handler transposes the outputs of the node; for the estimate of the cost.
    pub transposes_outputs: bool,
}

/// The first input.
#[must_use]
pub fn first_input(_: &Ctx<'_, '_, '_>, _: usize) -> Vec<usize> {
    vec![0]
}

/// Input `i` of `node` reads `value` with dimensions of 1 added at `axes`: the weight is reshaped in place, a Squeeze
/// before it is removed, or an Unsqueeze is added.
pub fn unsqueeze_input(ctx: &mut Ctx<'_, '_, '_>, node: usize, i: usize, axes: &[i64]) {
    let opset = ctx.opset;
    let api = &mut ctx.api;
    let Some(input) = api.inputs(node).get(i).copied().flatten() else { return };
    let mut constant = api.get_local_constant(Some(input));
    let mut dq_to_look_past: Option<DqToLookPast> = None;
    let mut constant_dq_input = None;
    if constant.is_none()
        && let Some(dq) = dq_with_const_input_and_single_consumer(api, Some(input))
    {
        let dq_input = dq.input0(api);
        constant = api.get_local_constant(dq_input);
        if constant.is_some() {
            constant_dq_input = dq_input;
            dq.disconnect_input0(api);
            dq_to_look_past = Some(dq);
        }
    }
    api.set_input(node, i, None);
    let value_to_modify = constant_dq_input.unwrap_or(input);
    let mut consumers = api.value_consumers(value_to_modify);

    // Case 1: a constant whose readers are all known.
    if let Some(constant) = &constant
        && consumers.comprehensive
    {
        if !consumers.nodes.is_empty() {
            let squeeze = make_squeeze_or_unsqueeze(api, opset, "Squeeze", value_to_modify, axes);
            let squeeze_out = api.first_output(squeeze);
            api.copy_value_info(value_to_modify, squeeze_out);
            replace_value_references(api, &consumers.nodes, value_to_modify, squeeze_out);
        }
        let new_shape = unsqueeze_shape(&constant.shape, axes);
        api.reshape_initializer(value_to_modify, &new_shape);
        if let Some(dq) = &mut dq_to_look_past {
            dq.set_unsqueezed_input(api, value_to_modify, axes);
        }
        api.set_input(node, i, Some(input));
        return;
    }

    // Case 2: a Squeeze of the same axes, perhaps behind a DequantizeLinear.
    let mut inp_node = api.producer(Some(input));
    if let Some(p) = inp_node
        && api.op_type(p) == "DequantizeLinear"
        && let Some(info) = quantization_info(api, p).filter(|q| q.mode.is_supported())
    {
        dq_to_look_past = Some(DqToLookPast::new(p, info));
        let dq_input = api.inputs(p)[0];
        inp_node = api.producer(dq_input);
        consumers = dq_input.map(|v| api.value_consumers(v)).unwrap_or_default();
    }
    if let Some(p) = inp_node
        && api.is_op(p, "Squeeze", "")
    {
        let p_inputs = api.inputs(p);
        let squeeze_axes = read_from_attr_or_input(api, p, "axes", 1, 13);
        if squeeze_axes.as_deref() == Some(axes) {
            if let Some(dq) = &mut dq_to_look_past {
                if let Some(pre) = p_inputs[0] {
                    dq.set_unsqueezed_input(api, pre, axes);
                }
                let out = dq.output(api);
                api.set_input(node, i, out);
            } else {
                api.set_input(node, i, p_inputs[0]);
            }
            if consumers.comprehensive
                && consumers.nodes.len() == usize::from(dq_to_look_past.is_some())
            {
                api.remove_node(p);
                if opset >= 13
                    && let Some(axes_value) = p_inputs.get(1).copied().flatten()
                    && !api.has_value_consumers(axes_value)
                {
                    api.remove_initializer(axes_value);
                }
            }
            return;
        }
    }

    // Case 3: an Unsqueeze.
    if let Some(dq) = dq_to_look_past.take() {
        inp_node = Some(dq.dq);
    }
    let unsqueeze = make_squeeze_or_unsqueeze(api, opset, "Unsqueeze", input, axes);
    let unsqueeze_out = api.first_output(unsqueeze);
    api.copy_value_info(input, unsqueeze_out);
    api.unsqueeze_dims(unsqueeze_out, axes);
    // An Unsqueeze of a Transpose: push the Transpose through it now, as the original does in one pass.
    if let Some(p) = inp_node
        && api.is_op(p, "Transpose", "")
        && let Some(perm) = perm_attr_if_valid(api, p)
    {
        let perm_inv = invert_perm(&perm);
        let mut args = HandlerArgs {
            transpose: p,
            node: unsqueeze,
            perm,
            perm_inv,
            transposible_inputs: vec![0],
            outputs_leading_to_transpose: BTreeSet::new(),
        };
        let new_input = help_handle_unsqueeze(ctx, &mut args, axes);
        ctx.api.set_input(node, i, Some(new_input));
        return;
    }
    let api = &mut ctx.api;
    api.set_input(node, i, Some(unsqueeze_out));
    if let Some(p) = inp_node
        && api.op_type(p) == "DequantizeLinear"
    {
        make_qdq_node_unit(api, p);
    }
}

/// Input `i` of `node` reads a new weight: the elements of a constant of rank 1 and as many elements as `perm` in the
/// order of `perm`. The old weight goes when nothing reads it.
pub(super) fn permute_1d_constant(
    api: &mut Api<'_, '_, '_>,
    node: usize,
    constant: &super::api::Tensor,
    i: usize,
    input: u32,
    perm: &[i64],
) {
    let rank = perm.len();
    if rank == 0 {
        return;
    }
    let size = constant.data.len() / rank;
    let mut data = Vec::with_capacity(constant.data.len());
    for &p in perm {
        let start = super::util::to_usize(p) * size;
        data.extend_from_slice(&constant.data[start..start + size]);
    }
    let new = api.add_initializer(constant.dtype, &constant.shape, data);
    api.set_input(node, i, Some(new));
    if !api.has_value_consumers(input) {
        api.remove_initializer(input);
    }
}

/// Input `i` of `node` reads its value transposed by `perm`: the weight is transposed in place, a Transpose before it
/// cancels or merges, a Transpose of the same `perm` is reused, or one is added. `perm_inv` is the inverse of `perm`.
pub fn transpose_input(
    api: &mut Api<'_, '_, '_>,
    node: usize,
    i: usize,
    perm: &[i64],
    perm_inv: &[i64],
) {
    let Some(input) = api.inputs(node).get(i).copied().flatten() else { return };
    // A DequantizeLinear per axis whose axis `perm_inv` does not index cannot be transposed.
    if !can_transpose_input_with_qdq(api, Some(input), perm_inv) {
        return;
    }
    let mut constant = api.get_local_constant(Some(input));
    let mut dq_to_look_past: Option<DqToLookPast> = None;
    let mut constant_dq_input = None;
    if constant.is_none()
        && let Some(dq) = dq_with_const_input_and_single_consumer(api, Some(input))
            .filter(|dq| dq.can_set_transposed_input(perm_inv))
    {
        let dq_input = dq.input0(api);
        constant = api.get_local_constant(dq_input);
        if constant.is_some() {
            constant_dq_input = dq_input;
            dq.disconnect_input0(api);
            dq_to_look_past = Some(dq);
        }
    }
    api.set_input(node, i, None);
    let to_modify = constant_dq_input.unwrap_or(input);
    let mut consumers = api.value_consumers(to_modify);

    // Case 1: a constant whose readers are all known.
    if let Some(constant) = &constant
        && consumers.comprehensive
    {
        let mut reconnect_input = Some(input);
        let mut reconnect_dq = constant_dq_input;
        if constant.num_elements() != 1 {
            if constant.shape.len() == 1 && constant.shape[0] == to_i64(perm.len()) {
                permute_1d_constant(api, node, constant, i, to_modify, perm);
                reconnect_input = None;
            } else {
                if !consumers.nodes.is_empty() {
                    let transpose_inv = make_transpose(api, Some(to_modify), perm_inv);
                    let out = api.first_output(transpose_inv);
                    api.copy_value_info(to_modify, out);
                    replace_value_references(api, &consumers.nodes, to_modify, out);
                }
                api.transpose_initializer(to_modify, perm);
                if let Some(dq) = &mut dq_to_look_past {
                    dq.set_transposed_input(api, to_modify, perm_inv);
                    reconnect_dq = None;
                }
            }
        }
        if let Some(v) = reconnect_input {
            api.set_input(node, i, Some(v));
        }
        if let (Some(v), Some(dq)) = (reconnect_dq, &dq_to_look_past) {
            dq.reconnect_input0(api, v);
        }
        return;
    }

    // Case 2: a Transpose, perhaps behind a DequantizeLinear.
    let mut inp_node = api.producer(Some(input));
    if let Some(p) = inp_node
        && api.op_type(p) == "DequantizeLinear"
        && let Some(info) = quantization_info(api, p).filter(|q| {
            q.mode.is_supported()
                && (q.mode != QuantizationMode::PerAxis
                    || is_axis_in_range_for_perm(q.norm_axis, perm_inv))
        })
    {
        dq_to_look_past = Some(DqToLookPast::new(p, info));
        let dq_input = api.inputs(p)[0];
        inp_node = api.producer(dq_input);
        consumers = dq_input.map(|v| api.value_consumers(v)).unwrap_or_default();
    }
    if let Some(p) = inp_node
        && api.is_op(p, "Transpose", "")
        && let Some(perm2) = perm_attr_if_valid(api, p)
        && perm2.len() == perm.len()
    {
        let pre_transpose = api.inputs(p)[0];
        if perm2 == perm_inv {
            if let Some(dq) = &mut dq_to_look_past {
                if let Some(pre) = pre_transpose {
                    dq.set_transposed_input(api, pre, perm_inv);
                }
                let out = dq.output(api);
                api.set_input(node, i, out);
            } else {
                api.set_input(node, i, pre_transpose);
            }
            if consumers.comprehensive
                && consumers.nodes.len() == usize::from(dq_to_look_past.is_some())
            {
                api.remove_node(p);
            }
            return;
        }
        if dq_to_look_past.is_none() {
            let combined = compose_perm(&perm2, perm);
            let transpose = make_transpose(api, pre_transpose, &combined);
            let out = api.first_output(transpose);
            api.copy_value_info(input, out);
            api.permute_dims(out, perm);
            if consumers.comprehensive && consumers.nodes.is_empty() {
                api.remove_node(p);
            }
            api.set_input(node, i, Some(out));
            return;
        }
    }
    if let Some(dq) = dq_to_look_past.take() {
        inp_node = Some(dq.dq);
        consumers = api.value_consumers(input);
    }

    // Case 3: a Transpose of the same `perm` already reads the value.
    if let Some(&t) = consumers.nodes.iter().find(|&&c| {
        api.is_op(c, "Transpose", "") && perm_attr_if_valid(api, c).as_deref() == Some(perm)
    }) {
        let out = api.outputs(t)[0];
        api.set_input(node, i, out);
        return;
    }

    // Case 4: a new Transpose.
    let transpose = make_transpose(api, Some(input), perm);
    let out = api.first_output(transpose);
    api.copy_value_info(input, out);
    api.permute_dims(out, perm);
    api.set_input(node, i, Some(out));
    if let Some(p) = inp_node
        && api.op_type(p) == "DequantizeLinear"
    {
        make_qdq_node_unit(api, p);
    }
}

/// Unsqueezes inputs `indices` of `node` to rank `target_rank`; false when a rank is not known or is larger.
pub fn normalize_input_ranks(
    ctx: &mut Ctx<'_, '_, '_>,
    node: usize,
    target_rank: usize,
    indices: &[usize],
) -> bool {
    let inputs = ctx.api.inputs(node);
    let mut ranks = Vec::with_capacity(indices.len());
    for &i in indices {
        let Some(shape) = inputs.get(i).copied().flatten().and_then(|v| ctx.api.shape(v)) else {
            return false;
        };
        if shape.len() > target_rank {
            return false;
        }
        ranks.push(shape.len());
    }
    for (k, &rank) in ranks.iter().enumerate() {
        let diff = target_rank - rank;
        if diff > 0 {
            let axes: Vec<i64> = (0..diff).map(to_i64).collect();
            unsqueeze_input(ctx, node, indices[k], &axes);
        }
    }
    true
}

/// Transposes inputs `indices` of `node` by `perm`.
pub fn transpose_inputs(ctx: &mut Ctx<'_, '_, '_>, node: usize, perm: &[i64], indices: &[usize]) {
    let perm_inv = invert_perm(perm);
    for &j in indices {
        transpose_input(&mut ctx.api, node, j, perm, &perm_inv);
    }
}

/// Transposes the first input of `node` by `perm`.
pub fn transpose_first_input(ctx: &mut Ctx<'_, '_, '_>, node: usize, perm: &[i64]) {
    transpose_inputs(ctx, node, perm, &[0]);
}

/// Adds a Transpose by `perm` after output `i` of `node`; the node writes a new value of the shape permuted by
/// `perm_inv` and the Transpose writes the old one. The old value.
pub fn transpose_output(
    api: &mut Api<'_, '_, '_>,
    node: usize,
    i: usize,
    perm: &[i64],
    perm_inv: &[i64],
) -> Option<u32> {
    let transpose = make_transpose(api, None, perm);
    api.move_output(node, i, transpose, 0);
    let new_output = api.outputs(node)[i];
    api.set_input(transpose, 0, new_output);
    let old_output = api.first_output(transpose);
    if let Some(new) = new_output {
        api.copy_value_info(old_output, new);
        api.permute_dims(new, perm_inv);
    }
    Some(old_output)
}

/// Adds a Transpose by `perm` after every output of `node`, unless `perm` changes nothing.
pub fn transpose_outputs(ctx: &mut Ctx<'_, '_, '_>, node: usize, perm: &[i64]) {
    if is_identity_perm(perm) {
        return;
    }
    let perm_inv = invert_perm(perm);
    for j in 0..ctx.api.outputs(node).len() {
        if ctx.api.outputs(node)[j].is_some() {
            transpose_output(&mut ctx.api, node, j, perm, &perm_inv);
        }
    }
}

/// The rank of a value without its dimensions of 1; 5 when not known.
fn estimate_value_rank(api: &Api<'_, '_, '_>, value: u32) -> i64 {
    api.shape(value).map_or(5, |s| to_i64(s.iter().filter(|&&d| d != 1).count()))
}

/// Whether every node that reads the output of a transpose has a handler.
fn can_likely_remove_transpose(api: &Api<'_, '_, '_>, transpose: usize) -> bool {
    let Some(out) = api.outputs(transpose)[0] else { return false };
    let consumers: ValueConsumers = api.value_consumers(out);
    consumers.comprehensive && consumers.nodes.iter().all(|&n| get_handler(api, n).is_some())
}

/// Whether transposing a value costs nothing at run time: a constant weight, or a DequantizeLinear of one the optimizer
/// can change in place.
fn is_constant(api: &Api<'_, '_, '_>, value: u32) -> bool {
    match api.producer(Some(value)) {
        None => api.get_constant(Some(value)).is_some(),
        Some(p) => {
            api.op_type(p) == "DequantizeLinear"
                && dq_with_const_input_and_single_consumer(api, Some(value)).is_some()
        }
    }
}

/// The estimated cost of transposing a value: 0 for a constant, minus its rank when a Transpose before it would
/// cancel, its rank otherwise.
fn estimate_transpose_value_cost(api: &Api<'_, '_, '_>, value: u32, perm_inv: &[i64]) -> i64 {
    if is_constant(api, value) {
        return 0;
    }
    if let Some(mut producer) = api.producer(Some(value)) {
        if api.op_type(producer) == "DequantizeLinear"
            && let Some(dq_input_node) = api.producer(api.inputs(producer)[0])
        {
            if api.op_type(dq_input_node) == "Squeeze" {
                if let Some(s) = api.producer(api.inputs(dq_input_node)[0])
                    && api.op_type(s) == "Transpose"
                {
                    producer = s;
                }
            } else {
                producer = dq_input_node;
            }
        }
        if api.is_op(producer, "Transpose", "")
            && let Some(perm2) = perm_attr_if_valid(api, producer)
        {
            return if perm2 == perm_inv && can_likely_remove_transpose(api, producer) {
                -estimate_value_rank(api, value)
            } else {
                0
            };
        }
    }
    estimate_value_rank(api, value)
}

/// The estimated cost of transposing inputs `indices` of `node`; negative when it pays.
#[must_use]
pub fn estimate_transpose_inputs_cost(
    api: &Api<'_, '_, '_>,
    node: usize,
    perm_inv: &[i64],
    indices: &[usize],
) -> i64 {
    let inputs = api.inputs(node);
    indices
        .iter()
        .filter_map(|&j| inputs.get(j).copied().flatten())
        .map(|v| estimate_transpose_value_cost(api, v, perm_inv))
        .sum()
}
