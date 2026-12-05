// Origin: 5cea01b2e98684e2d19f30d158b00e157b991895b8f0b0882a69623b22a58d0e
//! The tests of the original for Range of the standard domain (026 T243, FR-117, FR-128), translated from its tests
//! on the CPU (`test/providers/cpu/generator/range_test.cc`): `RunTest` at opset 11, and the checks of the element
//! count it runs on another provider (CUDA) at opset 11, here on the CPU. The part of `RunTest` at the Microsoft
//! domain and the tests of that domain's schema go with its kernel (contrib/misc). After them, one test runs every
//! kernel of `import/runtime-ops.tsv` of the operator for each element type.

use crate::math::binary::num::Num;
use crate::tests::support::OpTester;

/// The original's `RunTest`: Range at opset 11 of scalars `start`, `limit` and `delta` against `output`.
fn run_test<T: Num>(start: T, limit: T, delta: T, output: &[T]) {
    range_at(11, start, limit, delta, output);
}

fn range_at<T: Num>(opset: i64, start: T, limit: T, delta: T, output: &[T]) {
    let mut test = OpTester::with_opset("Range", opset);
    test.add_input::<T>(&[], &[start]).add_input::<T>(&[], &[limit]).add_input::<T>(&[], &[delta]);
    test.add_output::<T>(&[output.len()], output);
    test.run();
}

#[test]
fn delta_default() {
    run_test::<i32>(0, 5, 1, &[0, 1, 2, 3, 4]);
    run_test::<i64>(0, 5, 1, &[0, 1, 2, 3, 4]);
    run_test::<f32>(0.0, 5.0, 1.0, &[0.0, 1.0, 2.0, 3.0, 4.0]);
    run_test::<f64>(0.0, 5.0, 1.0, &[0.0, 1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn delta_non_default() {
    run_test::<i32>(0, 10, 2, &[0, 2, 4, 6, 8]);
    run_test::<i64>(0, 9, 2, &[0, 2, 4, 6, 8]);
    run_test::<i64>(1, 2, 2, &[1]);
}

#[test]
fn negative_delta() {
    run_test::<i32>(2, -9, -2, &[2, 0, -2, -4, -6, -8]);
    run_test::<i32>(2, 9, -2, &[]);
    run_test::<f32>(2.0, -8.1, -2.0, &[2.0, 0.0, -2.0, -4.0, -6.0, -8.0]);
}

#[test]
fn float_same_start_and_limit_and_almost_same_with_high_delta() {
    run_test::<f32>(2.0, 2.0, 1.0, &[]);
    run_test::<f32>(2.0, 2.01, 1_000_000.0, &[2.0]);
}

/// Range at opset 11 of doubles that fails with `message`.
fn fails(start: f64, limit: f64, delta: f64, message: &str) {
    let mut test = OpTester::with_opset("Range", 11);
    test.add_input::<f64>(&[], &[start]).add_input::<f64>(&[], &[limit]).add_input(&[], &[delta]);
    test.add_output::<f64>(&[0], &[]).run_expect_failure(message);
}

#[test]
fn kernel_count_exceeds_int64_range_and_non_finite_count_fail() {
    fails(0.0, 1e19, 1.0, "Range: the computed number of elements exceeds the supported range.");
    fails(-1e308, 1e308, 1.0, "Range: the computed number of elements is not a finite value.");
}

// Not in the original's kernel tests: the checks of the kernel, through it.
#[test]
fn range_refuses_a_zero_delta_and_inputs_that_are_not_scalars() {
    fails(0.0, 10.0, 0.0, "delta in Range operator can not be zero!");
    let mut test = OpTester::with_opset("Range", 11);
    test.add_input::<f32>(&[2], &[0.0; 2]).add_input::<f32>(&[], &[2.0]).add_input(&[], &[1.0f32]);
    test.add_output::<f32>(&[2], &[0.0, 1.0]);
    test.run_expect_failure(
        "start in Range operator should be scalar like tensor, yet got shape:{2}",
    );
    // A vector of one element is a scalar to the original's TensorShape::IsScalar.
    let mut test = OpTester::with_opset("Range", 11);
    test.add_input::<f32>(&[1], &[0.0]).add_input::<f32>(&[1], &[2.0]).add_input(&[1], &[1.0f32]);
    test.add_output::<f32>(&[2], &[0.0, 1.0]).run();
}

// Every kernel of the operator in import/runtime-ops.tsv (11 to 26; the one of opset 27 is out) at its first and
// last opset, for each element type the original enables (float, double, int16, int32 and int64).

fn sweep<T: Num>(opset: i64) {
    let [a, b, c] = [T::from_f64(1.0), T::from_f64(3.0), T::from_f64(5.0)];
    range_at(opset, a, T::from_f64(6.0), T::from_f64(2.0), &[a, b, c]);
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for opset in [11, 26] {
        sweep::<f32>(opset);
        sweep::<f64>(opset);
        sweep::<i16>(opset);
        sweep::<i32>(opset);
        sweep::<i64>(opset);
    }
}
