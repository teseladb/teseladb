// Origin: 5151c967fb725b6e3cc286e71ca293207bcf6f53e02b4f5c1803f1c182f4504c
//! The original's tests of `test/providers/cpu/math/matmul_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): MatMulFloat16Cpu,
//! MatMulFloat16SharedInitializerWithKernelOwnedPrepack.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::{sample, size};
use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester, value_range};

/// Under Miri, every this many cases of the original's `GenerateTestCases` run.
const CASES_MIRI_STRIDE: usize = 5;

/// The original's `GenerateTestCases` of a CPU build: name, shapes of A, B and Y, and Y's values as integers, which
/// each type takes as its own (`real_expected_vals`).
#[allow(clippy::type_complexity)]
const MAT_MUL_CASES: &[(&str, &[usize], &[usize], &[usize], &[i32])] = &[
    (
        "test padding and broadcast A > B",
        &[3, 1, 1, 2],
        &[2, 2, 2],
        &[3, 2, 1, 2],
        &[2, 3, 6, 7, 6, 11, 26, 31, 10, 19, 46, 55],
    ),
    (
        "test padding and broadcast A > B - no broadcast in B",
        &[2, 2, 3, 2],
        &[2, 1],
        &[2, 2, 3, 1],
        &[1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23],
    ),
    (
        "test padding and broadcast B > A",
        &[2, 3, 2],
        &[3, 2, 2, 1],
        &[3, 2, 3, 1],
        &[1, 3, 5, 33, 43, 53, 5, 23, 41, 85, 111, 137, 9, 43, 77, 137, 179, 221],
    ),
    ("test left 1D", &[2], &[3, 2, 1], &[3, 1], &[1, 3, 5]),
    ("test right 1D", &[3, 1, 2], &[2], &[3, 1], &[1, 3, 5]),
    ("test left 1D right 2D", &[2], &[2, 3], &[3], &[3, 4, 5]),
    ("test scalar output", &[3], &[3], &[], &[5]),
    ("test 2D", &[3, 4], &[4, 3], &[3, 3], &[42, 48, 54, 114, 136, 158, 186, 224, 262]),
    (
        "test 2D special",
        &[2, 2, 3],
        &[3, 4],
        &[2, 2, 4],
        &[20, 23, 26, 29, 56, 68, 80, 92, 92, 113, 134, 155, 128, 158, 188, 218],
    ),
    (
        "test 2D special 2",
        &[2, 2, 3],
        &[1, 3, 4],
        &[2, 2, 4],
        &[20, 23, 26, 29, 56, 68, 80, 92, 92, 113, 134, 155, 128, 158, 188, 218],
    ),
    ("test 2D special 3", &[2, 6], &[1, 1, 6, 1], &[1, 1, 2, 1], &[55, 145]),
    ("test 2D empty input", &[3, 4], &[4, 0], &[3, 0], &[]),
    ("test 3D batch", &[3, 1, 3], &[3, 3, 2], &[3, 1, 2], &[10, 13, 100, 112, 298, 319]),
    (
        "test 4D batch",
        &[2, 2, 1, 3],
        &[2, 2, 3, 2],
        &[2, 2, 1, 2],
        &[10, 13, 100, 112, 298, 319, 604, 634],
    ),
];

/// The original's `RunMatMulTest<T>(opset_version, is_a_constant, is_b_constant)`: every case of [`MAT_MUL_CASES`],
/// A and B the original's `ValueRange` (0, 1, 2, ...), each one a weight of the graph when asked.
fn run_mat_mul_test<T: Element + std::ops::Add<Output = T>>(
    opset: i64,
    is_a_constant: bool,
    is_b_constant: bool,
    of: fn(i32) -> T,
) {
    for &(_name, a_dims, b_dims, y_dims, expected) in sample(MAT_MUL_CASES, CASES_MIRI_STRIDE) {
        let mut test = OpTester::with_opset("MatMul", opset);
        let a = value_range::<T>(a_dims.iter().product(), of(0), of(1));
        test.add_input_initializer::<T>(a_dims, &a, is_a_constant);
        let b = value_range::<T>(b_dims.iter().product(), of(0), of(1));
        test.add_input_initializer::<T>(b_dims, &b, is_b_constant);
        let y: Vec<T> = expected.iter().map(|&v| of(v)).collect();
        test.add_output::<T>(y_dims, &y);
        test.run();
    }
}

// MathOpTest.MatMulFloatType
#[test]
fn mat_mul_float_type() {
    run_mat_mul_test::<f32>(7, false, false, |v| v as f32);
    run_mat_mul_test::<f32>(7, false, true, |v| v as f32);
}

