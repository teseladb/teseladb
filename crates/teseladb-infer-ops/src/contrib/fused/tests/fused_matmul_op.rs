// Origin: 71e5175435314e2f9b27faaab18a95ef248387a74e320d3b2d4692587944d36b
//! The original's `fused_matmul_op_test.cc` on the CPU: FusedMatMul of float and double over the cases of its
//! `GenerateSimpleTestCases`, each input transposed, batch-transposed and scaled as its `RunFusedMatMulTest` asks, the
//! second input a weight of the graph where it says so; then its checks of wrong inputs and of the empty cases.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, dims};

/// The original's `MatMulTestData`.
struct MatMulTestData {
    input0_dims: Vec<i64>,
    input1_dims: Vec<i64>,
    expected_dims: Vec<i64>,
    expected_vals: Vec<f64>,
}

fn case(input0: &[i64], input1: &[i64], expected: &[i64], vals: &[f64]) -> MatMulTestData {
    MatMulTestData {
        input0_dims: input0.to_vec(),
        input1_dims: input1.to_vec(),
        expected_dims: expected.to_vec(),
        expected_vals: vals.to_vec(),
    }
}

/// The original's `GenerateSimpleTestCases`, its names as comments.
fn generate_simple_test_cases() -> Vec<MatMulTestData> {
    vec![
        // test padding and broadcast
        case(
            &[3, 1, 1, 2],
            &[2, 2, 2],
            &[3, 2, 1, 2],
            &[2.0, 3.0, 6.0, 7.0, 6.0, 11.0, 26.0, 31.0, 10.0, 19.0, 46.0, 55.0],
        ),
        // test padding and broadcast
        case(
            &[2, 3, 2],
            &[3, 2, 2, 1],
            &[3, 2, 3, 1],
            &[
                1.0, 3.0, 5.0, 33.0, 43.0, 53.0, 5.0, 23.0, 41.0, 85.0, 111.0, 137.0, 9.0, 43.0,
                77.0, 137.0, 179.0, 221.0,
            ],
        ),
        // test left 1D
        case(&[2], &[3, 2, 1], &[3, 1], &[1.0, 3.0, 5.0]),
        // test right 1D
        case(&[3, 1, 2], &[2], &[3, 1], &[1.0, 3.0, 5.0]),
        // test scalar output
        case(&[3], &[3], &[], &[5.0]),
        // test 2D
        case(
            &[3, 4],
            &[4, 3],
            &[3, 3],
            &[42.0, 48.0, 54.0, 114.0, 136.0, 158.0, 186.0, 224.0, 262.0],
        ),
        // test 2D special
        case(
            &[2, 2, 3],
            &[3, 4],
            &[2, 2, 4],
            &[
                20.0, 23.0, 26.0, 29.0, 56.0, 68.0, 80.0, 92.0, 92.0, 113.0, 134.0, 155.0, 128.0,
                158.0, 188.0, 218.0,
            ],
        ),
        // test 2D special 2
        case(
            &[2, 2, 3],
            &[1, 3, 4],
            &[2, 2, 4],
            &[
                20.0, 23.0, 26.0, 29.0, 56.0, 68.0, 80.0, 92.0, 92.0, 113.0, 134.0, 155.0, 128.0,
                158.0, 188.0, 218.0,
            ],
        ),
        // test 2D special 3
        case(&[1, 2, 3], &[1, 3, 4], &[1, 2, 4], &[20.0, 23.0, 26.0, 29.0, 56.0, 68.0, 80.0, 92.0]),
        // test 2D with empty input
        case(&[0, 3], &[3, 4], &[0, 4], &[]),
        // test 4D
        case(
            &[2, 2, 2, 2],
            &[2, 2, 2, 2],
            &[2, 2, 2, 2],
            &[
                2.0, 3.0, 6.0, 11.0, 46.0, 55.0, 66.0, 79.0, 154.0, 171.0, 190.0, 211.0, 326.0,
                351.0, 378.0, 407.0,
            ],
        ),
        // test 4D and broadcast
        case(
            &[1, 2, 3, 2],
            &[3, 2, 2, 1],
            &[3, 2, 3, 1],
            &[
                1.0, 3.0, 5.0, 33.0, 43.0, 53.0, 5.0, 23.0, 41.0, 85.0, 111.0, 137.0, 9.0, 43.0,
                77.0, 137.0, 179.0, 221.0,
            ],
        ),
    ]
}

