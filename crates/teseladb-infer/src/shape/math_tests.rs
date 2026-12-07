//! The inference of the family `math` of the format (026 T374): each refusal with its exact message, the older
//! versions of `Gemm`, `TopK`, `Expand` and `Softmax`, and the shapes it leaves unknown when an input has none.

use super::tests::{OneNode, fixed};
use crate::tensor::{DataType, Dim};

const F32: DataType = DataType::F32;
const I32: DataType = DataType::I32;
const I64: DataType = DataType::I64;
const U8: DataType = DataType::U8;
const I8: DataType = DataType::I8;

type Out = Option<(DataType, Option<Vec<Dim>>)>;

fn some(dtype: DataType, dims: &[usize]) -> Out {
    Some((dtype, fixed(dims)))
}

fn typed(dtype: DataType) -> Out {
    Some((dtype, None))
}

fn dims(d: &[Option<usize>]) -> Option<Vec<Dim>> {
    Some(d.iter().map(|v| v.map_or(Dim::Unknown, Dim::Value)).collect())
}

#[track_caller]
fn refused(node: &OneNode, message: &str) {
    assert_eq!(node.infer().expect_err("refused").message, message);
}

#[track_caller]
fn infers(node: &OneNode) -> Vec<Out> {
    node.infer().expect("infers")
}

fn op(name: &'static str) -> OneNode {
    OneNode::new("", name)
}

#[test]
fn gemm_7_and_13_check_their_ranks() {
    let gemm = |v: i64, a: Option<Vec<Dim>>, b: &[usize]| {
        op("Gemm").version(v).input_dims("a", F32, a).input("b", F32, b).input("c", F32, &[1])
    };
    // The schemas start at version 7.
    refused(&gemm(6, fixed(&[2, 3]), &[3, 5]), "operator ai.onnx:Gemm of opset 6 is not supported");
    let transposed = gemm(8, fixed(&[3, 2]), &[5, 3]).int("transA", 1).int("transB", 1);
    assert_eq!(infers(&transposed), vec![some(F32, &[2, 5])]);
    assert_eq!(infers(&gemm(7, None, &[3, 5])), vec![typed(F32)]);
    refused(&gemm(7, fixed(&[1, 2, 3]), &[3, 5]), "First input does not have rank 2");
    refused(&gemm(7, fixed(&[2, 3]), &[1, 3, 5]), "Second input does not have rank 2");
    // From 13 a missing shape leaves its dimensions unknown, and another rank is refused.
    assert_eq!(infers(&gemm(13, None, &[3, 5])), vec![Some((F32, dims(&[None, Some(5)])))]);
    refused(
        &gemm(13, fixed(&[1, 2, 3]), &[3, 5]),
        "Input 0 expected to have rank 2 but has rank 3 in node Gemm.",
    );
}

#[test]
fn matmul_refuses_scalars_and_unequal_inner_sizes() {
    let mm = |a: &[usize], b: &[usize]| op("MatMul").input("a", F32, a).input("b", F32, b);
    refused(&mm(&[], &[3]), "Input tensors of wrong rank (0).");
    refused(&mm(&[3], &[]), "Input tensors of wrong rank (0).");
    refused(&mm(&[2, 3], &[4, 5]), "Incompatible dimensions for matrix multiplication");
    let unknown =
        op("MatMul").input_dims("a", F32, dims(&[Some(2), None])).input("b", F32, &[4, 5]);
    assert_eq!(infers(&unknown), vec![some(F32, &[2, 5])]);
}

fn qlinear_matmul(zp_a: DataType, zp_b: DataType) -> OneNode {
    op("QLinearMatMul")
        .input("a", U8, &[2, 3])
        .input("a_scale", F32, &[])
        .input("a_zero_point", zp_a, &[])
        .input("b", I8, &[3, 4])
        .input("b_scale", F32, &[])
        .input("b_zero_point", zp_b, &[])
        .input("y_scale", F32, &[])
        .input("y_zero_point", U8, &[])
}

#[test]
fn qlinear_matmul_needs_zero_points_of_the_input_types() {
    assert_eq!(infers(&qlinear_matmul(U8, I8)), vec![some(U8, &[2, 4])]);
    refused(&qlinear_matmul(I8, I8), "input and zero_point pair is expected to have be same type.");
    refused(&qlinear_matmul(U8, U8), "input and zero_point pair is expected to have same type.");
}

/// `TopK` of version 1, in a model of opset 9.
#[test]
fn top_k_1_takes_k_from_its_attribute() {
    let top = |x: Option<Vec<Dim>>| {
        op("TopK").version(9).input_dims("x", F32, x).outputs(&["values", "indices"])
    };
    assert_eq!(
        infers(&top(fixed(&[3, 6])).int("k", 2)),
        vec![some(F32, &[3, 2]), some(I64, &[3, 2])]
    );
    assert_eq!(infers(&top(None).int("k", 2)), vec![typed(F32), typed(I64)]);
    refused(&top(fixed(&[3, 6])), "Invalid value for attribute k");
    refused(&top(fixed(&[3, 6])).int("k", 2).int("axis", 2), "Invalid value for attribute axis");
    refused(&top(fixed(&[3, 6])).int("k", 2).int("axis", -3), "Invalid value for attribute axis");
}