// MathOpTest.MatMulDoubleType
#[test]
fn mat_mul_double_type() {
    run_mat_mul_test::<f64>(7, false, false, f64::from);
    run_mat_mul_test::<f64>(9, false, false, f64::from);
    run_mat_mul_test::<f64>(13, false, false, f64::from);
}

// MathOpTest.MatMulInt32Type
#[test]
fn mat_mul_int32_type() {
    run_mat_mul_test::<i32>(9, false, false, |v| v);
}

// MathOpTest.MatMulUint32Type
#[test]
fn mat_mul_uint32_type() {
    run_mat_mul_test::<u32>(9, false, false, |v| v as u32);
}

// MathOpTest.MatMulInt64Type
#[test]
fn mat_mul_int64_type() {
    run_mat_mul_test::<i64>(9, false, false, i64::from);
}

// MathOpTest.MatMulUint64Type
#[test]
fn mat_mul_uint64_type() {
    run_mat_mul_test::<u64>(9, false, false, |v| v as u64);
}

/// The original's `RunMatMulZeroKTest<T>`: empty inputs and an output of zeros.
fn run_mat_mul_zero_k_test<T: Element + Default>() {
    let expected = vec![T::default(); 4 * 4];
    let mut test = OpTester::with_opset("MatMul", 13);
    test.add_input::<T>(&[4, 0], &[]);
    test.add_input::<T>(&[0, 4], &[]);
    test.add_output::<T>(&[4, 4], &expected);
    test.run();
}

// MathOpTest.MatMulZeroKFloatType
#[test]
fn mat_mul_zero_k_float_type() {
    run_mat_mul_zero_k_test::<f32>();
}

// MathOpTest.MatMulZeroKInt32Type
#[test]
fn mat_mul_zero_k_int32_type() {
    run_mat_mul_zero_k_test::<i32>();
}

// MathOpTest.MatMulZeroKDoubleType
#[test]
fn mat_mul_zero_k_double_type() {
    run_mat_mul_zero_k_test::<f64>();
}

// MathOpTest.MatMulSharedPrepackedWeights: two sessions of the same graph with B a weight. The executor has no store
// of reordered weights shared between models, so the original's count of shared weights is not translated; each
// session reorders the same number of weights, as the original asserts.
#[test]
fn mat_mul_shared_prepacked_weights() {
    let b_init_values = vec![1.0f32; 12];
    let session = || {
        let mut test = OpTester::with_opset("MatMul", ORIGINAL_DEFAULT_OPSET);
        test.add_input::<f32>(&[2, 4], &[1.0, 2.0, 3.0, 4.0, -1.0, -2.0, -3.0, -4.0]);
        test.add_input_initializer::<f32>(&[4, 3], &b_init_values, true);
        test.add_output::<f32>(&[2, 3], &[10.0, 10.0, 10.0, -10.0, -10.0, -10.0]);
        test.run();
        test.pre_packed_weights()
    };
    let session_1 = session();
    let session_2 = session();
    assert_eq!(session_1, session_2);
}

// MathOpTest.MatMulBatchedSplitK
#[test]
fn mat_mul_batched_split_k() {
    const BATCH: usize = 2;
    const M: usize = 4;
    // A depth of 768 by 64 columns, 32 by 2 under Miri.
    let (depth, cols) = (size(768, 32), size(64, 2));
    let a_data: Vec<f32> = (0..BATCH * M * depth).map(|i| ((i % 11) as f32 - 5.0) * 0.01).collect();
    let b_data: Vec<f32> =
        (0..BATCH * depth * cols).map(|i| ((i % 13) as f32 - 6.0) * 0.01).collect();
    let mut expected = vec![0.0f32; BATCH * M * cols];
    for b_idx in 0..BATCH {
        for m in 0..M {
            for n in 0..cols {
                let mut sum = 0.0f32;
                for k in 0..depth {
                    sum += a_data[b_idx * M * depth + m * depth + k]
                        * b_data[b_idx * depth * cols + k * cols + n];
                }
                expected[b_idx * M * cols + m * cols + n] = sum;
            }
        }
    }
    let mut test = OpTester::with_opset("MatMul", 13);
    test.add_input::<f32>(&[BATCH, M, depth], &a_data);
    test.add_input::<f32>(&[BATCH, depth, cols], &b_data);
    test.add_output::<f32>(&[BATCH, M, cols], &expected);
    test.run();
}
