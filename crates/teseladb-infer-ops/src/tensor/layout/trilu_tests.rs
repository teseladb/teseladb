// Origin: e9ac520057ed822d8772a1c94d8270b1e33f384edcbed1d8ae66a687b5c73a7d
//! The tests of the original for Trilu (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/trilu_op_test.cc`), all of them; those it runs on another provider (WebGPU) run here on
//! the CPU, with their scalar `k`. After them, one test runs every kernel of `import/runtime-ops.tsv` of the operator
//! for each element type.

use teseladb_infer::tensor::Element;

use crate::math::binary::num::Num;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// Trilu at opset 14 of `x` of `dims`, with `upper` and `k` (its shape and value) when given, against `y`.
fn trilu<T: Element>(
    upper: Option<i64>,
    dims: &[usize],
    x: &[T],
    k: Option<(&[usize], i64)>,
    y: &[T],
) {
    let mut test = OpTester::with_opset("Trilu", 14);
    if let Some(upper) = upper {
        test.add_attribute_int("upper", upper);
    }
    test.add_input::<T>(dims, x);
    if let Some((k_dims, k)) = k {
        test.add_input::<i64>(k_dims, &[k]);
    }
    test.add_output::<T>(dims, y);
    test.run();
}

const K1: &[usize] = &[1];
const SCALAR: &[usize] = &[];

/// The original's `TestExtremeDiagonal`: a 2 x 2 float matrix with `k` at an end of int64 (fix between 1.29.0 and
/// 1.31.1, 026 T338).
fn extreme_diagonal(upper: bool, k: i64, expected: &[f32]) {
    trilu(Some(i64::from(upper)), &[2, 2], &[4.0f32, 7.0, 2.0, 6.0], Some((SCALAR, k)), expected);
}

// TriluOpTest.ExtremeNegativeDiagonal
#[test]
fn extreme_negative_diagonal() {
    extreme_diagonal(true, i64::MIN, &[4.0, 7.0, 2.0, 6.0]);
    extreme_diagonal(false, i64::MIN, &[0.0, 0.0, 0.0, 0.0]);
}

// TriluOpTest.ExtremePositiveDiagonal
#[test]
fn extreme_positive_diagonal() {
    extreme_diagonal(true, i64::MAX, &[0.0, 0.0, 0.0, 0.0]);
    extreme_diagonal(false, i64::MAX, &[4.0, 7.0, 2.0, 6.0]);
}

#[test]
fn two_by_two_float_upper_and_lower() {
    trilu(Some(1), &[2, 2], &[4.0f32, 7.0, 2.0, 6.0], None, &[4.0, 7.0, 0.0, 6.0]);
    trilu(Some(0), &[2, 2], &[4.0f32, 7.0, 2.0, 6.0], None, &[4.0, 0.0, 2.0, 6.0]);
}

#[test]
fn two_by_two_double_upper_and_lower() {
    trilu(None, &[2, 2], &[4.0f64, 7.0, 2.0, 6.0], Some((K1, 1)), &[0.0, 7.0, 0.0, 0.0]);
    trilu(Some(0), &[2, 2], &[4.0f64, 7.0, 2.0, 6.0], Some((K1, 1)), &[4.0, 7.0, 2.0, 6.0]);
}

#[test]
fn two_by_two_long_upper_and_lower() {
    trilu(Some(1), &[2, 2], &[4i64, 7, 2, 6], None, &[4, 7, 0, 6]);
    trilu(Some(0), &[2, 2], &[4i64, 7, 2, 6], None, &[4, 0, 2, 6]);
}

#[test]
fn two_by_two_int32_upper_and_lower() {
    trilu(None, &[2, 2], &[4i32, 7, 2, 6], Some((K1, 1)), &[0, 7, 0, 0]);
    trilu(Some(0), &[2, 2], &[4i32, 7, 2, 6], None, &[4, 0, 2, 6]);
}

#[test]
fn two_by_two_bool_upper() {
    trilu(Some(1), &[2, 2], &[true; 4], None, &[true, true, false, true]);
}

#[test]
fn three_by_three_bool_lower() {
    // A couple of false values check that they are copied.
    let x = [true, true, true, true, false, true, true, true, false];
    let y = [true, false, false, true, false, false, true, true, false];
    trilu(Some(0), &[3, 3], &x, None, &y);
}

/// The input of the original's tests of three dimensions.
const X3: [f32; 24] = [
    4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, //
    1.0, 6.0, 2.0, 1.0, 4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
];

#[test]
fn three_dim_float_upper() {
    let y = [
        0.0, 1.0, 5.0, 8.0, 0.0, 0.0, 2.0, 4.0, 0.0, 0.0, 0.0, 3.0, //
        0.0, 6.0, 2.0, 1.0, 0.0, 0.0, 5.0, 8.0, 0.0, 0.0, 0.0, 4.0,
    ];
    trilu(None, &[2, 3, 4], &X3, Some((K1, 1)), &y);
}

