// Origin: c55b159f4de227e64343bad2bf093638cf66407b32ddf345c5fe0b918bf60def
//! The original's tests of `test/providers/cpu/math/gemm_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): GemmNoTrans_f16,
//! GemmTransB_f16, GemmTransB_f16_32x32x128.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::{Sample, size};
use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester};

// GemmOpTypedTests.TestGemmScalarBroadcast<float>
#[test]
fn test_gemm_scalar_broadcast_f32() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f32>(&[4, 3], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f32>(&[1], &[1.0], c_is_initializer);
        test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmScalarBroadcast<double>
#[test]
fn test_gemm_scalar_broadcast_f64() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f64>(&[4, 3], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f64>(&[1], &[1.0], c_is_initializer);
        test.add_output::<f64>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemm2DBroadcast_2<float>
#[test]
fn test_gemm2_d_broadcast_2_f32() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f32>(&[4, 3], &[1.0; 12]);
    test.add_input::<f32>(&[1, 3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[2, 3], &[11.0, 12.0, 13.0, -9.0, -8.0, -7.0]);
    test.run();
}

// GemmOpTypedTests.TestGemm2DBroadcast_2<double>
#[test]
fn test_gemm2_d_broadcast_2_f64() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f64>(&[4, 3], &[1.0; 12]);
    test.add_input::<f64>(&[1, 3], &[1.0, 2.0, 3.0]);
    test.add_output::<f64>(&[2, 3], &[11.0, 12.0, 13.0, -9.0, -8.0, -7.0]);
    test.run();
}

// GemmOpTypedTests.TestGemm2DBroadcast_3<float>
#[test]
fn test_gemm2_d_broadcast_3_f32() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[3, 4], &[1.0; 12]);
    test.add_input::<f32>(&[4, 4], &[1.0; 16]);
    test.add_input::<f32>(&[1, 1], &[1.0]);
    test.add_output::<f32>(&[3, 4], &[5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0]);
    test.run();
}

// GemmOpTypedTests.TestGemm2DBroadcast_3<double>
#[test]
fn test_gemm2_d_broadcast_3_f64() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[3, 4], &[1.0; 12]);
    test.add_input::<f64>(&[4, 4], &[1.0; 16]);
    test.add_input::<f64>(&[1, 1], &[1.0]);
    test.add_output::<f64>(&[3, 4], &[5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0, 5.0]);
    test.run();
}

// GemmOpTypedTests.TestGemm2DBroadcast_4<float>
#[test]
fn test_gemm2_d_broadcast_4_f32() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[3, 4], &[1.0; 12]);
    test.add_input::<f32>(&[4, 4], &[1.0; 16]);
    test.add_input::<f32>(&[3, 1], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[3, 4], &[5.0, 5.0, 5.0, 5.0, 6.0, 6.0, 6.0, 6.0, 7.0, 7.0, 7.0, 7.0]);
    test.run();
}

