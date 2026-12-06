// Origin: dab8404fb1bb2818d44faac8a2fa85b7f93b8e4339c5be69d67a3e44fa5c0b9b
//! The original's tests of `test/providers/cpu/math/einsum_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor):
//! ExplicitEinsumAsBatchedMatmul_Half, ExplicitEinsumAsDiagonalOp_Half,
//! ExplicitEinsumAsElementwiseMulOpWithOneScalar_Half, ExplicitEinsumAsIdentity_1D_input_Half,
//! ExplicitEinsumAsMatmul_Half, ExplicitEinsumAsOuterProductOp_2D_input_Half,
//! ExplicitEinsumAsReduceOp_2D_input_0_Half, ExplicitEinsumAsTensorContraction_Half,
//! ExplicitEinsumAsTransposeOp_2D_input_Half.

use crate::tests::miri_sample::sample;
use crate::tests::support::OpTester;

/// Under Miri, every this many cases of the original's parametrized suites run.
const SUITE_MIRI_STRIDE: usize = 16;

// Einsum.ExplicitEinsumAsIdentity_1D_input
#[test]
fn explicit_einsum_as_identity_1_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i->i");
    test.add_input::<f32>(&[5], &[0.9, 2.5, 2.3, 1.5, -4.5]);
    test.add_output::<f32>(&[5], &[0.9, 2.5, 2.3, 1.5, -4.5]);
    test.run();
}

// Einsum.ImplicitEinsumAsIdentity_1D_input
#[test]
fn implicit_einsum_as_identity_1_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i");
    test.add_input::<f32>(&[5], &[0.9, 2.5, 2.3, 1.5, -4.5]);
    test.add_output::<f32>(&[5], &[0.9, 2.5, 2.3, 1.5, -4.5]);
    test.run();
}

// Einsum.ExplicitEinsumAsTransposeOp_2D_input
#[test]
fn explicit_einsum_as_transpose_op_2_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ji->ij");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 3.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsTransposeOp_2D_input_With_Broadcasting
#[test]
fn explicit_einsum_as_transpose_op_2_d_input_with_broadcasting() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...i->i...");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 3.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedTransposeOp_3D_input
#[test]
fn explicit_einsum_as_batched_transpose_op_3_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ji->...ij");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2, 2], &[1.0, 3.0, 2.0, 4.0, 1.0, 3.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsTransposeOp_2D_input
#[test]
fn implicit_einsum_as_transpose_op_2_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ji");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 3.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsBatchedTransposeOp_3D_input
#[test]
fn implicit_einsum_as_batched_transpose_op_3_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ji");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2, 2], &[1.0, 3.0, 2.0, 4.0, 1.0, 3.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsReduceOp_2D_input_0
#[test]
fn explicit_einsum_as_reduce_op_2_d_input_0() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij->i");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2], &[3.0, 7.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsReduceOp_2D_input_1
#[test]
fn explicit_einsum_as_reduce_op_2_d_input_1() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij->j");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2], &[4.0, 6.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedReduceOp_3D_input_0
#[test]
fn explicit_einsum_as_batched_reduce_op_3_d_input_0() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ji->...j");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[3.0, 7.0, 3.0, 7.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedReduceOp_3D_input_1
#[test]
fn explicit_einsum_as_batched_reduce_op_3_d_input_1() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ji->...");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2], &[1.0e1, 1.0e1]);
    test.run();
}

