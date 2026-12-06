// Origin: ea1e2eec0b376c857faa87d1ea9e2b44c57fe14a6cc678e7b7a17750842b2b01
//! The original's tests of `test/contrib_ops/dynamic_quantize_matmul_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with what they test: B_PerColumn_ND checks that the original's graph transformer fuses DynamicQuantizeLinear,
//! MatMulInteger, Cast and Mul into this operator, a rewrite of the graph the executor does not make; the Kleidi tests
//! run
//! only in a build with the KleidiAI library (`USE_KLEIDIAI`).

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QuantType, uniform_int};
use crate::tests::support::{OpTester, RandomValueGenerator, dims};

// DynamicQuantizeMatMul.UInt8_test_with_empty_input
#[test]
fn uint8_test_with_empty_input() {
    let a_dims: Vec<i64> = vec![0, 2];
    let b_dims: Vec<i64> = vec![2, 2];
    let mut test = OpTester::with_domain("DynamicQuantizeMatMul", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&dims(&a_dims), &[]);
    test.add_input::<u8>(&dims(&b_dims), &[1, 6, 0, 8]);
    test.add_input::<f32>(&[1], &[1.0]);
    test.add_input::<u8>(&[1], &[0]);
    test.add_optional_input_edge::<f32>();
    test.add_output::<f32>(&[0, 2], &[]);
    test.run();
}

// DynamicQuantizeMatMul.BiasShapeMismatch
#[test]
fn bias_shape_mismatch() {
    let m: i64 = 2;
    let k: i64 = 4;
    let n: i64 = 8;
    let a_data: Vec<f32> = vec![1.0; m as usize * k as usize];
    let b_data: Vec<u8> = vec![128; k as usize * n as usize];
    let b_scale: Vec<f32> = vec![0.5];
    let b_zero_point: Vec<u8> = vec![128];
    let bad_bias: Vec<f32> = vec![1.0];
    let mut test = OpTester::with_domain("DynamicQuantizeMatMul", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[m as usize, k as usize], &a_data);
    test.add_input::<u8>(&[k as usize, n as usize], &b_data);
    test.add_input::<f32>(&[1], &b_scale);
    test.add_input::<u8>(&[1], &b_zero_point);
    test.add_input::<f32>(&[1], &bad_bias);
    test.add_output::<f32>(&[m as usize, n as usize], &vec![0.0; m as usize * n as usize]);
    test.run_expect_failure("bias tensor's element count must equal B's last dimension");
}

/// The original's `CalculateDynamicQuantizeMatMul`: A quantized to `T` over its range with zero, each product of the
/// dequantized A and B summed in floats, then the bias.
#[allow(clippy::too_many_arguments)]
fn calculate_dynamic_quantize_matmul<T: QuantType>(
    (m, n, k): (usize, usize, usize),
    a_data: &[f32],
    b_data: &[T],
    b_scale: &[f32],
    b_zero_point: &[T],
    bias: &[f32],
    (per_column, has_zp, has_bias): (bool, bool, bool),
) -> Vec<f32> {
    let num_elements = m * k;
    let (qmax, qmin) = (T::MAX_I32 as f32, T::MIN_I32 as f32);
    let max = a_data[..num_elements].iter().fold(f32::MIN, |acc, &v| v.max(acc)).max(0.0);
    let min = a_data[..num_elements].iter().fold(f32::MAX, |acc, &v| v.min(acc)).min(0.0);
    let scale = (max - min) / (qmax - qmin);
    let zero_point = (qmin - min / scale).clamp(qmin, qmax).round() as i32;
    let quant_a: Vec<i32> = a_data[..num_elements]
        .iter()
        .map(|&v| T::clamp_from_i32(((v / scale) + zero_point as f32).round() as i32).to_i32())
        .collect();
    let b_zero_point: Vec<T> =
        if per_column { b_zero_point.to_vec() } else { vec![b_zero_point[0]; n] };
    let b_scale: Vec<f32> = if per_column { b_scale.to_vec() } else { vec![b_scale[0]; n] };
    let mut y = vec![0.0f32; m * n];
    for mi in 0..m {
        for ni in 0..n {
            let mut sum = 0.0f32;
            for ki in 0..k {
                let a_dequantized = (quant_a[mi * k + ki] - zero_point) as f32 * scale;
                let b = b_data[ki * n + ni].to_i32();
                let b_dequantized = if has_zp {
                    (b - b_zero_point[ni].to_i32()) as f32 * b_scale[ni]
                } else {
                    b as f32 * b_scale[ni]
                };
                sum += a_dequantized * b_dequantized;
            }
            if has_bias {
                sum += bias[ni];
            }
            y[mi * n + ni] = sum;
        }
    }
    y
}

/// The original's `TestDynamicQuantizeMatMulOptions`.
#[derive(Clone, Copy)]
struct TestDynamicQuantizeMatMulOptions {
    is_matrix_b_constant: bool,
    per_column: bool,
    is_scale_constant: bool,
    has_zp: bool,
    is_zp_constant: bool,
    is_zp_zero: bool,
    has_bias: bool,
    is_bias_constant: bool,
    empty_input: bool,
}

