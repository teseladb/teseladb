// Origin: 2fc0c77223204b2ad3fbf5c500cc9f45e8e33a22413d2022b2fa502263597142
//! The original's tests of `test/providers/cpu/math/det_op_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use crate::tests::support::OpTester;

// DetOpTest.2d
#[test]
fn v2d() {
    let mut test = OpTester::with_opset("Det", 11);
    test.add_input::<f32>(&[2, 2], &[0.0, 1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[-2.0]);
    test.run();
}

// DetOpTest.2dWithBatchSize3
#[test]
fn v2d_with_batch_size3() {
    let mut test = OpTester::with_opset("Det", 11);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 2.0, 1.0, 1.0, 3.0, 3.0, 1.0],
    );
    test.add_output::<f32>(&[3], &[-2.0, -3.0, -8.0]);
    test.run();
}

// DetOpTest.2dWithMultipleBatchDims
#[test]
fn v2d_with_multiple_batch_dims() {
    let mut test = OpTester::with_opset("Det", 11);
    test.add_input::<f32>(
        &[1, 2, 3, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 1.0, 2.0, 2.0, 1.0, 1.0, 3.0, 3.0, 1.0, 1.0, 2.0, 3.0, 4.0, 1.0,
            2.0, 2.0, 1.0, 1.0, 3.0, 3.0, 1.0,
        ],
    );
    test.add_output::<f32>(&[1, 2, 3], &[-2.0, -3.0, -8.0, -2.0, -3.0, -8.0]);
    test.run();
}

// DetOpTest.InputDimsLessThan2
#[test]
fn input_dims_less_than2() {
    let mut test = OpTester::with_opset("Det", 11);
    test.add_input::<f32>(&[1], &[3.0]);
    test.add_output::<f32>(&[], &[-14.0]);
    test.run_expect_failure("[ShapeInferenceError] Input rank must be >= 2.");
}

// DetOpTest.InputDoesNotHaveSquareMatrix
#[test]
fn input_does_not_have_square_matrix() {
    let mut test = OpTester::with_opset("Det", 11);
    test.add_input::<f32>(&[2, 3], &[3.0, 8.0, 4.0, 6.0, 4.0, 6.0]);
    test.add_output::<f32>(&[], &[-14.0]);
    test.run_expect_failure(
        "[ShapeInferenceError] The inner-most 2 dimensions must have the same size",
    );
}
