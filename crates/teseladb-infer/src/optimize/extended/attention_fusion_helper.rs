// Origin: 5a195e6dcb7758717825685f49b0abe28bb8ec6a2a57b84663bbd3a912c80189
//! The matching of the subgraphs around an attention that the attention fusion shares (026 FR-126), from the
//! original's `AttentionFusionHelper`: the `Gemm` subgraph of a GPT model, its unidirectional mask, its past state, the
//! input mask of an encoder and the checks of the paths of q, k and v. [`fuse_gpt_attention`] fuses the attention of a
//! GPT model.

use std::collections::BTreeMap;

use super::utils::{
    first_child_by_type, input_at, ints_attribute, is_full_shape_node,
    is_initialized_with_expected_value, is_initializer, is_initializer_with_expected_int,
    is_initializer_with_expected_value, new_node, output0, scalar_initializer_f32, standard_opset,
    tensor_from_initializer, validate_shape, value_dims,
};
use crate::model::{AttrValue, Attribute, ValueType, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::graph_edit::{
    EdgeEndToMatch, Editor, is_attribute_with_expected_value,
    is_supported_optype_version_and_domain, weight_f64s,
};
use crate::tensor::{DataType, Dim, SymbolicShape};

pub(super) const DOMAIN: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;
pub(super) const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;

pub(super) const TRANSPOSE: &[i64] = &[1, 13, 21, 23, 24, 25];
pub(super) const RESHAPE: &[i64] = &[5, 13, 14, 19, 21, 23, 24, 25];
pub(super) const BINARY: &[i64] = &[7, 13, 14];
pub(super) const MATMUL: &[i64] = &[1, 9, 13];
pub(super) const LAYER_NORM: &[i64] = &[1, 17];
pub(super) const CONCAT: &[i64] = &[4, 11, 13];
pub(super) const UNSQUEEZE: &[i64] = &[1, 11, 13, 21, 23, 24, 25];
pub(super) const SHAPE: &[i64] = &[1, 13, 15, 19, 21, 23, 24, 25];
pub(super) const GATHER: &[i64] = &[1, 11, 13];
pub(super) const SOFTMAX: &[i64] = &[1, 11, 13];
const GEMM: &[i64] = &[9, 11, 13];
const SLICE: &[i64] = &[1, 10, 11, 13];
const SLICE_10: &[i64] = &[10, 11, 13];
const SPLIT: &[i64] = &[2, 11, 13, 18];
const WHERE: &[i64] = &[9, 16];
const CAST: &[i64] = &[9, 13, 19, 21, 23, 24, 25];
/// The value the original's masks fill with when the graph gives none.
pub(super) const DEFAULT_MASK_FILTER_VALUE: f32 = -10000.0;
/// The `INT_MAX` of the original's checks of the ends of a `Slice`.
const INT_MAX: i64 = i32::MAX as i64;
/// The `to` of a `Cast` to 32-bit integers.
const INT32_CODE: i64 = 6;

/// A step of a path of the standard domain.
pub(super) const fn step(
    src_arg_index: usize,
    dst_arg_index: usize,
    op_type: &'static str,
    versions: &'static [i64],
) -> EdgeEndToMatch {
    EdgeEndToMatch { src_arg_index, dst_arg_index, op_type, versions, domain: DOMAIN }
}

/// Whether a node is operator `op` of the standard domain of one of `versions`.
pub(super) fn is_op(graph: &Editor, node: usize, op: &str, versions: &[i64]) -> bool {
    graph
        .node(node)
        .is_some_and(|n| is_supported_optype_version_and_domain(n, op, versions, DOMAIN))
}

/// Whether a node writes no graph output and has `n` edges out.
pub(super) fn edges_out(graph: &Editor, node: usize, n: usize) -> bool {
    graph.check_output_edges(node, n)
}

/// Whether an attribute of integers of a node is `expected`.
pub(super) fn has_ints(graph: &Editor, node: usize, name: &str, expected: &[i64]) -> bool {
    graph.node(node).and_then(|n| ints_attribute(n, name)).is_some_and(|v| v == expected)
}

/// The number of inputs of a node.
pub(super) fn input_count(graph: &Editor, node: usize) -> usize {
    graph.node(node).map_or(0, |n| n.inputs.len())
}

/// The original's `MatchGemmResult`.
pub(super) struct MatchGemmResult {
    /// The `Gemm`.
    pub(super) gemm: usize,
    /// The node of the subgraph that reads its input.
    pub(super) input_node: usize,
    /// All its nodes.
    pub(super) node_indices: Vec<usize>,
}

/// The original's `CheckSliceParameters`: the inputs of a `Slice` hold the expected values; an expected value of
/// `INT_MAX` or more asks for an end of at least `INT_MAX`.
fn check_slice_parameters(
    graph: &Editor,
    weights: &[Weight<'_>],
    slice: usize,
    input_indices: &[usize],
    expected: &[i64],
) -> bool {
    let Some(&last) = input_indices.last() else { return false };
    if input_count(graph, slice) <= last {
        return false;
    }
    input_indices.iter().zip(expected).all(|(&i, &e)| {
        let input = input_at(graph, slice, i);
        if e >= INT_MAX {
            tensor_from_initializer(graph, weights, input)
                .is_some_and(|ends| ends.len() == 1 && ends[0] >= INT_MAX)
        } else {
            is_initializer_with_expected_int(graph, weights, input, e)
        }
    })
}

/// Whether an `Unsqueeze` has the single axis `axis` in its attribute.
fn has_single_axis(graph: &Editor, node: usize, axis: i64) -> bool {
    has_ints(graph, node, "axes", &[axis])
}

/// The original's `MatchGemmSubgraph`: the `Gemm` between two `Reshape` nodes whose shapes come from the input of the
/// subgraph, read by `node_after_gemm_reshape` at `dst_arg_index`. With `use_shared_node`, one `Shape` feeds the three
/// paths.
pub(super) fn match_gemm_subgraph(
    graph: &Editor,
    weights: &[Weight<'_>],
    node_after_gemm_reshape: usize,
    dst_arg_index: usize,
    use_shared_node: bool,
) -> Option<MatchGemmResult> {
    let parent_path = [
        step(0, dst_arg_index, "Reshape", RESHAPE),
        step(0, 0, "Gemm", GEMM),
        step(0, 0, "Reshape", RESHAPE),
        step(0, 1, "Concat", CONCAT),
        step(0, 1, "Unsqueeze", UNSQUEEZE),
        step(0, 0, "Squeeze", UNSQUEEZE),
        step(0, 0, "Slice", SLICE),
        step(0, 0, "Shape", SHAPE),
    ];
    let path = graph.find_path(node_after_gemm_reshape, true, &parent_path)?;
    let [
        reshape_after_gemm,
        gemm,
        reshape_before_gemm,
        concat,
        unsqueeze,
        squeeze,
        slice,
        shape_before_slice,
    ] = path[..]
    else {
        return None;
    };
    if !graph.node(shape_before_slice).is_some_and(is_full_shape_node) {
        return None;
    }
    let subgraph_input = input_at(graph, shape_before_slice, 0);
    if input_at(graph, reshape_before_gemm, 0) != subgraph_input {
        return None;
    }
    let single = [slice, squeeze, unsqueeze, concat, reshape_before_gemm, gemm, reshape_after_gemm];
    if !edges_out(graph, shape_before_slice, if use_shared_node { 3 } else { 1 })
        || !single.iter().all(|&n| edges_out(graph, n, 1))
    {
        return None;
    }
    if input_count(graph, gemm) != 3 {
        return None;
    }
    let bias = input_at(graph, gemm, 2);
    if !is_initializer(graph, bias) {
        return None;
    }
    let bias_size = match value_dims(graph, bias)?.as_slice() {
        [Dim::Value(v)] => i64::try_from(*v).ok()?,
        _ => return None,
    };
    if !check_slice_parameters(graph, weights, slice, &[1, 2, 3], &[-1, INT_MAX, 0])
        || !is_initializer_with_expected_int(graph, weights, input_at(graph, concat, 0), -1)
    {
        return None;
    }
    let concat_after_gather =
        graph.find_path(reshape_after_gemm, true, &[step(0, 1, "Concat", CONCAT)])?[0];
    if input_count(graph, concat_after_gather) != 3
        || !edges_out(graph, concat_after_gather, 1)
        || !is_initializer_with_expected_int(
            graph,
            weights,
            input_at(graph, concat_after_gather, 2),
            bias_size,
        )
    {
        return None;
    }
    let mut node_indices = Vec::with_capacity(15);
    for i in 0..2_usize {
        let gather_path = [
            step(0, i, "Unsqueeze", UNSQUEEZE),
            step(0, 0, "Gather", GATHER),
            step(0, 0, "Shape", SHAPE),
        ];
        let p = graph.find_path(concat_after_gather, true, &gather_path)?;
        let (unsqueeze_after_gather, gather, shape) = (p[0], p[1], p[2]);
        if !edges_out(graph, unsqueeze_after_gather, 1)
            || !edges_out(graph, gather, 1)
            || (!edges_out(graph, shape, 1) && !use_shared_node)
        {
            return None;
        }
        node_indices.extend([unsqueeze_after_gather, gather]);
        if use_shared_node {
            if shape != shape_before_slice {
                return None;
            }
        } else {
            node_indices.push(shape);
        }
        if input_at(graph, shape, 0) != subgraph_input
            || !has_single_axis(graph, unsqueeze_after_gather, 0)
            || !graph.node(gather).is_some_and(|n| is_attribute_with_expected_value(n, "axis", 0))
            || !is_initializer_with_expected_int(
                graph,
                weights,
                input_at(graph, gather, 1),
                i64::try_from(i).ok()?,
            )
        {
            return None;
        }
    }
    node_indices.extend([
        reshape_after_gemm,
        gemm,
        reshape_before_gemm,
        concat,
        unsqueeze,
        squeeze,
        slice,
        shape_before_slice,
        concat_after_gather,
    ]);
    Some(MatchGemmResult { gemm, input_node: shape_before_slice, node_indices })
}

/// The original's `ValidateGemmInitializer`: the constant weights of a `Gemm` of `hidden_size` columns, or three times
/// as many before the split of q, k and v.
pub(super) fn validate_gemm_initializer(
    graph: &Editor,
    gemm: usize,
    hidden_size: i64,
    is_before_split: bool,
) -> bool {
    let bias = input_at(graph, gemm, 2);
    let weights = input_at(graph, gemm, 1);
    let bias_length = if is_before_split { 3 } else { 1 } * hidden_size;
    is_initializer(graph, bias)
        && validate_shape(graph, bias, &[bias_length])
        && is_initializer(graph, weights)
        && validate_shape(graph, weights, &[hidden_size, bias_length])
}

/// The original's `MatchUnidirMaskResult`.
pub(super) struct MatchUnidirMaskResult {
    /// The `Div` the subgraph starts from.
    pub(super) div_node: usize,
    /// Whether the mask is unidirectional.
    pub(super) is_unidirectional: bool,
    /// The value it fills with.
    pub(super) mask_filter_value: f32,
    /// Its nodes.
    pub(super) node_indices: Vec<usize>,
}

/// The original's `ValidateUnidirMask` of the data: `Some(unidirectional)` when a mask of `w` by `w` is lower
/// triangular or all ones.
fn validate_unidir_mask_data(data: &[f64], w: usize) -> Option<bool> {
    if data.len() != w * w {
        return None;
    }
    let mut is_one = true;
    let mut is_unidirectional = true;
    for i in 0..w {
        for j in 0..w {
            let v = data[i * w + j];
            if v != 1.0 {
                is_one = false;
            }
            if v != if i >= j { 1.0 } else { 0.0 } {
                is_unidirectional = false;
            }
        }
    }
    (is_unidirectional || is_one).then_some(is_unidirectional)
}

/// The original's `ValidateUnidirMask`: a constant mask of 1x1xWxW of bytes or single precision, lower triangular or
/// all ones; `Some(unidirectional)`.
fn validate_unidir_mask(graph: &Editor, weights: &[Weight<'_>], mask: Option<u32>) -> Option<bool> {
    if !is_initializer(graph, mask) {
        return None;
    }
    let w = match value_dims(graph, mask)?.as_slice() {
        [Dim::Value(1), Dim::Value(1), Dim::Value(a), Dim::Value(b)] if a == b => *a,
        _ => return None,
    };
    let tensor = graph.initializer_tensor(mask?)?;
    let weight = weights.get(tensor as usize)?;
    if weight.dtype != DataType::U8 && weight.dtype != DataType::F32 {
        return None;
    }
    validate_unidir_mask_data(&weight_f64s(weight), w)
}

/// The original's `MatchUnidirMaskSubgraph`: the `Where` of a lower triangular mask between the `Div` of q and k and
/// the `Add` or `Softmax` after it, with the slices of the mask from the shapes of that `Div`.
pub(super) fn match_unidir_mask_subgraph(
    graph: &Editor,
    weights: &[Weight<'_>],
    add_node: usize,
    use_shared_node: bool,
) -> Option<MatchUnidirMaskResult> {
    let root = graph.find_path(
        add_node,
        true,
        &[step(0, 0, "Where", WHERE), step(0, 1, "Div", BINARY)],
    )?;
    let (where_node, div_node) = (root[0], root[1]);
    let mask_filter_value =
        scalar_initializer_f32(graph, weights, input_at(graph, where_node, 2), true)?;
    let path1 = [
        step(0, 0, "Cast", CAST),
        step(0, 0, "Slice", SLICE_10),
        step(0, 0, "Slice", SLICE_10),
        step(0, 1, "Unsqueeze", UNSQUEEZE),
        step(0, 0, "Sub", BINARY),
        step(0, 0, "Squeeze", UNSQUEEZE),
        step(0, 0, "Slice", SLICE_10),
        step(0, 0, "Shape", SHAPE),
    ];
    let p = graph.find_path(where_node, true, &path1)?;
    let [cast, last_slice, mask_slice, unsqueeze1, sub, squeeze1, slice1, shape1] = p[..] else {
        return None;
    };
    let shared = |a: usize, b: usize| if use_shared_node { a } else { b };
    let ones = [where_node, cast, last_slice, mask_slice, unsqueeze1, sub, slice1];
    if !ones.iter().all(|&n| edges_out(graph, n, 1))
        || !edges_out(graph, squeeze1, shared(2, 3))
        || !edges_out(graph, shape1, shared(2, 1))
    {
        return None;
    }
    let div_output = output0(graph, div_node);
    if div_output != input_at(graph, shape1, 0)
        || !check_slice_parameters(graph, weights, last_slice, &[1, 3, 4], &[0, 3, 1])
        || !check_slice_parameters(graph, weights, mask_slice, &[3, 4], &[2, 1])
    {
        return None;
    }
    let is_unidirectional = validate_unidir_mask(graph, weights, input_at(graph, mask_slice, 0))?;
    if !check_slice_parameters(graph, weights, slice1, &[1, 2, 3], &[-1, INT_MAX, 0]) {
        return None;
    }
    let ends_path = [step(0, 2, "Unsqueeze", UNSQUEEZE), step(0, 0, "Squeeze", UNSQUEEZE)];
    let p2 = graph.find_path(last_slice, true, &ends_path)?;
    if p2[1] != squeeze1 {
        return None;
    }
    let unsqueeze2 = p2[0];
    if !edges_out(graph, unsqueeze2, shared(2, 1)) {
        return None;
    }
    let p3 = graph.find_path(mask_slice, true, &ends_path)?;
    if p3[1] != squeeze1 {
        return None;
    }
    let unsqueeze3 = p3[0];
    if !edges_out(graph, unsqueeze3, shared(2, 1)) {
        return None;
    }
    let path4 = [
        step(0, 1, "Squeeze", UNSQUEEZE),
        step(0, 0, "Slice", SLICE_10),
        step(0, 0, "Shape", SHAPE),
    ];
    let p4 = graph.find_path(sub, true, &path4)?;
    let (squeeze2, slice2, shape2) = (p4[0], p4[1], p4[2]);
    if div_output != input_at(graph, shape2, 0)
        || !edges_out(graph, squeeze2, 1)
        || !edges_out(graph, slice2, 1)
        || !edges_out(graph, shape2, shared(2, 1))
        || !check_slice_parameters(graph, weights, slice2, &[1, 2, 3], &[-2, -1, 0])
        || (use_shared_node && (shape1 != shape2 || unsqueeze2 != unsqueeze3))
    {
        return None;
    }
    let mut node_indices = vec![
        where_node, cast, last_slice, mask_slice, unsqueeze1, sub, squeeze1, slice1, shape1,
        unsqueeze2, squeeze2, slice2,
    ];
    if !use_shared_node {
        node_indices.extend([unsqueeze3, shape2]);
    }
    Some(MatchUnidirMaskResult { div_node, is_unidirectional, mask_filter_value, node_indices })
}

/// The nodes of an input mask of the original's `AttentionMaskNodes`.
pub(super) struct InputMask {
    pub(super) add: usize,
    pub(super) mul: usize,
    pub(super) sub: usize,
    /// The optional `Cast`.
    pub(super) cast: Option<usize>,
    pub(super) unsqueeze_2: usize,
    pub(super) unsqueeze_1: usize,
}

/// The original's `AttentionMaskNodes`: the `Softmax`, and the nodes of the input mask when there is one.
pub(super) struct AttentionMaskNodes {
    pub(super) softmax: usize,
    pub(super) mask: Option<InputMask>,
    pub(super) mask_filter_value: f32,
}

/// The original's `AttentionMaskNodesDistilBert`.
pub(super) struct AttentionMaskNodesDistilBert {
    pub(super) softmax: usize,
    pub(super) where_node: usize,
    pub(super) expand: usize,
    pub(super) reshape: usize,
    pub(super) equal: usize,
    pub(super) shape: usize,
}

/// The original's `SetMaskNodesToRemove`: the nodes of the mask that go with the fusion; those of the input mask only
/// when its `Mul` has no other reader.
pub(super) fn set_mask_nodes_to_remove(
    graph: &Editor,
    mask_nodes: &AttentionMaskNodes,
    nodes_to_remove: &mut Vec<usize>,
) {
    nodes_to_remove.push(mask_nodes.softmax);
    let Some(mask) = &mask_nodes.mask else { return };
    nodes_to_remove.push(mask.add);
    if edges_out(graph, mask.mul, 1) {
        nodes_to_remove.extend([mask.mul, mask.sub]);
        nodes_to_remove.extend(mask.cast);
        nodes_to_remove.extend([mask.unsqueeze_2, mask.unsqueeze_1]);
    }
}

/// The original's `SetMaskNodesToRemove` of the mask of a distilled encoder.
pub(super) fn set_distil_bert_mask_nodes_to_remove(
    mask_nodes: &AttentionMaskNodesDistilBert,
    nodes_to_remove: &mut Vec<usize>,
) {
    nodes_to_remove.extend([
        mask_nodes.softmax,
        mask_nodes.where_node,
        mask_nodes.expand,
        mask_nodes.reshape,
        mask_nodes.equal,
        mask_nodes.shape,
    ]);
}

/// The original's `MatchInputMaskSubgraph`: `Unsqueeze(axes=1)`, `Unsqueeze(axes=2)`, an optional `Cast`,
/// `Sub(1, *)`, `Mul(*, filter)`, `Add` and `Softmax` before the `MatMul` of q·k and v. With `is_input_mask_optional`,
/// a `Softmax` right after the `Where` of a unidirectional mask matches without an input mask.
pub(super) fn match_input_mask_subgraph(
    graph: &Editor,
    weights: &[Weight<'_>],
    qkv_matmul: usize,
    is_input_mask_optional: bool,
) -> Option<AttentionMaskNodes> {
    let softmax = graph.find_path(qkv_matmul, true, &[step(0, 0, "Softmax", SOFTMAX)])?[0];
    if !edges_out(graph, softmax, 1) {
        return None;
    }
    if is_input_mask_optional
        && graph
            .input_node(softmax, 0)
            .and_then(|p| graph.node(p))
            .is_some_and(|p| p.op_type == "Where")
    {
        return Some(AttentionMaskNodes {
            softmax,
            mask: None,
            mask_filter_value: DEFAULT_MASK_FILTER_VALUE,
        });
    }
    let mask_path =
        [step(0, 0, "Add", BINARY), step(0, 1, "Mul", BINARY), step(0, 0, "Sub", BINARY)];
    let p = graph.find_path(softmax, true, &mask_path)?;
    let (add, mul, sub) = (p[0], p[1], p[2]);
    let format_1 = [
        step(0, 1, "Cast", &[9]),
        step(0, 0, "Unsqueeze", &[1, 11]),
        step(0, 0, "Unsqueeze", &[1, 11]),
    ];
    let format_2 = [step(0, 1, "Unsqueeze", &[1, 11]), step(0, 0, "Unsqueeze", &[1, 11])];
    let (cast, unsqueeze_2, unsqueeze_1) = if let Some(f) = graph.find_path(sub, true, &format_1) {
        (Some(f[0]), f[1], f[2])
    } else {
        let f = graph.find_path(sub, true, &format_2)?;
        (None, f[0], f[1])
    };
    if !edges_out(graph, add, 1)
        || !edges_out(graph, sub, 1)
        || cast.is_some_and(|c| !edges_out(graph, c, 1))
        || !edges_out(graph, unsqueeze_2, 1)
        || !edges_out(graph, unsqueeze_1, 1)
        || !graph.node(softmax).is_some_and(|n| is_attribute_with_expected_value(n, "axis", 3))
        || !has_single_axis(graph, unsqueeze_1, 1)
        || !has_single_axis(graph, unsqueeze_2, 2)
        || !is_initialized_with_expected_value(graph, weights, input_at(graph, sub, 0), 1.0)
    {
        return None;
    }
    let mask_filter_value = scalar_initializer_f32(graph, weights, input_at(graph, mul, 1), false)?;
    Some(AttentionMaskNodes {
        softmax,
        mask: Some(InputMask { add, mul, sub, cast, unsqueeze_2, unsqueeze_1 }),
        mask_filter_value,
    })
}

/// The original's `MatchInputMaskSubgraph` of a distilled encoder: `Equal(mask, 0)`, `Reshape`, `Expand` to the shape
/// of q·k and `Where(*, -inf, q·k)` before the `Softmax`. `record_node_idx` is the `Unsqueeze` the check of path v
/// recorded.
pub(super) fn match_input_mask_subgraph_distil_bert(
    graph: &Editor,
    weights: &[Weight<'_>],
    layer_norm: usize,
    qkv_matmul: usize,
    record_node_idx: Option<usize>,
) -> Option<AttentionMaskNodesDistilBert> {
    let mask_path = [
        step(0, 0, "Softmax", SOFTMAX),
        step(0, 0, "Where", &[9]),
        step(0, 0, "Expand", &[8, 13]),
        step(0, 0, "Reshape", &[1, 5, 13]),
        step(0, 0, "Equal", &[1, 7, 11, 13]),
    ];
    let p = graph.find_path(qkv_matmul, true, &mask_path)?;
    let [softmax, where_node, expand, reshape, equal] = p[..] else { return None };
    if ![softmax, where_node, expand, reshape, equal].iter().all(|&n| edges_out(graph, n, 1))
        || !graph.node(softmax).is_some_and(|n| is_attribute_with_expected_value(n, "axis", 3))
        || !is_initializer_with_expected_value(
            graph,
            weights,
            input_at(graph, where_node, 1),
            f32::NEG_INFINITY,
        )
    {
        return None;
    }
    let sp = graph.find_path(
        expand,
        true,
        &[step(0, 1, "Shape", SHAPE), step(0, 0, "MatMul", MATMUL)],
    )?;
    let (shape, qk_matmul) = (sp[0], sp[1]);
    // The `Shape` of the expansion goes with the fusion: the `Expand` is its only reader.
    if graph.input_node(where_node, 2)? != qk_matmul
        || !edges_out(graph, shape, 1)
        || !is_initializer_with_expected_value(graph, weights, input_at(graph, equal, 1), 0.0)
    {
        return None;
    }
    let path_1 = [
        step(0, 1, "Concat", CONCAT),
        step(0, 0, "Unsqueeze", UNSQUEEZE),
        step(0, 0, "Gather", GATHER),
        step(0, 0, "Shape", SHAPE),
    ];
    let p1 = graph.find_path(reshape, true, &path_1)?;
    let (concat, unsqueeze_1, gather_1, shape_1) = (p1[0], p1[1], p1[2], p1[3]);
    if record_node_idx != Some(unsqueeze_1) {
        return None;
    }
    let path_2 = [
        step(0, 3, "Unsqueeze", UNSQUEEZE),
        step(0, 0, "Gather", GATHER),
        step(0, 0, "Shape", SHAPE),
    ];
    let p2 = graph.find_path(concat, true, &path_2)?;
    let (gather_2, shape_2) = (p2[1], p2[2]);
    if !is_initializer_with_expected_int(graph, weights, input_at(graph, gather_1, 1), 0)
        || !is_initializer_with_expected_int(graph, weights, input_at(graph, gather_2, 1), 1)
        || input_count(graph, shape_1) != 1
        || input_count(graph, shape_2) != 1
    {
        return None;
    }
    let root = input_at(graph, shape_1, 0);
    if root != input_at(graph, shape_2, 0)
        || graph.node(layer_norm).is_none_or(|n| n.outputs.is_empty())
        || root != output0(graph, layer_norm)
        || input_count(graph, concat) != 4
    {
        return None;
    }
    let is_one = |i: usize| {
        tensor_from_initializer(graph, weights, input_at(graph, concat, i))
            .is_some_and(|v| v == [1])
    };
    if !is_one(1) || !is_one(2) {
        return None;
    }
    Some(AttentionMaskNodesDistilBert { softmax, where_node, expand, reshape, equal, shape })
}

/// The original's `MatchPastResult`.
struct MatchPastResult {
    past: Option<u32>,
    present: Option<u32>,
    node_indices: Vec<usize>,
}

/// Whether a `Transpose` swaps the last two of four axes.
fn swaps_last_two(graph: &Editor, node: usize) -> bool {
    has_ints(graph, node, "perm", &[0, 1, 3, 2])
}

/// The original's `MatchPastSubgraph`: the past of k and v gathered from the past state, concatenated with the new k
/// and v and stacked again into the present state.
fn match_past_subgraph(
    graph: &Editor,
    weights: &[Weight<'_>],
    k_concat: usize,
    v_concat: usize,
    transpose_optimized_pattern: bool,
) -> Option<MatchPastResult> {
    let past_k_path: &[EdgeEndToMatch] = if transpose_optimized_pattern {
        &[step(0, 0, "Gather", GATHER)]
    } else {
        &[step(0, 0, "Transpose", TRANSPOSE), step(0, 0, "Gather", GATHER)]
    };
    let p = graph.find_path(k_concat, true, past_k_path)?;
    let (past_k_transpose, past_k_gather) =
        if transpose_optimized_pattern { (None, p[0]) } else { (Some(p[0]), p[1]) };
    let present_k_path: &[EdgeEndToMatch] = if transpose_optimized_pattern {
        &[step(0, 0, "Unsqueeze", UNSQUEEZE), step(0, 0, "Concat", CONCAT)]
    } else {
        &[
            step(0, 0, "Transpose", TRANSPOSE),
            step(0, 0, "Unsqueeze", UNSQUEEZE),
            step(0, 0, "Concat", CONCAT),
        ]
    };
    let p = graph.find_path(k_concat, false, present_k_path)?;
    let (present_k_transpose, present_k_unsqueeze, present_concat) =
        if transpose_optimized_pattern { (None, p[0], p[1]) } else { (Some(p[0]), p[1], p[2]) };
    let v_path = [
        step(0, 1, "Unsqueeze", UNSQUEEZE),
        step(0, 0, "Concat", CONCAT),
        step(0, 0, "Gather", GATHER),
    ];
    let p = graph.find_path(present_concat, true, &v_path)?;
    let (present_v_unsqueeze, past_v_concat, past_v_gather) = (p[0], p[1], p[2]);
    if past_v_concat != v_concat {
        return None;
    }
    let transposes = [past_k_transpose, present_k_transpose];
    if transposes.iter().flatten().any(|&t| !swaps_last_two(graph, t))
        || !has_single_axis(graph, present_k_unsqueeze, 0)
        || !has_single_axis(graph, present_v_unsqueeze, 0)
        || !is_initializer_with_expected_int(graph, weights, input_at(graph, past_v_gather, 1), 1)
        || !is_initializer_with_expected_int(graph, weights, input_at(graph, past_k_gather, 1), 0)
        || input_at(graph, past_v_gather, 0) != input_at(graph, past_k_gather, 0)
    {
        return None;
    }
    let singles = [past_k_gather, present_k_unsqueeze, present_v_unsqueeze, past_v_gather];
    if !edges_out(graph, k_concat, 2)
        || transposes.iter().flatten().any(|&t| !edges_out(graph, t, 1))
        || !singles.iter().all(|&n| edges_out(graph, n, 1))
        || !graph.output_edges(present_concat).is_empty()
        || !edges_out(graph, past_v_concat, 2)
    {
        return None;
    }
    let mut node_indices = vec![
        k_concat,
        past_k_gather,
        present_k_unsqueeze,
        present_concat,
        present_v_unsqueeze,
        past_v_concat,
        past_v_gather,
    ];
    node_indices.extend(transposes.iter().flatten());
    Some(MatchPastResult {
        past: input_at(graph, past_v_gather, 0),
        present: output0(graph, present_concat),
        node_indices,
    })
}

/// The original's `CheckDistilBertReshapeShape`: the shape of the last `Reshape` is a `Concat` of a size, -1 and the
/// hidden size; the `Unsqueeze` of its first input, to check with the mask.
fn check_distil_bert_reshape_shape(
    graph: &Editor,
    weights: &[Weight<'_>],
    reshape: usize,
    hidden_size: i64,
) -> Option<usize> {
    let concat = graph.input_node(reshape, 1)?;
    if graph.node(concat).is_none_or(|n| n.op_type != "Concat") || input_count(graph, concat) != 3 {
        return None;
    }
    let p = graph.find_path(
        reshape,
        true,
        &[step(0, 1, "Concat", CONCAT), step(0, 0, "Unsqueeze", UNSQUEEZE)],
    )?;
    let record = p[1];
    let value = |i: usize| tensor_from_initializer(graph, weights, input_at(graph, concat, i));
    (value(1)? == [-1] && value(2)? == [hidden_size]).then_some(record)
}

/// Whether a `Transpose` swaps the middle two of four axes.
fn swaps_middle_two(graph: &Editor, node: usize) -> bool {
    has_ints(graph, node, "perm", &[0, 2, 1, 3])
}

/// The heads, their size and the `Unsqueeze` recorded for a distilled encoder that the original's `CheckNodesInPathV`
/// finds.
pub(super) struct PathV {
    pub(super) num_heads: i64,
    pub(super) head_size: i64,
    pub(super) record_node_idx: Option<usize>,
}

/// The nodes of path v of the original's `CheckNodesInPathV`.
#[derive(Clone, Copy)]
pub(super) struct PathVNodes {
    pub(super) reshape: usize,
    pub(super) transpose: usize,
    pub(super) qkv_matmul: usize,
    pub(super) v_transpose: usize,
    pub(super) v_reshape: usize,
}

/// The original's `CheckNodesInPathV`: the shapes of the reshapes of v and of the output and the permutations of path
/// v. `num_heads` and `head_size` are those known so far: 0 when unknown, a `head_size` below 0 asks for a reshape
/// of v whose last size is -1.
pub(super) fn check_nodes_in_path_v(
    graph: &Editor,
    weights: &[Weight<'_>],
    nodes: &PathVNodes,
    num_heads: i64,
    head_size: i64,
    hidden_size: i64,
) -> Option<PathV> {
    let PathVNodes { reshape, transpose, qkv_matmul, v_transpose, v_reshape } = *nodes;
    if ![transpose, qkv_matmul, v_transpose, v_reshape].iter().all(|&n| edges_out(graph, n, 1))
        || !swaps_middle_two(graph, transpose)
        || !swaps_middle_two(graph, v_transpose)
    {
        return None;
    }
    // The original compares the head size with the product of the heads and the head size here.
    if num_heads > 0 && head_size > 0 && head_size != num_heads * head_size {
        return None;
    }
    let v_shape = tensor_from_initializer(graph, weights, input_at(graph, v_reshape, 1))?;
    let &[v0, v1, v2, v3] = v_shape.as_slice() else { return None };
    if v0 != 0
        || (v1 != 0 && v1 != -1)
        || v2 <= 0
        || v2 > hidden_size
        || (head_size < 0 && v3 != -1)
        || (head_size == 0 && v2 * v3 != hidden_size)
    {
        return None;
    }
    let (num_heads, head_size) = (v2, v3);
    let Some(shape) = tensor_from_initializer(graph, weights, input_at(graph, reshape, 1)) else {
        let record = check_distil_bert_reshape_shape(graph, weights, reshape, hidden_size)?;
        return Some(PathV { num_heads, head_size, record_node_idx: Some(record) });
    };
    match shape.as_slice() {
        &[0, 0, last] if last == num_heads * head_size || last == -1 => {
            Some(PathV { num_heads, head_size, record_node_idx: None })
        }
        _ => None,
    }
}

/// The original's `CheckNodesInPathQ`: the reshape of q to the heads, the `Div` by the square root of the head size
/// and the permutation of q.
pub(super) fn check_nodes_in_path_q(
    graph: &Editor,
    weights: &[Weight<'_>],
    qk_div: usize,
    q_reshape: usize,
    q_transpose: usize,
    num_heads: i64,
    head_size: i64,
) -> bool {
    if !only_internal(graph, q_reshape) || !only_internal(graph, q_transpose) {
        return false;
    }
    if !reshapes_to_heads(graph, weights, q_reshape, num_heads, head_size) {
        return false;
    }
    // A head size of -1 (a GPT reshape of v to `(0, 0, N, -1)`) gives NaN, which the original's comparison takes as
    // a match.
    let expected = (head_size as f32).sqrt();
    is_initialized_with_expected_value(graph, weights, input_at(graph, qk_div, 1), expected)
        && swaps_middle_two(graph, q_transpose)
}

/// Whether one node alone reads node `node` and none of its outputs is a graph output, as the original's checks of
/// `GetOutputEdgesCount() != 1 || NodeProducesGraphOutput`.
pub(super) fn only_internal(graph: &Editor, node: usize) -> bool {
    graph.output_edges(node).len() == 1 && !graph.node_produces_graph_output(node)
}

/// Whether a `Reshape` takes its input to `(0, 0 or -1, num_heads, head_size)`.
fn reshapes_to_heads(
    graph: &Editor,
    weights: &[Weight<'_>],
    reshape: usize,
    num_heads: i64,
    head_size: i64,
) -> bool {
    tensor_from_initializer(graph, weights, input_at(graph, reshape, 1)).is_some_and(|s| {
        matches!(s.as_slice(), &[0, d1, n, h] if (d1 == 0 || d1 == -1) && n == num_heads && h == head_size)
    })
}

/// The original's `CheckNodesInPathK`: the permutation of k, `(0, 2, 3, 1)`, or `(0, 2, 1, 3)` when the transpose
/// optimizer moved a transpose, and the reshape of k to the heads.
pub(super) fn check_nodes_in_path_k(
    graph: &Editor,
    weights: &[Weight<'_>],
    k_reshape: usize,
    k_transpose: usize,
    num_heads: i64,
    head_size: i64,
    transpose_optimized_pattern: bool,
) -> bool {
    if !only_internal(graph, k_reshape) || !only_internal(graph, k_transpose) {
        return false;
    }
    let Some(perm) = graph.node(k_transpose).and_then(|n| ints_attribute(n, "perm")) else {
        return false;
    };
    let expected: [i64; 4] = if transpose_optimized_pattern { [0, 2, 1, 3] } else { [0, 2, 3, 1] };
    perm == expected && reshapes_to_heads(graph, weights, k_reshape, num_heads, head_size)
}

/// The original's `CastMaskToInt32`: a `Cast` of the mask to 32-bit integers; its output.
pub(super) fn cast_mask_to_int32(graph: &mut Editor, mask_input: u32) -> u32 {
    let dims = match value_dims(graph, Some(mask_input)) {
        Some(d) if d.len() == 2 => d,
        _ => vec![Dim::Param(String::new()), Dim::Param(String::new())],
    };
    let shape = SymbolicShape::new(dims).ok();
    let cast32 = graph.add_value("Mask_Int32", Some(ValueType { dtype: DataType::I32, shape }));
    let name = graph.generate_node_name("MaskCast");
    let mut node = new_node(name, DOMAIN, standard_opset(graph), "Cast", vec![Some(mask_input)]);
    node.attributes.push(Attribute { name: "to".to_string(), value: AttrValue::Int(INT32_CODE) });
    node.outputs = vec![Some(cast32)];
    graph.add_node(node);
    cast32
}

/// The original's `GetOrCreateMaskInt32`: the cast of a mask to 32-bit integers, made once per mask.
fn get_or_create_mask_int32(
    graph: &mut Editor,
    mask_input: u32,
    mask_int32_map: &mut BTreeMap<u32, u32>,
) -> u32 {
    if let Some(&cast) = mask_int32_map.get(&mask_input) {
        return cast;
    }
    let cast = cast_mask_to_int32(graph, mask_input);
    mask_int32_map.insert(mask_input, cast);
    cast
}

/// The nodes of a GPT attention that the original's `FuseGptAttention` matches before it fuses them.
struct GptMatch {
    gemm0: MatchGemmResult,
    path_v: PathVNodes,
    v_split: usize,
    num_heads: i64,
    mask_nodes: AttentionMaskNodes,
    unidir: MatchUnidirMaskResult,
    /// The `Div` of q·k, the `MatMul` of q and k, and the transpose and reshape of q.
    q_nodes: [usize; 4],
    /// The transpose and reshape of k.
    k_nodes: [usize; 2],
    past: Option<MatchPastResult>,
    opt_k_transpose: Option<usize>,
}

/// Matches the GPT attention below a `LayerNormalization`, as the first part of the original's `FuseGptAttention`.
fn match_gpt_attention(
    graph: &Editor,
    weights: &[Weight<'_>],
    layer_norm: usize,
    hidden_size: i64,
    use_shared_node: bool,
) -> Option<GptMatch> {
    let parent = graph.input_node(layer_norm, 0)?;
    if !is_op(graph, parent, "Add", BINARY) {
        return None;
    }
    let add_after_gemm = first_child_by_type(graph, parent, "Add")?;
    let gemm1 = match_gemm_subgraph(graph, weights, add_after_gemm, 1, use_shared_node)?;
    if !validate_gemm_initializer(graph, gemm1.gemm, hidden_size, false) {
        return None;
    }
    let path1 = [
        step(0, 0, "Reshape", RESHAPE),
        step(0, 0, "Transpose", TRANSPOSE),
        step(0, 0, "MatMul", MATMUL),
    ];
    let p = graph.find_path(gemm1.input_node, true, &path1)?;
    let (reshape, transpose, qkv_matmul) = (p[0], p[1], p[2]);
    let v_concat = graph.input_node(qkv_matmul, 1)?;
    let has_past = is_op(graph, v_concat, "Concat", CONCAT);
    let path2 = [
        step(0, 1, "Transpose", TRANSPOSE),
        step(0, 0, "Reshape", RESHAPE),
        step(2, 0, "Split", SPLIT),
    ];
    let p = graph.find_path(if has_past { v_concat } else { qkv_matmul }, true, &path2)?;
    let (v_transpose, v_reshape, v_split) = (p[0], p[1], p[2]);
    let gemm0 = match_gemm_subgraph(graph, weights, v_split, 0, use_shared_node)?;
    if !validate_gemm_initializer(graph, gemm0.gemm, hidden_size, true)
        || graph.input_node(gemm0.input_node, 0) != Some(layer_norm)
    {
        return None;
    }
    let path_v = PathVNodes { reshape, transpose, qkv_matmul, v_transpose, v_reshape };
    let PathV { num_heads, head_size, .. } =
        check_nodes_in_path_v(graph, weights, &path_v, 0, -1, hidden_size)?;
    if !edges_out(graph, v_split, 3) {
        return None;
    }
    let mask_nodes = match_input_mask_subgraph(graph, weights, qkv_matmul, true)?;
    let mask_end = mask_nodes.mask.as_ref().map_or(mask_nodes.softmax, |m| m.add);
    let unidir = match_unidir_mask_subgraph(graph, weights, mask_end, use_shared_node)?;
    let q_path = [
        step(0, 0, "MatMul", MATMUL),
        step(0, 0, "Transpose", TRANSPOSE),
        step(0, 0, "Reshape", RESHAPE),
        step(0, 0, "Split", SPLIT),
    ];
    let qk_div = unidir.div_node;
    let p = graph.find_path(qk_div, true, &q_path)?;
    let (qk_matmul, q_transpose, q_reshape) = (p[0], p[1], p[2]);
    if p[3] != v_split
        || !check_nodes_in_path_q(
            graph,
            weights,
            qk_div,
            q_reshape,
            q_transpose,
            num_heads,
            head_size,
        )
    {
        return None;
    }
    let mut transpose_optimized_pattern = false;
    let mut opt_k_transpose = None;
    let mut k_concat = None;
    if has_past {
        let mut concat = graph.input_node(qk_matmul, 1)?;
        if is_op(graph, concat, "Transpose", TRANSPOSE) {
            transpose_optimized_pattern = true;
            if !only_internal(graph, concat) || !swaps_last_two(graph, concat) {
                return None;
            }
            opt_k_transpose = Some(concat);
            concat = graph.input_node(concat, 0)?;
        }
        if !is_op(graph, concat, "Concat", CONCAT) {
            return None;
        }
        k_concat = Some(concat);
    }
    let k_path = [
        step(0, 1, "Transpose", TRANSPOSE),
        step(0, 0, "Reshape", RESHAPE),
        step(1, 0, "Split", SPLIT),
    ];
    let p = graph.find_path(k_concat.unwrap_or(qk_matmul), true, &k_path)?;
    let (k_transpose, k_reshape) = (p[0], p[1]);
    if p[2] != v_split
        || !check_nodes_in_path_k(
            graph,
            weights,
            k_reshape,
            k_transpose,
            num_heads,
            head_size,
            transpose_optimized_pattern,
        )
    {
        return None;
    }
    let past = match k_concat {
        Some(k) => {
            Some(match_past_subgraph(graph, weights, k, v_concat, transpose_optimized_pattern)?)
        }
        None => None,
    };
    Some(GptMatch {
        gemm0,
        path_v,
        v_split,
        num_heads,
        mask_nodes,
        unidir,
        q_nodes: [qk_div, qk_matmul, q_transpose, q_reshape],
        k_nodes: [k_transpose, k_reshape],
        past,
        opt_k_transpose,
    })
}

/// The original's `FuseGptAttention`: the attention of a GPT model below a `LayerNormalization`, with its optional
/// input mask and past state, into one `Attention` of the original's own domain; whether it fused one.
pub(super) fn fuse_gpt_attention(
    graph: &mut Editor,
    weights: &[Weight<'_>],
    layer_norm: usize,
    hidden_size: i64,
    mask_int32_map: &mut BTreeMap<u32, u32>,
    use_shared_node: bool,
) -> bool {
    let Some(m) = match_gpt_attention(graph, weights, layer_norm, hidden_size, use_shared_node)
    else {
        return false;
    };
    let mut outputs = vec![output0(graph, m.path_v.reshape)];
    if let Some(past) = &m.past {
        outputs.push(past.present);
    }
    let nodes_to_remove = gpt_nodes_to_remove(graph, &m);
    // The fused node writes the outputs above: any other value of the nodes it takes must have no reader left.
    if !graph.reads_stay_inside(&nodes_to_remove, &outputs) {
        return false;
    }
    let mut inputs = vec![
        output0(graph, layer_norm),
        input_at(graph, m.gemm0.gemm, 1),
        input_at(graph, m.gemm0.gemm, 2),
    ];
    if let Some(mask) = &m.mask_nodes.mask {
        let Some(mask_input) = input_at(graph, mask.unsqueeze_1, 0) else { return false };
        inputs.push(Some(get_or_create_mask_int32(graph, mask_input, mask_int32_map)));
    } else {
        // A missing optional input for the mask.
        inputs.push(None);
    }
    if let Some(past) = &m.past {
        inputs.push(past.past);
    }
    let name = graph.generate_node_name("Attention");
    let mut node = new_node(name, CONTRIB, CONTRIB_OPSET, "Attention", inputs);
    node.attributes
        .push(Attribute { name: "num_heads".to_string(), value: AttrValue::Int(m.num_heads) });
    node.attributes.push(Attribute {
        name: "unidirectional".to_string(),
        value: AttrValue::Int(i64::from(m.unidir.is_unidirectional)),
    });
    let (input_mask, unidir_mask) = (m.mask_nodes.mask_filter_value, m.unidir.mask_filter_value);
    let is_default = |v: f32| v.to_bits() == DEFAULT_MASK_FILTER_VALUE.to_bits();
    if !is_default(input_mask) || !is_default(unidir_mask) {
        let value = if is_default(input_mask) { unidir_mask } else { input_mask };
        node.attributes.push(Attribute {
            name: "mask_filter_value".to_string(),
            value: AttrValue::Float(value),
        });
    }
    node.outputs = outputs;
    graph.add_node(node);
    for n in nodes_to_remove {
        graph.remove_node(n);
    }
    true
}

/// The nodes a GPT attention fusion takes into its `Attention` node.
fn gpt_nodes_to_remove(graph: &Editor, m: &GptMatch) -> Vec<usize> {
    let PathVNodes { reshape, transpose, qkv_matmul, v_transpose, v_reshape } = m.path_v;
    let [qk_div, qk_matmul, q_transpose, q_reshape] = m.q_nodes;
    let [k_transpose, k_reshape] = m.k_nodes;
    let mut nodes_to_remove = vec![
        reshape,
        transpose,
        qkv_matmul,
        v_transpose,
        v_reshape,
        m.v_split,
        qk_div,
        qk_matmul,
        q_transpose,
        q_reshape,
        k_transpose,
        k_reshape,
    ];
    nodes_to_remove.extend(&m.unidir.node_indices);
    nodes_to_remove.extend(&m.gemm0.node_indices);
    if let Some(past) = &m.past {
        nodes_to_remove.extend(&past.node_indices);
        nodes_to_remove.extend(m.opt_k_transpose);
    }
    set_mask_nodes_to_remove(graph, &m.mask_nodes, &mut nodes_to_remove);
    nodes_to_remove
}
