// Origin: e527edbb46745debc76bfdc23d193ad245298c8fc14b6ba63ae59913f78cfa06
//! The original's `fastgelu_op_test.cc` on the CPU: FastGelu of float with and without its bias, against its
//! `ComputeGelu` of its `AddBias`.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The original's `ComputeGelu`: the approximation by the hyperbolic tangent, in float.
fn compute_gelu(input_data: &[f32]) -> Vec<f32> {
    input_data
        .iter()
        .map(|&x| x * (0.5 + 0.5 * (x * (0.035_677_407 * x * x + 0.797_884_6)).tanh()))
        .collect()
}

/// The original's `AddBias`: the bias added along the last dimension.
fn add_bias(input_data: &[f32], bias_data: &[f32]) -> Vec<f32> {
    input_data.iter().enumerate().map(|(i, &x)| x + bias_data[i % bias_data.len()]).collect()
}

/// The original's `GetExpectedResult`.
fn get_expected_result(input_data: &[f32], bias_data: &[f32]) -> Vec<f32> {
    compute_gelu(&add_bias(input_data, bias_data))
}

/// The original's `RunFastGeluCpuTest`.
fn run_fast_gelu_cpu_test(
    input_data: &[f32],
    bias_data: &[f32],
    output_data: &[f32],
    input_dims: &[usize],
    bias_dims: &[usize],
    output_dims: &[usize],
    has_bias: bool,
) {
    let mut tester = OpTester::with_domain("FastGelu", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_input::<f32>(input_dims, input_data);
    if has_bias {
        tester.add_input::<f32>(bias_dims, bias_data);
    }
    tester.add_output::<f32>(output_dims, output_data);
    tester.run();
}

/// The original's `RunFastGeluTest`, which simulates Gelu in a Bert model: its run on the CPU.
fn run_fast_gelu_test(
    input_data: &[f32],
    bias_data: &[f32],
    batch_size: usize,
    sequence_length: usize,
    hidden_size: usize,
) {
    let has_bias = !bias_data.is_empty();
    let output_data = if has_bias {
        get_expected_result(input_data, bias_data)
    } else {
        compute_gelu(input_data)
    };
    let input_dims = [batch_size, sequence_length, hidden_size];
    let bias_dims = [hidden_size];
    run_fast_gelu_cpu_test(
        input_data,
        bias_data,
        &output_data,
        &input_dims,
        &bias_dims,
        &input_dims,
        has_bias,
    );
}

// FastGeluTest.FastGeluWithNullInput
#[test]
fn fast_gelu_with_null_input() {
    let input_data: Vec<f32> = vec![];
    let bias_data = vec![-0.5, 0.6, 1.2, 2.1];
    run_fast_gelu_test(&input_data, &bias_data, 1, 0, 4);
}

// FastGeluTest.ZeroLengthBiasIsNoOp (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn zero_length_bias_is_no_op() {
    let mut tester = OpTester::with_domain("FastGelu", 1, ONNX_DOMAIN_CONTRIB);
    tester.add_input::<f32>(&[2, 0], &[]);
    tester.add_input::<f32>(&[0], &[]);
    tester.add_output::<f32>(&[2, 0], &[]);
    tester.run();
}

// FastGeluTest.FastGeluWithBiasFloat32
#[test]
fn fast_gelu_with_bias_float32() {
    let input_data = vec![0.8, -0.5, 0.0, 1.0, 0.5, 0.2, 0.3, -0.6];
    let bias_data = vec![-0.5, 0.6, 1.2, 2.1];
    run_fast_gelu_test(&input_data, &bias_data, 1, 2, 4);
}

// FastGeluTest.FastGeluWithoutBiasFloat32
#[test]
fn fast_gelu_without_bias_float32() {
    let input_data = vec![0.8, -0.5, 0.0, 1.0, 0.5, 0.2, 0.3, -0.6];
    let bias_data: Vec<f32> = vec![];
    run_fast_gelu_test(&input_data, &bias_data, 1, 2, 4);
}
