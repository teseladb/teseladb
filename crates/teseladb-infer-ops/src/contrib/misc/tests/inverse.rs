// Origin: 9b61098dd2d8a49966f74a9a738d8293e60695ed03e79eb6ace933ff0f1aaa4d
//! The original's tests of `test/contrib_ops/inverse_test.cc`, translated (026 FR-117, FR-128): each test keeps its
//! name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): two_by_two_float16.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

// InverseContribOpTest.two_by_two_float
#[test]
fn two_by_two_float() {
    let mut test = OpTester::with_domain("Inverse", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[2, 2], &[4.0, 7.0, 2.0, 6.0]);
    test.add_output::<f32>(&[2, 2], &[0.6, -0.7, -0.2, 0.4]);
    test.run();
}

// InverseContribOpTest.two_by_two_double
#[test]
fn two_by_two_double() {
    let mut test = OpTester::with_domain("Inverse", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f64>(&[2, 2], &[4.0, 7.0, 2.0, 6.0]);
    test.add_output::<f64>(
        &[2, 2],
        &[(0.6f32 as f64), -(0.7f32 as f64), -(0.2f32 as f64), (0.4f32 as f64)],
    );
    test.run();
}

// InverseContribOpTest.four_by_four_float
#[test]
fn four_by_four_float() {
    let mut test = OpTester::with_domain("Inverse", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(
        &[4, 4],
        &[4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 1.0, 2.0, 0.0, 1.0, 0.0, 0.0, 1.0],
    );
    test.add_output::<f32>(
        &[4, 4],
        &[0.25, 0.0, 0.0, 0.0, 0.0, -1.0, 1.0, 0.0, 0.0, 0.5, 0.0, 0.0, -0.25, 0.0, 0.0, 1.0],
    );
    test.run();
}

// InverseContribOpTest.scalar_input_fails
#[test]
fn scalar_input_fails() {
    let mut test = OpTester::with_domain("Inverse", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[], &[4.0]);
    test.add_output::<f32>(&[], &[0.25]);
    test.run_expect_failure("rank must be >= 2");
}

// InverseContribOpTest.one_dim_input_fails
#[test]
fn one_dim_input_fails() {
    let mut test = OpTester::with_domain("Inverse", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[4], &[4.0, 7.0, 2.0, 6.0]);
    test.add_output::<f32>(&[4], &[0.0, 0.0, 0.0, 0.0]);
    test.run_expect_failure("rank must be >= 2");
}

// InverseContribOpTest.four_by_four_batches_float
#[test]
fn four_by_four_batches_float() {
    let mut test = OpTester::with_domain("Inverse", 1, ONNX_DOMAIN_CONTRIB);
    let one_input_matrix_4x4 =
        [4.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 1.0, 2.0, 0.0, 1.0, 0.0, 0.0, 1.0];
    // batches 3x4 i.e. 12 batches so the full shape is 3x4x4x4
    let input: Vec<f32> = one_input_matrix_4x4.repeat(3 * 4);
    let one_output_matrix_4x4 =
        [0.25f32, 0.0, 0.0, 0.0, 0.0, -1.0, 1.0, 0.0, 0.0, 0.5, 0.0, 0.0, -0.25, 0.0, 0.0, 1.0];
    let output: Vec<f32> = one_output_matrix_4x4.repeat(3 * 4);
    test.add_input::<f32>(&[3, 4, 4, 4], &input);
    test.add_output::<f32>(&[3, 4, 4, 4], &output);
    test.run();
}
