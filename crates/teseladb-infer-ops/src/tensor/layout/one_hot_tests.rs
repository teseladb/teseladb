// Origin: 0bcbd8830c10046c171319b1af5fb89c27bb00dc06080b02f7f5c883d1795229
//! The tests of the original for OneHot (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/tensor/onehot_op_test.cc`) at the opsets they name. The expected outputs are the original's,
//! written once per layout as 0 and 1 and mapped to the test's off and on values. The test of strings and those of
//! 16-bit floats (which the original runs on other providers only) stay out with their types. After them, one test
//! runs every kernel of `import/runtime-ops.tsv` of the operator at the first and last opset of its range.

use teseladb_infer::tensor::Element;

use crate::math::binary::num::Num;
use crate::tests::miri_sample::sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

const INDICES: [i64; 6] = [1, 9, 8, 2, 4, 6];
const NEGATIVE_INDEX: [i64; 6] = [1, -1, 8, 2, 4, 6];
const OUT_OF_RANGE: [i64; 6] = [1, -1, 8, 13, 4, -12];

/// The output of the default axis (and of axis 2), of dimensions 2, 3, 10.
#[rustfmt::skip]
const AXIS_2: [i64; 60] = [
    0, 1, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 0,
    0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 1, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 1, 0, 0, 0,
];

/// The output of axis 0 (and of axis -3), of dimensions 10, 2, 3.
#[rustfmt::skip]
const AXIS_0: [i64; 60] = [
    0, 0, 0, 0, 0, 0,
    1, 0, 0, 0, 0, 0,
    0, 0, 0, 1, 0, 0,
    0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 1, 0,
    0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 1,
    0, 0, 0, 0, 0, 0,
    0, 0, 1, 0, 0, 0,
    0, 1, 0, 0, 0, 0,
];

/// The output of axis 1, of dimensions 2, 10, 3.
#[rustfmt::skip]
const AXIS_1: [i64; 60] = [
    0, 0, 0,
    1, 0, 0,
    0, 0, 0,
    0, 0, 0,
    0, 0, 0,
    0, 0, 0,
    0, 0, 0,
    0, 0, 0,
    0, 0, 1,
    0, 1, 0,
    0, 0, 0,
    0, 0, 0,
    1, 0, 0,
    0, 0, 0,
    0, 1, 0,
    0, 0, 0,
    0, 0, 1,
    0, 0, 0,
    0, 0, 0,
    0, 0, 0,
];

/// The output of the indices out of range, of dimensions 2, 3, 10.
#[rustfmt::skip]
const AXIS_2_OUT_OF_RANGE: [i64; 60] = [
    0, 1, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 1, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
];

/// `pattern` with each 0 the off value and each 1 the on value of `values`.
fn expected<V: Num>(pattern: &[i64], values: [V; 2]) -> Vec<V> {
    pattern.iter().map(|&p| values[p as usize]).collect()
}

/// OneHot at `opset` of `indices` (dimensions 2, 3) with `depth` and `values`, `axis` when given, whose output of
/// `dims` is `pattern` of the values.
fn run<I: Element, V: Num, D: Element>(
    opset: i64,
    axis: Option<i64>,
    indices: &[I],
    depth: D,
    values: [V; 2],
    dims: &[usize],
    pattern: &[i64],
) {
    let mut test = OpTester::with_opset("OneHot", opset);
    if let Some(axis) = axis {
        test.add_attribute_int("axis", axis);
    }
    test.add_input::<I>(&[2, 3], indices).add_input::<D>(&[1], &[depth]);
    test.add_input::<V>(&[2], &values);
    test.add_output::<V>(dims, &expected(pattern, values)).run();
}

fn floats(values: &[i64]) -> Vec<f32> {
    values.iter().map(|&v| v as f32).collect()
}

fn int32s(values: &[i64]) -> Vec<i32> {
    values.iter().map(|&v| v as i32).collect()
}

const DEFAULT: [usize; 3] = [2, 3, 10];

/// The default-axis tests of the original for each type combination, with `off` and `on` values.
fn default_axis_types(off: i64, on: i64) {
    let (f, i) = (floats(&INDICES), int32s(&INDICES));
    let (off32, on32) = (off as i32, on as i32);
    let (offf, onf) = (off as f32, on as f32);
    run::<i64, i64, i64>(11, None, &INDICES, 10, [off, on], &DEFAULT, &AXIS_2);
    run::<f32, f32, f32>(11, None, &f, 10.0, [offf, onf], &DEFAULT, &AXIS_2);
    run::<i64, i32, f32>(11, None, &INDICES, 10.0, [off32, on32], &DEFAULT, &AXIS_2);
    run::<i64, f32, i64>(11, None, &INDICES, 10, [offf, onf], &DEFAULT, &AXIS_2);
    run::<i32, f32, f32>(11, None, &i, 10.0, [offf, onf], &DEFAULT, &AXIS_2);
    run::<i32, f32, i32>(11, None, &i, 10, [offf, onf], &DEFAULT, &AXIS_2);
    run::<f32, i64, i64>(11, None, &f, 10, [off, on], &DEFAULT, &AXIS_2);
}

