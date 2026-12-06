// Origin: 3b98918ecc0bb2d5b7bd3590a08e5fb1298c72dcc6075f85db0b3e22bf69423d
//! The original's tests of `test/contrib_ops/matmul_integer_to_float_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with what they test: MatMulInteger_With_ZeroPoint checks that the original's graph transformer fuses
//! MatMulInteger,
//! Cast and Mul into this operator, a rewrite of the graph the executor does not make; the float16 tests run only on
//! another provider of the original (DML).

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QuantType, uniform_int};
use crate::tests::support::{OpTester, RandomValueGenerator};

// MatMulIntegerToFloat.BiasShapeMismatch
#[test]
fn bias_shape_mismatch() {
    let m: i64 = 2;
    let k: i64 = 4;
    let n: i64 = 8;
    let a_data: Vec<u8> = vec![128; m as usize * k as usize];
    let b_data: Vec<u8> = vec![128; k as usize * n as usize];
    let a_scale: Vec<f32> = vec![0.5];
    let b_scale: Vec<f32> = vec![0.5];
    let a_zero_point: Vec<u8> = vec![128];
    let b_zero_point: Vec<u8> = vec![128];
    let bad_bias: Vec<f32> = vec![1.0];
    let mut test = OpTester::with_domain("MatMulIntegerToFloat", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<u8>(&[m as usize, k as usize], &a_data);
    test.add_input::<u8>(&[k as usize, n as usize], &b_data);
    test.add_input::<f32>(&[1], &a_scale);
    test.add_input::<f32>(&[1], &b_scale);
    test.add_input::<u8>(&[1], &a_zero_point);
    test.add_input::<u8>(&[1], &b_zero_point);
    test.add_input::<f32>(&[1], &bad_bias);
    test.add_output::<f32>(&[m as usize, n as usize], &vec![0.0; m as usize * n as usize]);
    test.run_expect_failure("bias tensor's element count must equal B's last dimension");
}

// MatMulIntegerToFloat.BiasShapeMismatch_LargerBias
#[test]
fn bias_shape_mismatch_larger_bias() {
    let m: i64 = 2;
    let k: i64 = 4;
    let n: i64 = 8;
    let a_data: Vec<u8> = vec![128; m as usize * k as usize];
    let b_data: Vec<u8> = vec![128; k as usize * n as usize];
    let a_scale: Vec<f32> = vec![0.5];
    let b_scale: Vec<f32> = vec![0.5];
    let a_zero_point: Vec<u8> = vec![128];
    let b_zero_point: Vec<u8> = vec![128];
    let bad_bias: Vec<f32> = vec![1.0; n as usize + 1];
    let mut test = OpTester::with_domain("MatMulIntegerToFloat", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<u8>(&[m as usize, k as usize], &a_data);
    test.add_input::<u8>(&[k as usize, n as usize], &b_data);
    test.add_input::<f32>(&[1], &a_scale);
    test.add_input::<f32>(&[1], &b_scale);
    test.add_input::<u8>(&[1], &a_zero_point);
    test.add_input::<u8>(&[1], &b_zero_point);
    test.add_input::<f32>(&[n as usize + 1], &bad_bias);
    test.add_output::<f32>(&[m as usize, n as usize], &vec![0.0; m as usize * n as usize]);
    test.run_expect_failure("bias tensor's element count must equal B's last dimension");
}

/// The original's `CalculateMatMulIntegerToFloat` for float outputs: each product of the dequantized A and B summed in
/// floats, then the bias.
#[allow(clippy::too_many_arguments)]
fn calculate_matmul_integer_to_float<I: QuantType, W: QuantType>(
    (m, n, k): (usize, usize, usize),
    a_data: &[I],
    a_scale: &[f32],
    a_zero_point: &[I],
    b_data: &[W],
    b_scale: &[f32],
    b_zero_point: &[W],
    bias: &[f32],
    (per_column, has_zp, has_bias): (bool, bool, bool),
) -> Vec<f32> {
    let b_zero_point: Vec<W> =
        if per_column { b_zero_point.to_vec() } else { vec![b_zero_point[0]; n] };
    let b_scale: Vec<f32> = if per_column { b_scale.to_vec() } else { vec![b_scale[0]; n] };
    let mut y = vec![0.0f32; m * n];
    for mi in 0..m {
        for ni in 0..n {
            let mut sum = 0.0f32;
            for ki in 0..k {
                let a = a_data[mi * k + ki].to_i32();
                let b = b_data[ki * n + ni].to_i32();
                let a_dequantized = if has_zp {
                    (a - a_zero_point[0].to_i32()) as f32 * a_scale[0]
                } else {
                    a as f32 * a_scale[0]
                };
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

/// The original's `TestMatMulIntegerToFloat` with float outputs, its seed left to the clock (a fixed one here, so
/// that a failure repeats).
fn test_matmul_integer_to_float<I: QuantType, W: QuantType>(
    is_matrix_b_constant: bool,
    per_column: bool,
    has_zp: bool,
    has_bias: bool,
) {
    const CLOCK_SEED: u32 = 0;
    let mut random = RandomValueGenerator::new(CLOCK_SEED);
    let (m, n, k) = (4usize, 128usize, 128usize);
    let a_data: Vec<I> = uniform_int(&mut random, m * k, I::MIN_I32, I::MAX_I32);
    let b_low = if W::MIN_I32 < 0 { i32::from(i8::MIN) / 2 } else { 0 };
    let b_data: Vec<W> = uniform_int(&mut random, k * n, b_low, W::MAX_I32 / 2);
    let a_scale = random.uniform(1, -0.1, 0.1);
    let a_zero_point = [I::clamp_from_i32((I::MIN_I32 + I::MAX_I32 + 2) / 2)];
    let b_scale_zp_size = if per_column { n } else { 1 };
    let b_scale = random.uniform(b_scale_zp_size, -0.1, 0.1);
    let b_zero_point: Vec<W> = (0..b_scale_zp_size)
        .map(|_| uniform_int(&mut random, 1, W::MIN_I32, W::MAX_I32)[0])
        .collect();
    let bias = random.uniform(n, -0.1, 0.1);
    let mut test = OpTester::with_domain("MatMulIntegerToFloat", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<I>(&[m, k], &a_data);
    test.add_input_initializer::<W>(&[k, n], &b_data, is_matrix_b_constant);
    test.add_input::<f32>(&[1], &a_scale);
    test.add_input::<f32>(&[b_scale_zp_size], &b_scale);
    if has_zp {
        test.add_input::<I>(&[1], &a_zero_point);
        test.add_input::<W>(&[b_scale_zp_size], &b_zero_point);
    } else {
        test.add_optional_input_edge::<I>();
        test.add_optional_input_edge::<W>();
    }
    if has_bias {
        test.add_input::<f32>(&[n], &bias);
    } else {
        test.add_optional_input_edge::<f32>();
    }
    let y_data = calculate_matmul_integer_to_float(
        (m, n, k),
        &a_data,
        &a_scale,
        &a_zero_point,
        &b_data,
        &b_scale,
        &b_zero_point,
        &bias,
        (per_column, has_zp, has_bias),
    );
    test.add_output::<f32>(&[m, n], &y_data);
    test.set_output_abs_err(0.001);
    test.set_output_rel_err(0.02);
    test.run();
}

/// The original's `RunMatMulIntegerToFloatTest`: B as an input and as a weight, per tensor and per column.
fn run_matmul_integer_to_float_test<I: QuantType, W: QuantType>(
    has_zero_point: bool,
    has_bias: bool,
) {
    test_matmul_integer_to_float::<I, W>(false, false, has_zero_point, has_bias);
    test_matmul_integer_to_float::<I, W>(true, false, has_zero_point, has_bias);
    test_matmul_integer_to_float::<I, W>(false, true, has_zero_point, has_bias);
    test_matmul_integer_to_float::<I, W>(true, true, has_zero_point, has_bias);
}

// MatMulIntegerToFloat.HasZeroPoint_NoBias_test_S8S8
#[test]
fn has_zero_point_no_bias_test_s8s8() {
    run_matmul_integer_to_float_test::<i8, i8>(true, false);
}

// MatMulIntegerToFloat.NoZeroPoint_HasBias_test_S8S8
#[test]
fn no_zero_point_has_bias_test_s8s8() {
    run_matmul_integer_to_float_test::<i8, i8>(false, true);
}

// MatMulIntegerToFloat.NoZeroPoint_NoBias_test_S8S8
#[test]
fn no_zero_point_no_bias_test_s8s8() {
    run_matmul_integer_to_float_test::<i8, i8>(false, false);
}

// MatMulIntegerToFloat.HasZeroPoint_HasBias_test_S8S8
#[test]
fn has_zero_point_has_bias_test_s8s8() {
    run_matmul_integer_to_float_test::<i8, i8>(true, true);
}

// MatMulIntegerToFloat.HasZeroPoint_NoBias_test_U8U8
#[test]
fn has_zero_point_no_bias_test_u8u8() {
    run_matmul_integer_to_float_test::<u8, u8>(true, false);
}

// MatMulIntegerToFloat.NoZeroPoint_HasBias_test_U8U8
#[test]
fn no_zero_point_has_bias_test_u8u8() {
    run_matmul_integer_to_float_test::<u8, u8>(false, true);
}

// MatMulIntegerToFloat.NoZeroPoint_NoBias_test_U8U8
#[test]
fn no_zero_point_no_bias_test_u8u8() {
    run_matmul_integer_to_float_test::<u8, u8>(false, false);
}

// MatMulIntegerToFloat.HasZeroPoint_HasBias_test_U8X8
#[test]
fn has_zero_point_has_bias_test_u8x8() {
    run_matmul_integer_to_float_test::<u8, u8>(true, true);
}

// MatMulIntegerToFloat.HasZeroPoint_NoBias_test_U8S8
#[test]
fn has_zero_point_no_bias_test_u8s8() {
    run_matmul_integer_to_float_test::<u8, i8>(true, false);
}

// MatMulIntegerToFloat.NoZeroPoint_HasBias_test_U8S8
#[test]
fn no_zero_point_has_bias_test_u8s8() {
    run_matmul_integer_to_float_test::<u8, i8>(false, true);
}

// MatMulIntegerToFloat.NoZeroPoint_NoBias_test_U8S8
#[test]
fn no_zero_point_no_bias_test_u8s8() {
    run_matmul_integer_to_float_test::<u8, i8>(false, false);
}

// MatMulIntegerToFloat.HasZeroPoint_HasBias_test_U8S8
#[test]
fn has_zero_point_has_bias_test_u8s8() {
    run_matmul_integer_to_float_test::<u8, i8>(true, true);
}

/// Not a test of the original (026 T280): `dynamic_quantize_matmul.cc:136-161` runs one `MlasGemmBatch` with the
/// pool, each share scaling its sums and adding the bias. A of 3 × 64 × 32 by B of 32 × 64 folds into one product of
/// 192 rows asking for 192 · 64 · 32 / 65,536 + 1 = 7 threads: 4 tasks on 4 threads, 7 on 8, none on one; the same
/// bits on every count.
#[test]
fn split_over_the_threads_as_one_quantized_batch_with_scale_and_bias() {
    let a: Vec<u8> = (0..3 * 64 * 32).map(|i| ((i * 31 + 7) % 253) as u8).collect();
    let b: Vec<u8> = (0..32 * 64).map(|i| ((i * 17 + 3) % 251) as u8).collect();
    let b_scale: Vec<f32> = (0..64).map(|c| 0.01 * (1 + c % 5) as f32).collect();
    let bias: Vec<f32> = (0..64).map(|c| c as f32 * 0.25 - 4.0).collect();
    let run = |threads: usize| {
        let mut test = OpTester::with_domain("MatMulIntegerToFloat", 1, ONNX_DOMAIN_CONTRIB);
        test.add_input::<u8>(&[3, 64, 32], &a);
        test.add_input::<u8>(&[32, 64], &b);
        test.add_input::<f32>(&[1], &[0.05]);
        test.add_input::<f32>(&[64], &b_scale);
        test.add_input::<u8>(&[1], &[120]);
        test.add_input::<u8>(&[64], &[128; 64]);
        test.add_input::<f32>(&[64], &bias);
        test.add_output::<f32>(&[3, 64, 64], &vec![0.0; 3 * 64 * 64]);
        test.set_threads(threads);
        let outputs = test.outputs().expect("the node runs");
        let bits: Vec<u32> =
            outputs[0].as_slice::<f32>().expect("f32").iter().map(|v| v.to_bits()).collect();
        (bits, test.tasks_run())
    };
    let (alone, none) = run(1);
    assert_eq!(none, 0);
    for (threads, tasks) in [(4, 4), (8, 7)] {
        let (bits, got) = run(threads);
        assert_eq!(bits, alone, "{threads} threads");
        assert_eq!(got, tasks, "{threads} threads");
    }
}
