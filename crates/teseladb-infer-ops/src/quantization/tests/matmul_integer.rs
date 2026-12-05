// Origin: e10d74a3a479a64ac7c205973df54468f1518fc1224a98436daccefb267150e7
//! The original's tests of `test/providers/cpu/math/matmul_integer_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.

use teseladb_infer::tensor::Element;

use crate::tests::support::{OpTester, RandomValueGenerator};

// MatmulIntegerOpTest.MatMulInteger_2D
#[test]
fn mat_mul_integer_2_d() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[4, 3], &[11, 7, 3, 10, 6, 2, 9, 5, 1, 8, 4, 0]);
    test.add_input::<u8>(&[3, 2], &[1, 4, 2, 5, 3, 6]);
    test.add_input::<u8>(&[], &[12]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[4, 2], &[-38, -83, -44, -98, -50, -113, -56, -128]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_2D_empty_input
#[test]
fn mat_mul_integer_2_d_empty_input() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[0, 3], &[]);
    test.add_input::<u8>(&[3, 2], &[1, 4, 2, 5, 3, 6]);
    test.add_input::<u8>(&[], &[12]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[0, 2], &[]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger
#[test]
fn mat_mul_integer() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[1, 1], &[11]);
    test.add_input::<u8>(&[1, 1], &[13]);
    test.add_input::<u8>(&[], &[12]);
    test.add_input::<u8>(&[], &[12]);
    test.add_output::<i32>(&[1, 1], &[-1]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_t
#[test]
fn mat_mul_integer_int8_t() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 4], &[-3, 7, 5, -6, 4, -5, 8, 7]);
    test.add_input::<i8>(&[4, 4], &[5, -3, 7, 8, -6, -8, -3, 6, 7, 9, 9, -5, 8, 7, -6, 7]);
    test.add_input::<i8>(&[], &[5]);
    test.add_input::<i8>(&[], &[5]);
    test.add_output::<i32>(&[2, 4], &[-55, 16, 89, -44, 122, 154, 68, -39]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_t_A_ND
#[test]
fn mat_mul_integer_int8_t_a_nd() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 2, 4], &[-3, 7, 5, -6, 4, -5, 8, 7, 7, -4, 3, 6, -4, -5, 5, 7]);
    test.add_input::<i8>(&[4, 3], &[5, -3, 7, 8, -6, -8, -3, 6, 7, 9, 9, -5]);
    test.add_input::<i8>(&[], &[3]);
    test.add_input::<i8>(&[], &[4]);
    test.add_output::<i32>(&[2, 2, 3], &[-49, -39, 21, -46, 103, 78, -9, 57, 69, -33, 153, 45]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_t_B_ND
#[test]
fn mat_mul_integer_int8_t_b_nd() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 4], &[-3, 7, 5, -6, 4, -5, 8, 7]);
    test.add_input::<i8>(
        &[2, 4, 3],
        &[5, -3, 7, 8, -6, -8, -3, 6, 7, 9, 9, -5, 5, -3, 7, 8, -6, -8, -3, 6, 7, 9, 9, -5],
    );
    test.add_input::<i8>(&[], &[1]);
    test.add_input::<i8>(&[], &[2]);
    test.add_output::<i32>(&[2, 2, 3], &[-45, -61, -11, -20, 103, 68, -45, -61, -11, -20, 103, 68]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_t_A_ND_B_ND
#[test]
fn mat_mul_integer_int8_t_a_nd_b_nd() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 2, 4], &[-3, 7, 5, -6, 4, -5, 8, 7, -3, 7, 5, -6, 4, -5, 8, 7]);
    test.add_input::<i8>(
        &[2, 4, 4],
        &[
            5, -3, 7, 8, -6, -8, -3, 6, 7, 9, 9, -5, 8, 7, -6, 7, 5, -3, 7, 8, -6, -8, -3, 6, 7, 9,
            9, -5, 8, 7, -6, 7,
        ],
    );
    test.add_input::<i8>(&[], &[5]);
    test.add_input::<i8>(&[], &[5]);
    test.add_output::<i32>(
        &[2, 2, 4],
        &[-55, 16, 89, -44, 122, 154, 68, -39, -55, 16, 89, -44, 122, 154, 68, -39],
    );
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_t_A_Has_Zero_Point
#[test]
fn mat_mul_integer_int8_t_a_has_zero_point() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 2, 4], &[-3, 7, 5, -6, 4, -5, 8, 7, -3, 7, 5, -6, 4, -5, 8, 7]);
    test.add_input::<i8>(
        &[2, 4, 4],
        &[
            0, -8, 2, 3, -11, -13, -8, 1, 2, 4, 4, -10, 3, 2, -11, 2, 0, -8, 2, 3, -11, -13, -8, 1,
            2, 4, 4, -10, 3, 2, -11, 2,
        ],
    );
    test.add_input::<i8>(&[], &[5]);
    test.add_output::<i32>(
        &[2, 2, 4],
        &[-55, 16, 89, -44, 122, 154, 68, -39, -55, 16, 89, -44, 122, 154, 68, -39],
    );
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_t_No_Zero_Point
#[test]
fn mat_mul_integer_int8_t_no_zero_point() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 2, 4], &[-8, 2, 0, -11, -1, -10, 3, 2, -8, 2, 0, -11, -1, -10, 3, 2]);
    test.add_input::<i8>(
        &[2, 4, 4],
        &[
            0, -8, 2, 3, -11, -13, -8, 1, 2, 4, 4, -10, 3, 2, -11, 2, 0, -8, 2, 3, -11, -13, -8, 1,
            2, 4, 4, -10, 3, 2, -11, 2,
        ],
    );
    test.add_output::<i32>(
        &[2, 2, 4],
        &[-55, 16, 89, -44, 122, 154, 68, -39, -55, 16, 89, -44, 122, 154, 68, -39],
    );
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_WithZero_ZeroPoint
#[test]
fn mat_mul_integer_with_zero_zero_point() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[4, 3], &[11, 7, 3, 10, 6, 2, 9, 5, 1, 8, 4, 0]);
    test.add_input::<u8>(&[3, 2], &[1, 4, 2, 5, 3, 6]);
    test.add_input::<u8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[4, 2], &[34, 97, 28, 82, 22, 67, 16, 52]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_PerColumn_ND