// GemmOpTypedTests.TestGemm2DBroadcast_4<double>
#[test]
fn test_gemm2_d_broadcast_4_f64() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[3, 4], &[1.0; 12]);
    test.add_input::<f64>(&[4, 4], &[1.0; 16]);
    test.add_input::<f64>(&[3, 1], &[1.0, 2.0, 3.0]);
    test.add_output::<f64>(&[3, 4], &[5.0, 5.0, 5.0, 5.0, 6.0, 6.0, 6.0, 6.0, 7.0, 7.0, 7.0, 7.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmFalseBroadcast<float>
#[test]
fn test_gemm_false_broadcast_f32() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f32>(&[4, 3], &[1.0; 12]);
    test.add_input::<f32>(&[2, 3], &[1.0, 1.0, 1.0, 2.0, 2.0, 2.0]);
    test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -8.0, -8.0, -8.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmFalseBroadcast<double>
#[test]
fn test_gemm_false_broadcast_f64() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f64>(&[4, 3], &[1.0; 12]);
    test.add_input::<f64>(&[2, 3], &[1.0, 1.0, 1.0, 2.0, 2.0, 2.0]);
    test.add_output::<f64>(&[2, 3], &[11.0, 11.0, 11.0, -8.0, -8.0, -8.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmBroadcast<float>
#[test]
fn test_gemm_broadcast_f32() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f32>(&[4, 3], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f32>(&[3], &[1.0, 2.0, 3.0], c_is_initializer);
        test.add_output::<f32>(&[2, 3], &[11.0, 12.0, 13.0, -9.0, -8.0, -7.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmBroadcast<double>
#[test]
fn test_gemm_broadcast_f64() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f64>(&[4, 3], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f64>(&[3], &[1.0, 2.0, 3.0], c_is_initializer);
        test.add_output::<f64>(&[2, 3], &[11.0, 12.0, 13.0, -9.0, -8.0, -7.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmTrans<float>
#[test]
fn test_gemm_trans_f32() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 1);
    test.add_attribute_int("transB", 1);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[4, 2], &[1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 4.0, -4.0]);
    test.add_input::<f32>(&[3, 4], &[1.0; 12]);
    test.add_input::<f32>(&[3], &[1.0; 3]);
    test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmTrans<double>
#[test]
fn test_gemm_trans_f64() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 1);
    test.add_attribute_int("transB", 1);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[4, 2], &[1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 4.0, -4.0]);
    test.add_input::<f64>(&[3, 4], &[1.0; 12]);
    test.add_input::<f64>(&[3], &[1.0; 3]);
    test.add_output::<f64>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmTransB<float>
#[test]
fn test_gemm_trans_b_f32() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 1);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f32>(&[3, 4], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f32>(&[1, 3], &[1.0; 3], c_is_initializer);
        test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmTransB<double>
#[test]
fn test_gemm_trans_b_f64() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 1);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f64>(&[3, 4], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f64>(&[1, 3], &[1.0; 3], c_is_initializer);
        test.add_output::<f64>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmTransB_1<float>
#[test]
fn test_gemm_trans_b_1_f32() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 1);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f32>(&[3, 4], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f32>(&[2, 1], &[1.0; 2], c_is_initializer);
        test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmTransB_1<double>
#[test]
fn test_gemm_trans_b_1_f64() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 1);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f64>(&[3, 4], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f64>(&[2, 1], &[1.0; 2], c_is_initializer);
        test.add_output::<f64>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmNaN<float>
#[test]
fn test_gemm_na_n_f32() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 0.0);
    test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f32>(&[4, 3], &[1.0; 12]);
    test.add_input::<f32>(&[2, 3], &[1.0; 6]);
    test.add_output::<f32>(&[2, 3], &[1.0e1, 1.0e1, 1.0e1, -1.0e1, -1.0e1, -1.0e1]);
    test.run();
}

// GemmOpTypedTests.TestGemmNaN<double>
#[test]
fn test_gemm_na_n_f64() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 0.0);
    test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f64>(&[4, 3], &[1.0; 12]);
    test.add_input::<f64>(&[2, 3], &[1.0; 6]);
    test.add_output::<f64>(&[2, 3], &[10.0, 10.0, 10.0, -10.0, -10.0, -10.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmAlphaBeta<float>
#[test]
fn test_gemm_alpha_beta_f32() {
    let mut test = OpTester::with_opset("Gemm", 13);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 0.5);
    test.add_attribute_float("beta", 2.0);
    test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f32>(&[4, 3], &[1.0; 12]);
    test.add_input::<f32>(&[3], &[1.0; 3]);
    test.add_output::<f32>(&[2, 3], &[7.0, 7.0, 7.0, -3.0, -3.0, -3.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmAlphaBeta<double>
#[test]
fn test_gemm_alpha_beta_f64() {
    let mut test = OpTester::with_opset("Gemm", 13);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 0.5);
    test.add_attribute_float("beta", 2.0);
    test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f64>(&[4, 3], &[1.0; 12]);
    test.add_input::<f64>(&[3], &[1.0; 3]);
    test.add_output::<f64>(&[2, 3], &[7.0, 7.0, 7.0, -3.0, -3.0, -3.0]);
    test.run();
}

// GemmOpTypedTests.TestGemm2DBroadcast_1<float>
#[test]
fn test_gemm2_d_broadcast_1_f32() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    let a_data: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0];
    test.add_input::<f32>(&[2, 4], &a_data);
    test.add_input::<f32>(&[4, 3], &[1.0; 12]);
    test.add_input::<f32>(&[2, 1], &[1.0, 2.0]);
    test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -8.0, -8.0, -8.0]);
    test.run();
}

// GemmOpTypedTests.TestGemm2DBroadcast_1<double>
#[test]
fn test_gemm2_d_broadcast_1_f64() {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    let a_data: Vec<f64> = vec![1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0];
    test.add_input::<f64>(&[2, 4], &a_data);
    test.add_input::<f64>(&[4, 3], &[1.0; 12]);
    test.add_input::<f64>(&[2, 1], &[1.0, 2.0]);
    test.add_output::<f64>(&[2, 3], &[11.0, 11.0, 11.0, -8.0, -8.0, -8.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmNoTrans<float>
#[test]
fn test_gemm_no_trans_f32() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", 13);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        let a_data: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0];
        test.add_input::<f32>(&[2, 4], &a_data);
        test.add_input_initializer::<f32>(&[4, 3], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f32>(&[2, 3], &[1.0; 6], c_is_initializer);
        test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, false);
    run_test(true, true);
}

// GemmOpTypedTests.TestGemmNoTrans<double>
#[test]
fn test_gemm_no_trans_f64() {
    let run_test = |b_is_initializer: bool, c_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gemm", 13);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        let a_data: Vec<f64> = vec![1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0];
        test.add_input::<f64>(&[2, 4], &a_data);
        test.add_input_initializer::<f64>(&[4, 3], &[1.0; 12], b_is_initializer);
        test.add_input_initializer::<f64>(&[2, 3], &[1.0; 6], c_is_initializer);
        test.add_output::<f64>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
    };
    run_test(false, false);
    run_test(true, false);
    run_test(true, true);
}

// GemmOpTypedTests.GemmEmptyTensor<float>
#[test]
fn gemm_empty_tensor_f32() {
    let mut test = OpTester::with_opset("Gemm", 13);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[0, 4], &[]);
    test.add_input::<f32>(&[4, 3], &[1.0; 12]);
    test.add_input::<f32>(&[3], &[1.0; 3]);
    test.add_output::<f32>(&[0, 3], &[]);
    test.run();
}

// GemmOpTypedTests.GemmEmptyTensor<double>
#[test]
fn gemm_empty_tensor_f64() {
    let mut test = OpTester::with_opset("Gemm", 13);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[0, 4], &[]);
    test.add_input::<f64>(&[4, 3], &[1.0; 12]);
    test.add_input::<f64>(&[3], &[1.0; 3]);
    test.add_output::<f64>(&[0, 3], &[]);
    test.run();
}

// GemmOpTypedTests.ZeroKWithBias<float>
#[test]
fn zero_k_with_bias_f32() {
    let mut test = OpTester::with_opset("Gemm", 13);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[4, 0], &[]);
    test.add_input::<f32>(&[0, 4], &[]);
    test.add_input::<f32>(&[4], &[1.0; 4]);
    test.add_output::<f32>(&[4, 4], &[1.0; 16]);
    test.run();
}