// Einsum.ExplicitEinsumAsReduceWithTransposeOp_3D_input_0
#[test]
fn explicit_einsum_as_reduce_with_transpose_op_3_d_input_0() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ijk->ki");
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 1.0, 2.0, 3.0, 4.0,
            5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0,
        ],
    );
    test.add_output::<f32>(&[4, 2], &[15.0, 15.0, 18.0, 18.0, 21.0, 21.0, 24.0, 24.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsOuterProductOp_2D_input
#[test]
fn explicit_einsum_as_outer_product_op_2_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i,j->ij");
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<f32>(&[2], &[3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[3.0, 4.0, 6.0, 8.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsOuterProductWithTransposeOp_2D_input
#[test]
fn explicit_einsum_as_outer_product_with_transpose_op_2_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i,j->ji");
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<f32>(&[2], &[3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[3.0, 6.0, 4.0, 8.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsOuterProductWithTransposeOp_Multi_Input
#[test]
fn explicit_einsum_as_outer_product_with_transpose_op_multi_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i,j,k->jik");
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<f32>(&[2], &[3.0, 4.0]);
    test.add_input::<f32>(&[2], &[5.0, 6.0]);
    test.add_output::<f32>(&[2, 2, 2], &[15.0, 18.0, 3.0e1, 36.0, 2.0e1, 24.0, 4.0e1, 48.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsOuterProductOp_2D_input
#[test]
fn implicit_einsum_as_outer_product_op_2_d_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i,j,k");
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<f32>(&[2], &[3.0, 4.0]);
    test.add_input::<f32>(&[2], &[5.0, 6.0]);
    test.add_output::<f32>(&[2, 2, 2], &[15.0, 18.0, 2.0e1, 24.0, 3.0e1, 36.0, 4.0e1, 48.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsOuterProductOp_Multi_Input
#[test]
fn implicit_einsum_as_outer_product_op_multi_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i,j,k");
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<f32>(&[2], &[3.0, 4.0]);
    test.add_input::<f32>(&[2], &[5.0, 6.0]);
    test.add_output::<f32>(&[2, 2, 2], &[15.0, 18.0, 2.0e1, 24.0, 3.0e1, 36.0, 4.0e1, 48.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmul
#[test]
fn explicit_einsum_as_matmul() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk->ik");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[7.0, 1.0e1, 15.0, 22.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmulNhcw
#[test]
fn explicit_einsum_as_matmul_nhcw() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "aibj,ajbk->aibk");
    test.add_input::<f32>(&[1, 3, 1, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<f32>(&[1, 2, 1, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_output::<f32>(&[1, 3, 1, 3], &[9.0, 12.0, 15.0, 19.0, 26.0, 33.0, 29.0, 4.0e1, 51.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmulNhcwTransposeA
#[test]
fn explicit_einsum_as_matmul_nhcw_transpose_a() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ajbi,ajbk->aibk");
    test.add_input::<f32>(&[1, 2, 1, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<f32>(&[1, 2, 1, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_output::<f32>(&[1, 3, 1, 3], &[17.0, 22.0, 27.0, 22.0, 29.0, 36.0, 27.0, 36.0, 45.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmulNhcwTransposeB
#[test]
fn explicit_einsum_as_matmul_nhcw_transpose_b() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "aibj,akbj->aibk");
    test.add_input::<f32>(&[1, 3, 1, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<f32>(&[1, 3, 1, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_output::<f32>(&[1, 3, 1, 3], &[5.0, 11.0, 17.0, 11.0, 25.0, 39.0, 17.0, 39.0, 61.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmulWithUpperCasedLabel
#[test]
fn explicit_einsum_as_matmul_with_upper_cased_label() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iK,Kk->ik");
    test.add_input::<f32>(&[2, 1], &[1.0, 2.0]);
    test.add_input::<f32>(&[1, 2], &[1.0, 2.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmulWithUpperCasedOutputLabel
#[test]
fn explicit_einsum_as_matmul_with_upper_cased_output_label() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "Ki,ik->Kk");
    test.add_input::<f32>(&[2, 1], &[1.0, 2.0]);
    test.add_input::<f32>(&[1, 2], &[1.0, 2.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmul_Multi_Input
#[test]
fn explicit_einsum_as_matmul_multi_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk,kl->li");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[37.0, 81.0, 54.0, 118.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedMatmul
#[test]
fn explicit_einsum_as_batched_matmul() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "bij,bjk->bik");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2, 2], &[7.0, 1.0e1, 15.0, 22.0, 7.0, 1.0e1, 15.0, 22.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedMatmulWithBroadcasting_0
#[test]
fn explicit_einsum_as_batched_matmul_with_broadcasting_0() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ij,...jk->...ik");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2, 2], &[7.0, 1.0e1, 15.0, 22.0, 7.0, 1.0e1, 15.0, 22.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedMatmulWithBroadcasting_1
#[test]
fn explicit_einsum_as_batched_matmul_with_broadcasting_1() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ij,bjk->...ik");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2, 2], &[14.0, 2.0e1, 3.0e1, 44.0, 14.0, 2.0e1, 3.0e1, 44.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmul_OutputTransposed
#[test]
fn explicit_einsum_as_matmul_output_transposed() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk->ki");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[7.0, 15.0, 1.0e1, 22.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsMatmul_2
#[test]
fn explicit_einsum_as_matmul_2() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk->ik");
    test.add_input::<f32>(&[2, 1], &[2.0, 3.0]);
    test.add_input::<f32>(&[1, 2], &[1.0, 2.0]);
    test.add_output::<f32>(&[2, 2], &[2.0, 4.0, 3.0, 6.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsMatmul
#[test]
fn implicit_einsum_as_matmul() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[7.0, 1.0e1, 15.0, 22.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsMatmul_Multi_Input
#[test]
fn implicit_einsum_as_matmul_multi_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk,kl");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[37.0, 54.0, 81.0, 118.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsBatchedMatmul
#[test]
fn implicit_einsum_as_batched_matmul() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "bij,bjk");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[14.0, 2.0e1, 3.0e1, 44.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsBatchedMatmulWithBroadcasting_0
#[test]
fn implicit_einsum_as_batched_matmul_with_broadcasting_0() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ij,...jk");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2, 2], &[7.0, 1.0e1, 15.0, 22.0, 7.0, 1.0e1, 15.0, 22.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsMatmul_2
#[test]
fn implicit_einsum_as_matmul_2() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk");
    test.add_input::<f32>(&[2, 1], &[2.0, 3.0]);
    test.add_input::<f32>(&[1, 2], &[1.0, 2.0]);
    test.add_output::<f32>(&[2, 2], &[2.0, 4.0, 3.0, 6.0]);
    test.run();
}

// Einsum.DiagonalWithMatmul
#[test]
fn diagonal_with_matmul() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iij, jk");
    test.add_input::<f32>(
        &[2, 2, 3],
        &[1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 1.0, 2.0, 3.0],
    );
    test.add_input::<f32>(&[3, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
    test.add_output::<f32>(&[3], &[6.0e1, 72.0, 84.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsDiagonalOp
#[test]
fn explicit_einsum_as_diagonal_op() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ii->i");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2], &[1.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsDiagonalOp_1
#[test]
fn explicit_einsum_as_diagonal_op_1() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iii->i");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2], &[1.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsDiagonalOpWithAxisReduced
#[test]
fn explicit_einsum_as_diagonal_op_with_axis_reduced() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iji->j");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2], &[3.0, 7.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsDiagonalOpWithAxisPreserved
#[test]
fn explicit_einsum_as_diagonal_op_with_axis_preserved() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iji->ij");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 3.0, 2.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsDiagonalOpWithTranspose
#[test]
fn explicit_einsum_as_diagonal_op_with_transpose() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iji->ji");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsDiagonalOpWithTranspose_int32
#[test]
fn explicit_einsum_as_diagonal_op_with_transpose_int32() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iji->ji");
    test.add_input::<i32>(&[2, 2, 2], &[1, 2, 3, 4, 1, 2, 3, 4]);
    test.add_output::<i32>(&[2, 2], &[1, 2, 3, 4]);
    test.run();
}

// Einsum.ExplicitEinsumAsDiagonalOpWithTranspose_int64
#[test]
fn explicit_einsum_as_diagonal_op_with_transpose_int64() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iji->ji");
    test.add_input::<i64>(&[2, 2, 2], &[1, 2, 3, 4, 1, 2, 3, 4]);
    test.add_output::<i64>(&[2, 2], &[1, 2, 3, 4]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedDiagonalOp
#[test]
fn explicit_einsum_as_batched_diagonal_op() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ii->...i");
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    test.add_output::<f32>(&[3, 2], &[1.0, 4.0, 1.0, 4.0, 1.0, 4.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBatchedDiagonalOp_1
#[test]
fn explicit_einsum_as_batched_diagonal_op_1() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...iij->...j");
    test.add_input::<f32>(
        &[2, 2, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    test.add_output::<f32>(&[2, 2], &[4.0, 6.0, 4.0, 6.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsDiagonalOp
#[test]
fn implicit_einsum_as_diagonal_op() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ii");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[], &[5.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsDiagonalOp_1
#[test]
fn implicit_einsum_as_diagonal_op_1() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iii");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[], &[5.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsDiagonalOpWithAxisReduced
#[test]
fn implicit_einsum_as_diagonal_op_with_axis_reduced() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "iji");
    test.add_input::<f32>(&[2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2], &[3.0, 7.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsBatchedDiagonalOp
#[test]
fn implicit_einsum_as_batched_diagonal_op() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...ii");
    test.add_input::<f32>(&[2, 1, 2, 2], &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 1], &[5.0, 5.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsBatchedDiagonalOp_1
#[test]
fn implicit_einsum_as_batched_diagonal_op_1() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "...iij");
    test.add_input::<f32>(
        &[2, 2, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 3.0, 4.0],
    );
    test.add_output::<f32>(&[2, 2], &[4.0, 6.0, 4.0, 6.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsElementwiseMulOpWithOneScalar
#[test]
fn explicit_einsum_as_elementwise_mul_op_with_one_scalar() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", ",...i->...i");
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0e1, 2.0e1, 3.0e1, 4.0e1]);
    test.run();
}

// Einsum.ExplicitEinsumAsElementwiseMulOpWithTwoScalars_Multi_Input
#[test]
fn explicit_einsum_as_elementwise_mul_op_with_two_scalars_multi_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", ",...i,->...i");
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_output::<f32>(&[2, 2], &[1.0e2, 2.0e2, 3.0e2, 4.0e2]);
    test.run();
}

// Einsum.ExplicitEinsumAsElementwiseMulOpWithAllScalars
#[test]
fn explicit_einsum_as_elementwise_mul_op_with_all_scalars() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", ",->");
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0e1]);
    test.run();
}

// Einsum.ExplicitEinsumReduceAxesInInputToScalarOutput
#[test]
fn explicit_einsum_reduce_axes_in_input_to_scalar_output() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij->");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[], &[1.0e1]);
    test.run();
}

// Einsum.ExplicitEinsumReduceAxesInInputToScalarOutput_Multi_Input
#[test]
fn explicit_einsum_reduce_axes_in_input_to_scalar_output_multi_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ij,jk->");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[], &[54.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsElementwiseMulOpWithOneScalar
#[test]
fn implicit_einsum_as_elementwise_mul_op_with_one_scalar() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", ",...i");
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0e1, 2.0e1, 3.0e1, 4.0e1]);
    test.run();
}

// Einsum.ImplicitEinsumAsElementwiseMulOpWithThreeScalars_Multi_Input
#[test]
fn implicit_einsum_as_elementwise_mul_op_with_three_scalars_multi_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", ",...i,,");
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_output::<f32>(&[2, 2], &[1.0e3, 2.0e3, 3.0e3, 4.0e3]);
    test.run();
}

// Einsum.ImplicitEinsumAsElementwiseMulOpWithAllScalars
#[test]
fn implicit_einsum_as_elementwise_mul_op_with_all_scalars() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", ",");
    test.add_input::<f32>(&[], &[1.0e1]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0e1]);
    test.run();
}

// Einsum.ExplicitEinsumAsTensorContraction
#[test]
fn explicit_einsum_as_tensor_contraction() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abcd,ea->bcde");
    test.add_input::<f32>(
        &[2, 2, 2, 2],
        &[1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0],
    );
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 1.0, 2.0]);
    test.add_output::<f32>(
        &[2, 2, 2, 2],
        &[3.0, 3.0, 6.0, 6.0, 3.0, 3.0, 6.0, 6.0, 3.0, 3.0, 6.0, 6.0, 3.0, 3.0, 6.0, 6.0],
    );
    test.run();
}

// Einsum.ExplicitEinsumAsTensorContractionReshapeFinal
#[test]
fn explicit_einsum_as_tensor_contraction_reshape_final() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "sbcd,es,eh->bce");
    test.add_input::<f32>(
        &[2, 2, 2, 2],
        &[1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0],
    );
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, -6.0, 2.0]);
    test.add_input::<f32>(&[2, 2], &[3.0, 4.0, 5.0, 6.0]);
    test.add_output::<f32>(&[2, 2, 2], &[63.0, -132.0, 63.0, -132.0, 63.0, -132.0, 63.0, -132.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsTensorContractionReshapeLeft
#[test]
fn explicit_einsum_as_tensor_contraction_reshape_left() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "bsnh,btnh->bnts");
    test.add_input::<f32>(&[2, 1, 2, 2], &[1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0]);
    test.add_input::<f32>(
        &[2, 2, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0],
    );
    test.add_output::<f32>(&[2, 2, 2, 1], &[5.0, 17.0, 11.0, 23.0, 29.0, 41.0, 35.0, 47.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsTensorContractionSameInput
#[test]
fn explicit_einsum_as_tensor_contraction_same_input() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "nchw,nchw->nch");
    test.add_input::<f32>(
        &[1, 3, 2, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 3.0,
            4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1,
        ],
    );
    test.add_input::<f32>(
        &[1, 3, 2, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 3.0,
            4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1,
        ],
    );
    test.add_output::<f32>(&[1, 3, 2], &[3.0e1, 174.0, 54.0, 2.3e2, 86.0, 294.0]);
    test.run();
}

// Einsum.ImplicitEinsumAsTensorContraction
#[test]
fn implicit_einsum_as_tensor_contraction() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abcd,ea");
    test.add_input::<f32>(
        &[2, 2, 2, 2],
        &[1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0],
    );
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 1.0, 2.0]);
    test.add_output::<f32>(
        &[2, 2, 2, 2],
        &[3.0, 3.0, 6.0, 6.0, 3.0, 3.0, 6.0, 6.0, 3.0, 3.0, 6.0, 6.0, 3.0, 3.0, 6.0, 6.0],
    );
    test.run();
}

// Einsum.EinsumEmptyInputOuterProduct
#[test]
fn einsum_empty_input_outer_product() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i,j->ij");
    test.add_input::<f32>(&[0], &[]);
    test.add_input::<f32>(&[0], &[]);
    test.add_output::<f32>(&[0, 0], &[]);
    test.run();
}

// Einsum.EinsumEmptyInputTranspose
#[test]
fn einsum_empty_input_transpose() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ab,ba->ab");
    test.add_input::<f32>(&[0, 1], &[]);
    test.add_input::<f32>(&[1, 0], &[]);
    test.add_output::<f32>(&[0, 1], &[]);
    test.run();
}

// Einsum.EinsumEmptyInputVanish
#[test]
fn einsum_empty_input_vanish() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "ab,ba->a");
    test.add_input::<f32>(&[1, 0], &[]);
    test.add_input::<f32>(&[0, 1], &[]);
    test.add_output::<f32>(&[1], &[0.0]);
    test.run();
}

// Einsum.EinsumEmptyInputVanish3d
#[test]
fn einsum_empty_input_vanish3d() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abc,bad->ad");
    test.add_input::<f32>(&[10, 0, 10], &[]);
    test.add_input::<f32>(&[0, 10, 1], &[]);
    test.add_output::<f32>(&[10, 1], &[0.0; 10]);
    test.run();
}

// Einsum.EinsumEmptyInputVanish3d2empty
#[test]
fn einsum_empty_input_vanish3d2empty() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abc,bcd->ad");
    test.add_input::<f32>(&[0, 0, 0], &[]);
    test.add_input::<f32>(&[0, 0, 1], &[]);
    test.add_output::<f32>(&[0, 1], &[]);
    test.run();
}

// Einsum.ExplicitEinsumAs5DContraction
#[test]
fn explicit_einsum_as5_d_contraction() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "bcknd,bckns->bcnds");
    test.add_input::<f32>(&[1, 1, 2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    test.add_input::<f32>(&[1, 1, 2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    test.add_output::<f32>(&[1, 1, 2, 2, 2], &[26.0, 32.0, 32.0, 4.0e1, 58.0, 68.0, 68.0, 8.0e1]);
    test.run();
}

// Einsum.ExplicitEinsumAs5DContraction_abcde_abcdf
#[test]
fn explicit_einsum_as5_d_contraction_abcde_abcdf() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abcde,abcdf->abef");
    test.add_input::<f32>(&[1, 1, 2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    test.add_input::<f32>(&[1, 1, 2, 2, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    test.add_output::<f32>(&[1, 1, 2, 2], &[84.0, 1.0e2, 1.0e2, 1.2e2]);
    test.run();
}

// Einsum.ExplicitEinsumAs5DContraction_abcde_afcde
#[test]
fn explicit_einsum_as5_d_contraction_abcde_afcde() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abcde,afcde->abf");
    test.add_input::<f32>(
        &[1, 2, 2, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0],
    );
    test.add_input::<f32>(
        &[1, 2, 2, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0],
    );
    test.add_output::<f32>(&[1, 2, 2], &[204.0, 492.0, 492.0, 1292.0]);
    test.run();
}

// Einsum.ExplicitEinsumAs5DReduction
#[test]
fn explicit_einsum_as5_d_reduction() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abcde->ace");
    test.add_input::<f32>(
        &[2, 2, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1,
            31.0, 32.0,
        ],
    );
    test.add_output::<f32>(&[2, 2, 2], &[24.0, 28.0, 4.0e1, 44.0, 88.0, 92.0, 104.0, 108.0]);
    test.run();
}

// Einsum.ExplicitEinsumAs6DContraction
#[test]
fn explicit_einsum_as6_d_contraction() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abcdef,abcdeg->abcfg");
    test.add_input::<f32>(&[1, 1, 1, 1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[1, 1, 1, 1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[1, 1, 1, 2, 2], &[1.0e1, 14.0, 14.0, 2.0e1]);
    test.run();
}

// Einsum.ExplicitEinsumAs6DReduction
#[test]
fn explicit_einsum_as6_d_reduction() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "abcdef->adf");
    test.add_input::<f32>(
        &[2, 2, 2, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1,
            31.0, 32.0, 33.0, 34.0, 35.0, 36.0, 37.0, 38.0, 39.0, 4.0e1, 41.0, 42.0, 43.0, 44.0,
            45.0, 46.0, 47.0, 48.0, 49.0, 5.0e1, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0, 57.0, 58.0,
            59.0, 6.0e1, 61.0, 62.0, 63.0, 64.0,
        ],
    );
    test.add_output::<f32>(&[2, 2, 2], &[112.0, 1.2e2, 144.0, 152.0, 368.0, 376.0, 4.0e2, 408.0]);
    test.run();
}

// Einsum.ExplicitEinsumAsBilinearFormToScalar
#[test]
fn explicit_einsum_as_bilinear_form_to_scalar() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.add_attribute_string("equation", "i,ij,j->");
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input::<f32>(&[4], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[], &[5.0e2]);
    test.run();
}

/// The original's `case0`: equation, output shape and expected values.
const CASE0: &[(&str, &[usize], &[f32])] = &[
    ("abc,cd->abc", &[2, 2, 2], &[0.0, 5.0, 2.0, 15.0, 4.0, 25.0, 6.0, 35.0]),
    ("abc,cd->abd", &[2, 2, 2], &[2.0, 3.0, 6.0, 11.0, 10.0, 19.0, 14.0, 27.0]),
    ("abc,cd->acd", &[2, 2, 2], &[0.0, 2.0, 8.0, 12.0, 0.0, 10.0, 24.0, 36.0]),
    ("abc,dc->abd", &[2, 2, 2], &[1.0, 3.0, 3.0, 13.0, 5.0, 23.0, 7.0, 33.0]),
    ("abc,dc->abc", &[2, 2, 2], &[0.0, 4.0, 4.0, 12.0, 8.0, 20.0, 12.0, 28.0]),
    ("abc,dc->acd", &[2, 2, 2], &[0.0, 4.0, 4.0, 12.0, 0.0, 20.0, 12.0, 36.0]),
    ("acb,cd->acd", &[2, 2, 2], &[0.0, 1.0, 10.0, 15.0, 0.0, 9.0, 26.0, 39.0]),
    ("acb,cd->abc", &[2, 2, 2], &[0.0, 10.0, 1.0, 15.0, 4.0, 30.0, 5.0, 35.0]),
    ("acb,cd->abd", &[2, 2, 2], &[4.0, 6.0, 6.0, 10.0, 12.0, 22.0, 14.0, 26.0]),
    ("acb,dc->acd", &[2, 2, 2], &[0.0, 2.0, 5.0, 15.0, 0.0, 18.0, 13.0, 39.0]),
    ("acb,dc->abd", &[2, 2, 2], &[2.0, 6.0, 3.0, 11.0, 6.0, 26.0, 7.0, 31.0]),
    ("acb,dc->abc", &[2, 2, 2], &[0.0, 8.0, 2.0, 12.0, 8.0, 24.0, 10.0, 28.0]),
    ("bac,cd->bac", &[2, 2, 2], &[0.0, 5.0, 2.0, 15.0, 4.0, 25.0, 6.0, 35.0]),
    ("bac,cd->bad", &[2, 2, 2], &[2.0, 3.0, 6.0, 11.0, 10.0, 19.0, 14.0, 27.0]),
    ("bac,cd->bcd", &[2, 2, 2], &[0.0, 2.0, 8.0, 12.0, 0.0, 10.0, 24.0, 36.0]),
    ("bac,dc->bad", &[2, 2, 2], &[1.0, 3.0, 3.0, 13.0, 5.0, 23.0, 7.0, 33.0]),
    ("bac,dc->bac", &[2, 2, 2], &[0.0, 4.0, 4.0, 12.0, 8.0, 20.0, 12.0, 28.0]),
    ("bac,dc->bcd", &[2, 2, 2], &[0.0, 4.0, 4.0, 12.0, 0.0, 20.0, 12.0, 36.0]),
    ("bca,cd->bcd", &[2, 2, 2], &[0.0, 1.0, 10.0, 15.0, 0.0, 9.0, 26.0, 39.0]),
    ("bca,cd->bac", &[2, 2, 2], &[0.0, 10.0, 1.0, 15.0, 4.0, 30.0, 5.0, 35.0]),
    ("bca,cd->bad", &[2, 2, 2], &[4.0, 6.0, 6.0, 10.0, 12.0, 22.0, 14.0, 26.0]),
    ("bca,dc->bcd", &[2, 2, 2], &[0.0, 2.0, 5.0, 15.0, 0.0, 18.0, 13.0, 39.0]),
    ("bca,dc->bad", &[2, 2, 2], &[2.0, 6.0, 3.0, 11.0, 6.0, 26.0, 7.0, 31.0]),
    ("bca,dc->bac", &[2, 2, 2], &[0.0, 8.0, 2.0, 12.0, 8.0, 24.0, 10.0, 28.0]),
    ("cab,cd->cad", &[2, 2, 2], &[0.0, 1.0, 0.0, 5.0, 18.0, 27.0, 26.0, 39.0]),
    ("cab,cd->cbd", &[2, 2, 2], &[0.0, 2.0, 0.0, 4.0, 20.0, 30.0, 24.0, 36.0]),
    ("cab,dc->cad", &[2, 2, 2], &[0.0, 2.0, 0.0, 10.0, 9.0, 27.0, 13.0, 39.0]),
    ("cab,dc->cbd", &[2, 2, 2], &[0.0, 4.0, 0.0, 8.0, 10.0, 30.0, 12.0, 36.0]),
    ("cba,cd->cbd", &[2, 2, 2], &[0.0, 1.0, 0.0, 5.0, 18.0, 27.0, 26.0, 39.0]),
    ("cba,cd->cad", &[2, 2, 2], &[0.0, 2.0, 0.0, 4.0, 20.0, 30.0, 24.0, 36.0]),
    ("cba,dc->cbd", &[2, 2, 2], &[0.0, 2.0, 0.0, 10.0, 9.0, 27.0, 13.0, 39.0]),
    ("cba,dc->cad", &[2, 2, 2], &[0.0, 4.0, 0.0, 8.0, 10.0, 30.0, 12.0, 36.0]),
];

/// The original's `case1`: equation, output shape and expected values.
const CASE1: &[(&str, &[usize], &[f32])] = &[
    ("abc,cd,def->abd", &[2, 2, 2], &[12.0, 66.0, 36.0, 242.0, 60.0, 418.0, 84.0, 594.0]),
    ("abc,cd,def->abe", &[2, 2, 2], &[29.0, 49.0, 105.0, 173.0, 181.0, 297.0, 257.0, 421.0]),
    ("abc,cd,def->acd", &[2, 2, 2], &[0.0, 44.0, 48.0, 264.0, 0.0, 220.0, 144.0, 792.0]),
    ("abc,cd,def->ace", &[2, 2, 2], &[18.0, 26.0, 116.0, 196.0, 90.0, 130.0, 348.0, 588.0]),
    ("abc,cd,dfe->abd", &[2, 2, 2], &[12.0, 66.0, 36.0, 242.0, 60.0, 418.0, 84.0, 594.0]),
    ("abc,cd,dfe->abf", &[2, 2, 2], &[29.0, 49.0, 105.0, 173.0, 181.0, 297.0, 257.0, 421.0]),
    ("abc,cd,dfe->acd", &[2, 2, 2], &[0.0, 44.0, 48.0, 264.0, 0.0, 220.0, 144.0, 792.0]),
    ("abc,cd,dfe->acf", &[2, 2, 2], &[18.0, 26.0, 116.0, 196.0, 90.0, 130.0, 348.0, 588.0]),
    ("abc,cd,edf->abe", &[2, 2, 2], &[17.0, 57.0, 61.0, 197.0, 105.0, 337.0, 149.0, 477.0]),
    ("abc,cd,edf->abd", &[2, 2, 2], &[20.0, 54.0, 60.0, 198.0, 100.0, 342.0, 140.0, 486.0]),
    ("abc,cd,edf->ace", &[2, 2, 2], &[10.0, 26.0, 68.0, 228.0, 50.0, 130.0, 204.0, 684.0]),
    ("abc,cd,edf->acd", &[2, 2, 2], &[0.0, 36.0, 80.0, 216.0, 0.0, 180.0, 240.0, 648.0]),
    ("abc,cd,efd->abe", &[2, 2, 2], &[16.0, 56.0, 56.0, 192.0, 96.0, 328.0, 136.0, 464.0]),
    ("abc,cd,efd->abf", &[2, 2, 2], &[26.0, 46.0, 90.0, 158.0, 154.0, 270.0, 218.0, 382.0]),
    ("abc,cd,efd->ace", &[2, 2, 2], &[8.0, 24.0, 64.0, 224.0, 40.0, 120.0, 192.0, 672.0]),
    ("abc,cd,efd->acf", &[2, 2, 2], &[12.0, 20.0, 104.0, 184.0, 60.0, 100.0, 312.0, 552.0]),
    ("abc,cd,fde->abf", &[2, 2, 2], &[17.0, 57.0, 61.0, 197.0, 105.0, 337.0, 149.0, 477.0]),
    ("abc,cd,fde->abd", &[2, 2, 2], &[20.0, 54.0, 60.0, 198.0, 100.0, 342.0, 140.0, 486.0]),
    ("abc,cd,fde->acf", &[2, 2, 2], &[10.0, 26.0, 68.0, 228.0, 50.0, 130.0, 204.0, 684.0]),
    ("abc,cd,fde->acd", &[2, 2, 2], &[0.0, 36.0, 80.0, 216.0, 0.0, 180.0, 240.0, 648.0]),
    ("abc,cd,fed->abf", &[2, 2, 2], &[16.0, 56.0, 56.0, 192.0, 96.0, 328.0, 136.0, 464.0]),
    ("abc,cd,fed->abe", &[2, 2, 2], &[26.0, 46.0, 90.0, 158.0, 154.0, 270.0, 218.0, 382.0]),
    ("abc,cd,fed->acf", &[2, 2, 2], &[8.0, 24.0, 64.0, 224.0, 40.0, 120.0, 192.0, 672.0]),
    ("abc,cd,fed->ace", &[2, 2, 2], &[12.0, 20.0, 104.0, 184.0, 60.0, 100.0, 312.0, 552.0]),
    ("abc,dc,def->abd", &[2, 2, 2], &[6.0, 66.0, 18.0, 286.0, 30.0, 506.0, 42.0, 726.0]),
    ("abc,dc,def->abe", &[2, 2, 2], &[28.0, 44.0, 120.0, 184.0, 212.0, 324.0, 304.0, 464.0]),
    ("abc,dc,def->acd", &[2, 2, 2], &[0.0, 88.0, 24.0, 264.0, 0.0, 440.0, 72.0, 792.0]),
    ("abc,dc,def->ace", &[2, 2, 2], &[36.0, 52.0, 112.0, 176.0, 180.0, 260.0, 336.0, 528.0]),
    ("abc,dc,dfe->abd", &[2, 2, 2], &[6.0, 66.0, 18.0, 286.0, 30.0, 506.0, 42.0, 726.0]),
    ("abc,dc,dfe->abf", &[2, 2, 2], &[28.0, 44.0, 120.0, 184.0, 212.0, 324.0, 304.0, 464.0]),
    ("abc,dc,dfe->acd", &[2, 2, 2], &[0.0, 88.0, 24.0, 264.0, 0.0, 440.0, 72.0, 792.0]),
    ("abc,dc,dfe->acf", &[2, 2, 2], &[36.0, 52.0, 112.0, 176.0, 180.0, 260.0, 336.0, 528.0]),
    ("abc,dc,edf->abe", &[2, 2, 2], &[16.0, 48.0, 68.0, 196.0, 120.0, 344.0, 172.0, 492.0]),
    ("abc,dc,edf->abd", &[2, 2, 2], &[10.0, 54.0, 30.0, 234.0, 50.0, 414.0, 70.0, 594.0]),
    ("abc,dc,edf->ace", &[2, 2, 2], &[20.0, 52.0, 64.0, 192.0, 100.0, 260.0, 192.0, 576.0]),
    ("abc,dc,edf->acd", &[2, 2, 2], &[0.0, 72.0, 40.0, 216.0, 0.0, 360.0, 120.0, 648.0]),
    ("abc,dc,efd->abe", &[2, 2, 2], &[14.0, 46.0, 58.0, 186.0, 102.0, 326.0, 146.0, 466.0]),
    ("abc,dc,efd->abf", &[2, 2, 2], &[22.0, 38.0, 90.0, 154.0, 158.0, 270.0, 226.0, 386.0]),
    ("abc,dc,efd->ace", &[2, 2, 2], &[16.0, 48.0, 56.0, 184.0, 80.0, 240.0, 168.0, 552.0]),
    ("abc,dc,efd->acf", &[2, 2, 2], &[24.0, 40.0, 88.0, 152.0, 120.0, 200.0, 264.0, 456.0]),
    ("abc,dc,fde->abf", &[2, 2, 2], &[16.0, 48.0, 68.0, 196.0, 120.0, 344.0, 172.0, 492.0]),
    ("abc,dc,fde->abd", &[2, 2, 2], &[10.0, 54.0, 30.0, 234.0, 50.0, 414.0, 70.0, 594.0]),
    ("abc,dc,fde->acf", &[2, 2, 2], &[20.0, 52.0, 64.0, 192.0, 100.0, 260.0, 192.0, 576.0]),
    ("abc,dc,fde->acd", &[2, 2, 2], &[0.0, 72.0, 40.0, 216.0, 0.0, 360.0, 120.0, 648.0]),
    ("abc,dc,fed->abf", &[2, 2, 2], &[14.0, 46.0, 58.0, 186.0, 102.0, 326.0, 146.0, 466.0]),
    ("abc,dc,fed->abe", &[2, 2, 2], &[22.0, 38.0, 90.0, 154.0, 158.0, 270.0, 226.0, 386.0]),
    ("abc,dc,fed->acf", &[2, 2, 2], &[16.0, 48.0, 56.0, 184.0, 80.0, 240.0, 168.0, 552.0]),
    ("abc,dc,fed->ace", &[2, 2, 2], &[24.0, 40.0, 88.0, 152.0, 120.0, 200.0, 264.0, 456.0]),
    ("acb,cd,def->acd", &[2, 2, 2], &[0.0, 22.0, 60.0, 330.0, 0.0, 198.0, 156.0, 858.0]),
    ("acb,cd,def->ace", &[2, 2, 2], &[9.0, 13.0, 145.0, 245.0, 81.0, 117.0, 377.0, 637.0]),
    ("acb,cd,def->abd", &[2, 2, 2], &[24.0, 132.0, 36.0, 220.0, 72.0, 484.0, 84.0, 572.0]),
    ("acb,cd,def->abe", &[2, 2, 2], &[58.0, 98.0, 96.0, 160.0, 210.0, 346.0, 248.0, 408.0]),
    ("acb,cd,dfe->acd", &[2, 2, 2], &[0.0, 22.0, 60.0, 330.0, 0.0, 198.0, 156.0, 858.0]),
    ("acb,cd,dfe->acf", &[2, 2, 2], &[9.0, 13.0, 145.0, 245.0, 81.0, 117.0, 377.0, 637.0]),
    ("acb,cd,dfe->abd", &[2, 2, 2], &[24.0, 132.0, 36.0, 220.0, 72.0, 484.0, 84.0, 572.0]),
    ("acb,cd,dfe->abf", &[2, 2, 2], &[58.0, 98.0, 96.0, 160.0, 210.0, 346.0, 248.0, 408.0]),
    ("acb,cd,edf->ace", &[2, 2, 2], &[5.0, 13.0, 85.0, 285.0, 45.0, 117.0, 221.0, 741.0]),
    ("acb,cd,edf->acd", &[2, 2, 2], &[0.0, 18.0, 100.0, 270.0, 0.0, 162.0, 260.0, 702.0]),
    ("acb,cd,edf->abe", &[2, 2, 2], &[34.0, 114.0, 56.0, 184.0, 122.0, 394.0, 144.0, 464.0]),
    ("acb,cd,edf->abd", &[2, 2, 2], &[40.0, 108.0, 60.0, 180.0, 120.0, 396.0, 140.0, 468.0]),
    ("acb,cd,efd->ace", &[2, 2, 2], &[4.0, 12.0, 80.0, 280.0, 36.0, 108.0, 208.0, 728.0]),
    ("acb,cd,efd->acf", &[2, 2, 2], &[6.0, 10.0, 130.0, 230.0, 54.0, 90.0, 338.0, 598.0]),
    ("acb,cd,efd->abe", &[2, 2, 2], &[32.0, 112.0, 52.0, 180.0, 112.0, 384.0, 132.0, 452.0]),
    ("acb,cd,efd->abf", &[2, 2, 2], &[52.0, 92.0, 84.0, 148.0, 180.0, 316.0, 212.0, 372.0]),
    ("acb,cd,fde->acf", &[2, 2, 2], &[5.0, 13.0, 85.0, 285.0, 45.0, 117.0, 221.0, 741.0]),
    ("acb,cd,fde->acd", &[2, 2, 2], &[0.0, 18.0, 100.0, 270.0, 0.0, 162.0, 260.0, 702.0]),
    ("acb,cd,fde->abf", &[2, 2, 2], &[34.0, 114.0, 56.0, 184.0, 122.0, 394.0, 144.0, 464.0]),
    ("acb,cd,fde->abd", &[2, 2, 2], &[40.0, 108.0, 60.0, 180.0, 120.0, 396.0, 140.0, 468.0]),
    ("acb,cd,fed->acf", &[2, 2, 2], &[4.0, 12.0, 80.0, 280.0, 36.0, 108.0, 208.0, 728.0]),
    ("acb,cd,fed->ace", &[2, 2, 2], &[6.0, 10.0, 130.0, 230.0, 54.0, 90.0, 338.0, 598.0]),
    ("acb,cd,fed->abf", &[2, 2, 2], &[32.0, 112.0, 52.0, 180.0, 112.0, 384.0, 132.0, 452.0]),
    ("acb,cd,fed->abe", &[2, 2, 2], &[52.0, 92.0, 84.0, 148.0, 180.0, 316.0, 212.0, 372.0]),
    ("acb,dc,def->acd", &[2, 2, 2], &[0.0, 44.0, 30.0, 330.0, 0.0, 396.0, 78.0, 858.0]),
    ("acb,dc,def->ace", &[2, 2, 2], &[18.0, 26.0, 140.0, 220.0, 162.0, 234.0, 364.0, 572.0]),
    ("acb,dc,def->abd", &[2, 2, 2], &[12.0, 132.0, 18.0, 242.0, 36.0, 572.0, 42.0, 682.0]),
    ("acb,dc,def->abe", &[2, 2, 2], &[56.0, 88.0, 102.0, 158.0, 240.0, 368.0, 286.0, 438.0]),
    ("acb,dc,dfe->acd", &[2, 2, 2], &[0.0, 44.0, 30.0, 330.0, 0.0, 396.0, 78.0, 858.0]),
    ("acb,dc,dfe->acf", &[2, 2, 2], &[18.0, 26.0, 140.0, 220.0, 162.0, 234.0, 364.0, 572.0]),
    ("acb,dc,dfe->abd", &[2, 2, 2], &[12.0, 132.0, 18.0, 242.0, 36.0, 572.0, 42.0, 682.0]),
    ("acb,dc,dfe->abf", &[2, 2, 2], &[56.0, 88.0, 102.0, 158.0, 240.0, 368.0, 286.0, 438.0]),
    ("acb,dc,edf->ace", &[2, 2, 2], &[10.0, 26.0, 80.0, 240.0, 90.0, 234.0, 208.0, 624.0]),
    ("acb,dc,edf->acd", &[2, 2, 2], &[0.0, 36.0, 50.0, 270.0, 0.0, 324.0, 130.0, 702.0]),
    ("acb,dc,edf->abe", &[2, 2, 2], &[32.0, 96.0, 58.0, 170.0, 136.0, 392.0, 162.0, 466.0]),
    ("acb,dc,edf->abd", &[2, 2, 2], &[20.0, 108.0, 30.0, 198.0, 60.0, 468.0, 70.0, 558.0]),
    ("acb,dc,efd->ace", &[2, 2, 2], &[8.0, 24.0, 70.0, 230.0, 72.0, 216.0, 182.0, 598.0]),
    ("acb,dc,efd->acf", &[2, 2, 2], &[12.0, 20.0, 110.0, 190.0, 108.0, 180.0, 286.0, 494.0]),
    ("acb,dc,efd->abe", &[2, 2, 2], &[28.0, 92.0, 50.0, 162.0, 116.0, 372.0, 138.0, 442.0]),
    ("acb,dc,efd->abf", &[2, 2, 2], &[44.0, 76.0, 78.0, 134.0, 180.0, 308.0, 214.0, 366.0]),
    ("acb,dc,fde->acf", &[2, 2, 2], &[10.0, 26.0, 80.0, 240.0, 90.0, 234.0, 208.0, 624.0]),
    ("acb,dc,fde->acd", &[2, 2, 2], &[0.0, 36.0, 50.0, 270.0, 0.0, 324.0, 130.0, 702.0]),
    ("acb,dc,fde->abf", &[2, 2, 2], &[32.0, 96.0, 58.0, 170.0, 136.0, 392.0, 162.0, 466.0]),
    ("acb,dc,fde->abd", &[2, 2, 2], &[20.0, 108.0, 30.0, 198.0, 60.0, 468.0, 70.0, 558.0]),
    ("acb,dc,fed->acf", &[2, 2, 2], &[8.0, 24.0, 70.0, 230.0, 72.0, 216.0, 182.0, 598.0]),
    ("acb,dc,fed->ace", &[2, 2, 2], &[12.0, 20.0, 110.0, 190.0, 108.0, 180.0, 286.0, 494.0]),
    ("acb,dc,fed->abf", &[2, 2, 2], &[28.0, 92.0, 50.0, 162.0, 116.0, 372.0, 138.0, 442.0]),
    ("acb,dc,fed->abe", &[2, 2, 2], &[44.0, 76.0, 78.0, 134.0, 180.0, 308.0, 214.0, 366.0]),
    ("bac,cd,def->bad", &[2, 2, 2], &[12.0, 66.0, 36.0, 242.0, 60.0, 418.0, 84.0, 594.0]),
    ("bac,cd,def->bae", &[2, 2, 2], &[29.0, 49.0, 105.0, 173.0, 181.0, 297.0, 257.0, 421.0]),
    ("bac,cd,def->bcd", &[2, 2, 2], &[0.0, 44.0, 48.0, 264.0, 0.0, 220.0, 144.0, 792.0]),
    ("bac,cd,def->bce", &[2, 2, 2], &[18.0, 26.0, 116.0, 196.0, 90.0, 130.0, 348.0, 588.0]),
    ("bac,cd,dfe->bad", &[2, 2, 2], &[12.0, 66.0, 36.0, 242.0, 60.0, 418.0, 84.0, 594.0]),
    ("bac,cd,dfe->baf", &[2, 2, 2], &[29.0, 49.0, 105.0, 173.0, 181.0, 297.0, 257.0, 421.0]),
    ("bac,cd,dfe->bcd", &[2, 2, 2], &[0.0, 44.0, 48.0, 264.0, 0.0, 220.0, 144.0, 792.0]),
    ("bac,cd,dfe->bcf", &[2, 2, 2], &[18.0, 26.0, 116.0, 196.0, 90.0, 130.0, 348.0, 588.0]),
    ("bac,cd,edf->bae", &[2, 2, 2], &[17.0, 57.0, 61.0, 197.0, 105.0, 337.0, 149.0, 477.0]),
    ("bac,cd,edf->bad", &[2, 2, 2], &[20.0, 54.0, 60.0, 198.0, 100.0, 342.0, 140.0, 486.0]),
    ("bac,cd,edf->bce", &[2, 2, 2], &[10.0, 26.0, 68.0, 228.0, 50.0, 130.0, 204.0, 684.0]),
    ("bac,cd,edf->bcd", &[2, 2, 2], &[0.0, 36.0, 80.0, 216.0, 0.0, 180.0, 240.0, 648.0]),
    ("bac,cd,efd->bae", &[2, 2, 2], &[16.0, 56.0, 56.0, 192.0, 96.0, 328.0, 136.0, 464.0]),
    ("bac,cd,efd->baf", &[2, 2, 2], &[26.0, 46.0, 90.0, 158.0, 154.0, 270.0, 218.0, 382.0]),
    ("bac,cd,efd->bce", &[2, 2, 2], &[8.0, 24.0, 64.0, 224.0, 40.0, 120.0, 192.0, 672.0]),
    ("bac,cd,efd->bcf", &[2, 2, 2], &[12.0, 20.0, 104.0, 184.0, 60.0, 100.0, 312.0, 552.0]),
    ("bac,cd,fde->baf", &[2, 2, 2], &[17.0, 57.0, 61.0, 197.0, 105.0, 337.0, 149.0, 477.0]),
    ("bac,cd,fde->bad", &[2, 2, 2], &[20.0, 54.0, 60.0, 198.0, 100.0, 342.0, 140.0, 486.0]),
    ("bac,cd,fde->bcf", &[2, 2, 2], &[10.0, 26.0, 68.0, 228.0, 50.0, 130.0, 204.0, 684.0]),
    ("bac,cd,fde->bcd", &[2, 2, 2], &[0.0, 36.0, 80.0, 216.0, 0.0, 180.0, 240.0, 648.0]),
    ("bac,cd,fed->baf", &[2, 2, 2], &[16.0, 56.0, 56.0, 192.0, 96.0, 328.0, 136.0, 464.0]),
    ("bac,cd,fed->bae", &[2, 2, 2], &[26.0, 46.0, 90.0, 158.0, 154.0, 270.0, 218.0, 382.0]),
    ("bac,cd,fed->bcf", &[2, 2, 2], &[8.0, 24.0, 64.0, 224.0, 40.0, 120.0, 192.0, 672.0]),
    ("bac,cd,fed->bce", &[2, 2, 2], &[12.0, 20.0, 104.0, 184.0, 60.0, 100.0, 312.0, 552.0]),
    ("bac,dc,def->bad", &[2, 2, 2], &[6.0, 66.0, 18.0, 286.0, 30.0, 506.0, 42.0, 726.0]),
    ("bac,dc,def->bae", &[2, 2, 2], &[28.0, 44.0, 120.0, 184.0, 212.0, 324.0, 304.0, 464.0]),
    ("bac,dc,def->bcd", &[2, 2, 2], &[0.0, 88.0, 24.0, 264.0, 0.0, 440.0, 72.0, 792.0]),
    ("bac,dc,def->bce", &[2, 2, 2], &[36.0, 52.0, 112.0, 176.0, 180.0, 260.0, 336.0, 528.0]),
    ("bac,dc,dfe->bad", &[2, 2, 2], &[6.0, 66.0, 18.0, 286.0, 30.0, 506.0, 42.0, 726.0]),
    ("bac,dc,dfe->baf", &[2, 2, 2], &[28.0, 44.0, 120.0, 184.0, 212.0, 324.0, 304.0, 464.0]),
    ("bac,dc,dfe->bcd", &[2, 2, 2], &[0.0, 88.0, 24.0, 264.0, 0.0, 440.0, 72.0, 792.0]),
    ("bac,dc,dfe->bcf", &[2, 2, 2], &[36.0, 52.0, 112.0, 176.0, 180.0, 260.0, 336.0, 528.0]),
    ("bac,dc,edf->bae", &[2, 2, 2], &[16.0, 48.0, 68.0, 196.0, 120.0, 344.0, 172.0, 492.0]),
    ("bac,dc,edf->bad", &[2, 2, 2], &[10.0, 54.0, 30.0, 234.0, 50.0, 414.0, 70.0, 594.0]),
    ("bac,dc,edf->bce", &[2, 2, 2], &[20.0, 52.0, 64.0, 192.0, 100.0, 260.0, 192.0, 576.0]),
    ("bac,dc,edf->bcd", &[2, 2, 2], &[0.0, 72.0, 40.0, 216.0, 0.0, 360.0, 120.0, 648.0]),
    ("bac,dc,efd->bae", &[2, 2, 2], &[14.0, 46.0, 58.0, 186.0, 102.0, 326.0, 146.0, 466.0]),
    ("bac,dc,efd->baf", &[2, 2, 2], &[22.0, 38.0, 90.0, 154.0, 158.0, 270.0, 226.0, 386.0]),
    ("bac,dc,efd->bce", &[2, 2, 2], &[16.0, 48.0, 56.0, 184.0, 80.0, 240.0, 168.0, 552.0]),
    ("bac,dc,efd->bcf", &[2, 2, 2], &[24.0, 40.0, 88.0, 152.0, 120.0, 200.0, 264.0, 456.0]),
    ("bac,dc,fde->baf", &[2, 2, 2], &[16.0, 48.0, 68.0, 196.0, 120.0, 344.0, 172.0, 492.0]),
    ("bac,dc,fde->bad", &[2, 2, 2], &[10.0, 54.0, 30.0, 234.0, 50.0, 414.0, 70.0, 594.0]),
    ("bac,dc,fde->bcf", &[2, 2, 2], &[20.0, 52.0, 64.0, 192.0, 100.0, 260.0, 192.0, 576.0]),
    ("bac,dc,fde->bcd", &[2, 2, 2], &[0.0, 72.0, 40.0, 216.0, 0.0, 360.0, 120.0, 648.0]),
    ("bac,dc,fed->baf", &[2, 2, 2], &[14.0, 46.0, 58.0, 186.0, 102.0, 326.0, 146.0, 466.0]),
    ("bac,dc,fed->bae", &[2, 2, 2], &[22.0, 38.0, 90.0, 154.0, 158.0, 270.0, 226.0, 386.0]),
    ("bac,dc,fed->bcf", &[2, 2, 2], &[16.0, 48.0, 56.0, 184.0, 80.0, 240.0, 168.0, 552.0]),
    ("bac,dc,fed->bce", &[2, 2, 2], &[24.0, 40.0, 88.0, 152.0, 120.0, 200.0, 264.0, 456.0]),
    ("bca,cd,def->bcd", &[2, 2, 2], &[0.0, 22.0, 60.0, 330.0, 0.0, 198.0, 156.0, 858.0]),
    ("bca,cd,def->bce", &[2, 2, 2], &[9.0, 13.0, 145.0, 245.0, 81.0, 117.0, 377.0, 637.0]),
    ("bca,cd,def->bad", &[2, 2, 2], &[24.0, 132.0, 36.0, 220.0, 72.0, 484.0, 84.0, 572.0]),
    ("bca,cd,def->bae", &[2, 2, 2], &[58.0, 98.0, 96.0, 160.0, 210.0, 346.0, 248.0, 408.0]),
    ("bca,cd,dfe->bcd", &[2, 2, 2], &[0.0, 22.0, 60.0, 330.0, 0.0, 198.0, 156.0, 858.0]),
    ("bca,cd,dfe->bcf", &[2, 2, 2], &[9.0, 13.0, 145.0, 245.0, 81.0, 117.0, 377.0, 637.0]),
    ("bca,cd,dfe->bad", &[2, 2, 2], &[24.0, 132.0, 36.0, 220.0, 72.0, 484.0, 84.0, 572.0]),
    ("bca,cd,dfe->baf", &[2, 2, 2], &[58.0, 98.0, 96.0, 160.0, 210.0, 346.0, 248.0, 408.0]),
    ("bca,cd,edf->bce", &[2, 2, 2], &[5.0, 13.0, 85.0, 285.0, 45.0, 117.0, 221.0, 741.0]),
    ("bca,cd,edf->bcd", &[2, 2, 2], &[0.0, 18.0, 100.0, 270.0, 0.0, 162.0, 260.0, 702.0]),
    ("bca,cd,edf->bae", &[2, 2, 2], &[34.0, 114.0, 56.0, 184.0, 122.0, 394.0, 144.0, 464.0]),
    ("bca,cd,edf->bad", &[2, 2, 2], &[40.0, 108.0, 60.0, 180.0, 120.0, 396.0, 140.0, 468.0]),
    ("bca,cd,efd->bce", &[2, 2, 2], &[4.0, 12.0, 80.0, 280.0, 36.0, 108.0, 208.0, 728.0]),
    ("bca,cd,efd->bcf", &[2, 2, 2], &[6.0, 10.0, 130.0, 230.0, 54.0, 90.0, 338.0, 598.0]),
    ("bca,cd,efd->bae", &[2, 2, 2], &[32.0, 112.0, 52.0, 180.0, 112.0, 384.0, 132.0, 452.0]),
    ("bca,cd,efd->baf", &[2, 2, 2], &[52.0, 92.0, 84.0, 148.0, 180.0, 316.0, 212.0, 372.0]),
    ("bca,cd,fde->bcf", &[2, 2, 2], &[5.0, 13.0, 85.0, 285.0, 45.0, 117.0, 221.0, 741.0]),
    ("bca,cd,fde->bcd", &[2, 2, 2], &[0.0, 18.0, 100.0, 270.0, 0.0, 162.0, 260.0, 702.0]),
    ("bca,cd,fde->baf", &[2, 2, 2], &[34.0, 114.0, 56.0, 184.0, 122.0, 394.0, 144.0, 464.0]),
    ("bca,cd,fde->bad", &[2, 2, 2], &[40.0, 108.0, 60.0, 180.0, 120.0, 396.0, 140.0, 468.0]),
    ("bca,cd,fed->bcf", &[2, 2, 2], &[4.0, 12.0, 80.0, 280.0, 36.0, 108.0, 208.0, 728.0]),
    ("bca,cd,fed->bce", &[2, 2, 2], &[6.0, 10.0, 130.0, 230.0, 54.0, 90.0, 338.0, 598.0]),
    ("bca,cd,fed->baf", &[2, 2, 2], &[32.0, 112.0, 52.0, 180.0, 112.0, 384.0, 132.0, 452.0]),
    ("bca,cd,fed->bae", &[2, 2, 2], &[52.0, 92.0, 84.0, 148.0, 180.0, 316.0, 212.0, 372.0]),
    ("bca,dc,def->bcd", &[2, 2, 2], &[0.0, 44.0, 30.0, 330.0, 0.0, 396.0, 78.0, 858.0]),
    ("bca,dc,def->bce", &[2, 2, 2], &[18.0, 26.0, 140.0, 220.0, 162.0, 234.0, 364.0, 572.0]),
    ("bca,dc,def->bad", &[2, 2, 2], &[12.0, 132.0, 18.0, 242.0, 36.0, 572.0, 42.0, 682.0]),
    ("bca,dc,def->bae", &[2, 2, 2], &[56.0, 88.0, 102.0, 158.0, 240.0, 368.0, 286.0, 438.0]),
    ("bca,dc,dfe->bcd", &[2, 2, 2], &[0.0, 44.0, 30.0, 330.0, 0.0, 396.0, 78.0, 858.0]),
    ("bca,dc,dfe->bcf", &[2, 2, 2], &[18.0, 26.0, 140.0, 220.0, 162.0, 234.0, 364.0, 572.0]),
    ("bca,dc,dfe->bad", &[2, 2, 2], &[12.0, 132.0, 18.0, 242.0, 36.0, 572.0, 42.0, 682.0]),
    ("bca,dc,dfe->baf", &[2, 2, 2], &[56.0, 88.0, 102.0, 158.0, 240.0, 368.0, 286.0, 438.0]),
    ("bca,dc,edf->bce", &[2, 2, 2], &[10.0, 26.0, 80.0, 240.0, 90.0, 234.0, 208.0, 624.0]),
    ("bca,dc,edf->bcd", &[2, 2, 2], &[0.0, 36.0, 50.0, 270.0, 0.0, 324.0, 130.0, 702.0]),
    ("bca,dc,edf->bae", &[2, 2, 2], &[32.0, 96.0, 58.0, 170.0, 136.0, 392.0, 162.0, 466.0]),
    ("bca,dc,edf->bad", &[2, 2, 2], &[20.0, 108.0, 30.0, 198.0, 60.0, 468.0, 70.0, 558.0]),
    ("bca,dc,efd->bce", &[2, 2, 2], &[8.0, 24.0, 70.0, 230.0, 72.0, 216.0, 182.0, 598.0]),
    ("bca,dc,efd->bcf", &[2, 2, 2], &[12.0, 20.0, 110.0, 190.0, 108.0, 180.0, 286.0, 494.0]),
    ("bca,dc,efd->bae", &[2, 2, 2], &[28.0, 92.0, 50.0, 162.0, 116.0, 372.0, 138.0, 442.0]),
    ("bca,dc,efd->baf", &[2, 2, 2], &[44.0, 76.0, 78.0, 134.0, 180.0, 308.0, 214.0, 366.0]),
    ("bca,dc,fde->bcf", &[2, 2, 2], &[10.0, 26.0, 80.0, 240.0, 90.0, 234.0, 208.0, 624.0]),
    ("bca,dc,fde->bcd", &[2, 2, 2], &[0.0, 36.0, 50.0, 270.0, 0.0, 324.0, 130.0, 702.0]),
    ("bca,dc,fde->baf", &[2, 2, 2], &[32.0, 96.0, 58.0, 170.0, 136.0, 392.0, 162.0, 466.0]),
    ("bca,dc,fde->bad", &[2, 2, 2], &[20.0, 108.0, 30.0, 198.0, 60.0, 468.0, 70.0, 558.0]),
    ("bca,dc,fed->bcf", &[2, 2, 2], &[8.0, 24.0, 70.0, 230.0, 72.0, 216.0, 182.0, 598.0]),
    ("bca,dc,fed->bce", &[2, 2, 2], &[12.0, 20.0, 110.0, 190.0, 108.0, 180.0, 286.0, 494.0]),
    ("bca,dc,fed->baf", &[2, 2, 2], &[28.0, 92.0, 50.0, 162.0, 116.0, 372.0, 138.0, 442.0]),
    ("bca,dc,fed->bae", &[2, 2, 2], &[44.0, 76.0, 78.0, 134.0, 180.0, 308.0, 214.0, 366.0]),
    ("cab,cd,def->cad", &[2, 2, 2], &[0.0, 22.0, 0.0, 110.0, 108.0, 594.0, 156.0, 858.0]),
    ("cab,cd,def->cae", &[2, 2, 2], &[9.0, 13.0, 45.0, 65.0, 261.0, 441.0, 377.0, 637.0]),
    ("cab,cd,def->cbd", &[2, 2, 2], &[0.0, 44.0, 0.0, 88.0, 120.0, 660.0, 144.0, 792.0]),
    ("cab,cd,def->cbe", &[2, 2, 2], &[18.0, 26.0, 36.0, 52.0, 290.0, 490.0, 348.0, 588.0]),
    ("cab,cd,dfe->cad", &[2, 2, 2], &[0.0, 22.0, 0.0, 110.0, 108.0, 594.0, 156.0, 858.0]),
    ("cab,cd,dfe->caf", &[2, 2, 2], &[9.0, 13.0, 45.0, 65.0, 261.0, 441.0, 377.0, 637.0]),
    ("cab,cd,dfe->cbd", &[2, 2, 2], &[0.0, 44.0, 0.0, 88.0, 120.0, 660.0, 144.0, 792.0]),
    ("cab,cd,dfe->cbf", &[2, 2, 2], &[18.0, 26.0, 36.0, 52.0, 290.0, 490.0, 348.0, 588.0]),
    ("cab,cd,edf->cae", &[2, 2, 2], &[5.0, 13.0, 25.0, 65.0, 153.0, 513.0, 221.0, 741.0]),
    ("cab,cd,edf->cad", &[2, 2, 2], &[0.0, 18.0, 0.0, 90.0, 180.0, 486.0, 260.0, 702.0]),
    ("cab,cd,edf->cbe", &[2, 2, 2], &[10.0, 26.0, 20.0, 52.0, 170.0, 570.0, 204.0, 684.0]),
    ("cab,cd,edf->cbd", &[2, 2, 2], &[0.0, 36.0, 0.0, 72.0, 200.0, 540.0, 240.0, 648.0]),
    ("cab,cd,efd->cae", &[2, 2, 2], &[4.0, 12.0, 20.0, 60.0, 144.0, 504.0, 208.0, 728.0]),
    ("cab,cd,efd->caf", &[2, 2, 2], &[6.0, 10.0, 30.0, 50.0, 234.0, 414.0, 338.0, 598.0]),
    ("cab,cd,efd->cbe", &[2, 2, 2], &[8.0, 24.0, 16.0, 48.0, 160.0, 560.0, 192.0, 672.0]),
    ("cab,cd,efd->cbf", &[2, 2, 2], &[12.0, 20.0, 24.0, 40.0, 260.0, 460.0, 312.0, 552.0]),
    ("cab,cd,fde->caf", &[2, 2, 2], &[5.0, 13.0, 25.0, 65.0, 153.0, 513.0, 221.0, 741.0]),
    ("cab,cd,fde->cad", &[2, 2, 2], &[0.0, 18.0, 0.0, 90.0, 180.0, 486.0, 260.0, 702.0]),
    ("cab,cd,fde->cbf", &[2, 2, 2], &[10.0, 26.0, 20.0, 52.0, 170.0, 570.0, 204.0, 684.0]),
    ("cab,cd,fde->cbd", &[2, 2, 2], &[0.0, 36.0, 0.0, 72.0, 200.0, 540.0, 240.0, 648.0]),
    ("cab,cd,fed->caf", &[2, 2, 2], &[4.0, 12.0, 20.0, 60.0, 144.0, 504.0, 208.0, 728.0]),
    ("cab,cd,fed->cae", &[2, 2, 2], &[6.0, 10.0, 30.0, 50.0, 234.0, 414.0, 338.0, 598.0]),
    ("cab,cd,fed->cbf", &[2, 2, 2], &[8.0, 24.0, 16.0, 48.0, 160.0, 560.0, 192.0, 672.0]),
    ("cab,cd,fed->cbe", &[2, 2, 2], &[12.0, 20.0, 24.0, 40.0, 260.0, 460.0, 312.0, 552.0]),
    ("cab,dc,def->cad", &[2, 2, 2], &[0.0, 44.0, 0.0, 220.0, 54.0, 594.0, 78.0, 858.0]),
    ("cab,dc,def->cae", &[2, 2, 2], &[18.0, 26.0, 90.0, 130.0, 252.0, 396.0, 364.0, 572.0]),
    ("cab,dc,def->cbd", &[2, 2, 2], &[0.0, 88.0, 0.0, 176.0, 60.0, 660.0, 72.0, 792.0]),
    ("cab,dc,def->cbe", &[2, 2, 2], &[36.0, 52.0, 72.0, 104.0, 280.0, 440.0, 336.0, 528.0]),
    ("cab,dc,dfe->cad", &[2, 2, 2], &[0.0, 44.0, 0.0, 220.0, 54.0, 594.0, 78.0, 858.0]),
    ("cab,dc,dfe->caf", &[2, 2, 2], &[18.0, 26.0, 90.0, 130.0, 252.0, 396.0, 364.0, 572.0]),
    ("cab,dc,dfe->cbd", &[2, 2, 2], &[0.0, 88.0, 0.0, 176.0, 60.0, 660.0, 72.0, 792.0]),
    ("cab,dc,dfe->cbf", &[2, 2, 2], &[36.0, 52.0, 72.0, 104.0, 280.0, 440.0, 336.0, 528.0]),
    ("cab,dc,edf->cae", &[2, 2, 2], &[10.0, 26.0, 50.0, 130.0, 144.0, 432.0, 208.0, 624.0]),
    ("cab,dc,edf->cad", &[2, 2, 2], &[0.0, 36.0, 0.0, 180.0, 90.0, 486.0, 130.0, 702.0]),
    ("cab,dc,edf->cbe", &[2, 2, 2], &[20.0, 52.0, 40.0, 104.0, 160.0, 480.0, 192.0, 576.0]),
    ("cab,dc,edf->cbd", &[2, 2, 2], &[0.0, 72.0, 0.0, 144.0, 100.0, 540.0, 120.0, 648.0]),
    ("cab,dc,efd->cae", &[2, 2, 2], &[8.0, 24.0, 40.0, 120.0, 126.0, 414.0, 182.0, 598.0]),
    ("cab,dc,efd->caf", &[2, 2, 2], &[12.0, 20.0, 60.0, 100.0, 198.0, 342.0, 286.0, 494.0]),
    ("cab,dc,efd->cbe", &[2, 2, 2], &[16.0, 48.0, 32.0, 96.0, 140.0, 460.0, 168.0, 552.0]),
    ("cab,dc,efd->cbf", &[2, 2, 2], &[24.0, 40.0, 48.0, 80.0, 220.0, 380.0, 264.0, 456.0]),
    ("cab,dc,fde->caf", &[2, 2, 2], &[10.0, 26.0, 50.0, 130.0, 144.0, 432.0, 208.0, 624.0]),
    ("cab,dc,fde->cad", &[2, 2, 2], &[0.0, 36.0, 0.0, 180.0, 90.0, 486.0, 130.0, 702.0]),
    ("cab,dc,fde->cbf", &[2, 2, 2], &[20.0, 52.0, 40.0, 104.0, 160.0, 480.0, 192.0, 576.0]),
    ("cab,dc,fde->cbd", &[2, 2, 2], &[0.0, 72.0, 0.0, 144.0, 100.0, 540.0, 120.0, 648.0]),
    ("cab,dc,fed->caf", &[2, 2, 2], &[8.0, 24.0, 40.0, 120.0, 126.0, 414.0, 182.0, 598.0]),
    ("cab,dc,fed->cae", &[2, 2, 2], &[12.0, 20.0, 60.0, 100.0, 198.0, 342.0, 286.0, 494.0]),
    ("cab,dc,fed->cbf", &[2, 2, 2], &[16.0, 48.0, 32.0, 96.0, 140.0, 460.0, 168.0, 552.0]),
    ("cab,dc,fed->cbe", &[2, 2, 2], &[24.0, 40.0, 48.0, 80.0, 220.0, 380.0, 264.0, 456.0]),
    ("cba,cd,def->cbd", &[2, 2, 2], &[0.0, 22.0, 0.0, 110.0, 108.0, 594.0, 156.0, 858.0]),
    ("cba,cd,def->cbe", &[2, 2, 2], &[9.0, 13.0, 45.0, 65.0, 261.0, 441.0, 377.0, 637.0]),
    ("cba,cd,def->cad", &[2, 2, 2], &[0.0, 44.0, 0.0, 88.0, 120.0, 660.0, 144.0, 792.0]),
    ("cba,cd,def->cae", &[2, 2, 2], &[18.0, 26.0, 36.0, 52.0, 290.0, 490.0, 348.0, 588.0]),
    ("cba,cd,dfe->cbd", &[2, 2, 2], &[0.0, 22.0, 0.0, 110.0, 108.0, 594.0, 156.0, 858.0]),
    ("cba,cd,dfe->cbf", &[2, 2, 2], &[9.0, 13.0, 45.0, 65.0, 261.0, 441.0, 377.0, 637.0]),
    ("cba,cd,dfe->cad", &[2, 2, 2], &[0.0, 44.0, 0.0, 88.0, 120.0, 660.0, 144.0, 792.0]),
    ("cba,cd,dfe->caf", &[2, 2, 2], &[18.0, 26.0, 36.0, 52.0, 290.0, 490.0, 348.0, 588.0]),
    ("cba,cd,edf->cbe", &[2, 2, 2], &[5.0, 13.0, 25.0, 65.0, 153.0, 513.0, 221.0, 741.0]),
    ("cba,cd,edf->cbd", &[2, 2, 2], &[0.0, 18.0, 0.0, 90.0, 180.0, 486.0, 260.0, 702.0]),
    ("cba,cd,edf->cae", &[2, 2, 2], &[10.0, 26.0, 20.0, 52.0, 170.0, 570.0, 204.0, 684.0]),
    ("cba,cd,edf->cad", &[2, 2, 2], &[0.0, 36.0, 0.0, 72.0, 200.0, 540.0, 240.0, 648.0]),
    ("cba,cd,efd->cbe", &[2, 2, 2], &[4.0, 12.0, 20.0, 60.0, 144.0, 504.0, 208.0, 728.0]),
    ("cba,cd,efd->cbf", &[2, 2, 2], &[6.0, 10.0, 30.0, 50.0, 234.0, 414.0, 338.0, 598.0]),
    ("cba,cd,efd->cae", &[2, 2, 2], &[8.0, 24.0, 16.0, 48.0, 160.0, 560.0, 192.0, 672.0]),
    ("cba,cd,efd->caf", &[2, 2, 2], &[12.0, 20.0, 24.0, 40.0, 260.0, 460.0, 312.0, 552.0]),
    ("cba,cd,fde->cbf", &[2, 2, 2], &[5.0, 13.0, 25.0, 65.0, 153.0, 513.0, 221.0, 741.0]),
    ("cba,cd,fde->cbd", &[2, 2, 2], &[0.0, 18.0, 0.0, 90.0, 180.0, 486.0, 260.0, 702.0]),
    ("cba,cd,fde->caf", &[2, 2, 2], &[10.0, 26.0, 20.0, 52.0, 170.0, 570.0, 204.0, 684.0]),
    ("cba,cd,fde->cad", &[2, 2, 2], &[0.0, 36.0, 0.0, 72.0, 200.0, 540.0, 240.0, 648.0]),
    ("cba,cd,fed->cbf", &[2, 2, 2], &[4.0, 12.0, 20.0, 60.0, 144.0, 504.0, 208.0, 728.0]),
    ("cba,cd,fed->cbe", &[2, 2, 2], &[6.0, 10.0, 30.0, 50.0, 234.0, 414.0, 338.0, 598.0]),
    ("cba,cd,fed->caf", &[2, 2, 2], &[8.0, 24.0, 16.0, 48.0, 160.0, 560.0, 192.0, 672.0]),
    ("cba,cd,fed->cae", &[2, 2, 2], &[12.0, 20.0, 24.0, 40.0, 260.0, 460.0, 312.0, 552.0]),
    ("cba,dc,def->cbd", &[2, 2, 2], &[0.0, 44.0, 0.0, 220.0, 54.0, 594.0, 78.0, 858.0]),
    ("cba,dc,def->cbe", &[2, 2, 2], &[18.0, 26.0, 90.0, 130.0, 252.0, 396.0, 364.0, 572.0]),
    ("cba,dc,def->cad", &[2, 2, 2], &[0.0, 88.0, 0.0, 176.0, 60.0, 660.0, 72.0, 792.0]),
    ("cba,dc,def->cae", &[2, 2, 2], &[36.0, 52.0, 72.0, 104.0, 280.0, 440.0, 336.0, 528.0]),
    ("cba,dc,dfe->cbd", &[2, 2, 2], &[0.0, 44.0, 0.0, 220.0, 54.0, 594.0, 78.0, 858.0]),
    ("cba,dc,dfe->cbf", &[2, 2, 2], &[18.0, 26.0, 90.0, 130.0, 252.0, 396.0, 364.0, 572.0]),
    ("cba,dc,dfe->cad", &[2, 2, 2], &[0.0, 88.0, 0.0, 176.0, 60.0, 660.0, 72.0, 792.0]),
    ("cba,dc,dfe->caf", &[2, 2, 2], &[36.0, 52.0, 72.0, 104.0, 280.0, 440.0, 336.0, 528.0]),
    ("cba,dc,edf->cbe", &[2, 2, 2], &[10.0, 26.0, 50.0, 130.0, 144.0, 432.0, 208.0, 624.0]),
    ("cba,dc,edf->cbd", &[2, 2, 2], &[0.0, 36.0, 0.0, 180.0, 90.0, 486.0, 130.0, 702.0]),
    ("cba,dc,edf->cae", &[2, 2, 2], &[20.0, 52.0, 40.0, 104.0, 160.0, 480.0, 192.0, 576.0]),
    ("cba,dc,edf->cad", &[2, 2, 2], &[0.0, 72.0, 0.0, 144.0, 100.0, 540.0, 120.0, 648.0]),
    ("cba,dc,efd->cbe", &[2, 2, 2], &[8.0, 24.0, 40.0, 120.0, 126.0, 414.0, 182.0, 598.0]),
    ("cba,dc,efd->cbf", &[2, 2, 2], &[12.0, 20.0, 60.0, 100.0, 198.0, 342.0, 286.0, 494.0]),
    ("cba,dc,efd->cae", &[2, 2, 2], &[16.0, 48.0, 32.0, 96.0, 140.0, 460.0, 168.0, 552.0]),
    ("cba,dc,efd->caf", &[2, 2, 2], &[24.0, 40.0, 48.0, 80.0, 220.0, 380.0, 264.0, 456.0]),
    ("cba,dc,fde->cbf", &[2, 2, 2], &[10.0, 26.0, 50.0, 130.0, 144.0, 432.0, 208.0, 624.0]),
    ("cba,dc,fde->cbd", &[2, 2, 2], &[0.0, 36.0, 0.0, 180.0, 90.0, 486.0, 130.0, 702.0]),
    ("cba,dc,fde->caf", &[2, 2, 2], &[20.0, 52.0, 40.0, 104.0, 160.0, 480.0, 192.0, 576.0]),
    ("cba,dc,fde->cad", &[2, 2, 2], &[0.0, 72.0, 0.0, 144.0, 100.0, 540.0, 120.0, 648.0]),
    ("cba,dc,fed->cbf", &[2, 2, 2], &[8.0, 24.0, 40.0, 120.0, 126.0, 414.0, 182.0, 598.0]),
    ("cba,dc,fed->cbe", &[2, 2, 2], &[12.0, 20.0, 60.0, 100.0, 198.0, 342.0, 286.0, 494.0]),
    ("cba,dc,fed->caf", &[2, 2, 2], &[16.0, 48.0, 32.0, 96.0, 140.0, 460.0, 168.0, 552.0]),
    ("cba,dc,fed->cae", &[2, 2, 2], &[24.0, 40.0, 48.0, 80.0, 220.0, 380.0, 264.0, 456.0]),
];

#[test]
fn einsum_transpose_mat_mul_two_inputs_test_suite() {
    let m1 = [0.0f32, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    let m2 = [0.0f32, 1.0, 2.0, 3.0];
    for &(equation, shape, expected) in sample(CASE0, SUITE_MIRI_STRIDE) {
        let mut test = OpTester::with_opset("Einsum", 12);
        test.add_attribute_string("equation", equation);
        test.add_input::<f32>(&[2, 2, 2], &m1);
        test.add_input::<f32>(&[2, 2], &m2);
        test.add_output::<f32>(shape, expected);
        test.run();
    }
}

/// The original's parametrized `EinsumTransposeMatMulThreeInputsTestSuite`, one run for each case of `case1`.
#[test]
fn einsum_transpose_mat_mul_three_inputs_test_suite() {
    let m1 = [0.0f32, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    let m2 = [0.0f32, 1.0, 2.0, 3.0];
    let m3 = [0.0f32, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    for &(equation, shape, expected) in sample(CASE1, SUITE_MIRI_STRIDE * 4) {
        let mut test = OpTester::with_opset("Einsum", 12);
        test.add_attribute_string("equation", equation);
        test.add_input::<f32>(&[2, 2, 2], &m1);
        test.add_input::<f32>(&[2, 2], &m2);
        test.add_input::<f32>(&[2, 2, 2], &m3);
        test.add_output::<f32>(shape, expected);
        test.run();
    }
}