impl Default for TestDynamicQuantizeMatMulOptions {
    fn default() -> Self {
        TestDynamicQuantizeMatMulOptions {
            is_matrix_b_constant: true,
            per_column: false,
            is_scale_constant: false,
            has_zp: true,
            is_zp_constant: false,
            is_zp_zero: false,
            has_bias: false,
            is_bias_constant: false,
            empty_input: false,
        }
    }
}

/// The original's `TestDynamicQuantizeMatMul(opts)`.
fn test_dynamic_quantize_matmul<T: QuantType>(opts: TestDynamicQuantizeMatMulOptions) {
    let mut random = RandomValueGenerator::new(1_668_426_375);
    let (m, n, k) = (if opts.empty_input { 1 } else { 4 }, 128usize, 128usize);
    let a_rows = if opts.empty_input { 0 } else { m };
    let a_data = random.uniform(a_rows * k, -1.0, 1.0);
    let b_low = if T::MIN_I32 < 0 { i32::from(i8::MIN) / 2 } else { 0 };
    let b_data: Vec<T> = uniform_int(&mut random, k * n, b_low, T::MAX_I32 / 2);
    let b_scale_zp_size = if opts.per_column { n } else { 1 };
    let b_scale = random.uniform(b_scale_zp_size, -0.1, 0.1);
    let b_zero_point: Vec<T> = if opts.is_zp_zero {
        vec![T::default(); b_scale_zp_size]
    } else {
        (0..b_scale_zp_size)
            .map(|_| uniform_int(&mut random, 1, T::MIN_I32, T::MAX_I32)[0])
            .collect()
    };
    let bias = random.uniform(n, -0.1, 0.1);
    let mut test = OpTester::with_domain("DynamicQuantizeMatMul", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[a_rows, k], &a_data);
    test.add_input_initializer::<T>(&[k, n], &b_data, opts.is_matrix_b_constant);
    test.add_input_initializer::<f32>(&[b_scale_zp_size], &b_scale, opts.is_scale_constant);
    if opts.has_zp {
        test.add_input_initializer::<T>(&[b_scale_zp_size], &b_zero_point, opts.is_zp_constant);
    } else {
        test.add_optional_input_edge::<T>();
    }
    if opts.has_bias {
        test.add_input_initializer::<f32>(&[n], &bias, opts.is_bias_constant);
    } else {
        test.add_optional_input_edge::<f32>();
    }
    let y_data = if opts.empty_input {
        Vec::new()
    } else {
        calculate_dynamic_quantize_matmul(
            (m, n, k),
            &a_data,
            &b_data,
            &b_scale,
            &b_zero_point,
            &bias,
            (opts.per_column, opts.has_zp, opts.has_bias),
        )
    };
    test.add_output::<f32>(&[a_rows, k], &y_data);
    test.set_output_rel_err(0.02);
    test.run();
}

/// The original's `RunDynamicQuantizeMatMulTest`: every combination of B constant, per column, zero point and bias.
fn run_dynamic_quantize_matmul_test<T: QuantType>() {
    for is_matrix_b_constant in [false, true] {
        for per_column in [false, true] {
            for has_zp in [false, true] {
                for has_bias in [false, true] {
                    test_dynamic_quantize_matmul::<T>(TestDynamicQuantizeMatMulOptions {
                        is_matrix_b_constant,
                        per_column,
                        has_zp,
                        has_bias,
                        ..TestDynamicQuantizeMatMulOptions::default()
                    });
                }
            }
        }
    }
}

// DynamicQuantizeMatMul.Int8
#[test]
fn int8() {
    run_dynamic_quantize_matmul_test::<i8>();
}

// DynamicQuantizeMatMul.UInt8
#[test]
fn uint8() {
    run_dynamic_quantize_matmul_test::<u8>();
}

// DynamicQuantizeMatMul.WithConstantBInputs
#[test]
fn with_constant_b_inputs() {
    let base_opts = TestDynamicQuantizeMatMulOptions {
        is_matrix_b_constant: true,
        is_scale_constant: true,
        is_zp_constant: true,
        ..TestDynamicQuantizeMatMulOptions::default()
    };
    // No zero point.
    let opts = TestDynamicQuantizeMatMulOptions { has_zp: false, ..base_opts };
    test_dynamic_quantize_matmul::<i8>(opts);
    test_dynamic_quantize_matmul::<u8>(opts);
    // A zero point that is zero (symmetric quantization).
    let opts = TestDynamicQuantizeMatMulOptions { has_zp: true, is_zp_zero: true, ..base_opts };
    test_dynamic_quantize_matmul::<i8>(opts);
    test_dynamic_quantize_matmul::<u8>(opts);
    // A zero point that is not zero.
    let opts = TestDynamicQuantizeMatMulOptions { has_zp: true, is_zp_zero: false, ..base_opts };
    test_dynamic_quantize_matmul::<i8>(opts);
    test_dynamic_quantize_matmul::<u8>(opts);
}