#[test]
fn mat_mul_integer_per_column_nd() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(
        &[2, 2, 4],
        &[125, 135, 133, 122, 132, 123, 136, 135, 125, 135, 133, 122, 132, 123, 136, 135],
    );
    test.add_input::<i8>(
        &[2, 4, 4],
        &[
            0, -8, 2, 3, -11, -13, -8, 1, 2, 4, 4, -10, 3, 2, -11, 2, 0, -8, 2, 3, -11, -13, -8, 1,
            2, 4, 4, -10, 3, 2, -11, 2,
        ],
    );
    test.add_input::<u8>(&[], &[133]);
    test.add_input::<i8>(&[2, 1, 4], &[1, -2, 2, -1, 2, -4, -1, 0]);
    test.add_output::<i32>(
        &[2, 2, 4],
        &[-38, -18, 123, -61, 128, 142, 80, -45, -21, -52, 72, -44, 134, 130, 62, -39],
    );
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_uint8_2D
#[test]
fn mat_mul_integer_int8_uint8_2_d() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 3], &[-3, 7, 5, 4, -5, 8]);
    test.add_input::<u8>(&[3, 2], &[5, 12, 7, 2, 9, 6]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[2, 2], &[79, 8, 57, 86]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_uint8_PerColumn_ND
#[test]
fn mat_mul_integer_int8_uint8_per_column_nd() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 2, 2], &[1, -2, 3, 4, -1, 5, 2, -3]);
    test.add_input::<u8>(&[2, 2, 3], &[10, 20, 30, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<u8>(&[2, 1, 3], &[1, 2, 3, 4, 5, 6]);
    test.add_output::<i32>(&[2, 2, 3], &[9, 18, 27, 27, 54, 81, 15, 15, 15, -9, -9, -9]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_1D_Vector_DotProduct
#[test]
fn mat_mul_integer_1_d_vector_dot_product() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[4], &[1, 2, 3, 4]);
    test.add_input::<u8>(&[4], &[5, 6, 7, 8]);
    test.add_input::<u8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[], &[70]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_1D_Vector_DotProduct_int8
#[test]
fn mat_mul_integer_1_d_vector_dot_product_int8() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[3], &[1, -2, 3]);
    test.add_input::<i8>(&[3], &[4, 5, -6]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<i8>(&[], &[0]);
    test.add_output::<i32>(&[], &[-24]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_1D_Vector_KDimensionMismatch
#[test]
fn mat_mul_integer_1_d_vector_k_dimension_mismatch() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_shape_to_tensor_data(false);
    test.add_input::<u8>(&[4], &[1, 1, 1, 1]);
    test.add_input::<u8>(&[1], &[5]);
    test.add_input::<u8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[], &[0]);
    test.run_expect_failure("MatMul dimension mismatch");
}

// MatmulIntegerOpTest.MatMulInteger_int8_1D_Vector_KDimensionMismatch
#[test]
fn mat_mul_integer_int8_1_d_vector_k_dimension_mismatch() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_shape_to_tensor_data(false);
    test.add_input::<i8>(&[8], &[1, 1, 1, 1, 1, 1, 1, 1]);
    test.add_input::<i8>(&[1], &[5]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<i8>(&[], &[0]);
    test.add_output::<i32>(&[], &[0]);
    test.run_expect_failure("MatMul dimension mismatch");
}

// MatmulIntegerOpTest.MatMulInteger_1D_Vector_DotProduct_uint8_int8
#[test]
fn mat_mul_integer_1_d_vector_dot_product_uint8_int8() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[3], &[10, 20, 30]);
    test.add_input::<i8>(&[3], &[1, -1, 2]);
    test.add_input::<u8>(&[], &[0]);
    test.add_input::<i8>(&[], &[0]);
    test.add_output::<i32>(&[], &[50]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_1D_Vector_DotProduct_int8_uint8
#[test]
fn mat_mul_integer_1_d_vector_dot_product_int8_uint8() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[3], &[-1, 2, -3]);
    test.add_input::<u8>(&[3], &[10, 20, 30]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[], &[-60]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_uint8_2D_WithZeroPoints
#[test]
fn mat_mul_integer_int8_uint8_2_d_with_zero_points() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 3], &[-3, 7, 5, 4, -5, 8]);
    test.add_input::<u8>(&[3, 2], &[15, 22, 17, 12, 19, 16]);
    test.add_input::<i8>(&[], &[2]);
    test.add_input::<u8>(&[], &[10]);
    test.add_output::<i32>(&[2, 2], &[37, -32, 15, 46]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_uint8_A_ND_B_ND
#[test]
fn mat_mul_integer_int8_uint8_a_nd_b_nd() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 2, 3], &[1, -2, 3, -1, 4, -2, 1, -2, 3, -1, 4, -2]);
    test.add_input::<u8>(&[2, 3, 2], &[10, 20, 30, 40, 50, 60, 10, 20, 30, 40, 50, 60]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[2, 2, 2], &[100, 120, 10, 20, 100, 120, 10, 20]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_int8_uint8_A_ND_B_2D
#[test]
fn mat_mul_integer_int8_uint8_a_nd_b_2_d() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<i8>(&[2, 2, 3], &[1, -2, 3, -1, 4, -2, 2, 0, -1, 0, 3, 1]);
    test.add_input::<u8>(&[3, 2], &[10, 20, 30, 40, 50, 60]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[2, 2, 2], &[100, 120, 10, 20, -30, -20, 140, 180]);
    test.run();
}

