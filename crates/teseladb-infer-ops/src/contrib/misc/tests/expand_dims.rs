// Origin: 3160b1b88236003fc3c25442d3df0585476bcf1aef05c465b7ba982c9b2fdb05
//! The original's tests of `test/contrib_ops/expand_dims_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! A test whose axis is a weight resolves the node's schema with the axis's value, as the original's graph does.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The original's `GenerateInput`: `size` values from 1, one apart.
fn generate_input(size: usize) -> Vec<f32> {
    (1..=size).map(|v| v as f32).collect()
}

/// The number of elements of a shape (the original's `ShapeSize`).
fn shape_size(shape: &[usize]) -> usize {
    shape.iter().product()
}

/// The original's `RunExpandDimsTest`.
fn run_expand_dims_test(input_shape: &[usize], expand_axis: i32, expected_output_shape: &[usize]) {
    let input_data = generate_input(shape_size(input_shape));
    let mut test = OpTester::with_domain("ExpandDims", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(input_shape, &input_data);
    test.add_input::<i32>(&[], &[expand_axis]);
    test.add_output::<f32>(expected_output_shape, &input_data);
    test.run();
}

/// The original's `RunExpandDimsExpectedFailureTest`.
fn run_expand_dims_expected_failure_test(
    input_shape: &[usize],
    expand_axis: i32,
    expected_failure_message: &str,
) {
    let input_data = generate_input(shape_size(input_shape));
    let mut test = OpTester::with_domain("ExpandDims", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(input_shape, &input_data);
    test.add_input::<i32>(&[], &[expand_axis]);
    test.add_output::<f32>(input_shape, &input_data);
    test.run_expect_failure(expected_failure_message);
}

/// The original's `RunExpandDimsConstAxisTest`: the axis is a weight, so the shape inference of the schema runs with
/// its value as well as the kernel.
fn run_expand_dims_const_axis_test(
    input_shape: &[usize],
    expand_axis: i32,
    expected_output_shape: &[usize],
) {
    let input_data = generate_input(shape_size(input_shape));
    let mut test = OpTester::with_domain("ExpandDims", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(input_shape, &input_data);
    test.add_input_initializer::<i32>(&[], &[expand_axis], true);
    test.add_output::<f32>(expected_output_shape, &input_data);
    test.run();
}

/// The original's `RunExpandDimsMalformedConstAxisTest`.
fn run_expand_dims_malformed_const_axis_test(
    input_shape: &[usize],
    expand_axes: &[i32],
    expected_failure_message: &str,
) {
    let input_data = generate_input(shape_size(input_shape));
    let mut test = OpTester::with_domain("ExpandDims", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(input_shape, &input_data);
    test.add_input_initializer::<i32>(&[expand_axes.len()], expand_axes, true);
    test.add_output::<f32>(input_shape, &input_data);
    test.run_expect_failure(expected_failure_message);
}

// ExpandDimsTest.Basic
#[test]
fn basic() {
    run_expand_dims_test(&[2, 3], 1, &[2, 1, 3]);
    run_expand_dims_test(&[2, 3], 0, &[1, 2, 3]);
    run_expand_dims_test(&[2, 3], -1, &[2, 3, 1]);
}

// ExpandDimsTest.MaxAxis
#[test]
fn max_axis() {
    run_expand_dims_test(&[2, 3], 2, &[2, 3, 1]);
    run_expand_dims_test(&[], 0, &[1]);
}

// ExpandDimsTest.MinAxis
#[test]
fn min_axis() {
    run_expand_dims_test(&[2, 3], -3, &[1, 2, 3]);
    run_expand_dims_test(&[], -1, &[1]);
}

// ExpandDimsTest.NegativeAxisConstInitializerShapeInference
#[test]
fn negative_axis_const_initializer_shape_inference() {
    run_expand_dims_const_axis_test(&[2, 3], -1, &[2, 3, 1]);
    run_expand_dims_const_axis_test(&[2, 3], -2, &[2, 1, 3]);
    run_expand_dims_const_axis_test(&[2, 3], -3, &[1, 2, 3]);
    run_expand_dims_const_axis_test(&[], -1, &[1]);
}

// ExpandDimsTest.MalformedConstInitializerAxisFailsShapeInference
#[test]
fn malformed_const_initializer_axis_fails_shape_inference() {
    run_expand_dims_malformed_const_axis_test(
        &[2, 3],
        &[0, 1],
        "Input axis must be a single int32 scalar initializer",
    );
}

// ExpandDimsTest.PositiveAxisOutOfRange
#[test]
fn positive_axis_out_of_range() {
    run_expand_dims_expected_failure_test(
        &[2, 3],
        3,
        "Axis must be within range [-3, 2]. Axis is 3",
    );
    run_expand_dims_expected_failure_test(&[], 1, "Axis must be within range [-1, 0]. Axis is 1");
}

// ExpandDimsTest.NegativeAxisOutOfRange
#[test]
fn negative_axis_out_of_range() {
    run_expand_dims_expected_failure_test(
        &[2, 3],
        -4,
        "Axis must be within range [-3, 2]. Axis is -4",
    );
    run_expand_dims_expected_failure_test(&[], -2, "Axis must be within range [-1, 0]. Axis is -2");
}