/// The axis tests of the original with `off` and `on` values.
fn axes(off: i64, on: i64) {
    run::<i64, i64, i64>(11, Some(0), &INDICES, 10, [off, on], &[10, 2, 3], &AXIS_0);
    run::<i64, i64, i64>(11, Some(1), &INDICES, 10, [off, on], &[2, 10, 3], &AXIS_1);
    run::<i64, i64, i64>(11, Some(2), &INDICES, 10, [off, on], &DEFAULT, &AXIS_2);
    run::<i64, i64, i64>(11, Some(-3), &INDICES, 10, [off, on], &[10, 2, 3], &AXIS_0);
    run::<i64, i64, i64>(11, Some(-3), &NEGATIVE_INDEX, 10, [off, on], &[10, 2, 3], &AXIS_0);
    run::<i64, i64, i64>(11, None, &OUT_OF_RANGE, 10, [off, on], &DEFAULT, &AXIS_2_OUT_OF_RANGE);
}

#[test]
fn one_hot_default_axis_of_each_type() {
    default_axis_types(0, 1);
}

#[test]
fn one_hot_default_axis_of_each_type_with_a_non_zero_off_value() {
    default_axis_types(2, 3);
}

#[test]
fn one_hot_axes_negative_indices_and_indices_out_of_range() {
    axes(0, 1);
}

#[test]
fn one_hot_axes_negative_indices_and_indices_out_of_range_with_a_non_zero_off_value() {
    axes(2, 3);
}

#[test]
fn one_hot_dim_with_zero() {
    let mut test = OpTester::with_opset("OneHot", 11);
    test.add_attribute_int("axis", 0);
    test.add_input::<i64>(&[2, 0], &[]).add_input::<i64>(&[1], &[10]);
    test.add_input::<i64>(&[2], &[0, 1]).add_output::<i64>(&[10, 2, 0], &[]).run();
}

/// OneHot at opset 11 of `indices` of `dims` with `depth` and values 0 and 1, which fails with `message`.
fn fails(dims: &[usize], indices: &[i64], depth: i64, out: &[usize], message: &str) {
    let mut test = OpTester::with_opset("OneHot", 11);
    test.add_input::<i64>(dims, indices).add_input::<i64>(&[1], &[depth]);
    test.add_input::<i64>(&[2], &[0, 1]);
    test.add_output::<i64>(out, &vec![0; out.iter().product()]).run_expect_failure(message);
}

#[test]
fn one_hot_depth_too_large_output_size_overflow() {
    let overflow = "output tensor size would overflow";
    fails(&[2, 3], &[1, 2, 3, 4, 5, 6], i64::MAX, &[2, 3, 1], overflow);
    fails(&[1000], &[0; 1000], i64::MAX / 500, &[1000, 1], overflow);
}

#[test]
fn one_hot_negative_depth() {
    fails(&[2, 3], &[1, 2, 3, 4, 5, 6], -5, &[2, 3, 1], "Depth is negative");
}

#[test]
fn one_hot_depth_one() {
    let mut test = OpTester::with_opset("OneHot", 11);
    test.add_input::<i64>(&[3], &[0, 0, 0]).add_input::<i64>(&[1], &[1]);
    test.add_input::<i64>(&[2], &[0, 1]).add_output::<i64>(&[3, 1], &[1, 1, 1]).run();
}

#[test]
fn one_hot_scalar_indices_rejected() {
    let mut test = OpTester::with_opset("OneHot", 11);
    test.add_input::<i64>(&[], &[2]).add_input::<i64>(&[1], &[5]);
    test.add_input::<i64>(&[2], &[0, 1]).add_output::<i64>(&[5], &[0, 0, 1, 0, 0]);
    test.run_expect_failure("ndices tensor must have rank >= 1");
}

#[test]
fn one_hot_default_axis_opset9() {
    run::<i64, i64, i64>(9, None, &INDICES, 10, [0, 1], &DEFAULT, &AXIS_2);
}

// Every kernel of the operator in import/runtime-ops.tsv (9 to 10, and from 11) at its first and last opset, for each
// combination of types of its registration (strings stay out).

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let (f, i) = (floats(&INDICES), int32s(&INDICES));
    // Under Miri, the kernels of every fourth opset (the first) run.
    for opset in sample([9, 10, 11, LATEST_OPSET], 4) {
        run::<i64, i64, i64>(opset, None, &INDICES, 10, [0, 1], &DEFAULT, &AXIS_2);
        run::<f32, i64, i64>(opset, None, &f, 10, [0, 1], &DEFAULT, &AXIS_2);
        run::<i64, f32, i64>(opset, None, &INDICES, 10, [0.0, 1.0], &DEFAULT, &AXIS_2);
        run::<i32, f32, i32>(opset, None, &i, 10, [0.0, 1.0], &DEFAULT, &AXIS_2);
        run::<i32, f32, f32>(opset, None, &i, 10.0, [0.0, 1.0], &DEFAULT, &AXIS_2);
        run::<f32, f32, f32>(opset, None, &f, 10.0, [0.0, 1.0], &DEFAULT, &AXIS_2);
        run::<i64, i32, f32>(opset, None, &INDICES, 10.0, [0, 1], &DEFAULT, &AXIS_2);
        run::<i64, f32, f32>(opset, None, &INDICES, 10.0, [0.0, 1.0], &DEFAULT, &AXIS_2);
        run::<i64, f32, i32>(opset, None, &INDICES, 10, [0.0, 1.0], &DEFAULT, &AXIS_2);
    }
}