// MatmulIntegerOpTest.MatMulInteger_PerRow_A_ZeroPoint_Rejected
#[test]
fn mat_mul_integer_per_row_a_zero_point_rejected() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_shape_to_tensor_data(false);
    test.add_input::<u8>(&[2, 3], &[11, 7, 3, 10, 6, 2]);
    test.add_input::<u8>(&[3, 2], &[1, 4, 2, 5, 3, 6]);
    test.add_input::<u8>(&[2, 1], &[12, 10]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<i32>(&[2, 2], &[0, 0, 0, 0]);
    test.run_expect_failure("");
}

/// A weight type of the original's random MatMulInteger tests: its range and its value as an integer.
trait RandomWeight: Element + Copy {
    const MIN: i32;
    const MAX: i32;
    fn from_draw(v: i32) -> Self;
    fn widen(self) -> i32;
}

impl RandomWeight for i8 {
    const MIN: i32 = i8::MIN as i32;
    const MAX: i32 = i8::MAX as i32;
    fn from_draw(v: i32) -> Self {
        i8::try_from(v).expect("a draw in the range of i8")
    }
    fn widen(self) -> i32 {
        i32::from(self)
    }
}

impl RandomWeight for u8 {
    const MIN: i32 = u8::MIN as i32;
    const MAX: i32 = u8::MAX as i32;
    fn from_draw(v: i32) -> Self {
        u8::try_from(v).expect("a draw in the range of u8")
    }
    fn widen(self) -> i32 {
        i32::from(self)
    }
}