#[test]
fn three_dim_float_lower() {
    let y = [
        4.0, 1.0, 0.0, 0.0, 4.0, 3.0, 2.0, 0.0, 6.0, 1.0, 2.0, 3.0, //
        1.0, 6.0, 0.0, 0.0, 4.0, 1.0, 5.0, 0.0, 4.0, 3.0, 2.0, 4.0,
    ];
    trilu(Some(0), &[2, 3, 4], &X3, Some((K1, 1)), &y);
}

#[test]
fn neg_k_float_upper() {
    let y = [
        4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 0.0, 1.0, 2.0, 3.0, //
        1.0, 6.0, 2.0, 1.0, 4.0, 1.0, 5.0, 8.0, 0.0, 3.0, 2.0, 4.0,
    ];
    trilu(Some(1), &[2, 3, 4], &X3, Some((K1, -1)), &y);
}

#[test]
fn neg_k_float_lower() {
    let y = [
        0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 6.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 4.0, 3.0, 0.0, 0.0,
    ];
    trilu(Some(0), &[2, 3, 4], &X3, Some((K1, -1)), &y);
}

#[test]
fn small_k_float_upper_and_lower() {
    trilu(None, &[2, 3, 4], &X3, Some((K1, -5)), &X3);
    trilu(Some(0), &[2, 3, 4], &X3, Some((K1, -5)), &[0.0; 24]);
}

#[test]
fn zero_dim_upper_and_lower() {
    trilu::<f32>(None, &[2, 3, 0], &[], Some((K1, 0)), &[]);
    trilu::<f32>(Some(0), &[2, 3, 0], &[], Some((K1, 0)), &[]);
    trilu::<f32>(None, &[2, 0, 0], &[], Some((K1, -5)), &[]);
    trilu::<f32>(Some(0), &[2, 0, 0], &[], Some((K1, -5)), &[]);
}

// The original's tests on WebGPU, on the CPU here.

#[test]
fn webgpu_upper_and_lower_default_k() {
    trilu(None, &[2, 2], &[4.0f32, 7.0, 2.0, 6.0], None, &[4.0, 7.0, 0.0, 6.0]);
    trilu(Some(0), &[2, 2], &[4.0f32, 7.0, 2.0, 6.0], None, &[4.0, 0.0, 2.0, 6.0]);
}

#[test]
fn webgpu_upper_positive_k_and_lower_negative_k() {
    let x = &X3[..12];
    let upper = [0.0, 1.0, 5.0, 8.0, 0.0, 0.0, 2.0, 4.0, 0.0, 0.0, 0.0, 3.0];
    trilu(None, &[3, 4], x, Some((SCALAR, 1)), &upper);
    let lower = [0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 6.0, 1.0, 0.0, 0.0];
    trilu(Some(0), &[3, 4], x, Some((SCALAR, -1)), &lower);
}

#[test]
fn webgpu_batched_upper() {
    let y = [
        0.0, 1.0, 5.0, 8.0, 0.0, 0.0, 2.0, 4.0, 0.0, 0.0, 0.0, 3.0, //
        0.0, 6.0, 2.0, 1.0, 0.0, 0.0, 5.0, 8.0, 0.0, 0.0, 0.0, 4.0,
    ];
    trilu(None, &[2, 3, 4], &X3, Some((SCALAR, 1)), &y);
}

// Not in the original's kernel tests: the checks of the kernel, through it.
#[test]
fn trilu_refuses_a_rank_below_2_and_a_k_of_several_elements() {
    let mut test = OpTester::with_opset("Trilu", 14);
    test.add_input::<f32>(&[3], &[1.0; 3]).add_output::<f32>(&[3], &[1.0; 3]);
    test.run_expect_failure("Input tensor should have a rank of at least 2");
    let mut test = OpTester::with_opset("Trilu", 14);
    test.add_input::<f32>(&[2, 2], &[1.0; 4]).add_input::<i64>(&[2], &[0, 1]);
    test.add_output::<f32>(&[2, 2], &[1.0; 4]);
    test.run_expect_failure("k should be a 1-D or 0-D tensor.");
}

// Every kernel of the operator in import/runtime-ops.tsv at its first and last opset, for each element type of its
// registration (float, double, int32, int64 and bool).

fn sweep<T: Num>(opset: i64) {
    let [a, b] = [T::from_f64(1.0), T::from_f64(2.0)];
    let mut test = OpTester::with_opset("Trilu", opset);
    test.add_input::<T>(&[2, 2], &[a, b, b, a]).add_output::<T>(&[2, 2], &[a, b, T::default(), a]);
    test.run();
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for opset in [14, LATEST_OPSET] {
        sweep::<f32>(opset);
        sweep::<f64>(opset);
        sweep::<i32>(opset);
        sweep::<i64>(opset);
        let mut test = OpTester::with_opset("Trilu", opset);
        test.add_attribute_int("upper", 0);
        test.add_input::<bool>(&[2, 2], &[true; 4]).add_output(&[2, 2], &[true, false, true, true]);
        test.run();
    }
}