#[test]
fn top_k_10_checks_its_k_input() {
    let top = |x: Option<Vec<Dim>>, k: (DataType, &[usize], Vec<u8>)| {
        op("TopK")
            .version(11)
            .input_dims("x", F32, x)
            .weight("k", k.0, k.1, k.2)
            .outputs(&["values", "indices"])
    };
    let k64 = |v: i64| v.to_le_bytes().to_vec();
    assert_eq!(infers(&top(fixed(&[3, 6]), (I64, &[1], k64(2))))[0], some(F32, &[3, 2]));
    assert_eq!(infers(&top(None, (I64, &[1], k64(2))))[0], typed(F32));
    let two = [k64(2), k64(2)].concat();
    refused(
        &top(fixed(&[3, 6]), (I64, &[2], two)),
        "K input must be a one-dimensional tensor of size 1.",
    );
    refused(
        &top(fixed(&[3, 6]), (I32, &[1], 2i32.to_le_bytes().to_vec())),
        "K input must be of type int64.",
    );
    refused(
        &top(fixed(&[3, 6]), (I64, &[1], k64(9))),
        "Axis has less than the requested k elements.",
    );
}

#[test]
fn expand_8_needs_a_shape_of_one_dimension() {
    let expand = |shape: &[usize]| {
        op("Expand").version(8).input("x", F32, &[3, 1]).input("shape", I64, shape)
    };
    refused(&expand(&[2, 2]), "'shape' input must be 1D tensor");
    assert_eq!(infers(&expand(&[2])), vec![Some((F32, dims(&[Some(3), None])))]);
}

#[test]
fn det_needs_square_matrices() {
    let det = |x: Option<Vec<Dim>>| op("Det").input_dims("x", F32, x);
    assert_eq!(infers(&det(None)), vec![typed(F32)]);
    refused(&det(fixed(&[3])), "Input rank must be >= 2.");
    refused(
        &det(fixed(&[2, 3, 4])),
        "The inner-most 2 dimensions must have the same size (mat_w:4 != mat_h:3).",
    );
    assert_eq!(infers(&det(dims(&[Some(2), None, Some(4)]))), vec![some(F32, &[2])]);
}

#[test]
fn softmax_11_names_itself_in_lower_case() {
    let node = op("Softmax").version(11).input("x", F32, &[]);
    refused(&node, "Input rank must be >= 1 for softmax.");
}

/// An `Einsum` of `equation` over inputs of `shapes`.
fn einsum(equation: &str, shapes: &[Option<Vec<Dim>>]) -> OneNode {
    const NAMES: [&str; 3] = ["a", "b", "c"];
    let node = shapes
        .iter()
        .zip(NAMES)
        .fold(op("Einsum"), |n, (s, name)| n.input_dims(name, F32, s.clone()));
    node.attr_string("equation", equation)
}

#[test]
fn einsum_refuses_operands_and_ellipses_that_do_not_match() {
    // No equation, or an operand of no shape: no shape.
    assert_eq!(infers(&einsum("", &[fixed(&[2])])), vec![typed(F32)]);
    assert_eq!(infers(&einsum("i,i", &[fixed(&[2]), None])), vec![typed(F32)]);
    let mismatch = "Number of input tensors does not match the operands in the equation.";
    refused(&einsum("ij,jk->ik", &[fixed(&[2, 3])]), mismatch);
    refused(&einsum("ij->ij", &[fixed(&[2, 3]), fixed(&[3])]), mismatch);
    refused(
        &einsum("...ij->ij", &[fixed(&[2])]),
        "Ellipsis represents incompatible dimensions for input 0. Rank 1 is less than term size 2.",
    );
    refused(
        &einsum("...i,...i->...", &[fixed(&[2, 3, 4]), fixed(&[3, 4])]),
        "Ellipsis represents incompatible dimensions.",
    );
    refused(&einsum("->i", &[fixed(&[])]), "Einsum output label not in the inputs");
}

#[test]
fn einsum_broadcasts_ellipses_and_skips_other_signs() {
    // A second ellipsis of an unknown size keeps the first one's.
    let out = infers(&einsum("...i,...i->...", &[fixed(&[1, 4]), dims(&[None, Some(4)])]));
    assert_eq!(out, vec![some(F32, &[1])]);
    // Signs that are no letters are skipped, in the operands and in the result.
    let out = infers(&einsum("i.j->j.i", &[fixed(&[2, 3])]));
    assert_eq!(out, vec![some(F32, &[3, 2])]);
}