/// The original's random MatMulInteger case: `A` of `M × K` drawn in `a_range` and `B` of `K × N` drawn over the
/// whole range of its type, both with a zero point of 0, and the expected product `A × B` computed in integers, as
/// the original computes it with its matrices.
fn run_mat_mul_integer_x8_test<A: RandomWeight, W: RandomWeight>(
    seed: u32,
    a_range: (i32, i32),
    m: usize,
    n: usize,
    k: usize,
    b_is_initializer: bool,
) {
    let mut generator = RandomValueGenerator::new(seed);
    let a_candidates: Vec<i32> = (a_range.0..=a_range.1).collect();
    let b_candidates: Vec<i32> = (W::MIN..=W::MAX).collect();
    let matrix_a: Vec<A> =
        generator.discrete(m * k, &a_candidates).into_iter().map(A::from_draw).collect();
    let matrix_b: Vec<W> =
        generator.discrete(k * n, &b_candidates).into_iter().map(W::from_draw).collect();
    let matrix_c: Vec<i32> = (0..m * n)
        .map(|i| {
            let (row, col) = (i / n, i % n);
            (0..k).map(|x| matrix_a[row * k + x].widen() * matrix_b[x * n + col].widen()).sum()
        })
        .collect();
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<A>(&[m, k], &matrix_a);
    test.add_input_initializer::<W>(&[k, n], &matrix_b, b_is_initializer);
    test.add_output::<i32>(&[m, n], &matrix_c);
    test.run();
}

/// The original's `RunMatMulIntegerU8X8TestBatch`: `A` in `[0, 127]` of `u8`, `B` of `i8` and of `u8`, each as an
/// input and as a weight, twice.
fn run_mat_mul_integer_u8_x8_test_batch(m: usize, n: usize, k: usize) {
    for _ in 0..2 {
        for b_is_initializer in [false, true] {
            run_mat_mul_integer_x8_test::<u8, i8>(123, (0, 127), m, n, k, b_is_initializer);
        }
        for b_is_initializer in [false, true] {
            run_mat_mul_integer_x8_test::<u8, u8>(123, (0, 127), m, n, k, b_is_initializer);
        }
    }
}

/// The original's `RunMatMulIntegerS8X8TestBatch`: `A` in `[-64, 63]` of `i8`, `B` of `i8` and of `u8`, each as an
/// input and as a weight.
fn run_mat_mul_integer_s8_x8_test_batch(m: usize, n: usize, k: usize) {
    for b_is_initializer in [false, true] {
        run_mat_mul_integer_x8_test::<i8, i8>(456, (-64, 63), m, n, k, b_is_initializer);
    }
    for b_is_initializer in [false, true] {
        run_mat_mul_integer_x8_test::<i8, u8>(456, (-64, 63), m, n, k, b_is_initializer);
    }
}