// GemmOpTypedTests.ZeroKWithBias<double>
#[test]
fn zero_k_with_bias_f64() {
    let mut test = OpTester::with_opset("Gemm", 13);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[4, 0], &[]);
    test.add_input::<f64>(&[0, 4], &[]);
    test.add_input::<f64>(&[4], &[1.0; 4]);
    test.add_output::<f64>(&[4, 4], &[1.0; 16]);
    test.run();
}

// GemmOpTypedTests.ZeroKWithNoBias<float>
#[test]
fn zero_k_with_no_bias_f32() {
    {
        let mut test = OpTester::with_opset("Gemm", 13);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 0.0);
        test.add_input::<f32>(&[4, 0], &[]);
        test.add_input::<f32>(&[0, 4], &[]);
        test.add_output::<f32>(&[4, 4], &[0.0; 16]);
        test.run();
    }
    {
        let mut test = OpTester::with_opset("Gemm", 13);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 0.0);
        test.add_input::<f32>(&[64, 0], &[]);
        test.add_input::<f32>(&[0, 64], &[]);
        test.add_output::<f32>(&[64, 64], &vec![0.0; 64 * 64]);
        test.run();
    }
}

// GemmOpTypedTests.ZeroKWithNoBias<double>
#[test]
fn zero_k_with_no_bias_f64() {
    {
        let mut test = OpTester::with_opset("Gemm", 13);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 0.0);
        test.add_input::<f64>(&[4, 0], &[]);
        test.add_input::<f64>(&[0, 4], &[]);
        test.add_output::<f64>(&[4, 4], &[0.0; 16]);
        test.run();
    }
    {
        let mut test = OpTester::with_opset("Gemm", 13);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 0.0);
        test.add_input::<f64>(&[64, 0], &[]);
        test.add_input::<f64>(&[0, 64], &[]);
        test.add_output::<f64>(&[64, 64], &vec![0.0; 64 * 64]);
        test.run();
    }
}