/// The original's `Transpose`: `[batch, n, m]` to `[batch, m, n]`.
fn transpose<T: Copy>(src: &[T], dst: &mut [T], batch: usize, n: usize, m: usize) {
    for b in 0..batch {
        for i in 0..n * m {
            dst[b * n * m + i] = src[b * n * m + m * (i % n) + i / n];
        }
    }
}

/// The original's `TransposeBatch`: `[batch, n, m]` to `[n, batch, m]`.
fn transpose_batch<T: Copy>(src: &[T], dst: &mut [T], batch: usize, n: usize, m: usize) {
    for i in 0..batch * n {
        let src_pos = ((i % batch) * n + i / batch) * m;
        let dst_pos = i * m;
        dst[dst_pos..dst_pos + m].copy_from_slice(&src[src_pos..src_pos + m]);
    }
}

/// The original's `TransposeInput`: the values and dimensions of the input the kernel undoes with its attributes.
fn transpose_input<T: Copy>(
    src: &[T],
    dst: &mut [T],
    input_dims: &[i64],
    new_dims: &mut Vec<i64>,
    is_trans: bool,
    is_trans_batch: bool,
) {
    if input_dims.len() < 2 || (!is_trans && !is_trans_batch) {
        return;
    }
    assert!(!is_trans_batch || input_dims.len() >= 3);
    let size = input_dims.len();
    new_dims.resize(size, 0);
    let mut batch = 1;
    for i in 0..size - 2 {
        batch *= input_dims[i] as usize;
        new_dims[i + usize::from(is_trans_batch)] = input_dims[i];
    }
    let n = input_dims[size - 2] as usize;
    let m = input_dims[size - 1] as usize;
    if is_trans && !is_trans_batch {
        new_dims[size - 1] = input_dims[size - 2];
        new_dims[size - 2] = input_dims[size - 1];
        transpose(src, dst, batch, n, m);
    } else if !is_trans && is_trans_batch {
        new_dims[0] = input_dims[size - 2];
        transpose_batch(src, dst, batch, n, m);
    } else {
        new_dims[size - 1] = input_dims[size - 2];
        new_dims[0] = input_dims[size - 1];
        let mut intermediate = src.to_vec();
        transpose(src, &mut intermediate, batch, n, m);
        transpose_batch(&intermediate, dst, batch, m, n);
    }
}

/// The original's `ProcessInputs`: the first values of `common_input_vals` in the input's shape, then transposed.
fn process_inputs<T: Copy>(
    input_dims: &[i64],
    common_input_vals: &[T],
    is_trans: bool,
    is_trans_batch: bool,
) -> (Vec<i64>, Vec<T>) {
    assert!(!input_dims.is_empty());
    let size0 = input_dims.iter().product::<i64>() as usize;
    let input_vals_raw = common_input_vals[..size0].to_vec();
    let mut input_vals = input_vals_raw.clone();
    let mut modified_input_dims = input_dims.to_vec();
    transpose_input(
        &input_vals_raw,
        &mut input_vals,
        input_dims,
        &mut modified_input_dims,
        is_trans,
        is_trans_batch,
    );
    (modified_input_dims, input_vals)
}

/// The element types of the tests, with the conversion of the original's integral values.
trait Value: Element + Copy {
    fn of(v: f64) -> Self;
}

impl Value for f32 {
    fn of(v: f64) -> f32 {
        v as f32
    }
}

impl Value for f64 {
    fn of(v: f64) -> f64 {
        v
    }
}