// MatmulIntegerOpTest.MatMulInteger_Uint8_Int8_Scalar
#[test]
fn mat_mul_integer_uint8_int8_scalar() {
    run_mat_mul_integer_u8_x8_test_batch(1, 1, 32);
    run_mat_mul_integer_u8_x8_test_batch(1, 1, 260);
    run_mat_mul_integer_u8_x8_test_batch(1, 1, 288);
}

// MatmulIntegerOpTest.MatMulInteger_Uint8_Int8_GEMV
#[test]
fn mat_mul_integer_uint8_int8_gemv() {
    run_mat_mul_integer_u8_x8_test_batch(1, 2, 16);
    run_mat_mul_integer_u8_x8_test_batch(1, 2, 64);
    run_mat_mul_integer_u8_x8_test_batch(1, 8, 36);
    run_mat_mul_integer_u8_x8_test_batch(1, 8, 68);
    run_mat_mul_integer_u8_x8_test_batch(1, 8, 400);
    // The largest size of the sweep, half a million products eight times, is left to the native runs under Miri.
    if !cfg!(miri) {
        run_mat_mul_integer_u8_x8_test_batch(1, 512, 1024);
    }
}

// MatmulIntegerOpTest.MatMulInteger_Uint8_Int8_GEMM
#[test]
fn mat_mul_integer_uint8_int8_gemm() {
    run_mat_mul_integer_u8_x8_test_batch(2, 2, 40);
    run_mat_mul_integer_u8_x8_test_batch(2, 48, 33);
    run_mat_mul_integer_u8_x8_test_batch(2, 51, 40);
    run_mat_mul_integer_u8_x8_test_batch(4, 8, 68);
}

// MatmulIntegerOpTest.SharedPrepackedWeights: the executor shares no weight between sessions, so each of the
// original's two sessions reorders the weight itself; the test checks that both reorder the same number of weights.
#[test]
fn shared_prepacked_weights() {
    let mut test = OpTester::with_opset("MatMulInteger", 10);
    test.add_input::<u8>(&[1, 1], &[11]);
    test.add_input_initializer::<u8>(&[1, 1], &[13], true);
    test.add_input::<u8>(&[], &[12]);
    test.add_input::<u8>(&[], &[12]);
    test.add_output::<i32>(&[1, 1], &[-1]);
    test.run();
    let session_1 = test.pre_packed_weights();
    if session_1 == 0 {
        return;
    }
    test.run();
    assert_eq!(test.pre_packed_weights() - session_1, session_1);
}

// MatmulIntegerOpTest.MatMulInteger_Int8_X8_Scalar
#[test]
fn mat_mul_integer_int8_x8_scalar() {
    run_mat_mul_integer_s8_x8_test_batch(1, 1, 32);
    run_mat_mul_integer_s8_x8_test_batch(1, 1, 260);
    run_mat_mul_integer_s8_x8_test_batch(1, 1, 288);
}

// MatmulIntegerOpTest.MatMulInteger_Int8_X8_GEMV
#[test]
fn mat_mul_integer_int8_x8_gemv() {
    run_mat_mul_integer_s8_x8_test_batch(1, 2, 16);
    run_mat_mul_integer_s8_x8_test_batch(1, 2, 64);
    run_mat_mul_integer_s8_x8_test_batch(1, 8, 36);
    run_mat_mul_integer_s8_x8_test_batch(1, 8, 68);
    run_mat_mul_integer_s8_x8_test_batch(1, 8, 400);
}

// MatmulIntegerOpTest.MatMulInteger_Int8_X8_GEMM
#[test]
fn mat_mul_integer_int8_x8_gemm() {
    run_mat_mul_integer_s8_x8_test_batch(2, 2, 40);
    run_mat_mul_integer_s8_x8_test_batch(2, 48, 33);
    run_mat_mul_integer_s8_x8_test_batch(2, 51, 40);
    run_mat_mul_integer_s8_x8_test_batch(4, 8, 68);
}