// GemmOpTypedTests.MissingBias<float>
#[test]
fn missing_bias_f32() {
    let mut test = OpTester::with_opset("Gemm", 11);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f32>(&[4, 3], &[1.0; 12]);
    test.add_output::<f32>(&[2, 3], &[1.0e1, 1.0e1, 1.0e1, -1.0e1, -1.0e1, -1.0e1]);
    test.run();
}

// GemmOpTypedTests.MissingBias<double>
#[test]
fn missing_bias_f64() {
    let mut test = OpTester::with_opset("Gemm", 11);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f64>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
    test.add_input::<f64>(&[4, 3], &[1.0; 12]);
    test.add_output::<f64>(&[2, 3], &[10.0, 10.0, 10.0, -10.0, -10.0, -10.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmWithAlphaOpset11<float>
#[test]
fn test_gemm_with_alpha_opset11_f32() {
    let mut test = OpTester::with_opset("Gemm", 11);
    test.add_attribute_float("alpha", 2.0);
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f32>(&[2, 2], &[1.0; 4]);
    test.add_output::<f32>(&[2, 2], &[6.0, 6.0, 14.0, 14.0]);
    test.run();
}

// GemmOpTypedTests.TestGemmWithAlphaOpset11<double>
#[test]
fn test_gemm_with_alpha_opset11_f64() {
    let mut test = OpTester::with_opset("Gemm", 11);
    test.add_attribute_float("alpha", 2.0);
    test.add_input::<f64>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<f64>(&[2, 2], &[1.0; 4]);
    test.add_output::<f64>(&[2, 2], &[6.0, 6.0, 14.0, 14.0]);
    test.run();
}

/// The scalar factors of a test of `TestGemmAlpha`, `TestGemmBeta`, `TestGemmZeroAlpha`, `TestGemmZeroBeta` and
/// `TestGemmZeroAlphaBeta`: the original's two cases of each, 2x4 by 4x3 with its expected values and 64x64 by 64x64
/// with the values its loops compute.
fn run_gemm_alpha_beta_test<T: Element + std::ops::Add<Output = T> + std::ops::Mul<Output = T>>(
    alpha: f32,
    beta: f32,
    small_expected: [f32; 6],
    of: fn(f32) -> T,
) {
    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", alpha);
    test.add_attribute_float("beta", beta);
    let a = [1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0].map(of);
    test.add_input::<T>(&[2, 4], &a);
    test.add_input::<T>(&[4, 3], &[of(1.0); 12]);
    test.add_input::<T>(&[3], &[of(1.0); 3]);
    test.add_output::<T>(&[2, 3], &small_expected.map(of));
    test.run();

    let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    test.add_attribute_float("alpha", alpha);
    test.add_attribute_float("beta", beta);
    // 64 by 64, 8 by 8 under Miri.
    let side = size(64, 8);
    let a_data: Vec<T> = (0..side * side).map(|i| of(((i % 7) + 1) as f32)).collect();
    let b_data = vec![of(1.0); side * side];
    let c_data: Vec<T> = (0..side * side).map(|i| of(((i % 3) + 1) as f32)).collect();
    let mut y_data = vec![of(0.0); side * side];
    for i in 0..side {
        let mut row_sum = of(0.0);
        for k in 0..side {
            row_sum = row_sum + a_data[i * side + k];
        }
        for j in 0..side {
            // The original writes each test's own formula; with a zero factor its term is left out.
            let product = if alpha == 0.0 { of(0.0) } else { of(alpha) * row_sum };
            let bias = if beta == 0.0 { of(0.0) } else { of(beta) * c_data[i * side + j] };
            y_data[i * side + j] = product + bias;
        }
    }
    test.add_input::<T>(&[side, side], &a_data);
    test.add_input::<T>(&[side, side], &b_data);
    test.add_input::<T>(&[side, side], &c_data);
    test.add_output::<T>(&[side, side], &y_data);
    test.run();
}

// GemmOpTypedTests.TestGemmAlpha<float> and <double>
#[test]
fn test_gemm_alpha() {
    let expected = [6.0, 6.0, 6.0, -4.0, -4.0, -4.0];
    run_gemm_alpha_beta_test::<f32>(0.5, 1.0, expected, |v| v);
    run_gemm_alpha_beta_test::<f64>(0.5, 1.0, expected, f64::from);
}

// GemmOpTypedTests.TestGemmBeta<float> and <double>
#[test]
fn test_gemm_beta() {
    let expected = [12.0, 12.0, 12.0, -8.0, -8.0, -8.0];
    run_gemm_alpha_beta_test::<f32>(1.0, 2.0, expected, |v| v);
    run_gemm_alpha_beta_test::<f64>(1.0, 2.0, expected, f64::from);
}

// GemmOpTypedTests.TestGemmZeroAlpha<float> and <double>
#[test]
fn test_gemm_zero_alpha() {
    let expected = [2.0; 6];
    run_gemm_alpha_beta_test::<f32>(0.0, 2.0, expected, |v| v);
    run_gemm_alpha_beta_test::<f64>(0.0, 2.0, expected, f64::from);
}

// GemmOpTypedTests.TestGemmZeroBeta<float> and <double>
#[test]
fn test_gemm_zero_beta() {
    let expected = [20.0, 20.0, 20.0, -20.0, -20.0, -20.0];
    run_gemm_alpha_beta_test::<f32>(2.0, 0.0, expected, |v| v);
    run_gemm_alpha_beta_test::<f64>(2.0, 0.0, expected, f64::from);
}

// GemmOpTypedTests.TestGemmZeroAlphaBeta<float> and <double>
#[test]
fn test_gemm_zero_alpha_beta() {
    let expected = [0.0; 6];
    run_gemm_alpha_beta_test::<f32>(0.0, 0.0, expected, |v| v);
    run_gemm_alpha_beta_test::<f64>(0.0, 0.0, expected, f64::from);
}

// GemmOpTest.SharedPrepackedWeights: two sessions of the same graph with B a weight. The executor has no store of
// reordered weights shared between models, so the original's count of shared weights is not translated; each session
// reorders the same number of weights, as the original asserts.
#[test]
fn shared_prepacked_weights() {
    let b_init_values = vec![1.0f32; 12];
    let session = || {
        let mut test = OpTester::with_opset("Gemm", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("transA", 0);
        test.add_attribute_int("transB", 0);
        test.add_attribute_float("alpha", 1.0);
        test.add_attribute_float("beta", 1.0);
        test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f32>(&[4, 3], &b_init_values, true);
        test.add_input::<f32>(&[2, 3], &[1.0; 6]);
        test.add_output::<f32>(&[2, 3], &[11.0, 11.0, 11.0, -9.0, -9.0, -9.0]);
        test.run();
        test.pre_packed_weights()
    };
    let session_1 = session();
    let session_2 = session();
    assert_eq!(session_1, session_2);
}

/// The original's `BiasType`: the shape of C in the optimize-packed tests.
#[derive(Clone, Copy, PartialEq)]
enum BiasType {
    Absent,
    M,
    Scalar,
    Mn,
    N,
}

/// The original's `initialize_matrix`.
fn initialize_matrix(rows: usize, cols: usize) -> Vec<f32> {
    (0..rows * cols).map(|i| ((i % 7) + 1) as f32).collect()
}

/// The original's `initialize_bias`: C's values and shape.
fn initialize_bias(bias_type: BiasType, m: usize, n: usize) -> (Vec<f32>, Vec<usize>) {
    let pattern = |count: usize| (0..count).map(|i| ((i % 7) + 1) as f32).collect::<Vec<f32>>();
    match bias_type {
        BiasType::Absent => (Vec::new(), Vec::new()),
        BiasType::M => (pattern(m), vec![m, 1]),
        BiasType::Scalar => (vec![1.0], vec![1, 1]),
        BiasType::Mn => (pattern(m * n), vec![m, n]),
        BiasType::N => (pattern(n), vec![n]),
    }
}

/// The original's `get_bias_value`.
fn get_bias_value(bias_data: &[f32], bias_type: BiasType, i: usize, j: usize, n: usize) -> f32 {
    if bias_data.is_empty() {
        return 0.0;
    }
    match bias_type {
        BiasType::Absent => 0.0,
        BiasType::M => bias_data[i],
        BiasType::Scalar => bias_data[0],
        BiasType::Mn => bias_data[i * n + j],
        BiasType::N => bias_data[j],
    }
}

/// The original's `run_gemm_optimize_packed_test`.
fn run_gemm_optimize_packed_test(
    (m, k, n): (usize, usize, usize),
    bias_type: BiasType,
    trans_a: bool,
    trans_b: bool,
) {
    let mut test = OpTester::with_opset("Gemm", 13);
    test.add_attribute_int("transA", i64::from(trans_a));
    test.add_attribute_int("transB", i64::from(trans_b));
    test.add_attribute_float("alpha", 1.0);
    test.add_attribute_float("beta", 1.0);
    let (a_data, a_shape) =
        if trans_a { (initialize_matrix(k, m), [k, m]) } else { (initialize_matrix(m, k), [m, k]) };
    let (b_data, b_shape) =
        if trans_b { (initialize_matrix(n, k), [n, k]) } else { (initialize_matrix(k, n), [k, n]) };
    let (c_data, c_shape) = initialize_bias(bias_type, m, n);
    test.add_input::<f32>(&a_shape, &a_data);
    test.add_input::<f32>(&b_shape, &b_data);
    if !c_data.is_empty() {
        test.add_input::<f32>(&c_shape, &c_data);
    }
    let mut expected_data = vec![0.0f32; m * n];
    for i in 0..m {
        for j in 0..n {
            let mut sum = 0.0f32;
            for kk in 0..k {
                let a_val = if trans_a { a_data[kk * m + i] } else { a_data[i * k + kk] };
                let b_val = if trans_b { b_data[j * k + kk] } else { b_data[kk * n + j] };
                sum += a_val * b_val;
            }
            expected_data[i * n + j] = sum + get_bias_value(&c_data, bias_type, i, j, n);
        }
    }
    test.add_output::<f32>(&[m, n], &expected_data);
    test.run();
}

/// The original's `GenerateGemmParams`: its sizes.
const GEMM_OPTIMIZE_PACKED_SIZES: &[(usize, usize, usize)] = &[
    (1, 1, 1),
    (1, 64, 448),
    (2, 3, 4),
    (8, 8, 8),
    (31, 31, 31),
    (32, 32, 32),
    (33, 67, 99),
    (37, 64, 256),
    (48, 48, 120),
    (60, 16, 92),
    (63, 64, 65),
    (64, 64, 64),
    (64, 64, 65),
    (72, 80, 84),
    (96, 24, 48),
    (128, 32, 64),
    (128, 128, 128),
    (129, 129, 129),
    (256, 64, 1024),
    (16, 768, 192),
    (15, 768, 192),
    (16, 768, 191),
];

/// Under Miri, every this many of the optimize-packed cases of at most [`PACKED_MIRI_PRODUCTS`] products run.
const PACKED_MIRI_STRIDE: usize = 6;
/// The largest case, in products `m * k * n`, of those that run under Miri.
const PACKED_MIRI_PRODUCTS: usize = 512;

// GemmOptimizePackedVariants/GemmOptimizePackedTest.TestVariants: every case of `GenerateGemmParams`, in its order.
#[test]
fn gemm_optimize_packed_test_variants() {
    let bias_types = [BiasType::Absent, BiasType::M, BiasType::Scalar, BiasType::Mn, BiasType::N];
    let mut cases = Sample::small(PACKED_MIRI_STRIDE, PACKED_MIRI_PRODUCTS);
    for (trans_a, trans_b) in [(false, false), (true, false), (false, true), (true, true)] {
        for &(m, k, n) in GEMM_OPTIMIZE_PACKED_SIZES {
            for bias_type in bias_types {
                if cases.runs(m * k * n) {
                    run_gemm_optimize_packed_test((m, k, n), bias_type, trans_a, trans_b);
                }
            }
        }
    }
    assert_eq!(cases.offered(), 4 * GEMM_OPTIMIZE_PACKED_SIZES.len() * bias_types.len());
}