/// The original's `RunFusedMatMulTest` with its arguments after the operator's name and opset.
fn run_fused_mat_mul_test<T: Value>(
    transa: bool,
    transb: bool,
    is_trans_batch_a: bool,
    is_trans_batch_b: bool,
    alpha: f32,
    is_b_constant: bool,
) {
    let trans = (transa, transb, is_trans_batch_a, is_trans_batch_b);
    run_mat_mul_test::<T>("FusedMatMul", trans, alpha, is_b_constant);
}

/// The body of the original's `RunFusedMatMulTest` for operator `op`, its transpositions in the order
/// `(transA, transB, transBatchA, transBatchB)`.
fn run_mat_mul_test<T: Value>(
    op: &'static str,
    (transa, transb, is_trans_batch_a, is_trans_batch_b): (bool, bool, bool, bool),
    alpha: f32,
    is_b_constant: bool,
) {
    let common_input_vals: Vec<T> = (0..16).map(|v| T::of(f64::from(v))).collect();
    for t in generate_simple_test_cases() {
        // A transposed batch needs rank 3 or more and the same rank on both sides.
        if (is_trans_batch_a || is_trans_batch_b)
            && (t.input0_dims.len() < 3 || t.input0_dims.len() != t.input1_dims.len())
        {
            continue;
        }
        let mut test = OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB);
        let (input0_dims, input0_vals) =
            process_inputs(&t.input0_dims, &common_input_vals, transa, is_trans_batch_a);
        let (input1_dims, input1_vals) =
            process_inputs(&t.input1_dims, &common_input_vals, transb, is_trans_batch_b);
        test.add_input::<T>(&dims(&input0_dims), &input0_vals);
        test.add_input_initializer::<T>(&dims(&input1_dims), &input1_vals, is_b_constant);
        test.add_attribute_int("transA", i64::from(transa));
        test.add_attribute_int("transB", i64::from(transb));
        test.add_attribute_int("transBatchA", i64::from(is_trans_batch_a));
        test.add_attribute_int("transBatchB", i64::from(is_trans_batch_b));
        test.add_attribute_float("alpha", alpha);
        let expected: Vec<T> = t
            .expected_vals
            .iter()
            .map(|&v| if alpha != 1.0 { T::of(f64::from(alpha) * v) } else { T::of(v) })
            .collect();
        test.add_output::<T>(&dims(&t.expected_dims), &expected);
        test.run();
    }
}

/// The calls of the original with their defaults: no transposition, alpha 1, B not a weight.
fn run<T: Value>(transa: bool, transb: bool) {
    run_fused_mat_mul_test::<T>(transa, transb, false, false, 1.0, false);
}

// FusedMatMulOpTest.FloatTypeNoTranspose
#[test]
fn float_type_no_transpose() {
    run::<f32>(false, false);
}

// FusedMatMulOpTest.DoubleTypeNoTranspose
#[test]
fn double_type_no_transpose() {
    run::<f64>(false, false);
}

// FusedMatMulOpTest.DoubleTypeTransposeA
#[test]
fn double_type_transpose_a() {
    run::<f64>(true, false);
}

// FusedMatMulOpTest.DoubleTypeTransposeB
#[test]
fn double_type_transpose_b() {
    run::<f64>(false, true);
}

// FusedMatMulOpTest.DoubleTypeTransposeAB
#[test]
fn double_type_transpose_ab() {
    run::<f64>(true, true);
}

// FusedMatMulOpTest.DoubleTypeScale
#[test]
fn double_type_scale() {
    run_fused_mat_mul_test::<f64>(false, false, false, false, 0.5, false);
    run_fused_mat_mul_test::<f64>(true, false, false, false, 2.0, false);
    run_fused_mat_mul_test::<f64>(true, true, false, false, 4.0, false);
}

