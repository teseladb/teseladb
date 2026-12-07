// Origin: b631cb3db2741cf6b49690620292bfdf5223c20c74a5d84b4aef44fcc1ba0972
// Origin: e3264347a1192e910e977e782af90a7f44f07d271d070e6a4a62a71151b4ef4a
//! The fusion of the attention of an encoder into one `Attention` node of the original's own domain, and of a packed
//! attention with its projection into one `MultiHeadAttention` (026 FR-126), from the original's `AttentionFusion`.
//!
//! ```text
//!                  [Input](BxSxW)
//!                        |
//!                LayerNormalization
//!            /       |        |     \     [Weights](WxW)
//!           /        |        |      \    /
//!          |   q_MatMul    k_MatMul  v_MatMul  [Bias](W)
//!          |         |        |        |   /
//!          |     q_Add     k_Add     v_Add     [Shape=0,0,N,H]
//!          |         |        |        |      /
//!          | q_Reshape   k_Reshape   v_Reshape                [Mask] (BxS)
//!          |         |        |        |                          |
//!          |q_Transpose  k_Transpose v_Transpose            mask_Unsqueeze(axes=1)
//!          |  (0,2,1,3)  (0,2,3,1)    (perm=0,2,1,3)              |
//!          |         \       /         |                    mask_Unsqueeze(axes=2)
//!          |      qk_MatMul            |                          |
//!          |           |    [B=2]      |              ([A=1.0] mask_Cast(to=1))
//!          |           |   /           |                   \     /
//!          |        qk_Div             |                 mask_Sub   [B=-10000.0 or mask_filter_value]
//!          |            \              |                        \   /
//!          |       mask_Add <-------- /---------------------mask_Mul
//!          |             |           /
//!          |          Softmax       /
//!          |             \         /
//!          |            qkv_MatMul
//!          |                   |
//!          |                Transpose (perm=0,2,1,3)
//!          |                   |
//!          |                Reshape---[shape=0,0,W]
//!          |                   |
//!          |                 MatMul----[Weights](WxW)
//!          |                   |
//!          |                  Add----[Bias](W)
//!          +-------------------|---+
//!                              |   |
//!                               Add
//! ```
//!
//! The fused `Attention` reads the output of the `LayerNormalization`, the weights and bias of q, k and v merged
//! into one, and the mask as 32-bit integers. A distilled encoder masks with `Equal`, `Expand` and `Where` instead,
//! and a GPT model ([`fuse_gpt_attention`]) projects q, k and v with one `Gemm` and masks with a lower triangular mask.
//! The original fuses only nodes of its compatible devices; every node of this executor runs on its one device.

use std::collections::BTreeMap;

use super::attention_fusion_helper::{
    AttentionMaskNodes, AttentionMaskNodesDistilBert, BINARY, CONTRIB, DOMAIN, LAYER_NORM, MATMUL,
    PathV, PathVNodes, RESHAPE, SOFTMAX, TRANSPOSE, cast_mask_to_int32, check_nodes_in_path_k,
    check_nodes_in_path_q, check_nodes_in_path_v, edges_out, fuse_gpt_attention, has_ints,
    input_count, is_op, match_input_mask_subgraph, match_input_mask_subgraph_distil_bert,
    only_internal, set_distil_bert_mask_nodes_to_remove, set_mask_nodes_to_remove, step,
};
use super::utils::{
    initialized_weight, input_at, is_initializer, known_dims, new_node, output0,
    remove_nodes_with_one_output_bottom_up, scalar_initializer_f32, standard_opset,
    tensor_from_initializer, validate_shape, value_dims, value_dtype,
};
use crate::model::{AttrValue, Attribute, ValueType, Weight};
use crate::onnx::CONTRIB_OPSET;
use crate::optimize::OptimizeError;
use crate::optimize::graph_edit::{Editor, is_attribute_with_expected_value};
use crate::optimize::rule::{GraphTransformer, recurse};
use crate::tensor::{DataType, Dim, SymbolicShape};

const SQUEEZE: &[i64] = &[13, 21, 23, 24, 25];
const SPLIT: &[i64] = &[13, 18];
const GEMM: &[i64] = &[7, 9, 11, 13];
/// The tolerance of the original's check that `alpha` and `beta` of a projection `Gemm` are 1.
const GEMM_SCALE_TOLERANCE: f32 = 1e-6;

/// The transformer.
#[derive(Clone, Copy, Debug, Default)]
pub struct AttentionFusion;

/// The original's `ValidateMatMulInitializer`: the weight of a `MatMul` is a weight of `hidden_size` by `hidden_size`.
fn validate_matmul_initializer(graph: &Editor, matmul: usize, hidden_size: i64) -> bool {
    let b = input_at(graph, matmul, 1);
    is_initializer(graph, b) && validate_shape(graph, b, &[hidden_size, hidden_size])
}

/// The original's `ValidateAddBiasInitializer`: the second input of an `Add` is a weight of `hidden_size`.
fn validate_add_bias_initializer(graph: &Editor, add: usize, hidden_size: i64) -> bool {
    let b = input_at(graph, add, 1);
    is_initializer(graph, b) && validate_shape(graph, b, &[hidden_size])
}

/// The original's `ValidateAddBiasInitializerEitherInput`: either input of an `Add` is a weight of `hidden_size`.
fn validate_add_bias_initializer_either_input(
    graph: &Editor,
    add: usize,
    hidden_size: i64,
) -> bool {
    input_count(graph, add) >= 2
        && (0..2).any(|i| {
            let input = input_at(graph, add, i);
            is_initializer(graph, input) && validate_shape(graph, input, &[hidden_size])
        })
}

