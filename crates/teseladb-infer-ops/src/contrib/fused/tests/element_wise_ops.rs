// Origin: fded6454f4c04337f9cc29385cd37d39da546aaa3b863b91e8544d9192047321
//! The original's `element_wise_ops_test.cc` on the CPU: Affine and Scale at the original's default opset, and
//! BiasGelu of float against its `ComputeGeluWithErf` of its `Add_Simple`.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{
    ORIGINAL_DEFAULT_OPSET, OpTester, RandomValueGenerator, dims, gelu_erf,
};

/// The original's `Add_Simple`: the shorter list added again and again along the longer one.
fn add_simple(input_a_data: &[f32], input_b_data: &[f32]) -> Vec<f32> {
    assert!(
        input_a_data.len().is_multiple_of(input_b_data.len())
            || input_b_data.len().is_multiple_of(input_a_data.len())
    );
    let (large, small) = if input_a_data.len() >= input_b_data.len() {
        (input_a_data, input_b_data)
    } else {
        (input_b_data, input_a_data)
    };
    large
        .chunks(small.len())
        .flat_map(|chunk| chunk.iter().zip(small).map(|(a, b)| a + b))
        .collect()
}

/// The original's `ComputeGeluWithErf`.
fn compute_gelu_with_erf(input_data: &[f32]) -> Vec<f32> {
    input_data.iter().map(|&x| gelu_erf(x)).collect()
}

/// The original's `RunBiasGeluTestFloat`.
fn run_bias_gelu_test_float(input_dims: &[i64], bias_dims: &[i64]) {
    let mut random = RandomValueGenerator::new(2333);
    let count = |d: &[i64]| d.iter().product::<i64>() as usize;
    let input_data = random.uniform(count(input_dims), -1.0, 1.0);
    let bias_data = random.uniform(count(bias_dims), -1.0, 1.0);
    let output_data = compute_gelu_with_erf(&add_simple(&input_data, &bias_data));
    let mut tester = OpTester::with_domain("BiasGelu", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_input::<f32>(&dims(input_dims), &input_data);
    tester.add_input::<f32>(&dims(bias_dims), &bias_data);
    tester.add_output::<f32>(&dims(input_dims), &output_data);
    tester.run();
}

// BiasGeluTest.Float
#[test]
fn bias_gelu_float() {
    run_bias_gelu_test_float(&[2, 4], &[4]);
    run_bias_gelu_test_float(&[3, 7], &[7]);
    run_bias_gelu_test_float(&[2, 4, 512], &[512]);
    run_bias_gelu_test_float(&[2, 3, 333], &[333]);
    run_bias_gelu_test_float(&[2, 2048], &[2048]);
    run_bias_gelu_test_float(&[2, 2333], &[2333]);
}

// BiasGeluTest.ZeroLengthBiasIsNoOp (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn bias_gelu_zero_length_bias_is_no_op() {
    let mut tester = OpTester::with_domain("BiasGelu", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_input::<f32>(&[2, 0], &[]);
    tester.add_input::<f32>(&[0], &[]);
    tester.add_output::<f32>(&[2, 0], &[]);
    tester.run();
}

// MathOpTest.AffineDefaultAttributes
#[test]
fn affine_default_attributes() {
    let mut test = OpTester::with_opset("Affine", ORIGINAL_DEFAULT_OPSET);
    let dims_values: Vec<i64> = vec![2, 2];
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 1.0, 2.0, 3.0]);
    test.add_output::<f32>(&dims(&dims_values), &[0.0, 1.0, 2.0, 3.0]);
    test.run();
}

// MathOpTest.Affine
#[test]
fn affine() {
    let mut test = OpTester::with_opset("Affine", ORIGINAL_DEFAULT_OPSET);
    let dims_values: Vec<i64> = vec![2, 2];
    test.add_attribute_float("alpha", 2.0);
    test.add_attribute_float("beta", 1.0);
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 1.0, 2.0, 3.0]);
    test.add_output::<f32>(&dims(&dims_values), &[1.0, 3.0, 5.0, 7.0]);
    test.run();
}

// MathOpTest.Scale
#[test]
fn scale() {
    let mut test = OpTester::with_opset("Scale", ORIGINAL_DEFAULT_OPSET);
    let dims_values: Vec<i64> = vec![2, 2];
    test.add_attribute_float("scale", 2.0);
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 1.0, 2.0, 3.0]);
    test.add_output::<f32>(&dims(&dims_values), &[0.0, 2.0, 4.0, 6.0]);
    test.run();
}

// MathOpTest.Scale_Default
#[test]
fn scale_default() {
    let mut test = OpTester::with_opset("Scale", ORIGINAL_DEFAULT_OPSET);
    let dims_values: Vec<i64> = vec![2, 2];
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 1.0, 2.0, 3.0]);
    test.add_output::<f32>(&dims(&dims_values), &[0.0, 1.0, 2.0, 3.0]);
    test.run();
}
