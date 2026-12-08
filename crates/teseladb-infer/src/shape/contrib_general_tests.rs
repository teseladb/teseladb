//! Tests of the inference of the original's own general operators (026 FR-120): each function's shapes, and each
//! refusal with its message.

use teseladb_names::ONNX_DOMAIN_CONTRIB as MS;

use super::tests::{Inferred, OneNode, fixed};
use crate::tensor::{DataType, Dim};

const F32: DataType = DataType::F32;
const I32: DataType = DataType::I32;
const I64: DataType = DataType::I64;

fn some(dtype: DataType, dims: &[usize]) -> Option<Inferred> {
    Some((dtype, fixed(dims)))
}

fn first(node: &OneNode) -> Option<Inferred> {
    node.infer().expect("infers").swap_remove(0)
}

fn refusal(node: &OneNode) -> String {
    node.infer().expect_err("refused").reason()
}

fn i32_scalar(v: i32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn i64s(values: &[i64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn f32s(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn unshaped(op: &'static str, dtype: DataType) -> OneNode {
    OneNode::new(MS, op).input_dims("x", dtype, None)
}

#[test]
fn inverse_and_trilu_need_a_matrix_and_keep_its_shape() {
    for op in ["Inverse", "Trilu"] {
        let node = OneNode::new(MS, op).input("x", F32, &[3]);
        assert_eq!(refusal(&node), "[ShapeInferenceError] Input rank must be >= 2.", "{op}");
        assert_eq!(first(&OneNode::new(MS, op).input("x", F32, &[2, 3, 3])), some(F32, &[2, 3, 3]));
        assert_eq!(first(&unshaped(op, F32)), Some((F32, None)), "{op}");
    }
    let named = OneNode::new(MS, "Inverse").input_dims(
        "x",
        F32,
        Some(vec![Dim::Param("n".into()), Dim::Value(3)]),
    );
    assert_eq!(first(&named), Some((F32, Some(vec![Dim::Param("n".into()), Dim::Value(3)]))));
}

#[test]
fn fused_conv_shapes_as_a_convolution() {
    let node =
        OneNode::new(MS, "FusedConv").input("x", F32, &[1, 2, 5, 5]).input("w", F32, &[4, 2, 3, 3]);
    assert_eq!(first(&node), some(F32, &[1, 4, 3, 3]));
}

#[test]
fn fused_gemm_multiplies_two_matrices_with_their_transpositions() {
    let gemm = |a: &[usize], b: &[usize]| {
        OneNode::new(MS, "FusedGemm").input("a", F32, a).input("b", F32, b)
    };
    assert_eq!(first(&gemm(&[2, 3], &[3, 4])), some(F32, &[2, 4]));
    assert_eq!(
        first(&gemm(&[3, 2], &[4, 3]).int("transA", 1).int("transB", 1)),
        some(F32, &[2, 4])
    );
    assert_eq!(
        refusal(&gemm(&[1, 2, 3], &[3, 4])),
        "[ShapeInferenceError] First input does not have rank 2"
    );
    assert_eq!(
        refusal(&gemm(&[2, 3], &[1, 3, 4])),
        "[ShapeInferenceError] Second input does not have rank 2"
    );
    let unshaped =
        OneNode::new(MS, "FusedGemm").input_dims("a", F32, None).input("b", F32, &[3, 4]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

fn expand_dims(shape: Option<Vec<Dim>>, axis: OneNodeAxis) -> OneNode {
    let node = OneNode::new(MS, "ExpandDims").input_dims("x", F32, shape);
    match axis {
        OneNodeAxis::Scalar(v) => node.weight("axis", I32, &[], i32_scalar(v)),
        OneNodeAxis::Vector(v) => node.weight("axis", I32, &[1], i32_scalar(v)),
        OneNodeAxis::Input => node.input("axis", I32, &[]),
    }
}

/// How the axis of an `ExpandDims` comes.
enum OneNodeAxis {
    Scalar(i32),
    Vector(i32),
    Input,
}

#[test]
fn expand_dims_inserts_a_one_at_a_valid_constant_axis() {
    assert_eq!(first(&expand_dims(fixed(&[2, 3]), OneNodeAxis::Scalar(2))), some(F32, &[2, 3, 1]));
    assert_eq!(first(&expand_dims(fixed(&[2, 3]), OneNodeAxis::Scalar(-3))), some(F32, &[1, 2, 3]));
    assert_eq!(
        refusal(&expand_dims(fixed(&[2, 3]), OneNodeAxis::Scalar(3))),
        "[ShapeInferenceError] Input axis is invalid: 3"
    );
    assert_eq!(
        refusal(&expand_dims(fixed(&[2, 3]), OneNodeAxis::Scalar(-4))),
        "[ShapeInferenceError] Input axis is invalid: -4"
    );
    assert_eq!(
        refusal(&expand_dims(fixed(&[2, 3]), OneNodeAxis::Vector(0))),
        "[ShapeInferenceError] Input axis must be a single int32 scalar initializer"
    );
    // An axis from an input, or an input without a shape, leaves the shape unknown.
    assert_eq!(first(&expand_dims(fixed(&[2, 3]), OneNodeAxis::Input)), Some((F32, None)));
    assert_eq!(first(&expand_dims(None, OneNodeAxis::Scalar(0))), Some((F32, None)));
}

#[test]
fn matmul_integer16_gives_32_bit_products() {
    let node = OneNode::new(MS, "MatMulInteger16").input("a", DataType::I16, &[2, 3]).input(
        "b",
        DataType::I16,
        &[3, 4],
    );
    assert_eq!(first(&node), some(I32, &[2, 4]));
}

fn fused_matmul(a: &[usize], b: &[usize]) -> OneNode {
    OneNode::new(MS, "FusedMatMul").input("a", F32, a).input("b", F32, b)
}

#[test]
fn fused_matmul_multiplies_vectors_and_batches_transposed() {
    assert_eq!(first(&fused_matmul(&[3], &[3, 4])), some(F32, &[4]));
    assert_eq!(first(&fused_matmul(&[2, 3], &[3])), some(F32, &[2]));
    // A batch transposed: [3, 2, 4] read as [2, 3, 4].
    assert_eq!(
        first(&fused_matmul(&[3, 2, 4], &[2, 4, 5]).int("transBatchA", 1)),
        some(F32, &[2, 3, 5])
    );
    assert_eq!(
        first(&fused_matmul(&[2, 3, 4], &[5, 2, 4]).int("transBatchB", 1).int("transB", 1)),
        some(F32, &[2, 3, 5])
    );
    assert_eq!(
        refusal(&fused_matmul(&[2, 3], &[4, 5])),
        "[ShapeInferenceError] Incompatible dimensions for matrix multiplication"
    );
    assert_eq!(
        refusal(&fused_matmul(&[], &[4, 5])),
        "[ShapeInferenceError] Input tensors of wrong rank (0)."
    );
    let unshaped =
        OneNode::new(MS, "FusedMatMul").input_dims("a", F32, None).input("b", F32, &[3, 4]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn gather_nd_keeps_the_batch_of_the_indices_and_the_rest_of_the_data() {
    let node = |data: &[usize], indices: &[usize]| {
        OneNode::new(MS, "GatherND").input("data", F32, data).input("indices", I64, indices)
    };
    assert_eq!(first(&node(&[2, 3, 4], &[5, 2])), some(F32, &[5, 4]));
    assert_eq!(
        refusal(&node(&[2, 3], &[5, 3])),
        "[ShapeInferenceError] last dimension of indices must not be larger and rank of data tensor"
    );
    assert_eq!(
        refusal(&node(&[], &[5, 1])),
        "[ShapeInferenceError] both data and indices tensor need to have rank larger than zero."
    );
    let unshaped =
        OneNode::new(MS, "GatherND").input_dims("data", F32, None).input("indices", I64, &[1]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn pad_of_the_original_domain_checks_constant_pads_and_leaves_their_shape() {
    let pad = || OneNode::new(MS, "Pad").input("x", F32, &[2, 3]);
    // Constant pads of the right form: the original reads no shape from raw data.
    assert_eq!(first(&pad().weight("pads", I64, &[4], i64s(&[0, 1, 0, 1]))), Some((F32, None)));
    assert_eq!(first(&pad().weight("pads", I64, &[1, 4], i64s(&[0, 1, 0, 1]))), Some((F32, None)));
    let message = "[ShapeInferenceError] 'pads' input must be a 1D (shape: [input_rank]) or 2D tensor (shape: \
                   [1, input_rank]) of type int64";
    assert_eq!(refusal(&pad().weight("pads", I64, &[2, 2], i64s(&[0, 1, 0, 1]))), message);
    assert_eq!(refusal(&pad().weight("pads", I64, &[1, 1, 4], i64s(&[0, 1, 0, 1]))), message);
    // Pads from an input: every size unknown.
    assert_eq!(
        first(&pad().input("pads", I64, &[4])),
        Some((F32, Some(vec![Dim::Unknown, Dim::Unknown])))
    );
    assert_eq!(first(&unshaped("Pad", F32).input("pads", I64, &[4])), Some((F32, None)));
}

#[test]
fn unique_gives_unknown_counts_and_indices_of_the_input_shape() {
    let out = OneNode::new(MS, "Unique")
        .input("x", F32, &[5])
        .outputs(&["y", "idx", "counts"])
        .infer()
        .expect("infers");
    assert_eq!(out[0], Some((F32, Some(vec![Dim::Unknown]))));
    assert_eq!(out[1], some(I64, &[5]));
    assert_eq!(out[2], Some((I64, Some(vec![Dim::Unknown]))));
    let out = unshaped("Unique", F32).outputs(&["y", "idx", "counts"]).infer().expect("infers");
    assert_eq!(out[1], Some((I64, None)));
}

fn range(start: f32, limit: f32, delta: Option<f32>) -> OneNode {
    let node = OneNode::new(MS, "Range").weight("start", F32, &[], f32s(&[start])).weight(
        "limit",
        F32,
        &[],
        f32s(&[limit]),
    );
    match delta {
        Some(d) => node.weight("delta", F32, &[], f32s(&[d])),
        None => node,
    }
}

#[test]
fn range_counts_its_constant_elements() {
    assert_eq!(first(&range(0.0, 5.0, None)), some(F32, &[5]));
    assert_eq!(first(&range(0.0, 5.0, Some(2.0))), some(F32, &[3]));
    assert_eq!(first(&range(5.0, 0.0, Some(1.0))), some(F32, &[0]));
    assert_eq!(
        refusal(&range(0.0, 5.0, Some(0.0))),
        "[ShapeInferenceError] delta in Range operator can not be zero!"
    );
    assert_eq!(
        refusal(&range(0.0, f32::INFINITY, Some(1.0))),
        "[ShapeInferenceError] Range: the computed number of elements is not a finite value."
    );
    assert_eq!(
        refusal(&range(0.0, 1.0e30, Some(1.0))),
        "[ShapeInferenceError] Range: the computed number of elements exceeds the supported range."
    );
    // A limit from an input leaves the count unknown.
    let node =
        OneNode::new(MS, "Range").weight("start", F32, &[], f32s(&[0.0])).input("limit", F32, &[]);
    assert_eq!(first(&node), Some((F32, Some(vec![Dim::Unknown]))));
    // An empty start has no first element.
    let node = OneNode::new(MS, "Range").weight("start", F32, &[0], Vec::new()).weight(
        "limit",
        F32,
        &[],
        f32s(&[1.0]),
    );
    assert_eq!(
        refusal(&node),
        "[ShapeInferenceError] Range: raw_data size is smaller than the element size for the given data type."
    );
}

/// The refusals the other tests leave: an operand without a type, a second operand of rank 0, indices of rank 0, pads
/// of another element type and a range of a type the operator does not count.
#[test]
fn contrib_general_operators_refuse_untyped_scalar_and_mistyped_inputs() {
    let typed_message = "[TypeInferenceError] inputs are expected to have tensor type and output type should not \
                         be null.";
    let integer16 = |first_typed: bool| {
        let node = OneNode::new(MS, "MatMulInteger16");
        if first_typed {
            node.input("a", DataType::I16, &[2, 3]).untyped("b")
        } else {
            node.untyped("a").input("b", DataType::I16, &[3, 4])
        }
    };
    assert_eq!(refusal(&integer16(false)), typed_message);
    assert_eq!(refusal(&integer16(true)), typed_message);
    assert_eq!(
        refusal(&fused_matmul(&[4, 5], &[])),
        "[ShapeInferenceError] Input tensors of wrong rank (0)."
    );
    assert_eq!(
        refusal(&OneNode::new(MS, "GatherND").input("data", F32, &[2]).input("indices", I64, &[])),
        "[ShapeInferenceError] both data and indices tensor need to have rank larger than zero."
    );
    let pads = OneNode::new(MS, "Pad").input("x", F32, &[2, 3]).weight(
        "pads",
        I32,
        &[4],
        [0i32, 1, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect(),
    );
    assert!(refusal(&pads).contains("of type int64"), "{}", refusal(&pads));
    let bytes = OneNode::new(MS, "Range").weight("start", DataType::U8, &[], vec![0]).weight(
        "limit",
        DataType::U8,
        &[],
        vec![4],
    );
    assert!(refusal(&bytes).contains("Unsupported type") || refusal(&bytes).contains("uint8"));
}

/// A normalization the original registers in the standard domain at version 1, which opsets 7 to 16 hold.
fn norm(op: &'static str) -> OneNode {
    OneNode::new("", op).version(7)
}

#[test]
fn layer_normalizations_shape_their_statistics_from_the_axis() {
    let out = norm("LayerNormalization")
        .input("x", F32, &[2, 3, 4])
        .input("scale", F32, &[4])
        .int("axis", 1)
        .outputs(&["y", "mean", "inv"])
        .infer()
        .expect("infers");
    assert_eq!(out[1], some(F32, &[2, 1, 1]));
    assert_eq!(out[2], some(F32, &[2, 1, 1]));
    let out = norm("SimplifiedLayerNormalization")
        .input("x", F32, &[2, 3, 4])
        .input("scale", F32, &[4])
        .outputs(&["y", "inv"])
        .infer()
        .expect("infers");
    assert_eq!(out[0], Some((F32, None)));
    assert_eq!(out[1], some(F32, &[2, 3, 1]));
    for op in ["LayerNormalization", "SimplifiedLayerNormalization"] {
        let node = norm(op).input("x", F32, &[2, 3]).input("scale", F32, &[3]).int("axis", 2);
        assert_eq!(
            refusal(&node),
            "[ShapeInferenceError] axis 2 is not in valid range [-2,1]",
            "{op}"
        );
        let node = norm(op).input("x", F32, &[2, 3]).input("scale", F32, &[3]).int("axis", -3);
        assert_eq!(
            refusal(&node),
            "[ShapeInferenceError] axis -3 is not in valid range [-2,1]",
            "{op}"
        );
        let node =
            norm(op).input_dims("x", F32, None).input("scale", F32, &[3]).outputs(&["y", "s"]);
        assert_eq!(node.infer().expect("infers")[1], Some((F32, None)), "{op}");
    }
    let out = norm("SimplifiedLayerNormalization")
        .input("x", F32, &[2, 3])
        .input("scale", F32, &[3])
        .infer()
        .expect("infers");
    assert_eq!(out[0], Some((F32, None)));
}