// FusedMatMulOpTest.DoubleTypeTransposeBatch
#[test]
fn double_type_transpose_batch() {
    run_fused_mat_mul_test::<f64>(false, false, true, false, 1.0, false);
    run_fused_mat_mul_test::<f64>(false, false, false, true, 1.0, false);
    run_fused_mat_mul_test::<f64>(false, false, true, true, 0.5, false);
    run_fused_mat_mul_test::<f64>(true, false, true, false, 1.0, false);
    run_fused_mat_mul_test::<f64>(true, false, false, true, 1.0, false);
    run_fused_mat_mul_test::<f64>(true, false, true, true, 1.0, false);
    run_fused_mat_mul_test::<f64>(false, true, true, false, 1.0, false);
    run_fused_mat_mul_test::<f64>(false, true, false, true, 1.0, false);
    run_fused_mat_mul_test::<f64>(false, true, true, true, 1.0, false);
    run_fused_mat_mul_test::<f64>(true, true, true, false, 2.0, false);
    run_fused_mat_mul_test::<f64>(true, true, false, true, 1.0, false);
    run_fused_mat_mul_test::<f64>(true, true, true, true, 1.0, false);
}

// FusedMatMulOpTest.FloatTypeTransposeA
#[test]
fn float_type_transpose_a() {
    run::<f32>(true, false);
}

// FusedMatMulOpTest.FloatTypeTransposeB
#[test]
fn float_type_transpose_b() {
    run::<f32>(false, true);
    // B a weight: the packing of the weight.
    run_fused_mat_mul_test::<f32>(false, true, false, false, 1.0, true);
}

// FusedMatMulOpTest.FloatTypeTransposeAB
#[test]
fn float_type_transpose_ab() {
    run::<f32>(true, true);
    // B a weight: the packing of the weight.
    run_fused_mat_mul_test::<f32>(true, true, false, false, 1.0, true);
}

// FusedMatMulOpTest.FloatTypeScale
#[test]
fn float_type_scale() {
    run_fused_mat_mul_test::<f32>(false, false, false, false, 0.5, false);
    run_fused_mat_mul_test::<f32>(true, false, false, false, 2.0, false);
    run_fused_mat_mul_test::<f32>(true, true, false, false, 4.0, false);
    // The same with B a weight.
    run_fused_mat_mul_test::<f32>(false, false, false, false, 0.5, true);
    run_fused_mat_mul_test::<f32>(true, false, false, false, 2.0, true);
    run_fused_mat_mul_test::<f32>(true, true, false, false, 4.0, true);
}

// FusedMatMulOpTest.FloatTypeTransposeBatch
#[test]
fn float_type_transpose_batch() {
    run_fused_mat_mul_test::<f32>(false, false, true, false, 1.0, false);
    run_fused_mat_mul_test::<f32>(false, false, false, true, 1.0, false);
    run_fused_mat_mul_test::<f32>(false, false, true, true, 0.5, false);
    run_fused_mat_mul_test::<f32>(true, false, true, false, 1.0, false);
    run_fused_mat_mul_test::<f32>(true, false, false, true, 1.0, false);
    run_fused_mat_mul_test::<f32>(true, false, true, true, 1.0, false);
    run_fused_mat_mul_test::<f32>(false, true, true, false, 1.0, false);
    run_fused_mat_mul_test::<f32>(false, true, false, true, 1.0, true);
    run_fused_mat_mul_test::<f32>(false, true, true, true, 1.0, false);
    run_fused_mat_mul_test::<f32>(true, true, true, false, 2.0, true);
    run_fused_mat_mul_test::<f32>(true, true, false, true, 1.0, false);
    run_fused_mat_mul_test::<f32>(true, true, true, true, 1.0, false);
}

/// TransposeMatMul has no test of its own in the original, which runs it with the kernel of FusedMatMul: the cases of
/// `GenerateSimpleTestCases`, whose expected values are the plain product, through TransposeMatMul of float with each
/// transposition, a scale and B a weight.
#[test]
fn transpose_mat_mul_float_against_the_plain_product() {
    let op = "TransposeMatMul";
    for (transa, transb) in [(false, false), (true, false), (false, true), (true, true)] {
        for is_b_constant in [false, true] {
            run_mat_mul_test::<f32>(op, (transa, transb, false, false), 1.0, is_b_constant);
        }
    }
    run_mat_mul_test::<f32>(op, (true, true, false, false), 4.0, false);
    run_mat_mul_test::<f32>(op, (false, false, true, false), 1.0, false);
    run_mat_mul_test::<f32>(op, (true, false, false, true), 0.5, true);
}