/// The original's `ValidateProjectionGemmInitializer`: a `Gemm` of `alpha` and `beta` 1, no transposition and
/// constant weights of `hidden_size` by `hidden_size` and of `hidden_size`.
fn validate_projection_gemm_initializer(graph: &Editor, gemm: usize, hidden_size: i64) -> bool {
    let Some(node) = graph.node(gemm) else { return false };
    if node.inputs.len() < 3 {
        return false;
    }
    let float_is_one = |name: &str| match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Float(v)) => (v - 1.0).abs() <= GEMM_SCALE_TOLERANCE,
        _ => true,
    };
    let int_is_zero =
        |name: &str| node.attribute(name).and_then(Attribute::as_int).is_none_or(|v| v == 0);
    if !float_is_one("alpha")
        || !float_is_one("beta")
        || !int_is_zero("transA")
        || !int_is_zero("transB")
    {
        return false;
    }
    let (b, c) = (input_at(graph, gemm, 1), input_at(graph, gemm, 2));
    is_initializer(graph, b)
        && is_initializer(graph, c)
        && validate_shape(graph, b, &[hidden_size, hidden_size])
        && validate_shape(graph, c, &[hidden_size])
}

/// The original's `HasExpectedAxesInput`: the axes of a `Squeeze` are a constant `expected`.
fn has_axes_input(graph: &Editor, weights: &[Weight<'_>], node: usize, expected: &[i64]) -> bool {
    input_count(graph, node) >= 2
        && tensor_from_initializer(graph, weights, input_at(graph, node, 1))
            .is_some_and(|a| a == expected)
}

/// The original's `GetOnlyChildByOutputIndex`: the single reader of an output of a node, of operator `op`.
fn only_child(graph: &Editor, node: usize, output: usize, op: &str) -> Option<usize> {
    let edges = graph.output_edges_of(node, output);
    let [edge] = edges.as_slice() else { return None };
    graph.node(edge.dst).is_some_and(|n| n.op_type == op).then_some(edge.dst)
}

/// The original's `TryGetMobileClipQkvReshapeInfo`: the heads and head size of the reshape of the packed q, k and v to
/// `(_, _, 3, heads, head size)`, and the hidden size they make.
fn qkv_reshape_info(
    graph: &Editor,
    weights: &[Weight<'_>],
    qkv_reshape: usize,
) -> Option<(i64, i64, i64)> {
    let dims = tensor_from_initializer(graph, weights, input_at(graph, qkv_reshape, 1))?;
    let &[_, _, 3, num_heads, head_size] = dims.as_slice() else { return None };
    if num_heads <= 0 || head_size <= 0 {
        return None;
    }
    let hidden_size = num_heads.checked_mul(head_size)?;
    // The packed weight is `hidden_size` by 3 × `hidden_size`.
    (hidden_size > 0 && hidden_size <= i64::MAX / 3).then_some((num_heads, head_size, hidden_size))
}

/// The bytes of 64-bit integers.
fn i64_bytes(values: &[i64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A type of fixed sizes.
fn fixed_type(dtype: DataType, dims: &[i64]) -> Option<ValueType> {
    let dims = dims
        .iter()
        .map(|&d| usize::try_from(d).ok().map(Dim::Value))
        .collect::<Option<Vec<_>>>()?;
    Some(ValueType { dtype, shape: SymbolicShape::new(dims).ok() })
}

/// The projection a fused packed attention writes through: what it reads and writes.
struct Projection {
    original_input: Option<u32>,
    weight: Option<u32>,
    bias: Option<u32>,
    output: Option<u32>,
    base_name: String,
}

/// The original's `TryCreateNormalizedProjectionGemm`: the projection as a `Gemm` of two dimensions between two
/// `Reshape` nodes, reading `projection_input`; whether the shapes allow it.
fn create_normalized_projection_gemm(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    projection_input: u32,
    projection: &Projection,
) -> bool {
    let Some(input_dims) = value_dims(graph, projection.original_input) else { return false };
    let Some(input_shape) = known_dims(graph, projection.original_input, input_dims.len()) else {
        return false;
    };
    let Some(&[k, n]) = known_dims(graph, projection.weight, 2).as_deref() else { return false };
    let Some((&last, leading)) = input_shape.split_last() else { return false };
    if leading.is_empty() {
        return false;
    }
    let m: i64 = leading.iter().product();
    if m <= 0 || last != k || known_dims(graph, projection.bias, 1).as_deref() != Some(&[n]) {
        return false;
    }
    let Some(dtype) = value_dtype(graph, projection.original_input) else { return false };
    let (Some(gemm_input_type), Some(gemm_output_type)) =
        (fixed_type(dtype, &[m, k]), fixed_type(dtype, &[m, n]))
    else {
        return false;
    };
    let mut output_shape = input_shape.clone();
    if let Some(l) = output_shape.last_mut() {
        *l = n;
    }
    let gemm_input = graph.add_value("proj_gemm_input", Some(gemm_input_type));
    let gemm_output = graph.add_value("proj_gemm_output", Some(gemm_output_type));
    let input_shape_arg = graph.add_initializer(
        weights,
        "proj_gemm_input_shape",
        DataType::I64,
        vec![2],
        i64_bytes(&[m, k]),
    );
    let output_shape_arg = graph.add_initializer(
        weights,
        "proj_gemm_output_shape",
        DataType::I64,
        vec![output_shape.len()],
        i64_bytes(&output_shape),
    );
    let opset = standard_opset(graph);
    let add = |graph: &mut Editor,
               base: &str,
               op: &str,
               inputs: Vec<Option<u32>>,
               output: Option<u32>| {
        let name = graph.generate_node_name(base);
        let mut node = new_node(name, DOMAIN, opset, op, inputs);
        node.outputs = vec![output];
        graph.add_node(node);
    };
    add(
        graph,
        "ProjGemmInputReshape",
        "Reshape",
        vec![Some(projection_input), Some(input_shape_arg)],
        Some(gemm_input),
    );
    let gemm_name = format!("{}/ProjectionGemm", projection.base_name);
    add(
        graph,
        &gemm_name,
        "Gemm",
        vec![Some(gemm_input), projection.weight, projection.bias],
        Some(gemm_output),
    );
    add(
        graph,
        "ProjGemmOutputReshape",
        "Reshape",
        vec![Some(gemm_output), Some(output_shape_arg)],
        projection.output,
    );
    true
}

/// The nodes of a packed attention the original's `TryFuseMobileClipMHA` matches.
struct PackedAttention {
    qkv_reshape: usize,
    split: usize,
    q_transpose: usize,
    q_squeeze: usize,
    q_scale_mul: usize,
    k_squeeze: usize,
    k_transpose: usize,
    qk_matmul: usize,
    softmax: usize,
    v_transpose: usize,
    v_squeeze: usize,
    qkv_matmul_1: usize,
    transpose_3: usize,
    reshape_2: usize,
    proj: PackedProjection,
    scale: f32,
    num_heads: i64,
    hidden_size: i64,
}

/// The projection after a packed attention.
enum PackedProjection {
    /// A `MatMul` and the `Add` of its bias.
    MatMulAdd { matmul: usize, add: usize },
    /// A `Gemm` of two dimensions.
    Gemm(usize),
    /// A `Gemm` between two `Reshape` nodes; the first one.
    GemmWithReshapes { input_reshape: usize },
}

/// The checks of the packed q, k and v of the original's `TryFuseMobileClipMHA`, from the `MatMul` that projects them
/// to the `Reshape` of the attention's output.
fn match_packed_attention(
    graph: &Editor,
    weights: &[Weight<'_>],
    qkv_matmul: usize,
) -> Option<PackedAttention> {
    if !is_op(graph, qkv_matmul, "MatMul", MATMUL)
        || !edges_out(graph, qkv_matmul, 1)
        || input_count(graph, qkv_matmul) < 2
        || !is_initializer(graph, input_at(graph, qkv_matmul, 1))
    {
        return None;
    }
    let sequence_transpose = graph.input_node(qkv_matmul, 0)?;
    if !is_op(graph, sequence_transpose, "Transpose", TRANSPOSE)
        || !has_ints(graph, sequence_transpose, "perm", &[0, 2, 1])
        || !edges_out(graph, sequence_transpose, 1)
    {
        return None;
    }
    let input_reshape = graph.input_node(sequence_transpose, 0)?;
    if !is_op(graph, input_reshape, "Reshape", RESHAPE) || !edges_out(graph, input_reshape, 1) {
        return None;
    }
    let qkv_reshape = only_child(graph, qkv_matmul, 0, "Reshape")?;
    if !is_op(graph, qkv_reshape, "Reshape", RESHAPE) || !edges_out(graph, qkv_reshape, 1) {
        return None;
    }
    let split = only_child(graph, qkv_reshape, 0, "Split")?;
    if !is_op(graph, split, "Split", SPLIT)
        || graph
            .node(split)
            .is_none_or(|n| n.outputs.len() != 3 || !is_attribute_with_expected_value(n, "axis", 2))
    {
        return None;
    }
    let q_transpose = only_child(graph, split, 0, "Transpose")?;
    let k_squeeze = only_child(graph, split, 1, "Squeeze")?;
    let v_transpose = only_child(graph, split, 2, "Transpose")?;
    if !is_op(graph, q_transpose, "Transpose", TRANSPOSE)
        || !is_op(graph, k_squeeze, "Squeeze", SQUEEZE)
        || !is_op(graph, v_transpose, "Transpose", TRANSPOSE)
        || !has_ints(graph, q_transpose, "perm", &[2, 0, 3, 1, 4])
        || !has_ints(graph, v_transpose, "perm", &[2, 0, 3, 1, 4])
        || !has_axes_input(graph, weights, k_squeeze, &[2])
    {
        return None;
    }
    let q_squeeze = only_child(graph, q_transpose, 0, "Squeeze")?;
    let v_squeeze = only_child(graph, v_transpose, 0, "Squeeze")?;
    if !is_op(graph, q_squeeze, "Squeeze", SQUEEZE)
        || !is_op(graph, v_squeeze, "Squeeze", SQUEEZE)
        || !has_axes_input(graph, weights, q_squeeze, &[0])
        || !has_axes_input(graph, weights, v_squeeze, &[0])
    {
        return None;
    }
    let q_scale_mul = only_child(graph, q_squeeze, 0, "Mul")?;
    let k_transpose = only_child(graph, k_squeeze, 0, "Transpose")?;
    if !is_op(graph, q_scale_mul, "Mul", BINARY)
        || !is_op(graph, k_transpose, "Transpose", TRANSPOSE)
        || !has_ints(graph, k_transpose, "perm", &[0, 2, 3, 1])
        || input_count(graph, q_scale_mul) < 2
    {
        return None;
    }
    let q_out = output0(graph, q_squeeze);
    let (a, b) = (input_at(graph, q_scale_mul, 0), input_at(graph, q_scale_mul, 1));
    let scale_input = match (a.is_some() && a == q_out, b.is_some() && b == q_out) {
        (true, false) => b,
        (false, true) => a,
        _ => return None,
    };
    let scale = scalar_initializer_f32(graph, weights, scale_input, true)?;
    let qk_matmul = only_child(graph, q_scale_mul, 0, "MatMul")?;
    if !is_op(graph, qk_matmul, "MatMul", MATMUL)
        || graph.input_node(qk_matmul, 1) != Some(k_transpose)
        || !edges_out(graph, qk_matmul, 1)
    {
        return None;
    }
    let softmax = only_child(graph, qk_matmul, 0, "Softmax")?;
    if !is_op(graph, softmax, "Softmax", SOFTMAX)
        || !graph.node(softmax).is_some_and(|n| is_attribute_with_expected_value(n, "axis", -1))
        || !edges_out(graph, softmax, 1)
    {
        return None;
    }
    let qkv_matmul_1 = only_child(graph, softmax, 0, "MatMul")?;
    if !is_op(graph, qkv_matmul_1, "MatMul", MATMUL)
        || graph.input_node(qkv_matmul_1, 1) != Some(v_squeeze)
        || !edges_out(graph, qkv_matmul_1, 1)
    {
        return None;
    }
    let transpose_3 = only_child(graph, qkv_matmul_1, 0, "Transpose")?;
    if !is_op(graph, transpose_3, "Transpose", TRANSPOSE)
        || !has_ints(graph, transpose_3, "perm", &[0, 2, 1, 3])
        || !edges_out(graph, transpose_3, 1)
    {
        return None;
    }
    let reshape_2 = only_child(graph, transpose_3, 0, "Reshape")?;
    if !is_op(graph, reshape_2, "Reshape", RESHAPE) || !edges_out(graph, reshape_2, 1) {
        return None;
    }
    let proj = match_packed_projection(graph, reshape_2)?;
    let (num_heads, _, hidden_size) = qkv_reshape_info(graph, weights, qkv_reshape)?;
    let valid = match proj {
        PackedProjection::MatMulAdd { matmul, add } => {
            validate_matmul_initializer(graph, matmul, hidden_size)
                && validate_add_bias_initializer_either_input(graph, add, hidden_size)
        }
        PackedProjection::Gemm(gemm) => {
            validate_projection_gemm_initializer(graph, gemm, hidden_size)
        }
        PackedProjection::GemmWithReshapes { input_reshape } => {
            let gemm = only_child(graph, input_reshape, 0, "Gemm")?;
            validate_projection_gemm_initializer(graph, gemm, hidden_size)
        }
    };
    if !valid
        || !validate_shape(graph, input_at(graph, qkv_matmul, 1), &[hidden_size, 3 * hidden_size])
    {
        return None;
    }
    Some(PackedAttention {
        qkv_reshape,
        split,
        q_transpose,
        q_squeeze,
        q_scale_mul,
        k_squeeze,
        k_transpose,
        qk_matmul,
        softmax,
        v_transpose,
        v_squeeze,
        qkv_matmul_1,
        transpose_3,
        reshape_2,
        proj,
        scale,
        num_heads,
        hidden_size,
    })
}

/// The projection that reads the `Reshape` of the attention's output: a `MatMul` and its `Add`, a `Gemm`, or a `Gemm`
/// between two `Reshape` nodes.
fn match_packed_projection(graph: &Editor, reshape_2: usize) -> Option<PackedProjection> {
    if let Some(matmul) = only_child(graph, reshape_2, 0, "MatMul") {
        if !is_op(graph, matmul, "MatMul", MATMUL)
            || input_count(graph, matmul) < 2
            || !is_initializer(graph, input_at(graph, matmul, 1))
            || !edges_out(graph, matmul, 1)
        {
            return None;
        }
        let add = only_child(graph, matmul, 0, "Add")?;
        return (is_op(graph, add, "Add", BINARY) && edges_out(graph, add, 1))
            .then_some(PackedProjection::MatMulAdd { matmul, add });
    }
    if let Some(gemm) = only_child(graph, reshape_2, 0, "Gemm") {
        return (is_op(graph, gemm, "Gemm", GEMM) && edges_out(graph, gemm, 1))
            .then_some(PackedProjection::Gemm(gemm));
    }
    let input_reshape = only_child(graph, reshape_2, 0, "Reshape")?;
    if !is_op(graph, input_reshape, "Reshape", RESHAPE) || !edges_out(graph, input_reshape, 1) {
        return None;
    }
    let gemm = only_child(graph, input_reshape, 0, "Gemm")?;
    if !is_op(graph, gemm, "Gemm", GEMM) || !edges_out(graph, gemm, 1) {
        return None;
    }
    let output_reshape = only_child(graph, gemm, 0, "Reshape")?;
    (is_op(graph, output_reshape, "Reshape", RESHAPE) && edges_out(graph, output_reshape, 1))
        .then_some(PackedProjection::GemmWithReshapes { input_reshape })
}

/// The original's `TryFuseMobileClipMHA`: a packed projection of q, k and v reshaped and split in three, the attention
/// of each head and its projection, into a `Split` of the packed q, k and v, one `MultiHeadAttention` and the
/// projection as a `Gemm` of two dimensions; whether it fused one.
fn try_fuse_packed_attention(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    qkv_matmul: usize,
) -> bool {
    let Some(m) = match_packed_attention(graph, weights, qkv_matmul) else { return false };
    let (nodes_to_remove, kept) = packed_nodes_to_remove(graph, &m);
    // The new nodes write the projection's output: any other value of the nodes they take must have no reader left.
    if !graph.reads_stay_inside(&nodes_to_remove, &[kept]) {
        return false;
    }
    let qkv_output = output0(graph, qkv_matmul);
    let mha_type =
        qkv_output.and_then(|v| graph.value(v)).and_then(|v| v.ty.clone()).map(|mut t| {
            if let Some(shape) = &t.shape {
                let mut dims = shape.dims().to_vec();
                if let (Some(last), Ok(h)) = (dims.last_mut(), usize::try_from(m.hidden_size)) {
                    *last = Dim::Value(h);
                }
                t.shape = SymbolicShape::new(dims).ok();
            }
            t
        });
    let mha_output = graph.add_value("packed_mha_output", mha_type);
    let rewritten = match m.proj {
        PackedProjection::MatMulAdd { matmul, add } => {
            let matmul_output = output0(graph, matmul);
            let bias_index = usize::from(input_at(graph, add, 0) == matmul_output);
            let projection = Projection {
                original_input: input_at(graph, matmul, 0),
                weight: input_at(graph, matmul, 1),
                bias: input_at(graph, add, bias_index),
                output: output0(graph, add),
                base_name: graph.node(matmul).map(|n| n.name.clone()).unwrap_or_default(),
            };
            create_normalized_projection_gemm(graph, weights, mha_output, &projection)
        }
        PackedProjection::Gemm(gemm) => {
            let projection = Projection {
                original_input: input_at(graph, gemm, 0),
                weight: input_at(graph, gemm, 1),
                bias: input_at(graph, gemm, 2),
                output: output0(graph, gemm),
                base_name: graph.node(gemm).map(|n| n.name.clone()).unwrap_or_default(),
            };
            create_normalized_projection_gemm(graph, weights, mha_output, &projection)
        }
        PackedProjection::GemmWithReshapes { .. } => true,
    };
    if !rewritten {
        return false;
    }
    let h = m.hidden_size;
    let split_sizes = graph.add_initializer(
        weights,
        "packed_mha_split_sizes",
        DataType::I64,
        vec![3],
        i64_bytes(&[h, h, h]),
    );
    let q = graph.add_value("packed_mha_q", None);
    let k = graph.add_value("packed_mha_k", None);
    let v = graph.add_value("packed_mha_v", None);
    let name = graph.generate_node_name("SplitForMHA");
    let mut split =
        new_node(name, DOMAIN, standard_opset(graph), "Split", vec![qkv_output, Some(split_sizes)]);
    split.attributes.push(Attribute { name: "axis".to_string(), value: AttrValue::Int(2) });
    split.outputs = vec![Some(q), Some(k), Some(v)];
    graph.add_node(split);
    let name = graph.generate_node_name("PackedMultiHeadAttention");
    let mut mha = new_node(
        name,
        CONTRIB,
        CONTRIB_OPSET,
        "MultiHeadAttention",
        vec![Some(q), Some(k), Some(v)],
    );
    mha.attributes
        .push(Attribute { name: "num_heads".to_string(), value: AttrValue::Int(m.num_heads) });
    mha.attributes.push(Attribute { name: "scale".to_string(), value: AttrValue::Float(m.scale) });
    mha.outputs = vec![Some(mha_output)];
    let mha = graph.add_node(mha);
    if matches!(m.proj, PackedProjection::GemmWithReshapes { .. }) {
        graph.replace_downstream_node_input(m.reshape_2, 0, mha, 0);
    }
    for n in nodes_to_remove {
        graph.remove_node(n);
    }
    true
}

/// The nodes a packed attention fusion takes, and the value of them its projection keeps writing.
fn packed_nodes_to_remove(graph: &Editor, m: &PackedAttention) -> (Vec<usize>, Option<u32>) {
    let mut nodes_to_remove = vec![
        m.qkv_reshape,
        m.split,
        m.q_transpose,
        m.q_squeeze,
        m.q_scale_mul,
        m.k_squeeze,
        m.k_transpose,
        m.qk_matmul,
        m.softmax,
        m.v_transpose,
        m.v_squeeze,
        m.qkv_matmul_1,
        m.transpose_3,
        m.reshape_2,
    ];
    let kept = match m.proj {
        PackedProjection::MatMulAdd { matmul, add } => {
            nodes_to_remove.extend([matmul, add]);
            output0(graph, add)
        }
        PackedProjection::Gemm(gemm) => {
            nodes_to_remove.push(gemm);
            output0(graph, gemm)
        }
        PackedProjection::GemmWithReshapes { .. } => output0(graph, m.reshape_2),
    };
    (nodes_to_remove, kept)
}

/// The original's `LoadQkvWeights`: the weights q, k and v read at input 1, of single precision; half precision
/// reaches the optimizers in single precision.
fn load_qkv_weights<'a, 'w>(
    graph: &Editor,
    weights: &'a [Weight<'w>],
    nodes: [usize; 3],
) -> Option<[&'a Weight<'w>; 3]> {
    let load = |n: usize| initialized_weight(graph, weights, input_at(graph, n, 1));
    let (q, k, v) = (load(nodes[0])?, load(nodes[1])?, load(nodes[2])?);
    (q.dtype == DataType::F32 && k.dtype == q.dtype && v.dtype == q.dtype).then_some([q, k, v])
}

/// The original's `MergeQkvWeights`: the weights of q, k and v side by side, row by row for those of a `MatMul`
/// (`hidden_size` by 3 × `hidden_size`), one after another for a bias.
fn merge_qkv_weights(
    tensors: [&Weight<'_>; 3],
    hidden_size: usize,
    is_matmul: bool,
) -> Option<Vec<u8>> {
    let row = hidden_size * DataType::F32.size();
    let rows = if is_matmul { hidden_size } else { 1 };
    if tensors.iter().any(|t| t.data.len() < row * rows) {
        return None;
    }
    let mut merged = Vec::with_capacity(3 * row * rows);
    for r in 0..rows {
        for t in tensors {
            merged.extend_from_slice(&t.data[r * row..(r + 1) * row]);
        }
    }
    Some(merged)
}

/// The original's `ConvertMaskToInt32`: a mask of two dimensions of 64 or 32-bit integers or single precision, cast to
/// 32-bit integers once per mask.
fn convert_mask_to_int32(
    graph: &mut Editor,
    mask_input: Option<u32>,
    mask_int32_map: &mut BTreeMap<u32, u32>,
) -> Option<u32> {
    let mask = mask_input?;
    if let Some(&cast) = mask_int32_map.get(&mask) {
        return Some(cast);
    }
    if value_dims(graph, Some(mask))?.len() != 2 {
        return None;
    }
    let output = match value_dtype(graph, Some(mask))? {
        DataType::I32 => mask,
        DataType::I64 | DataType::F32 => cast_mask_to_int32(graph, mask),
        _ => return None,
    };
    mask_int32_map.insert(mask, output);
    Some(output)
}

/// The nodes of path v the original's `FuseSubGraph` keeps in `parent_path_nodes`.
struct ParentPath {
    path_v: PathVNodes,
    v_add: usize,
    v_matmul: usize,
}

impl ParentPath {
    fn nodes(&self) -> [usize; 7] {
        let PathVNodes { reshape, transpose, qkv_matmul, v_transpose, v_reshape } = self.path_v;
        [reshape, transpose, qkv_matmul, v_transpose, v_reshape, self.v_add, self.v_matmul]
    }
}

/// What the original's `FuseSubGraphQKImpl` reads besides the graph.
struct QkContext<'m> {
    layer_norm: usize,
    parent: &'m ParentPath,
    mask_input: Option<u32>,
    hidden_size: i64,
    num_heads: i64,
    head_size: i64,
    mask_filter_value: f32,
}

/// The original's `FuseSubGraphQKImpl`: from the `MatMul` of q and k and the `Div` found by `pivot_path`, the paths of q
/// and k back to the `LayerNormalization`; then the merged weights and the `Attention` node. The nodes to remove.
fn fuse_sub_graph_qk_impl(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    ctx: &QkContext<'_>,
    pivot_path: &[usize],
    mask_int32_map: &mut BTreeMap<u32, u32>,
) -> Option<Vec<usize>> {
    let &[first, last] = pivot_path else { return None };
    let op = |n: usize| graph.node(n).map(|n| n.op_type.clone()).unwrap_or_default();
    let qk_div = if op(first) == "Div" { first } else { last };
    let qk_matmul = if op(last) == "MatMul" { last } else { first };
    let branch = |dst: usize| {
        [
            step(0, dst, "Transpose", TRANSPOSE),
            step(0, 0, "Reshape", RESHAPE),
            step(0, 0, "Add", BINARY),
            step(0, 0, "MatMul", MATMUL),
            step(0, 0, "LayerNormalization", LAYER_NORM),
        ]
    };
    let q = graph.find_path(last, true, &branch(0))?;
    let [q_transpose, q_reshape, q_add, q_matmul, q_root] = q[..] else { return None };
    let hidden = ctx.hidden_size;
    // The projections of q and k go into the fused node: no other node may read them.
    if q_root != ctx.layer_norm
        || !only_internal(graph, q_matmul)
        || !only_internal(graph, q_add)
        || !check_nodes_in_path_q(
            graph,
            weights,
            qk_div,
            q_reshape,
            q_transpose,
            ctx.num_heads,
            ctx.head_size,
        )
        || !(validate_add_bias_initializer(graph, q_add, hidden)
            && validate_matmul_initializer(graph, q_matmul, hidden))
    {
        return None;
    }
    let k = graph.find_path(qk_matmul, true, &branch(1))?;
    let [k_transpose, k_reshape, k_add, k_matmul, k_root] = k[..] else { return None };
    if k_root != ctx.layer_norm
        || !only_internal(graph, k_matmul)
        || !only_internal(graph, k_add)
        || !check_nodes_in_path_k(
            graph,
            weights,
            k_reshape,
            k_transpose,
            ctx.num_heads,
            ctx.head_size,
            false,
        )
        || !(validate_add_bias_initializer(graph, k_add, hidden)
            && validate_matmul_initializer(graph, k_matmul, hidden))
    {
        return None;
    }
    let hidden_size = usize::try_from(hidden).ok()?;
    let qkv_weights = load_qkv_weights(graph, weights, [q_matmul, k_matmul, ctx.parent.v_matmul])?;
    let qkv_bias = load_qkv_weights(graph, weights, [q_add, k_add, ctx.parent.v_add])?;
    let merged_weights = merge_qkv_weights(qkv_weights, hidden_size, true)?;
    let merged_bias = merge_qkv_weights(qkv_bias, hidden_size, false)?;
    let mask_int32 = convert_mask_to_int32(graph, ctx.mask_input, mask_int32_map)?;
    let weights_value = graph.add_initializer(
        weights,
        "qkv_weights",
        DataType::F32,
        vec![hidden_size, 3 * hidden_size],
        merged_weights,
    );
    let bias_value = graph.add_initializer(
        weights,
        "qkv_bias",
        DataType::F32,
        vec![3 * hidden_size],
        merged_bias,
    );
    let inputs = vec![
        output0(graph, ctx.layer_norm),
        Some(weights_value),
        Some(bias_value),
        Some(mask_int32),
    ];
    let name = graph.generate_node_name("Attention");
    let mut node = new_node(name, CONTRIB, CONTRIB_OPSET, "Attention", inputs);
    node.attributes
        .push(Attribute { name: "num_heads".to_string(), value: AttrValue::Int(ctx.num_heads) });
    node.attributes.push(Attribute {
        name: "mask_filter_value".to_string(),
        value: AttrValue::Float(ctx.mask_filter_value),
    });
    node.outputs = vec![output0(graph, ctx.parent.path_v.reshape)];
    graph.add_node(node);
    let mut nodes_to_remove = ctx.parent.nodes().to_vec();
    nodes_to_remove.extend([qk_matmul, qk_div]);
    nodes_to_remove.extend([
        q_transpose,
        q_reshape,
        q_add,
        q_matmul,
        k_transpose,
        k_reshape,
        k_add,
        k_matmul,
    ]);
    Some(nodes_to_remove)
}

/// The original's `FuseSubGraphQK`: the attention of an encoder whose input mask is added before the `Softmax`.
fn fuse_sub_graph_qk(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    ctx: &QkContext<'_>,
    mask_nodes: &AttentionMaskNodes,
    mask_int32_map: &mut BTreeMap<u32, u32>,
) -> bool {
    let Some(mask) = &mask_nodes.mask else { return false };
    let path = [step(0, 0, "Div", BINARY), step(0, 0, "MatMul", MATMUL)];
    let Some(pivot) = graph.find_path(mask.add, true, &path) else { return false };
    // The product of q and k and its scaling go into the fused node: the scaling is read by the mask's `Add` only, the
    // product by the scaling only.
    if !edges_out(graph, pivot[0], 1) || !edges_out(graph, pivot[1], 1) {
        return false;
    }
    let Some(mut nodes_to_remove) =
        fuse_sub_graph_qk_impl(graph, weights, ctx, &pivot, mask_int32_map)
    else {
        return false;
    };
    set_mask_nodes_to_remove(graph, mask_nodes, &mut nodes_to_remove);
    for n in nodes_to_remove {
        graph.remove_node(n);
    }
    true
}

/// The original's `FuseSubGraphQKDistilBert`: the attention of a distilled encoder, whose mask goes through `Equal`,
/// `Expand` and `Where`; the shapes of its two reshapes go with it.
fn fuse_sub_graph_qk_distil_bert(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    ctx: &QkContext<'_>,
    mask_nodes: &AttentionMaskNodesDistilBert,
    mask_int32_map: &mut BTreeMap<u32, u32>,
) -> bool {
    let path = [step(0, 2, "MatMul", MATMUL), step(0, 0, "Div", BINARY)];
    let Some(pivot) = graph.find_path(mask_nodes.where_node, true, &path) else { return false };
    // The product of q and k goes into the fused node, read by the mask's `Where` and the `Shape` of its expansion; its
    // scaling is read by the product only.
    if !edges_out(graph, pivot[0], 2) || !edges_out(graph, pivot[1], 1) {
        return false;
    }
    let Some(mut nodes_to_remove) =
        fuse_sub_graph_qk_impl(graph, weights, ctx, &pivot, mask_int32_map)
    else {
        return false;
    };
    let concat_1 = graph.input_node(ctx.parent.path_v.reshape, 1);
    let concat_2 = graph.input_node(mask_nodes.reshape, 1);
    let (Some(concat_1), Some(concat_2)) = (concat_1, concat_2) else { return false };
    remove_nodes_with_one_output_bottom_up(graph, concat_1);
    remove_nodes_with_one_output_bottom_up(graph, concat_2);
    set_distil_bert_mask_nodes_to_remove(mask_nodes, &mut nodes_to_remove);
    for n in nodes_to_remove {
        graph.remove_node(n);
    }
    true
}

/// The original's `FuseSubGraph`: the attention of an encoder between a `LayerNormalization` and the `Add` after its
/// projection; whether it fused one.
fn fuse_sub_graph(
    graph: &mut Editor,
    weights: &mut Vec<Weight<'_>>,
    layer_norm: usize,
    add_after_layer_norm: usize,
    hidden_size: i64,
    mask_int32_map: &mut BTreeMap<u32, u32>,
) -> bool {
    let parent_path = [
        step(0, 0, "Add", BINARY),
        step(0, 0, "MatMul", MATMUL),
        step(0, 0, "Reshape", RESHAPE),
        step(0, 0, "Transpose", TRANSPOSE),
        step(0, 0, "MatMul", MATMUL),
        step(0, 1, "Transpose", TRANSPOSE),
        step(0, 0, "Reshape", RESHAPE),
        step(0, 0, "Add", BINARY),
        step(0, 0, "MatMul", MATMUL),
        step(0, 0, "LayerNormalization", LAYER_NORM),
    ];
    let Some(p) = graph.find_path(add_after_layer_norm, true, &parent_path) else { return false };
    let [
        add,
        matmul,
        reshape,
        transpose,
        qkv_matmul,
        v_transpose,
        v_reshape,
        v_add,
        v_matmul,
        v_root,
    ] = p[..]
    else {
        return false;
    };
    if v_root != layer_norm || !edges_out(graph, v_add, 1) || !edges_out(graph, v_matmul, 1) {
        return false;
    }
    let path_v = PathVNodes { reshape, transpose, qkv_matmul, v_transpose, v_reshape };
    let Some(PathV { num_heads, head_size, record_node_idx }) =
        check_nodes_in_path_v(graph, weights, &path_v, 0, 0, hidden_size)
    else {
        return false;
    };
    if !(validate_add_bias_initializer(graph, add, hidden_size)
        && validate_matmul_initializer(graph, matmul, hidden_size)
        && validate_add_bias_initializer(graph, v_add, hidden_size)
        && validate_matmul_initializer(graph, v_matmul, hidden_size))
    {
        return false;
    }
    let parent = ParentPath { path_v, v_add, v_matmul };
    if let Some(mask_nodes) = match_input_mask_subgraph(graph, weights, qkv_matmul, false) {
        let mask_input = mask_nodes.mask.as_ref().and_then(|m| input_at(graph, m.unsqueeze_1, 0));
        let ctx = QkContext {
            layer_norm,
            parent: &parent,
            mask_input,
            hidden_size,
            num_heads,
            head_size,
            mask_filter_value: mask_nodes.mask_filter_value,
        };
        return fuse_sub_graph_qk(graph, weights, &ctx, &mask_nodes, mask_int32_map);
    }
    let Some(mask_nodes) = match_input_mask_subgraph_distil_bert(
        graph,
        weights,
        layer_norm,
        qkv_matmul,
        record_node_idx,
    ) else {
        return false;
    };
    let ctx = QkContext {
        layer_norm,
        parent: &parent,
        mask_input: input_at(graph, mask_nodes.equal, 0),
        hidden_size,
        num_heads,
        head_size,
        mask_filter_value: super::attention_fusion_helper::DEFAULT_MASK_FILTER_VALUE,
    };
    fuse_sub_graph_qk_distil_bert(graph, weights, &ctx, &mask_nodes, mask_int32_map)
}

/// How many readers of each operator a `LayerNormalization` has, one per edge.
#[derive(Default)]
struct ChildCounts {
    add: usize,
    add_node: Option<usize>,
    matmul: usize,
    shape: usize,
    reshape: usize,
}

fn child_counts(graph: &Editor, node: usize) -> ChildCounts {
    let mut counts = ChildCounts::default();
    for edge in graph.output_edges(node) {
        match graph.node(edge.dst).map(|n| n.op_type.as_str()) {
            Some("Add") => {
                counts.add += 1;
                counts.add_node = Some(edge.dst);
            }
            Some("MatMul") => counts.matmul += 1,
            Some("Shape") => counts.shape += 1,
            Some("Reshape") => counts.reshape += 1,
            _ => {}
        }
    }
    counts
}

/// The readers a `LayerNormalization` before an attention has, from 2 to 6 for a distilled encoder.
const LAYER_NORM_EDGES: std::ops::RangeInclusive<usize> = 2..=6;

impl GraphTransformer for AttentionFusion {
    fn name(&self) -> &str {
        "AttentionFusion"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        weights: &mut Vec<Weight<'_>>,
        level: usize,
    ) -> Result<bool, OptimizeError> {
        let mut modified = false;
        let mut mask_int32_map: BTreeMap<u32, u32> = BTreeMap::new();
        for node in graph.topological_order() {
            if graph.node(node).is_none() {
                continue;
            }
            modified |= recurse(self, graph, weights, node, level)?;
            if try_fuse_packed_attention(graph, weights, node) {
                modified = true;
                continue;
            }
            let edges = graph.output_edges(node).len();
            if !LAYER_NORM_EDGES.contains(&edges)
                || !is_op(graph, node, "LayerNormalization", LAYER_NORM)
            {
                continue;
            }
            // The bias is an optional input of the normalization; its size is the hidden size.
            let bias = input_at(graph, node, 2);
            if bias.is_none() {
                continue;
            }
            let Some(&[hidden_size]) = known_dims(graph, bias, 1).as_deref() else { continue };
            let counts = child_counts(graph, node);
            if counts.add == 1 && counts.matmul == 3 && edges.checked_sub(4) == Some(counts.shape) {
                let Some(add) = counts.add_node else { continue };
                modified |=
                    fuse_sub_graph(graph, weights, node, add, hidden_size, &mut mask_int32_map);
            } else if counts.reshape == 1
                && (counts.shape == 1 || counts.shape == 3)
                && counts.reshape + counts.shape == edges
            {
                let shared = counts.shape == 1;
                modified |= fuse_gpt_attention(
                    graph,
                    weights,
                    node,
                    hidden_size,
                    &mut mask_int32_map,
                    shared,
                );
            }
        }
        Ok(modified)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::qkv_reshape_info;
    use crate::model::Weight;
    use crate::optimize::graph_edit::Editor;
    use crate::optimize::tests::{Builder, ty};
    use crate::tensor::DataType;

    /// The reshape of the packed q, k and v to `(1, 1, 3, num_heads, head_size)`.
    fn reshape_of(num_heads: i64, head_size: i64) -> (Editor, Vec<Weight<'static>>, usize) {
        let mut b = Builder::named("qkv");
        b.input("qkv", ty(DataType::F32, &[1, 1, 3]));
        let dims: Vec<u8> =
            [1, 1, 3, num_heads, head_size].iter().flat_map(|v| v.to_le_bytes()).collect();
        b.weight("shape", DataType::I64, &[5], dims);
        let reshape = b.node("reshape", "Reshape", &["qkv", "shape"], &["out"]);
        b.output("out");
        (Editor::new(b.graph), b.weights, reshape)
    }

    /// The original's `TryGetMobileClipQkvReshapeInfo` refuses a hidden size whose triple overflows.
    #[test]
    fn a_hidden_size_whose_triple_overflows_is_refused() {
        let (graph, weights, reshape) = reshape_of(2, 4);
        assert_eq!(qkv_reshape_info(&graph, &weights, reshape), Some((2, 4, 8)));
        // The original's `AttentionFusionMobileClipMhaOverflowingQkvShapeTest`: both of its shapes.
        let (graph, weights, reshape) = reshape_of(i64::MAX, 2);
        assert_eq!(qkv_reshape_info(&graph, &weights, reshape), None);
        let (graph, weights, reshape) = reshape_of(i64::MAX / 3 + 1, 1);
        assert_eq!(qkv_reshape_info(&graph, &weights, reshape), None);
        let (graph, weights, reshape) = reshape_of(1, i64::MAX / 3 + 1);
        assert_eq!(qkv_reshape_info(&graph, &weights, reshape), None);
        let (graph, weights, reshape) = reshape_of(1, i64::MAX / 3);
        assert_eq!(
            qkv_reshape_info(&graph, &weights, reshape),
            Some((1, i64::MAX / 3, i64::MAX / 3))
        );
    }
}