/// A FusedMatMul of double with the original's attributes of its checks; `trans_batch_a` set when given.
fn check_test(trans_batch_a: Option<i64>, alpha: f32) -> OpTester {
    let mut test = OpTester::with_domain("FusedMatMul", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("transA", 0);
    test.add_attribute_int("transB", 0);
    if let Some(value) = trans_batch_a {
        test.add_attribute_int("transBatchA", value);
    }
    test.add_attribute_float("alpha", alpha);
    test
}

// FusedMatMulOpTest.DoubleTypeDimensionMismatch
#[test]
fn double_type_dimension_mismatch() {
    let mut test = check_test(None, 1.0);
    // A is [2, 3] and B [4, 2]: K does not match (3 against 4).
    test.add_input::<f64>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<f64>(&[4, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    test.add_output::<f64>(&[2, 2], &[0.0, 0.0, 0.0, 0.0]);
    test.run_expect_failure("Incompatible dimensions for matrix multiplication");
}

// FusedMatMulOpTest.DoubleTypeTransposeBatchRankMismatch
#[test]
fn double_type_transpose_batch_rank_mismatch() {
    let mut test = check_test(Some(1), 1.0);
    // transBatchA needs rank 3 or more and the same rank on both inputs: A has rank 3 and B rank 2.
    test.add_input::<f64>(&[2, 3, 4], &[1.0; 24]);
    test.add_input::<f64>(&[4, 5], &[1.0; 20]);
    test.add_output::<f64>(&[2, 3, 5], &[0.0; 30]);
    test.run_expect_failure("ShapeInferenceError");
}

// FusedMatMulOpTest.DoubleTypeTransposeBatchRankTooLow
#[test]
fn double_type_transpose_batch_rank_too_low() {
    let mut test = check_test(Some(1), 1.0);
    // transBatchA needs rank 3 or more, but the inputs have rank 2.
    test.add_input::<f64>(&[3, 4], &[1.0; 12]);
    test.add_input::<f64>(&[4, 5], &[1.0; 20]);
    test.add_output::<f64>(&[3, 5], &[0.0; 15]);
    test.run_expect_failure("Two inputs should have same rank and rank >= 3");
}

// FusedMatMulOpTest.DoubleTypeBroadcastIncompatible
#[test]
fn double_type_broadcast_incompatible() {
    let mut test = check_test(None, 1.0);
    // The batch dimensions [2] and [3] do not broadcast.
    test.add_input::<f64>(&[2, 3, 4], &[1.0; 24]);
    test.add_input::<f64>(&[3, 4, 2], &[1.0; 24]);
    test.add_output::<f64>(&[3, 3, 2], &[0.0; 18]);
    test.run_expect_failure("Incompatible dimensions");
}

// FusedMatMulOpTest.DoubleTypeAlphaZero
#[test]
fn double_type_alpha_zero() {
    // alpha 0 gives an output of zeros.
    let mut test = check_test(None, 0.0);
    test.add_input::<f64>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<f64>(&[3, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_output::<f64>(&[2, 2], &[0.0, 0.0, 0.0, 0.0]);
    test.run();
}

// FusedMatMulOpTest.DoubleTypeEmptyInput
#[test]
fn double_type_empty_input() {
    // An empty input: M is 0.
    let mut test = check_test(None, 1.0);
    test.add_input::<f64>(&[0, 3], &[]);
    test.add_input::<f64>(&[3, 4], &[1.0; 12]);
    test.add_output::<f64>(&[0, 4], &[]);
    test.run();
}

// FusedMatMulOpTest.DoubleTypeEmptyKDim
#[test]
fn double_type_empty_k_dim() {
    // K is 0: the output is zeros.
    let mut test = check_test(None, 1.0);
    test.add_input::<f64>(&[2, 0], &[]);
    test.add_input::<f64>(&[0, 3], &[]);
    test.add_output::<f64>(&[2, 3], &[0.0; 6]);
    test.run();
}
