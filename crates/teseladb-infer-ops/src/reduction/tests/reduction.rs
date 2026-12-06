// Origin: 130a2dcf66ada50ad1b9452a1f99cc3619cb01a5d9c43dc6acad30374c1b14f7
//! The original's tests of `test/providers/cpu/reduction/reduction_ops_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.

use crate::reduction::{FastReduceKind, optimize_shape_for_fast_reduce};
use crate::tests::miri_sample::{Sample, sample, size};
use crate::tests::support::{
    ClockRand, ORIGINAL_DEFAULT_OPSET, OpTester, RandomValueGenerator, dims,
};

/// Under Miri the sweeps of `test_apex_reduce_sum` run every this many of their cases of at most
/// [`APEX_MIRI_ELEMENTS`] elements.
const APEX_MIRI_STRIDE: usize = 8;
/// The largest case of those sweeps that runs under Miri.
const APEX_MIRI_ELEMENTS: usize = 256;
/// The rows of a case of the original's large reductions under Miri, where every case has thousands of rows.
const APEX_MIRI_ROWS: usize = 2;
/// A stride that keeps the first case of a table alone under Miri.
const FIRST_CASE: usize = usize::MAX;

fn test_empty_set(op: &'static str, opset: i64, axes_as_input: bool, empty_value: f32) {
    let mut test = OpTester::with_opset(op, opset);
    let input_shape: Vec<i64> = vec![2, 0, 4];
    let input_size: i64 = input_shape.iter().product::<i64>();
    let data: Vec<f32> = vec![0.0; input_size as usize];
    test.add_input::<f32>(&dims(&input_shape), &data);
    let axes: Vec<i64> = vec![1];
    if axes_as_input {
        test.add_input::<i64>(&[((axes.len()) as usize)], &axes);
    } else {
        test.add_attribute_ints("axes", &axes);
    }
    let output_shape: Vec<i64> = vec![2, 1, 4];
    let output_size: i64 = output_shape.iter().product::<i64>();
    let reduced: Vec<f32> = vec![empty_value; output_size as usize];
    test.add_output::<f32>(&dims(&output_shape), &reduced);
    test.run();
}

// ReductionOpTest.ReduceL1_default_axes_keepdims
#[test]
fn reduce_l1_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[78.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_do_not_keep_dims
#[test]
fn reduce_l1_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[3.0, 7.0, 11.0, 15.0, 19.0, 23.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_do_not_keep_dims_2
#[test]
fn reduce_l1_do_not_keep_dims_2() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[6.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_keepdims
#[test]
fn reduce_l1_keepdims() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2, 1], &[3.0, 7.0, 11.0, 15.0, 19.0, 23.0]);
    test.run();
}

// ReductionOpTest.ReduceL1
#[test]
fn reduce_l1() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[33.0, 45.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_double
#[test]
fn reduce_l1_double() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[1, 2, 1], &[33.0, 45.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_int32
#[test]
fn reduce_l1_int32() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[1, 2, 1], &[33, 45]);
    test.run();
}

// ReductionOpTest.ReduceL1_int64
#[test]
fn reduce_l1_int64() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[1, 2, 1], &[33, 45]);
    test.run();
}

// ReductionOpTest.ReduceL10DTensor
#[test]
fn reduce_l10_d_tensor() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_0DTensor_negative_input
#[test]
fn reduce_l1_0_d_tensor_negative_input() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[-3.0]);
    test.add_output::<f32>(&[], &[3.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_int32_singleton_axis_negative_input
#[test]
fn reduce_l1_int32_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[1, 1], &[-4]);
    test.add_output::<i32>(&[1], &[4]);
    test.run();
}

// ReductionOpTest.ReduceL1_int64_singleton_axis_negative_input
#[test]
fn reduce_l1_int64_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i64>(&[1, 1], &[-4]);
    test.add_output::<i64>(&[1], &[4]);
    test.run();
}

// ReductionOpTest.ReduceL1_float_singleton_axis_negative_input
#[test]
fn reduce_l1_float_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 1], &[-4.0]);
    test.add_output::<f32>(&[1], &[4.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_double_singleton_axis_negative_input
#[test]
fn reduce_l1_double_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(&[1, 1], &[-4.0]);
    test.add_output::<f64>(&[1], &[4.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_float_multi_element_all_negative
#[test]
fn reduce_l1_float_multi_element_all_negative() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3, 2], &[-1.0, -2.0, -3.0, -4.0, -5.0, -6.0]);
    test.add_output::<f32>(&[2], &[9.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_int32_keepdims_singleton_axis_negative_input
#[test]
fn reduce_l1_int32_keepdims_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[1, 2], &[-3, -7]);
    test.add_output::<i32>(&[1, 2], &[3, 7]);
    test.run();
}

// ReductionOpTest.ReduceL1_int32_INT_MIN
#[test]
fn reduce_l1_int32_int_min() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[1], &[i32::MIN]);
    test.add_output::<i32>(&[], &[i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceL1_int32_summation_overflow
#[test]
fn reduce_l1_int32_summation_overflow() {
    let mut test = OpTester::with_opset("ReduceL1", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[3], &[1000000000, 1000000000, 1000000000]);
    test.add_output::<i32>(&[], &[i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceL2_default_axes_keepdims
#[test]
fn reduce_l2_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[25.495098]);
    test.run();
}

// ReductionOpTest.ReduceL2_default_axes_do_not_keep_dims
#[test]
fn reduce_l2_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[], &[25.495098]);
    test.run();
}

// ReductionOpTest.ReduceL2_do_not_keepdims
#[test]
fn reduce_l2_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[2.236068, 5.0, 7.81025, 10.630146, 13.453624, 16.27882]);
    test.run();
}

// ReductionOpTest.ReduceL2_do_not_keepdims_2
#[test]
fn reduce_l2_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[3.7416575]);
    test.run();
}

// ReductionOpTest.ReduceL2_singleton_axis_negative_input
#[test]
fn reduce_l2_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 1], &[-4.0]);
    test.add_output::<f32>(&[1], &[4.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_double_singleton_axis_negative_input
#[test]
fn reduce_l2_double_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(&[1, 1], &[-4.0]);
    test.add_output::<f64>(&[1], &[4.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_int32_singleton_axis_negative_input
#[test]
fn reduce_l2_int32_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[1, 1], &[-4]);
    test.add_output::<i32>(&[1], &[4]);
    test.run();
}

// ReductionOpTest.ReduceL2_float_multi_element_all_negative
#[test]
fn reduce_l2_float_multi_element_all_negative() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3, 2], &[-1.0, -2.0, -3.0, -4.0, -5.0, -6.0]);
    test.add_output::<f32>(&[2], &[5.91608, 7.483315]);
    test.run();
}

// ReductionOpTest.ReduceL2_float_keepdims_singleton_axis_negative_input
#[test]
fn reduce_l2_float_keepdims_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[1, 2], &[-3.0, -7.0]);
    test.add_output::<f32>(&[1, 2], &[3.0, 7.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_int32_keepdims_singleton_axis_negative_input
#[test]
fn reduce_l2_int32_keepdims_singleton_axis_negative_input() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[1, 2], &[-3, -7]);
    test.add_output::<i32>(&[1, 2], &[3, 7]);
    test.run();
}

// ReductionOpTest.ReduceL2_int32_INT_MIN
#[test]
fn reduce_l2_int32_int_min() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[1], &[i32::MIN]);
    test.add_output::<i32>(&[], &[i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceL2_int32_squaring_overflow
#[test]
fn reduce_l2_int32_squaring_overflow() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[2], &[50000, 50000]);
    test.add_output::<i32>(&[], &[70710]);
    test.run();
}

// ReductionOpTest.ReduceL2_keepdims
#[test]
fn reduce_l2_keepdims() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2, 1], &[2.236068, 5.0, 7.81025, 10.630146, 13.453624, 16.27882]);
    test.run();
}

// ReductionOpTest.ReduceL2
#[test]
fn reduce_l2() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[2], &[15.716233, 20.07486]);
    test.run();
}

// ReductionOpTest.ReduceL2_double
#[test]
fn reduce_l2_double() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[2], &[(15.716233f32 as f64), (20.07486f32 as f64)]);
    test.run();
}

// ReductionOpTest.ReduceL2_int32
#[test]
fn reduce_l2_int32() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[2], &[15, 20]);
    test.run();
}

// ReductionOpTest.ReduceL2_int64
#[test]
fn reduce_l2_int64() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[2], &[15, 20]);
    test.run();
}

// ReductionOpTest.ReduceL20DTensor
#[test]
fn reduce_l20_d_tensor() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_0DTensor_negative_input
#[test]
fn reduce_l2_0_d_tensor_negative_input() {
    let mut test = OpTester::with_opset("ReduceL2", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[-5.0]);
    test.add_output::<f32>(&[], &[5.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSum
#[test]
fn reduce_log_sum() {
    let mut test = OpTester::with_opset("ReduceLogSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(
        &[3, 1, 2],
        &[1.3862944, 1.7917595, 2.4849067, 2.6390574, 2.9957323, 3.0910425],
    );
    test.run();
}

// ReductionOpTest.ReduceLogSum_double
#[test]
fn reduce_log_sum_double() {
    let mut test = OpTester::with_opset("ReduceLogSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(
        &[3, 1, 2],
        &[
            (1.3862944f32 as f64),
            (1.7917595f32 as f64),
            (2.4849067f32 as f64),
            (2.6390574f32 as f64),
            (2.9957323f32 as f64),
            (3.0910425f32 as f64),
        ],
    );
    test.run();
}

// ReductionOpTest.ReduceLogSum_samesize
#[test]
fn reduce_log_sum_samesize() {
    let mut test = OpTester::with_opset("ReduceLogSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[3, 2, 1], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_output::<f32>(
        &[3, 2, 1],
        &[0.0, (6931471.0 / 10000000.0), 1.0986123, 1.3862944, 1.609438, 1.7917595],
    );
    test.run();
}

// ReductionOpTest.ReduceLogSum_do_not_keepdims_2
#[test]
fn reduce_log_sum_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceLogSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[1.7917595]);
    test.run();
}

// ReductionOpTest.ReduceLogSumAxes01
#[test]
fn reduce_log_sum_axes01() {
    let mut test = OpTester::with_opset("ReduceLogSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4, 5],
        &[
            0.5172141, 0.36681905, 0.7489675, 0.21859895, 0.6378839, 0.6120873, 0.74698675,
            0.87222993, 0.23919299, 0.4877085, 0.58392614, 0.56973755, 0.28744474, 0.56500393,
            0.13348383, 0.06321382, 0.20588198, 0.08760026, 0.9710815, 0.6781033, 0.38189054,
            0.9127731, 0.21229997, 0.7597165, 0.36321816, 0.18440539, 0.44839138, 0.888846,
            0.54862875, 0.15642975, 0.5046317, 0.6035792, 0.42172152, 0.55201846, 0.8684674,
            0.8725194, 0.89469117, 0.88513845, 0.48750868, 0.2512843, 0.54381144, 0.970685,
            0.44817686, 0.7655562, 0.64186585, 0.8696393, 0.91110307, 0.12956737, 0.9199235,
            0.26789218, 0.25372583, 0.6147827, 0.67517287, 0.74066293, 0.6317299, 0.70738846,
            0.27802366, 0.15887405, 0.95882577, 0.23314993,
        ],
    );
    test.add_output::<f32>(&[5], &[1.8073791, 2.0180254, 1.7606194, 2.0446842, 1.6773242]);
    test.run();
}

// ReductionOpTest.ReduceLogSum0DTensor
#[test]
fn reduce_log_sum0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceLogSum", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[(693147.0 / 1000000.0)]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp1DTensor
#[test]
fn reduce_log_sum_exp1_d_tensor() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(
        &[24],
        &[
            -4.02567,
            -9.444348,
            -3.119398,
            -5.943698,
            -0.37018046,
            -4.397126,
            -6.6059685,
            -5.5342774,
            -7.361471,
            -1.9987547,
            -9.093968,
            -8.693619,
            -8.416788,
            -1.0107411,
            -9.814585,
            -9.72526,
            -9.157071,
            -0.001698819,
            -9.963415,
            -5.9916596,
            -6.1805997,
            -1.2336506,
            -0.4423434,
            -6.9900723,
        ],
    );
    test.add_output::<f32>(&[1], &[1.1666962]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_default_axes_keepdims
#[test]
fn reduce_log_sum_exp_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[60.006714]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_default_axes_keepdims_double
#[test]
fn reduce_log_sum_exp_default_axes_keepdims_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(&[1, 1, 1], &[60.00671387]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_default_axes_do_not_keep_dims
#[test]
fn reduce_log_sum_exp_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[], &[60.006714]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_default_axes_do_not_keep_dims_double
#[test]
fn reduce_log_sum_exp_default_axes_do_not_keep_dims_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(&[], &[60.00671387]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_do_not_keepdims
#[test]
fn reduce_log_sum_exp_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(
        &[3, 2],
        &[2.0e1, 2.3132617, 40.000046, 2.3132617, 60.006714, 2.3132617],
    );
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_do_not_keepdims_double
#[test]
fn reduce_log_sum_exp_do_not_keepdims_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(
        &[3, 2],
        &[20.0, 2.31326175, 40.00004578, 2.31326175, 60.00671387, 2.31326175],
    );
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_do_not_keepdims_2
#[test]
fn reduce_log_sum_exp_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[3.407606]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_do_not_keepdims_2_double
#[test]
fn reduce_log_sum_exp_do_not_keepdims_2_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f64>(&[], &[3.40760596]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_keepdims
#[test]
fn reduce_log_sum_exp_keepdims() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(
        &[3, 1, 2],
        &[2.0e1, 2.3132617, 40.000046, 2.3132617, 60.006714, 2.3132617],
    );
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_keepdims_double
#[test]
fn reduce_log_sum_exp_keepdims_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(
        &[3, 1, 2],
        &[20.0, 2.31326175, 40.00004578, 2.31326175, 60.00671387, 2.31326175],
    );
    test.run();
}

// ReductionOpTest.ReduceLogSumExp
#[test]
fn reduce_log_sum_exp() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[10.331741, 12.331741]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_double
#[test]
fn reduce_log_sum_exp_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[1, 2, 1], &[10.33174133, 12.33174133]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_float_no_reduction
#[test]
fn reduce_log_sum_exp_float_no_reduction() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_float_no_reduction_keepdims
#[test]
fn reduce_log_sum_exp_float_no_reduction_keepdims() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_int32
#[test]
fn reduce_log_sum_exp_int32() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[1, 2, 1], &[10, 12]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_int64
#[test]
fn reduce_log_sum_exp_int64() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[1, 2, 1], &[10, 12]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp0DTensor
#[test]
fn reduce_log_sum_exp0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp0DTensor_double
#[test]
fn reduce_log_sum_exp0_d_tensor_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f64>(&[], &[2.0]);
    test.add_output::<f64>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_default_axes_keepdims
#[test]
fn reduce_max_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[6.0e1]);
    test.run();
}

// ReductionOpTest.ReduceMax_default_axes_do_not_keep_dims
#[test]
fn reduce_max_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[], &[6.0e1]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_0
#[test]
fn test_bool_reduce_max_0() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[-1, 1]);
    test.add_output::<bool>(&[2], &[true, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_1
#[test]
fn test_bool_reduce_min_1() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[-1, 1]);
    test.add_output::<bool>(&[2], &[false, false]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_2
#[test]
fn test_bool_reduce_max_2() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[-1, 1]);
    test.add_output::<bool>(&[2, 1, 1], &[true, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_3
#[test]
fn test_bool_reduce_min_3() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[-1, 1]);
    test.add_output::<bool>(&[2, 1, 1], &[false, false]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_4
#[test]
fn test_bool_reduce_max_4() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[2, 1]);
    test.add_output::<bool>(&[2], &[true, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_5
#[test]
fn test_bool_reduce_min_5() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[2, 1]);
    test.add_output::<bool>(&[2], &[false, false]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_6
#[test]
fn test_bool_reduce_max_6() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[2, 1]);
    test.add_output::<bool>(&[2, 1, 1], &[true, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_7
#[test]
fn test_bool_reduce_min_7() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[2], &[2, 1]);
    test.add_output::<bool>(&[2, 1, 1], &[false, false]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_8
#[test]
fn test_bool_reduce_max_8() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<bool>(&[3, 2], &[false, true, true, true, false, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_9
#[test]
fn test_bool_reduce_min_9() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<bool>(&[3, 2], &[false, false, false, true, false, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_10
#[test]
fn test_bool_reduce_max_10() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<bool>(&[1, 3, 2], &[false, true, true, true, false, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_11
#[test]
fn test_bool_reduce_min_11() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<bool>(&[1, 3, 2], &[false, false, false, true, false, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_12
#[test]
fn test_bool_reduce_max_12() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[2]);
    test.add_output::<bool>(&[2, 3], &[false, true, true, true, true, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_13
#[test]
fn test_bool_reduce_min_13() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[2]);
    test.add_output::<bool>(&[2, 3], &[false, true, false, false, false, false]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_14
#[test]
fn test_bool_reduce_max_14() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[2]);
    test.add_output::<bool>(&[2, 3, 1], &[false, true, true, true, true, true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_15
#[test]
fn test_bool_reduce_min_15() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_input::<i64>(&[1], &[2]);
    test.add_output::<bool>(&[2, 3, 1], &[false, true, false, false, false, false]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_16
#[test]
fn test_bool_reduce_max_16() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_output::<bool>(&[], &[true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_17
#[test]
fn test_bool_reduce_min_17() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_output::<bool>(&[], &[false]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMax_18
#[test]
fn test_bool_reduce_max_18() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_output::<bool>(&[1, 1, 1], &[true]);
    test.run();
}

// ReductionOpTest.test_bool_ReduceMin_19
#[test]
fn test_bool_reduce_min_19() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<bool>(
        &[2, 3, 2],
        &[false, false, true, true, false, true, false, true, false, true, false, true],
    );
    test.add_output::<bool>(&[1, 1, 1], &[false]);
    test.run();
}

// ReductionOpTest.ReduceMax_do_not_keepdims
#[test]
fn reduce_max_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[3, 2], &[2.0e1, 2.0, 4.0e1, 2.0, 6.0e1, 2.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_do_not_keepdims_2
#[test]
fn reduce_max_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[5.0, 1.0, 2.0e1]);
    test.add_output::<f32>(&[], &[2.0e1]);
    test.run();
}

// ReductionOpTest.ReduceMax_keepdims
#[test]
fn reduce_max_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[2.0e1, 2.0, 4.0e1, 2.0, 6.0e1, 2.0]);
    test.run();
}

// ReductionOpTest.ReduceMax
#[test]
fn reduce_max() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 1], &[4.0, 8.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMaxAxesInitializerOpset18
#[test]
fn reduce_max_axes_initializer_opset18() {
    let mut test = OpTester::with_opset("ReduceMax", 18);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input_initializer::<i64>(&[2], &[1, 2], true);
    test.add_output::<f32>(&[3, 1, 1], &[4.0, 8.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_double
#[test]
fn reduce_max_double() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[3, 1, 1], &[4.0, 8.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_int32
#[test]
fn reduce_max_int32() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[3, 1, 1], &[4, 8, 12]);
    test.run();
}

// ReductionOpTest.ReduceMax_int64
#[test]
fn reduce_max_int64() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[3, 1, 1], &[4, 8, 12]);
    test.run();
}

// ReductionOpTest.ReduceMax_int8
#[test]
fn reduce_max_int8() {
    let mut test = OpTester::with_opset("ReduceMax", 12);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i8>(&[3, 1, 1], &[4, 8, 12]);
    test.run();
}

// ReductionOpTest.ReduceMax_uint8
#[test]
fn reduce_max_uint8() {
    let mut test = OpTester::with_opset("ReduceMax", 12);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<u8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<u8>(&[3, 1, 1], &[4, 8, 12]);
    test.run();
}

// ReductionOpTest.ReduceMax0DTensor
#[test]
fn reduce_max0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_default_axes_keepdims
#[test]
fn reduce_mean_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[18.25]);
    test.run();
}

// ReductionOpTest.ReduceMean_default_axes_keepdims_double
#[test]
fn reduce_mean_default_axes_keepdims_double() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(&[1, 1, 1], &[18.25]);
    test.run();
}

// ReductionOpTest.ReduceMean_default_axes_do_not_keep_dims
#[test]
fn reduce_mean_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[], &[18.25]);
    test.run();
}

// ReductionOpTest.ReduceMean_default_axes_do_not_keep_dims_double
#[test]
fn reduce_mean_default_axes_do_not_keep_dims_double() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(&[], &[18.25]);
    test.run();
}

// ReductionOpTest.ReduceMean_do_not_keepdims
#[test]
fn reduce_mean_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[3, 2], &[12.5, 1.5, 35.0, 1.5, 57.5, 1.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_do_not_keepdims_double
#[test]
fn reduce_mean_do_not_keepdims_double() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(&[3, 2], &[12.5, 1.5, 35.0, 1.5, 57.5, 1.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_do_not_keepdims_2
#[test]
fn reduce_mean_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_do_not_keepdims_2_double
#[test]
fn reduce_mean_do_not_keepdims_2_double() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f64>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_keepdims
#[test]
fn reduce_mean_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[12.5, 1.5, 35.0, 1.5, 57.5, 1.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_keepdims_double
#[test]
fn reduce_mean_keepdims_double() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[5.0, 1.0, 20.0, 2.0, 30.0, 1.0, 40.0, 2.0, 55.0, 1.0, 60.0, 2.0],
    );
    test.add_output::<f64>(&[3, 1, 2], &[12.5, 1.5, 35.0, 1.5, 57.5, 1.5]);
    test.run();
}

// ReductionOpTest.ReduceMean
#[test]
fn reduce_mean() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[5.5, 7.5]);
    test.run();
}

// ReductionOpTest.ReduceMeanAxesInitializerOpset18
#[test]
fn reduce_mean_axes_initializer_opset18() {
    let mut test = OpTester::with_opset("ReduceMean", 18);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input_initializer::<i64>(&[2], &[0, 2], true);
    test.add_output::<f32>(&[1, 2, 1], &[5.5, 7.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_double
#[test]
fn reduce_mean_double() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[1, 2, 1], &[5.5, 7.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_int32
#[test]
fn reduce_mean_int32() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]);
    test.add_output::<i32>(&[1, 2, 1], &[55, 75]);
    test.run();
}

// ReductionOpTest.ReduceMean_int64
#[test]
fn reduce_mean_int64() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[3, 2, 2], &[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]);
    test.add_output::<i64>(&[1, 2, 1], &[55, 75]);
    test.run();
}

// ReductionOpTest.ReduceMean_axes_input
#[test]
fn reduce_mean_axes_input() {
    let mut test = OpTester::with_opset("ReduceMean", 18);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input_initializer::<i64>(&[2], &[0, 2], true);
    test.add_output::<f32>(&[1, 2, 1], &[5.5, 7.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_do_not_keepdims_axes_input_initializer
#[test]
fn reduce_mean_do_not_keepdims_axes_input_initializer() {
    let mut test = OpTester::with_opset("ReduceMean", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[1], &[1], true);
    test.add_output::<f32>(&[1, 2], &[2.0, 3.0]);
    test.run();
}

// ReductionOpTest.ReduceMean0DTensor
#[test]
fn reduce_mean0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceMean0DTensor_double
#[test]
fn reduce_mean0_d_tensor_double() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f64>(&[], &[2.0]);
    test.add_output::<f64>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_keepdims_results_in_noop
#[test]
fn reduce_mean_keepdims_results_in_noop() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[1, 3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[1, 3], &[1.0, 2.0, 3.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_keepdims_results_in_shape_change
#[test]
fn reduce_mean_keepdims_results_in_shape_change() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_default_axes_keepdims
#[test]
fn reduce_min_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[1.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_default_axes_do_not_keep_dims
#[test]
fn reduce_min_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[], &[1.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_default_axes_do_not_keep_dims_2D
#[test]
fn reduce_min_default_axes_do_not_keep_dims_2_d() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[2, 2], &[5.0, 1.0, 2.0e1, 2.0]);
    test.add_output::<f32>(&[], &[1.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_do_not_keepdims
#[test]
fn reduce_min_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[3, 2], &[5.0, 1.0, 3.0e1, 1.0, 55.0, 1.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_do_not_keepdims_2
#[test]
fn reduce_min_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[5.0, 1.0, 2.0e1]);
    test.add_output::<f32>(&[], &[1.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_keepdims
#[test]
fn reduce_min_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[5.0, 1.0, 2.0e1, 2.0, 3.0e1, 1.0, 4.0e1, 2.0, 55.0, 1.0, 6.0e1, 2.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[5.0, 1.0, 3.0e1, 1.0, 55.0, 1.0]);
    test.run();
}

// ReductionOpTest.ReduceMin
#[test]
fn reduce_min() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[1.0, 3.0]);
    test.run();
}

// ReductionOpTest.ReduceMinAxesInitializerOpset18
#[test]
fn reduce_min_axes_initializer_opset18() {
    let mut test = OpTester::with_opset("ReduceMin", 18);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input_initializer::<i64>(&[2], &[0, 2], true);
    test.add_output::<f32>(&[1, 2, 1], &[1.0, 3.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_double
#[test]
fn reduce_min_double() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[1, 2, 1], &[1.0, 3.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_int32
#[test]
fn reduce_min_int32() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[1, 2, 1], &[1, 3]);
    test.run();
}

// ReductionOpTest.ReduceMin_int64
#[test]
fn reduce_min_int64() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[1, 2, 1], &[1, 3]);
    test.run();
}

// ReductionOpTest.ReduceMin_int8
#[test]
fn reduce_min_int8() {
    let mut test = OpTester::with_opset("ReduceMin", 12);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i8>(&[1, 2, 1], &[1, 3]);
    test.run();
}

// ReductionOpTest.ReduceMin_uint8
#[test]
fn reduce_min_uint8() {
    let mut test = OpTester::with_opset("ReduceMin", 12);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<u8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<u8>(&[1, 2, 1], &[1, 3]);
    test.run();
}

// ReductionOpTest.ReduceMin0DTensor
#[test]
fn reduce_min0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceSum
#[test]
fn reduce_sum() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[33.0, 45.0]);
    test.run();
}

// ReductionOpTest.ReduceSumAxesInitializerOpset13
#[test]
fn reduce_sum_axes_initializer_opset13() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input_initializer::<i64>(&[2], &[0, 2], true);
    test.add_output::<f32>(&[1, 2, 1], &[33.0, 45.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_double
#[test]
fn reduce_sum_double() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[1, 2, 1], &[33.0, 45.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_axes01
#[test]
fn reduce_sum_axes01() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[3.0, 7.0, 11.0, 15.0, 19.0, 23.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_axes02
#[test]
fn reduce_sum_axes02() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[4.0, 6.0, 12.0, 14.0, 2.0e1, 22.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_int32
#[test]
fn reduce_sum_int32() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[1, 2, 1], &[33, 45]);
    test.run();
}

// ReductionOpTest.ReduceSum_apex_reduction
#[test]
fn reduce_sum_apex_reduction() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_ints("axes", &[0, 1]);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[2], &[36.0, 42.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_int64
#[test]
fn reduce_sum_int64() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[1, 2, 1], &[33, 45]);
    test.run();
}

// ReductionOpTest.ReduceSum_default_axes_keepdims
#[test]
fn reduce_sum_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[78.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_default_axes_do_not_keep_dims
#[test]
fn reduce_sum_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[], &[78.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_do_not_keepdims
#[test]
fn reduce_sum_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_output::<f32>(&[1, 2], &[4.0, 6.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_do_not_keepdims_2
#[test]
fn reduce_sum_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[6.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_keepdims
#[test]
fn reduce_sum_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[4.0, 6.0, 12.0, 14.0, 2.0e1, 22.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_int32_axes_input
#[test]
fn reduce_sum_int32_axes_input() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_input_initializer::<i64>(&[2], &[0, 2], true);
    test.add_output::<i32>(&[1, 2, 1], &[33, 45]);
    test.run();
}

// ReductionOpTest.ReduceSum_do_not_keepdims_axes_input_initializer
#[test]
fn reduce_sum_do_not_keepdims_axes_input_initializer() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[1], &[1], true);
    test.add_output::<f32>(&[1, 2], &[4.0, 6.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_do_not_keepdims_axes_input_not_initializer
#[test]
fn reduce_sum_do_not_keepdims_axes_input_not_initializer() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<f32>(&[1, 2], &[4.0, 6.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_noop_axes_input_initializer_opset_13
#[test]
fn reduce_sum_noop_axes_input_initializer_opset_13() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_empty_axes_input_initializer_opset_13
#[test]
fn reduce_sum_empty_axes_input_initializer_opset_13() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[1.0e1]);
    test.run();
}

// ReductionOpTest.ReduceSum_missing_axes_input_noop_opset_13
#[test]
fn reduce_sum_missing_axes_input_noop_opset_13() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_optional_input_edge::<i64>();
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceSum0DTensor
#[test]
fn reduce_sum0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare
#[test]
fn reduce_sum_square() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[247.0, 403.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_double
#[test]
fn reduce_sum_square_double() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[1, 2, 1], &[247.0, 403.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_int32
#[test]
fn reduce_sum_square_int32() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[1, 2, 1], &[247, 403]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_int64
#[test]
fn reduce_sum_square_int64() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[1, 2, 1], &[247, 403]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_default_axes_keepdims
#[test]
fn reduce_sum_square_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[6.5e2]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_default_axes_do_not_keep_dims
#[test]
fn reduce_sum_square_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[], &[6.5e2]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_do_not_keepdims
#[test]
fn reduce_sum_square_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[1.0e1, 2.0e1, 74.0, 1.0e2, 202.0, 244.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_do_not_keepdims_2
#[test]
fn reduce_sum_square_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[14.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_keepdims
#[test]
fn reduce_sum_square_keepdims() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[1.0e1, 2.0e1, 74.0, 1.0e2, 202.0, 244.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare0DTensor
#[test]
fn reduce_sum_square0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceSumSquare", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[4.0]);
    test.run();
}

// ReductionOpTest.ReduceProd_default_axes_keepdims
#[test]
fn reduce_prod_default_axes_keepdims() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 1, 1], &[4.790016e8]);
    test.run();
}

// ReductionOpTest.ReduceProd_default_axes_do_not_keep_dims
#[test]
fn reduce_prod_default_axes_do_not_keep_dims() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[], &[4.790016e8]);
    test.run();
}

// ReductionOpTest.ReduceProd_do_not_keepdims
#[test]
fn reduce_prod_do_not_keepdims() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[3.0, 8.0, 35.0, 48.0, 99.0, 1.2e2]);
    test.run();
}

// ReductionOpTest.ReduceProd_do_not_keepdims_2
#[test]
fn reduce_prod_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(&[], &[6.0]);
    test.run();
}

// ReductionOpTest.ReduceProd_keepdims
#[test]
fn reduce_prod_keepdims() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[3.0, 8.0, 35.0, 48.0, 99.0, 1.2e2]);
    test.run();
}

// ReductionOpTest.ReduceProd
#[test]
fn reduce_prod() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[5.4e3, 88704.0]);
    test.run();
}

// ReductionOpTest.ReduceProd_double
#[test]
fn reduce_prod_double() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<f64>(&[1, 2, 1], &[5400.0, 88704.0]);
    test.run();
}

// ReductionOpTest.ReduceProdAxesInitializerOpset18
#[test]
fn reduce_prod_axes_initializer_opset18() {
    let mut test = OpTester::with_opset("ReduceProd", 18);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input_initializer::<i64>(&[2], &[0, 2], true);
    test.add_output::<f32>(&[1, 2, 1], &[5.4e3, 88704.0]);
    test.run();
}

// ReductionOpTest.ReduceProd_int32
#[test]
fn reduce_prod_int32() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i32>(&[1, 2, 1], &[5400, 88704]);
    test.run();
}

// ReductionOpTest.ReduceProd_int64
#[test]
fn reduce_prod_int64() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[1, 2, 1], &[5400, 88704]);
    test.run();
}

// ReductionOpTest.ReduceProd0DTensor
#[test]
fn reduce_prod0_d_tensor() {
    let mut test = OpTester::with_opset("ReduceProd", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ArgMax_Double_Type
#[test]
fn arg_max_double_type() {
    let mut test = OpTester::with_opset("ArgMax", 11);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax_do_not_keepdims
#[test]
fn arg_max_do_not_keepdims() {
    let mut test = OpTester::with_opset("ArgMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<i64>(&[3, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax_do_not_keepdims_2
#[test]
fn arg_max_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ArgMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<i64>(&[], &[2]);
    test.run();
}

// ReductionOpTest.ArgMax_int64
#[test]
fn arg_max_int64() {
    let mut test = OpTester::with_opset("ArgMax", 13);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax_int32
#[test]
fn arg_max_int32() {
    let mut test = OpTester::with_opset("ArgMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax_int32_last_index_nodups
#[test]
fn arg_max_int32_last_index_nodups() {
    let mut test = OpTester::with_opset("ArgMax", 12);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_attribute_int("select_last_index", 1);
    test.add_input::<i32>(&[3, 2, 2], &[2, 2, 3, 4, 5, 6, 7, 8, 10, 10, 11, 12]);
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax_int32_last_index_dups
#[test]
fn arg_max_int32_last_index_dups() {
    let mut test = OpTester::with_opset("ArgMax", 12);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_attribute_int("select_last_index", 1);
    test.add_input::<i32>(&[3, 2, 2], &[2, 4, 3, 4, 8, 6, 7, 8, 9, 13, 11, 12]);
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 0, 1, 1, 0]);
    test.run();
}

// ReductionOpTest.ArgMax_int32_neg_axis
#[test]
fn arg_max_int32_neg_axis() {
    let mut test = OpTester::with_opset("ArgMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", -2);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax_int8
#[test]
fn arg_max_int8() {
    let mut test = OpTester::with_opset("ArgMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax_uint8
#[test]
fn arg_max_uint8() {
    let mut test = OpTester::with_opset("ArgMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<u8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 1, 1, 1, 1]);
    test.run();
}

// ReductionOpTest.ArgMax2D
#[test]
fn arg_max2_d() {
    let mut test = OpTester::with_opset("ArgMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[3, 2], &[1.0, 2.0, 6.0, 5.0, 9.0, 1.0e1]);
    test.add_output::<i64>(&[3, 1], &[1, 0, 1]);
    test.run();
}

// ReductionOpTest.ArgMax2D_select_last
#[test]
fn arg_max2_d_select_last() {
    let mut test = OpTester::with_opset("ArgMax", 12);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_attribute_int("select_last_index", 1);
    test.add_input::<f32>(&[3, 2], &[1.0, 2.0, 6.0, 5.0, 9.0, 1.0e1]);
    test.add_output::<i64>(&[3, 1], &[1, 0, 1]);
    test.run();
}

// ReductionOpTest.ArgMax2D_dim1
#[test]
fn arg_max2_d_dim1() {
    let mut test = OpTester::with_opset("ArgMax", 11);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[3, 1], &[1.0, 6.0, 9.0]);
    test.add_output::<i64>(&[3, 1], &[0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin
#[test]
fn arg_min() {
    let mut test = OpTester::with_opset("ArgMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<i64>(&[1, 2, 2], &[0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_Double_Type
#[test]
fn arg_min_double_type() {
    let mut test = OpTester::with_opset("ArgMin", 11);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0],
    );
    test.add_output::<i64>(&[3, 1, 2], &[0, 0, 0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_Double_Precision
#[test]
fn arg_min_double_precision() {
    let mut test = OpTester::with_opset("ArgMin", 11);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f64>(
        &[3, 2, 2],
        &[
            1.0 + 1e-10,
            3.0,
            1.0,
            3.0 - 5e-11,
            1.0,
            3.0 + 1e-10,
            1.0 + 1e-10,
            3.0 - 1e-10,
            1.0 + 2e-10,
            3.0 - 1e-10,
            1.0 - 1e-10,
            3.0,
        ],
    );
    test.add_output::<i64>(&[3, 1, 2], &[1, 1, 0, 1, 1, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_do_not_keepdims
#[test]
fn arg_min_do_not_keepdims() {
    let mut test = OpTester::with_opset("ArgMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<i64>(&[2, 2], &[0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_do_not_keepdims_2
#[test]
fn arg_min_do_not_keepdims_2() {
    let mut test = OpTester::with_opset("ArgMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<i64>(&[], &[0]);
    test.run();
}

// ReductionOpTest.ArgMin_do_not_keepdims_2_select_last
#[test]
fn arg_min_do_not_keepdims_2_select_last() {
    let mut test = OpTester::with_opset("ArgMin", 12);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("select_last_index", 1);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<i64>(&[], &[0]);
    test.run();
}

// ReductionOpTest.ArgMin_uint8
#[test]
fn arg_min_uint8() {
    let mut test = OpTester::with_opset("ArgMin", 13);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<u8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[2, 2], &[0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_int8
#[test]
fn arg_min_int8() {
    let mut test = OpTester::with_opset("ArgMin", 13);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i8>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[2, 2], &[0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_int64
#[test]
fn arg_min_int64() {
    let mut test = OpTester::with_opset("ArgMin", 13);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i64>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[2, 2], &[0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_int32
#[test]
fn arg_min_int32() {
    let mut test = OpTester::with_opset("ArgMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[2, 2], &[0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_int32_select_last
#[test]
fn arg_min_int32_select_last() {
    let mut test = OpTester::with_opset("ArgMin", 12);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("select_last_index", 1);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 1, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[2, 2], &[1, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ArgMin_int32_neg_axis
#[test]
fn arg_min_int32_neg_axis() {
    let mut test = OpTester::with_opset("ArgMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", -3);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i32>(&[3, 2, 2], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    test.add_output::<i64>(&[2, 2], &[0, 0, 0, 0]);
    test.run();
}

// ReductionOpTest.ReduceL1_noop_axes_input_initializer_opset_18
#[test]
fn reduce_l1_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceL1", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_empty_axes_input_initializer_opset_18
#[test]
fn reduce_l1_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceL1", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[1.0e1]);
    test.run();
}

// ReductionOpTest.ReduceL2_noop_axes_input_initializer_opset_18
#[test]
fn reduce_l2_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceL2", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_empty_axes_input_initializer_opset_18
#[test]
fn reduce_l2_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceL2", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[5.477226]);
    test.run();
}

// ReductionOpTest.ReduceMax_noop_axes_input_initializer_opset_18
#[test]
fn reduce_max_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceMax", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_empty_axes_input_initializer_opset_18
#[test]
fn reduce_max_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceMax", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[4.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_noop_axes_input_initializer_opset_18
#[test]
fn reduce_mean_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceMean", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_empty_axes_input_initializer_opset_18
#[test]
fn reduce_mean_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceMean", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[2.5]);
    test.run();
}

// ReductionOpTest.ReduceMin_noop_axes_input_initializer_opset_18
#[test]
fn reduce_min_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceMin", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_empty_axes_input_initializer_opset_18
#[test]
fn reduce_min_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceMin", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[1.0]);
    test.run();
}

// ReductionOpTest.ReduceProd_noop_axes_input_initializer_opset_18
#[test]
fn reduce_prod_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceProd", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceProd_empty_axes_input_initializer_opset_18
#[test]
fn reduce_prod_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceProd", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[24.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_noop_axes_input_initializer_opset_18
#[test]
fn reduce_sum_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceSum", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_empty_axes_input_initializer_opset_18
#[test]
fn reduce_sum_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceSum", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[1.0e1]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_noop_axes_input_initializer_opset_18
#[test]
fn reduce_sum_square_noop_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 2, 2], &[1.0, 4.0, 9.0, 16.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_empty_axes_input_initializer_opset_18
#[test]
fn reduce_sum_square_empty_axes_input_initializer_opset_18() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_int("noop_with_empty_axes", 0);
    test.add_input::<f32>(&[1, 2, 2], &[1.0, 2.0, 3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[], &[3.0e1]);
    test.run();
}

// ReductionOpTest.ReduceInfMax
#[test]
fn reduce_inf_max() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[6, 2],
        &[
            1.0,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            4.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            1.0,
            f32::INFINITY,
            f32::INFINITY,
            4.0,
        ],
    );
    test.add_output::<f32>(
        &[6],
        &[1.0, 4.0, f32::INFINITY, f32::INFINITY, f32::INFINITY, f32::INFINITY],
    );
    test.run();
}

// ReductionOpTest.ReduceInfMax_double
#[test]
fn reduce_inf_max_double() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(
        &[6, 2],
        &[
            1.0,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            4.0,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            1.0,
            f64::INFINITY,
            f64::INFINITY,
            4.0,
        ],
    );
    test.add_output::<f64>(
        &[6],
        &[1.0, 4.0, f64::INFINITY, f64::INFINITY, f64::INFINITY, f64::INFINITY],
    );
    test.run();
}

// ReductionOpTest.ReduceInfMin
#[test]
fn reduce_inf_min() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[6, 2],
        &[
            1.0,
            f32::INFINITY,
            f32::INFINITY,
            4.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            1.0,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            4.0,
        ],
    );
    test.add_output::<f32>(
        &[6],
        &[1.0, 4.0, f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY],
    );
    test.run();
}

// ReductionOpTest.ReduceInfMin_double
#[test]
fn reduce_inf_min_double() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(
        &[6, 2],
        &[
            1.0,
            f64::INFINITY,
            f64::INFINITY,
            4.0,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            1.0,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            4.0,
        ],
    );
    test.add_output::<f64>(
        &[6],
        &[1.0, 4.0, f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY],
    );
    test.run();
}

// ReductionOpTest.ReduceInfSum
#[test]
fn reduce_inf_sum() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[6, 2],
        &[
            1.0,
            f32::INFINITY,
            f32::INFINITY,
            4.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            1.0,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            4.0,
        ],
    );
    test.add_output::<f32>(
        &[6],
        &[f32::INFINITY, f32::INFINITY, f32::NAN, f32::NAN, f32::NEG_INFINITY, f32::NEG_INFINITY],
    );
    test.run();
}

// ReductionOpTest.ReduceInfLogSum
#[test]
fn reduce_inf_log_sum() {
    let mut test = OpTester::with_opset("ReduceLogSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[6, 2],
        &[
            1.0,
            f32::INFINITY,
            f32::INFINITY,
            1.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            1.0,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
            1.0,
        ],
    );
    test.add_output::<f32>(
        &[6],
        &[f32::INFINITY, f32::INFINITY, -f32::NAN, f32::NAN, f32::NAN, f32::NAN],
    );
    test.run();
}

// ReductionOpTest.ReduceInfLogSumExp
#[test]
fn reduce_inf_log_sum_exp() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[2, 2], &[1.0, f32::NEG_INFINITY, f32::NEG_INFINITY, 1.0]);
    test.add_output::<f32>(&[2], &[1.0, 1.0]);
    test.run();
}

// ReductionOpTest.ReduceInfLogSumExp_double
#[test]
fn reduce_inf_log_sum_exp_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f64>(&[2, 2], &[1.0, f64::NEG_INFINITY, f64::NEG_INFINITY, 1.0]);
    test.add_output::<f64>(&[2], &[1.0, 1.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_KR_parallel
#[test]
fn reduce_max_kr_parallel() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[4, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[4], &[3.0, 6.0, 9.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_KR
#[test]
fn reduce_max_kr() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3], &[4.0, 8.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_KR_keepdims
#[test]
fn reduce_max_kr_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1], &[4.0, 8.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_RK
#[test]
fn reduce_max_rk() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[4], &[9.0, 1.0e1, 11.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_RK_keepdims
#[test]
fn reduce_max_rk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 4], &[9.0, 1.0e1, 11.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_KRK
#[test]
fn reduce_max_krk() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[3.0, 4.0, 7.0, 8.0, 11.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_KRK_keepdims
#[test]
fn reduce_max_krk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[3.0, 4.0, 7.0, 8.0, 11.0, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_RKR
#[test]
fn reduce_max_rkr() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[2], &[1.0e1, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_RKR_parallel
#[test]
fn reduce_max_rkr_parallel() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[2, 16, 2],
        &[
            0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
            16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0,
            3.0e1, 31.0, 32.0, 33.0, 34.0, 35.0, 36.0, 37.0, 38.0, 39.0, 4.0e1, 41.0, 42.0, 43.0,
            44.0, 45.0, 46.0, 47.0, 48.0, 49.0, 5.0e1, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0, 57.0,
            58.0, 59.0, 6.0e1, 61.0, 62.0, 63.0,
        ],
    );
    test.add_output::<f32>(
        &[16],
        &[
            33.0, 35.0, 37.0, 39.0, 41.0, 43.0, 45.0, 47.0, 49.0, 51.0, 53.0, 55.0, 57.0, 59.0,
            61.0, 63.0,
        ],
    );
    test.run();
}

// ReductionOpTest.ReduceMax_RKR_keepdims
#[test]
fn reduce_max_rkr_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[1.0e1, 12.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_RKRK
#[test]
fn reduce_max_rkrk() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[2, 2], &[19.0, 2.0e1, 23.0, 24.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_RKRK_keepdims
#[test]
fn reduce_max_rkrk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMax", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[1, 2, 1, 2], &[19.0, 2.0e1, 23.0, 24.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_KR
#[test]
fn reduce_mean_kr() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3], &[2.5, 6.5, 10.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_KR_keepdims
#[test]
fn reduce_mean_kr_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1], &[2.5, 6.5, 10.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_RK
#[test]
fn reduce_mean_rk() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[4], &[5.0, 6.0, 7.0, 8.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_RK_keepdims
#[test]
fn reduce_mean_rk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 4], &[5.0, 6.0, 7.0, 8.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_KRK
#[test]
fn reduce_mean_krk() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[2.0, 3.0, 6.0, 7.0, 1.0e1, 11.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_KRK_keepdims
#[test]
fn reduce_mean_krk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[2.0, 3.0, 6.0, 7.0, 1.0e1, 11.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_RKR
#[test]
fn reduce_mean_rkr() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[2], &[5.5, 7.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_RKR_parallel
#[test]
fn reduce_mean_rkr_parallel() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[2, 16, 2],
        &[
            0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
            16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0,
            3.0e1, 31.0, 32.0, 33.0, 34.0, 35.0, 36.0, 37.0, 38.0, 39.0, 4.0e1, 41.0, 42.0, 43.0,
            44.0, 45.0, 46.0, 47.0, 48.0, 49.0, 5.0e1, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0, 57.0,
            58.0, 59.0, 6.0e1, 61.0, 62.0, 63.0,
        ],
    );
    test.add_output::<f32>(
        &[16],
        &[
            16.5, 18.5, 20.5, 22.5, 24.5, 26.5, 28.5, 30.5, 32.5, 34.5, 36.5, 38.5, 40.5, 42.5,
            44.5, 46.5,
        ],
    );
    test.run();
}

// ReductionOpTest.ReduceMean_RKR_keepdims
#[test]
fn reduce_mean_rkr_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[5.5, 7.5]);
    test.run();
}

// ReductionOpTest.ReduceMean_RKRK
#[test]
fn reduce_mean_rkrk() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[2, 2], &[1.0e1, 11.0, 14.0, 15.0]);
    test.run();
}

// ReductionOpTest.ReduceMean_RKRK_keepdims
#[test]
fn reduce_mean_rkrk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMean", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[1, 2, 1, 2], &[1.0e1, 11.0, 14.0, 15.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_KR
#[test]
fn reduce_min_kr() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3], &[1.0, 5.0, 9.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_KR_parallel
#[test]
fn reduce_min_kr_parallel() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[4, 3],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[4], &[11.0, 14.0, 17.0, 2.0e1]);
    test.run();
}

// ReductionOpTest.ReduceMin_KR_keepdims
#[test]
fn reduce_min_kr_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[3, 1], &[11.0, 15.0, 19.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_RK
#[test]
fn reduce_min_rk() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[4], &[11.0, 12.0, 13.0, 14.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_RK_keepdims
#[test]
fn reduce_min_rk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[1, 4], &[11.0, 12.0, 13.0, 14.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_KRK
#[test]
fn reduce_min_krk() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[3, 2], &[11.0, 12.0, 15.0, 16.0, 19.0, 2.0e1]);
    test.run();
}

// ReductionOpTest.ReduceMin_KRK_keepdims
#[test]
fn reduce_min_krk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[11.0, 12.0, 15.0, 16.0, 19.0, 2.0e1]);
    test.run();
}

// ReductionOpTest.ReduceMin_RKR
#[test]
fn reduce_min_rkr() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[2], &[11.0, 13.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_RKR_parallel
#[test]
fn reduce_min_rkr_parallel() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[2, 16, 2],
        &[
            0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
            16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0,
            3.0e1, 31.0, 32.0, 33.0, 34.0, 35.0, 36.0, 37.0, 38.0, 39.0, 4.0e1, 41.0, 42.0, 43.0,
            44.0, 45.0, 46.0, 47.0, 48.0, 49.0, 5.0e1, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0, 57.0,
            58.0, 59.0, 6.0e1, 61.0, 62.0, 63.0,
        ],
    );
    test.add_output::<f32>(
        &[16],
        &[
            0.0, 2.0, 4.0, 6.0, 8.0, 1.0e1, 12.0, 14.0, 16.0, 18.0, 2.0e1, 22.0, 24.0, 26.0, 28.0,
            3.0e1,
        ],
    );
    test.run();
}

// ReductionOpTest.ReduceMin_RKR_keepdims
#[test]
fn reduce_min_rkr_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[11.0, 13.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_RKRK
#[test]
fn reduce_min_rkrk() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 5.0, 6.0]);
    test.run();
}

// ReductionOpTest.ReduceMin_RKRK_keepdims
#[test]
fn reduce_min_rkrk_keepdims() {
    let mut test = OpTester::with_opset("ReduceMin", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[1, 2, 1, 2], &[1.0, 2.0, 5.0, 6.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KR
#[test]
fn reduce_sum_kr() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3], &[1.0e1, 26.0, 42.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KR_parallel
#[test]
fn reduce_sum_kr_parallel() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[4, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[4], &[6.0, 15.0, 24.0, 33.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KR_keepdims
#[test]
fn reduce_sum_kr_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1], &[1.0e1, 26.0, 42.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KR2
#[test]
fn reduce_sum_kr2() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3], &[1.0e1, 26.0, 42.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KR2_keepdims
#[test]
fn reduce_sum_kr2_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 1], &[1.0e1, 26.0, 42.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RK
#[test]
fn reduce_sum_rk() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[4], &[15.0, 18.0, 21.0, 24.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RK_keepdims
#[test]
fn reduce_sum_rk_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 4],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 4], &[15.0, 18.0, 21.0, 24.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RK2
#[test]
fn reduce_sum_rk2() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[2], &[36.0, 42.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RK2_keepdims
#[test]
fn reduce_sum_rk2_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 1, 2], &[36.0, 42.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KRK
#[test]
fn reduce_sum_krk() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 2], &[4.0, 6.0, 12.0, 14.0, 2.0e1, 22.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KRK_keepdims
#[test]
fn reduce_sum_krk_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[3, 1, 2], &[4.0, 6.0, 12.0, 14.0, 2.0e1, 22.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KRK2
#[test]
fn reduce_sum_krk2() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[3, 2], &[16.0, 2.0e1, 48.0, 52.0, 8.0e1, 84.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_KRK2_keepdims
#[test]
fn reduce_sum_krk2_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[3, 1, 1, 2], &[16.0, 2.0e1, 48.0, 52.0, 8.0e1, 84.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RKR
#[test]
fn reduce_sum_rkr() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[2], &[33.0, 45.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RKR_parallel
#[test]
fn reduce_sum_rkr_parallel() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[2, 16, 2],
        &[
            0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
            16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0,
            3.0e1, 31.0, 32.0, 33.0, 34.0, 35.0, 36.0, 37.0, 38.0, 39.0, 4.0e1, 41.0, 42.0, 43.0,
            44.0, 45.0, 46.0, 47.0, 48.0, 49.0, 5.0e1, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0, 57.0,
            58.0, 59.0, 6.0e1, 61.0, 62.0, 63.0,
        ],
    );
    test.add_output::<f32>(
        &[16],
        &[
            66.0, 74.0, 82.0, 9.0e1, 98.0, 106.0, 114.0, 122.0, 1.3e2, 138.0, 146.0, 154.0, 162.0,
            1.7e2, 178.0, 186.0,
        ],
    );
    test.run();
}

// ReductionOpTest.ReduceSum_RKR_keepdims
#[test]
fn reduce_sum_rkr_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_output::<f32>(&[1, 2, 1], &[33.0, 45.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RKR2
#[test]
fn reduce_sum_rkr2() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 3]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[2, 2], &[57.0, 69.0, 81.0, 93.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RKR2_keepdims
#[test]
fn reduce_sum_rkr2_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 3]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[1, 2, 2, 1], &[57.0, 69.0, 81.0, 93.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_RKRK
#[test]
fn reduce_sum_rkrk() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[2, 2], &[6.0e1, 66.0, 84.0, 9.0e1]);
    test.run();
}

// ReductionOpTest.ReduceSum_RKRK_keepdims
#[test]
fn reduce_sum_rkrk_keepdims() {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(
        &[3, 2, 2, 2],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_output::<f32>(&[1, 2, 1, 2], &[6.0e1, 66.0, 84.0, 9.0e1]);
    test.run();
}

// The four tests below come with the original's fix between 1.29.0 and 1.31.1 (026 T338).

// ReductionOpTest.EmptySetMissingOptionalAxesReducesAllDimensions
#[test]
fn empty_set_missing_optional_axes_reduces_all_dimensions() {
    let mut test = OpTester::with_opset("ReduceSum", 20);
    test.add_input::<f32>(&[2, 0, 4], &[]);
    test.add_optional_input_edge::<i64>();
    test.add_output::<f32>(&[1, 1, 1], &[0.0]);
    test.run();
}

// ReductionOpTest.EmptySetAxesMustBeVector
#[test]
fn empty_set_axes_must_be_vector() {
    let cases: [(&[usize], &[i64]); 2] = [(&[], &[1]), (&[2, 0], &[])];
    for op in ["ReduceSum", "ReduceLogSumExp"] {
        for (axes_shape, axes_data) in cases {
            let mut test = OpTester::with_opset(op, 20);
            test.add_input::<f32>(&[2, 0, 4], &[]);
            test.add_input::<i64>(axes_shape, axes_data);
            test.add_output::<f32>(&[1, 1, 1], &[0.0]);
            test.run_expect_failure("An axes tensor must be a vector tensor.");
        }
    }
}

/// The original's `TestEmptySetNoopWithEmptyAxes`.
fn empty_set_noop_with_empty_axes_case(op: &'static str, omit_axes: bool) {
    let mut test = OpTester::with_opset(op, 20);
    test.add_input::<f32>(&[2, 0, 4], &[]);
    if omit_axes {
        test.add_optional_input_edge::<i64>();
    } else {
        test.add_input_initializer::<i64>(&[0], &[], true);
    }
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 0, 4], &[]);
    test.run();
}

// ReductionOpTest.EmptySetNoopWithMissingAxes
#[test]
fn empty_set_noop_with_missing_axes() {
    empty_set_noop_with_empty_axes_case("ReduceSum", true);
    empty_set_noop_with_empty_axes_case("ReduceLogSumExp", true);
}

// ReductionOpTest.EmptySetNoopWithEmptyAxes
#[test]
fn empty_set_noop_with_empty_axes() {
    empty_set_noop_with_empty_axes_case("ReduceSum", false);
    empty_set_noop_with_empty_axes_case("ReduceLogSumExp", false);
}

// ReductionOpTest.empty_set_ReduceL1
#[test]
fn empty_set_reduce_l1() {
    test_empty_set("ReduceL1", 20, true, 0.0);
}

// ReductionOpTest.empty_set_ReduceL1_13
#[test]
fn empty_set_reduce_l1_13() {
    test_empty_set("ReduceL1", 13, false, 0.0);
}

// ReductionOpTest.empty_set_ReduceL2
#[test]
fn empty_set_reduce_l2() {
    test_empty_set("ReduceL2", 20, true, 0.0);
}

// ReductionOpTest.empty_set_ReduceL2_13
#[test]
fn empty_set_reduce_l2_13() {
    test_empty_set("ReduceL2", 13, false, 0.0);
}

// ReductionOpTest.empty_set_ReduceLogSum
#[test]
fn empty_set_reduce_log_sum() {
    test_empty_set("ReduceLogSum", 20, true, -f32::INFINITY);
}

// ReductionOpTest.empty_set_ReduceLogSum_13
#[test]
fn empty_set_reduce_log_sum_13() {
    test_empty_set("ReduceLogSum", 13, false, -f32::INFINITY);
}

// ReductionOpTest.empty_set_ReduceLogSumExp
#[test]
fn empty_set_reduce_log_sum_exp() {
    test_empty_set("ReduceLogSumExp", 20, true, -f32::INFINITY);
}

// ReductionOpTest.empty_set_ReduceLogSumExp_13
#[test]
fn empty_set_reduce_log_sum_exp_13() {
    test_empty_set("ReduceLogSumExp", 13, false, -f32::INFINITY);
}

// ReductionOpTest.empty_set_ReduceMin
#[test]
fn empty_set_reduce_min() {
    test_empty_set("ReduceMin", 20, true, f32::INFINITY);
}

// ReductionOpTest.empty_set_ReduceMin_13
#[test]
fn empty_set_reduce_min_13() {
    test_empty_set("ReduceMin", 13, false, f32::INFINITY);
}

// ReductionOpTest.empty_set_ReduceProd
#[test]
fn empty_set_reduce_prod() {
    test_empty_set("ReduceProd", 20, true, 1.0);
}

// ReductionOpTest.empty_set_ReduceProd_13
#[test]
fn empty_set_reduce_prod_13() {
    test_empty_set("ReduceProd", 13, false, 1.0);
}

// ReductionOpTest.empty_set_ReduceSum
#[test]
fn empty_set_reduce_sum() {
    test_empty_set("ReduceSum", 20, true, 0.0);
}

// ReductionOpTest.empty_set_ReduceSum_13
#[test]
fn empty_set_reduce_sum_13() {
    test_empty_set("ReduceSum", 11, false, 0.0);
}

// ReductionOpTest.empty_set_ReduceSumSquare
#[test]
fn empty_set_reduce_sum_square() {
    test_empty_set("ReduceSumSquare", 20, true, 0.0);
}

// ReductionOpTest.empty_set_ReduceSumSquare_13
#[test]
fn empty_set_reduce_sum_square_13() {
    test_empty_set("ReduceSumSquare", 13, false, 0.0);
}

// ReductionOpTest.MissingOptionalAxes
#[test]
fn missing_optional_axes() {
    let mut test = OpTester::with_opset("ReduceMax", 18);
    test.add_input::<f32>(&[2, 2], &[1.0, 4.0, 3.0, 2.0]);
    test.add_optional_input_edge::<i64>();
    test.add_output::<f32>(&[1, 1], &[4.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_NoopWithEmptyAxes_Scalar
#[test]
fn reduce_sum_square_noop_with_empty_axes_scalar() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_input::<f32>(&[], &[-3.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[], &[9.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_NoopWithEmptyAxes_ElementwiseSquare
#[test]
fn reduce_sum_square_noop_with_empty_axes_elementwise_square() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_input::<f32>(&[2], &[2.0, 3.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2], &[4.0, 9.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_NoopWithEmptyAxes_2D_ElementwiseSquare
#[test]
fn reduce_sum_square_noop_with_empty_axes_2_d_elementwise_square() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_input::<f32>(&[2, 3], &[-1.0, 2.0, -3.0, 0.5, -0.5, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 3], &[1.0, 4.0, 9.0, 0.25, 0.25, 16.0]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_NoopWithEmptyAxes_3D_ElementwiseSquare
#[test]
fn reduce_sum_square_noop_with_empty_axes_3_d_elementwise_square() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_input::<f32>(&[2, 1, 3], &[-1.0, 2.0, -3.0, 0.5, -0.5, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 1, 3], &[1.0, 4.0, 9.0, 0.25, 0.25, 16.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_NoopWithEmptyAxes_Scalar
#[test]
fn reduce_l1_noop_with_empty_axes_scalar() {
    let mut test = OpTester::with_opset("ReduceL1", 18);
    test.add_input::<f32>(&[], &[-3.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[], &[3.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_NoopWithEmptyAxes_ElementwiseAbs
#[test]
fn reduce_l1_noop_with_empty_axes_elementwise_abs() {
    let mut test = OpTester::with_opset("ReduceL1", 18);
    test.add_input::<f32>(&[4], &[-2.0, 0.0, 3.5, -4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[4], &[2.0, 0.0, 3.5, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_NoopWithEmptyAxes_2D_ElementwiseAbs
#[test]
fn reduce_l1_noop_with_empty_axes_2_d_elementwise_abs() {
    let mut test = OpTester::with_opset("ReduceL1", 18);
    test.add_input::<f32>(&[2, 2], &[-2.0, 0.0, 3.5, -4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 2], &[2.0, 0.0, 3.5, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceL1_NoopWithEmptyAxes_3D_ElementwiseAbs
#[test]
fn reduce_l1_noop_with_empty_axes_3_d_elementwise_abs() {
    let mut test = OpTester::with_opset("ReduceL1", 18);
    test.add_input::<f32>(&[1, 2, 2], &[-2.0, 0.0, 3.5, -4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[1, 2, 2], &[2.0, 0.0, 3.5, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_NoopWithEmptyAxes_Scalar
#[test]
fn reduce_l2_noop_with_empty_axes_scalar() {
    let mut test = OpTester::with_opset("ReduceL2", 18);
    test.add_input::<f32>(&[], &[-3.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[], &[3.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_NoopWithEmptyAxes_ElementwiseAbs
#[test]
fn reduce_l2_noop_with_empty_axes_elementwise_abs() {
    let mut test = OpTester::with_opset("ReduceL2", 18);
    test.add_input::<f32>(&[3], &[-3.0, 0.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[3], &[3.0, 0.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceL2_NoopWithEmptyAxes_2D_ElementwiseAbs
#[test]
fn reduce_l2_noop_with_empty_axes_2_d_elementwise_abs() {
    let mut test = OpTester::with_opset("ReduceL2", 18);
    test.add_input::<f32>(&[2, 2], &[-3.0, 0.0, 4.0, -1.5]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 2], &[3.0, 0.0, 4.0, 1.5]);
    test.run();
}

// ReductionOpTest.ReduceL2_NoopWithEmptyAxes_3D_ElementwiseAbs
#[test]
fn reduce_l2_noop_with_empty_axes_3_d_elementwise_abs() {
    let mut test = OpTester::with_opset("ReduceL2", 18);
    test.add_input::<f32>(&[2, 1, 3], &[-3.0, 0.0, 4.0, 1.5, -2.5, -1.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 1, 3], &[3.0, 0.0, 4.0, 1.5, 2.5, 1.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSum_NoopWithEmptyAxes_Scalar
#[test]
fn reduce_log_sum_noop_with_empty_axes_scalar() {
    let mut test = OpTester::with_opset("ReduceLogSum", 18);
    test.add_input::<f32>(&[], &[2.7182817]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[], &[1.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSum_NoopWithEmptyAxes_ElementwiseLog
#[test]
fn reduce_log_sum_noop_with_empty_axes_elementwise_log() {
    let mut test = OpTester::with_opset("ReduceLogSum", 18);
    test.add_input::<f32>(&[2], &[2.7182817, 7.389056]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2], &[1.0, 2.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSum_NoopWithEmptyAxes_2D_ElementwiseLog
#[test]
fn reduce_log_sum_noop_with_empty_axes_2_d_elementwise_log() {
    let mut test = OpTester::with_opset("ReduceLogSum", 18);
    test.add_input::<f32>(&[2, 2], &[2.7182817, 7.389056, 1.6487213, 20.085537]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 0.5, 3.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSum_NoopWithEmptyAxes_3D_ElementwiseLog
#[test]
fn reduce_log_sum_noop_with_empty_axes_3_d_elementwise_log() {
    let mut test = OpTester::with_opset("ReduceLogSum", 18);
    test.add_input::<f32>(
        &[2, 1, 3],
        &[2.7182817, 7.389056, 1.6487213, 20.085537, 54.59815, 148.41316],
    );
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 1, 3], &[1.0, 2.0, 0.5, 3.0, 4.0, 5.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_NoopWithEmptyAxes_Scalar
#[test]
fn reduce_log_sum_exp_noop_with_empty_axes_scalar() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[], &[2.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_NoopWithEmptyAxes_Identity
#[test]
fn reduce_log_sum_exp_noop_with_empty_axes_identity() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    test.add_input::<f32>(&[3], &[2.0, -0.5, 0.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[3], &[2.0, -0.5, 0.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_NoopWithEmptyAxes_2D_Identity
#[test]
fn reduce_log_sum_exp_noop_with_empty_axes_2_d_identity() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    test.add_input::<f32>(&[2, 3], &[2.0, -0.5, 0.0, 1.25, -3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 3], &[2.0, -0.5, 0.0, 1.25, -3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_NoopWithEmptyAxes_3D_Identity
#[test]
fn reduce_log_sum_exp_noop_with_empty_axes_3_d_identity() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    test.add_input::<f32>(&[2, 1, 3], &[2.0, -0.5, 0.0, 1.25, -3.0, 4.0]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2, 1, 3], &[2.0, -0.5, 0.0, 1.25, -3.0, 4.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_AllNegInf
#[test]
fn reduce_log_sum_exp_all_neg_inf() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    let neg_inf: f32 = -f32::INFINITY;
    test.add_input::<f32>(&[5], &[neg_inf, neg_inf, neg_inf, neg_inf, neg_inf]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<f32>(&[1], &[neg_inf]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_AllNegInf_NoKeepDims
#[test]
fn reduce_log_sum_exp_all_neg_inf_no_keep_dims() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    test.add_attribute_int("keepdims", 0);
    let neg_inf: f32 = -f32::INFINITY;
    test.add_input::<f32>(&[2, 3], &[neg_inf, neg_inf, neg_inf, neg_inf, neg_inf, neg_inf]);
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<f32>(&[2], &[neg_inf, neg_inf]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_MixedNegInfAndFinite
#[test]
fn reduce_log_sum_exp_mixed_neg_inf_and_finite() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    let neg_inf: f32 = -f32::INFINITY;
    test.add_input::<f32>(&[2], &[neg_inf, 0.0]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<f32>(&[1], &[0.0]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_PosInf
#[test]
fn reduce_log_sum_exp_pos_inf() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    let pos_inf: f32 = f32::INFINITY;
    test.add_input::<f32>(&[2], &[pos_inf, 0.0]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<f32>(&[1], &[pos_inf]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_AllNegInf_Double
#[test]
fn reduce_log_sum_exp_all_neg_inf_double() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    let neg_inf: f64 = -f64::INFINITY;
    test.add_input::<f64>(&[4], &[neg_inf, neg_inf, neg_inf, neg_inf]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<f64>(&[1], &[neg_inf]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_NoopWithAxesNotProvided_ElementwiseSquare
#[test]
fn reduce_sum_square_noop_with_axes_not_provided_elementwise_square() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_input::<f32>(&[2], &[2.0, 3.0]);
    test.add_attribute_int("noop_with_empty_axes", 1);
    test.add_output::<f32>(&[2], &[4.0, 9.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_int32_Overflow_Saturates
#[test]
fn reduce_sum_int32_overflow_saturates() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    let big: i32 = 1100000000;
    test.add_input::<i32>(&[3], &[big, big, big]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceSum_int32_NegativeOverflow_Saturates
#[test]
fn reduce_sum_int32_negative_overflow_saturates() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    let neg: i32 = -1100000000;
    test.add_input::<i32>(&[3], &[neg, neg, neg]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[i32::MIN]);
    test.run();
}

// ReductionOpTest.ReduceSum_int64_Overflow_Saturates
#[test]
fn reduce_sum_int64_overflow_saturates() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    let big: i64 = 4000000000000000000;
    test.add_input::<i64>(&[3], &[big, big, big]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i64>(&[1], &[i64::MAX]);
    test.run();
}

// ReductionOpTest.ReduceMean_int32_LargeValues_NoOverflow
#[test]
fn reduce_mean_int32_large_values_no_overflow() {
    let mut test = OpTester::with_opset("ReduceMean", 18);
    let big: i32 = 2000000000;
    test.add_input::<i32>(&[3], &[big, big, big]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[big]);
    test.run();
}

// ReductionOpTest.ReduceMean_int64_LargeValues_NoOverflow
#[test]
fn reduce_mean_int64_large_values_no_overflow() {
    let mut test = OpTester::with_opset("ReduceMean", 18);
    let big: i64 = 4000000000000000000;
    test.add_input::<i64>(&[3], &[big, big, big]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i64>(&[1], &[big]);
    test.run();
}

// ReductionOpTest.ReduceProd_int32_Overflow_Saturates
#[test]
fn reduce_prod_int32_overflow_saturates() {
    let mut test = OpTester::with_opset("ReduceProd", 18);
    test.add_input::<i32>(&[3], &[100000, 100000, 100000]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceProd_int32_NegativeOverflow_Saturates
#[test]
fn reduce_prod_int32_negative_overflow_saturates() {
    let mut test = OpTester::with_opset("ReduceProd", 18);
    test.add_input::<i32>(&[3], &[-100000, 100000, 100000]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[i32::MIN]);
    test.run();
}

// ReductionOpTest.ReduceSumSquare_int32_Overflow_Saturates
#[test]
fn reduce_sum_square_int32_overflow_saturates() {
    let mut test = OpTester::with_opset("ReduceSumSquare", 18);
    test.add_input::<i32>(&[2], &[50000, 50000]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_int32_Saturation
#[test]
fn reduce_log_sum_exp_int32_saturation() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    let big: i32 = i32::MAX;
    test.add_input::<i32>(&[3], &[big, big, big]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceLogSumExp_int32_NormalCase
#[test]
fn reduce_log_sum_exp_int32_normal_case() {
    let mut test = OpTester::with_opset("ReduceLogSumExp", 18);
    test.add_input::<i32>(&[3], &[5, 5, 3]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1], &[5]);
    test.run();
}

// ReductionOpTest.ReduceMax_int32_EmptySet
#[test]
fn reduce_max_int32_empty_set() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[0, 3], &[]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1, 3], &[i32::MIN, i32::MIN, i32::MIN]);
    test.run();
}

// ReductionOpTest.ReduceMin_int32_EmptySet
#[test]
fn reduce_min_int32_empty_set() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i32>(&[0, 3], &[]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i32>(&[1, 3], &[i32::MAX, i32::MAX, i32::MAX]);
    test.run();
}

// ReductionOpTest.ReduceMax_int64_EmptySet
#[test]
fn reduce_max_int64_empty_set() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[0, 2], &[]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i64>(&[1, 2], &[i64::MIN, i64::MIN]);
    test.run();
}

// ReductionOpTest.ReduceMin_int64_EmptySet
#[test]
fn reduce_min_int64_empty_set() {
    let mut test = OpTester::with_opset("ReduceMin", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<i64>(&[0, 2], &[]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<i64>(&[1, 2], &[i64::MAX, i64::MAX]);
    test.run();
}

// ReductionOpTest.ReduceSum_EmptySet_DefaultAxes_KeepDims
#[test]
fn reduce_sum_empty_set_default_axes_keep_dims() {
    let mut test = OpTester::with_opset("ReduceSum", 13);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[3, 0, 2], &[]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 1, 1], &[0.0]);
    test.run();
}

// ReductionOpTest.ReduceMax_EmptySet_DefaultAxes_KeepDims
#[test]
fn reduce_max_empty_set_default_axes_keep_dims() {
    let mut test = OpTester::with_opset("ReduceMax", 20);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[2, 0, 3], &[]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 1, 1], &[-f32::INFINITY]);
    test.run();
}

// ReductionOpTest.ReduceProd_EmptySet_DefaultAxes_KeepDims
#[test]
fn reduce_prod_empty_set_default_axes_keep_dims() {
    let mut test = OpTester::with_opset("ReduceProd", 18);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[2, 0], &[]);
    test.add_input_initializer::<i64>(&[0], &[], true);
    test.add_output::<f32>(&[1, 1], &[1.0]);
    test.run();
}

// EigenMax and EigenSum check the original's matrix library, not a kernel: they have no counterpart here.

/// The original's `test_apex_reduce_sum(m, n)`: ReduceSum over the first axis of `m` rows of `n` values drawn from
/// `std::default_random_engine(0)` in [0, 1) and divided by `m`, against their sums added row by row in float.
fn test_apex_reduce_sum(m: usize, n: usize) {
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    let mut random = RandomValueGenerator::new(0);
    let x: Vec<f32> = random.uniform(m * n, 0.0, 1.0).into_iter().map(|v| v / m as f32).collect();
    let mut y = vec![0.0f32; n];
    for row in x.chunks(n) {
        for (s, &v) in y.iter_mut().zip(row) {
            *s += v;
        }
    }
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_ints("axes", &[0]);
    test.add_input::<f32>(&[m, n], &x);
    test.add_output::<f32>(&[n], &y);
    test.run();
}

// ReductionOpTest.ReduceSum_apex_matrix_large
#[test]
fn reduce_sum_apex_matrix_large() {
    let threshold = 32768;
    let mut cases = Sample::small(APEX_MIRI_STRIDE, APEX_MIRI_ELEMENTS);
    let mut m = 1;
    while m < 2049 {
        let mut n = 2;
        while n < 2049 {
            if m * n <= threshold {
                for extra in [0, 1, 3, 5, 23, 47, 97] {
                    if cases.runs((m + extra) * n) {
                        test_apex_reduce_sum(m + extra, n);
                    }
                }
            }
            n *= 8;
        }
        m *= 8;
    }
    assert_eq!(cases.offered(), 91);
}

// ReductionOpTest.ReduceSum_apex_bert
#[test]
fn reduce_sum_apex_bert() {
    let cases = [(6 * 128, 128), (8 * 128, 128), (6 * 384, 128), (8 * 384, 128)];
    for (m, n) in sample(cases, FIRST_CASE) {
        test_apex_reduce_sum(size(m, APEX_MIRI_ROWS), n);
    }
}

// ReductionOpTest.ReduceSum_batch_by_two
#[test]
fn reduce_sum_batch_by_two() {
    for i in sample(1..128, APEX_MIRI_STRIDE * 4) {
        test_apex_reduce_sum(i, 2);
    }
}

// ReductionOpTest.ReduceSum_batch_by_seq_by_128
#[test]
fn reduce_sum_batch_by_seq_by_128() {
    let mut cases = Sample::new(FIRST_CASE);
    for i in 1..16 {
        for (m, n) in [(128, 128), (512, 128), (128, 768), (512, 768), (128, 1024), (512, 1024)] {
            if cases.next() {
                test_apex_reduce_sum(size(i * m, APEX_MIRI_ROWS), n);
            }
        }
    }
    assert_eq!(cases.offered(), 90);
}

// ReductionOpTest.ReduceSum_bert_selected_batch_size
#[test]
fn reduce_sum_bert_selected_batch_size() {
    for m in sample([85 * 128, 86 * 128], FIRST_CASE) {
        test_apex_reduce_sum(size(m, APEX_MIRI_ROWS), 768);
    }
}

// ReductionOpTest.ReduceSum_apex_more
#[test]
fn reduce_sum_apex_more() {
    let mut cases = Sample::new(APEX_MIRI_STRIDE * 7);
    for m in 1..16 {
        for n in 1..16 {
            if cases.next() {
                test_apex_reduce_sum(2 * m, 2 * n);
            }
        }
    }
    assert_eq!(cases.offered(), 225);
}

/// The original's `ArgMax_float_first_index_random` and `ArgMin_float_first_index_random`: eight places of 64Ki zeros
/// (1Ki under Miri) set to `extreme` (the original draws them from a random device; here from a fixed seed), and the
/// first of them expected.
fn first_index_random(op: &'static str, opset: i64, extreme: f32) {
    let vector_size = size(64 * 1024, 1024);
    let mut test = OpTester::with_opset(op, opset);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("keepdims", 1);
    test.add_attribute_int("select_last_index", 0);
    let mut data = vec![0.0f32; vector_size];
    let mut rand = ClockRand::new(vector_size as u64);
    let mut first = usize::MAX;
    for _ in 0..8 {
        let index = rand.next() as usize % vector_size;
        data[index] = extreme;
        first = first.min(index);
    }
    test.add_input::<f32>(&[vector_size], &data);
    test.add_output::<i64>(&[1], &[first as i64]);
    test.run();
}

// ReductionOpTest.ArgMax_float_first_index_random
#[test]
fn arg_max_float_first_index_random() {
    first_index_random("ArgMax", 12, f32::INFINITY);
}

// ReductionOpTest.ArgMin_float_first_index_random
#[test]
fn arg_min_float_first_index_random() {
    first_index_random("ArgMin", 13, f32::NEG_INFINITY);
}

// ReductionOpTest.ReduceDimWithZero1: all axes reduced with keepdims, the 0 dimension gives the sum 0.
#[test]
fn reduce_dim_with_zero1() {
    let mut test = OpTester::with_opset("ReduceSum", 10);
    test.add_attribute_int("keepdims", 1);
    test.add_input::<f32>(&[3, 0, 2], &[]);
    test.add_output::<f32>(&[1, 1, 1], &[0.0]);
    test.run();
}

// ReductionOpTest.ReduceDimWithZero2: all axes reduced without keepdims, a scalar 0.
#[test]
fn reduce_dim_with_zero2() {
    let mut test = OpTester::with_opset("ReduceSum", 10);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[3, 0, 2], &[]);
    test.add_output::<f32>(&[], &[0.0]);
    test.run();
}

// ReductionOpTest.ReduceSum_ReduceDimWithZero3: a non-zero dimension reduced without keepdims.
#[test]
fn reduce_sum_reduce_dim_with_zero3() {
    let mut test = OpTester::with_opset("ReduceSum", 10);
    test.add_attribute_int("keepdims", 0);
    test.add_attribute_ints("axes", &[2]);
    test.add_input::<f32>(&[3, 0, 2], &[]);
    test.add_output::<f32>(&[3, 0], &[]);
    test.run();
}

/// The input of the original's `*_RK_parallel` tests, `rows` by 32: 1 + (i mod 17) / 17 in float.
fn rk_parallel_input(rows: usize) -> Vec<f32> {
    (0..rows * 32).map(|i| 1.0 + (i % 17) as f32 / 17.0).collect()
}

/// ReduceMax, ReduceMin or ReduceSum over the first axis of 2048 by 32 (16 rows under Miri), against `fold` from
/// `start` column by column.
fn rk_parallel(op: &'static str, start: f32, fold: fn(f32, f32) -> f32) {
    let rows = size(2048, 16);
    let x = rk_parallel_input(rows);
    let expected: Vec<f32> =
        (0..32).map(|i| (0..rows).fold(start, |acc, j| fold(acc, x[i + j * 32]))).collect();
    let mut test = OpTester::with_opset(op, ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[rows, 32], &x);
    test.add_output::<f32>(&[32], &expected);
    test.run();
}

// ReductionOpTest.ReduceMax_RK_parallel
#[test]
fn reduce_max_rk_parallel() {
    rk_parallel("ReduceMax", 0.0, f32::max);
}

// ReductionOpTest.ReduceMin_RK_parallel
#[test]
fn reduce_min_rk_parallel() {
    rk_parallel("ReduceMin", 10.0, f32::min);
}

// ReductionOpTest.ReduceSum_RK_parallel
#[test]
fn reduce_sum_rk_parallel() {
    rk_parallel("ReduceSum", 0.0, |a, b| a + b);
}

// ReductionOpTest.ReduceSum_KRK_parallel
#[test]
fn reduce_sum_krk_parallel() {
    let x: Vec<f32> = (0..512).map(|i| i as f32).collect();
    let expected: Vec<f32> =
        (0..256).map(|o| x[(o / 2) * 4 + o % 2] + x[(o / 2) * 4 + 2 + o % 2]).collect();
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[1]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[128, 2, 2], &x);
    test.add_output::<f32>(&[128, 2], &expected);
    test.run();
}

// ReductionOpTest.ReduceSum_RKR_parallel_bigger
#[test]
fn reduce_sum_rkr_parallel_bigger() {
    let x: Vec<f32> = (0..512).map(|i| i as f32).collect();
    let expected: Vec<f32> = (0..128)
        .map(|j| {
            (0..2)
                .flat_map(|i| (0..2).map(move |k| (i, k)))
                .fold(0.0, |s, (i, k)| s + x[i * 256 + j * 2 + k])
        })
        .collect();
    let mut test = OpTester::with_opset("ReduceSum", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_ints("axes", &[0, 2]);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<f32>(&[2, 128, 2], &x);
    test.add_output::<f32>(&[128], &expected);
    test.run();
}

/// The arguments of `OptimizeShapeForFastReduce`: input shape, axes, keep_dims and noop_with_empty_axes.
type FastReduceCall<'a> = (&'a [i64], &'a [i64], bool, bool);
/// What it gives: the shape, the output shape and the axes.
type FastReduceShapes<'a> = (&'a [i64], &'a [i64], &'a [i64]);

/// The original's checks of `OptimizeShapeForFastReduce`: the kind, and the shapes and axes it gives.
fn check_fast_reduce(
    call: FastReduceCall<'_>,
    kind: FastReduceKind,
    expected: FastReduceShapes<'_>,
) {
    let (input, axes, keep_dims, noop_with_empty_axes) = call;
    let (fast_shape, fast_output_shape, fast_axes) = expected;
    let got = optimize_shape_for_fast_reduce(input, axes, keep_dims, noop_with_empty_axes);
    assert_eq!(got.kind, kind, "{input:?} {axes:?}");
    assert_eq!(got.shape, fast_shape, "{input:?} {axes:?}");
    assert_eq!(got.output_shape, fast_output_shape, "{input:?} {axes:?}");
    assert_eq!(got.axes, fast_axes, "{input:?} {axes:?}");
}

// ReductionOpTest.OptimizeShapeForFastReduce_ReduceDimWithZero1
#[test]
fn optimize_shape_for_fast_reduce_reduce_dim_with_zero1() {
    check_fast_reduce(
        (&[3, 0, 2], &[], true, false),
        FastReduceKind::Empty,
        (&[], &[1, 0, 1], &[]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_ReduceDimWithScalarInputAxesPresent
#[test]
fn optimize_shape_for_fast_reduce_reduce_dim_with_scalar_input_axes_present() {
    check_fast_reduce((&[], &[1, 2, 3], true, false), FastReduceKind::Empty, (&[], &[], &[]));
}

// ReductionOpTest.OptimizeShapeForFastReduce_ReduceDimWithZero1b
#[test]
fn optimize_shape_for_fast_reduce_reduce_dim_with_zero1b() {
    check_fast_reduce(
        (&[3, 0, 2], &[1], true, false),
        FastReduceKind::Empty,
        (&[], &[3, 0, 2], &[]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_ReduceDimWithZero2
#[test]
fn optimize_shape_for_fast_reduce_reduce_dim_with_zero2() {
    check_fast_reduce((&[3, 0, 2], &[], false, false), FastReduceKind::Empty, (&[], &[], &[]));
}

// ReductionOpTest.OptimizeShapeForFastReduce_ReduceDimWithZero3
#[test]
fn optimize_shape_for_fast_reduce_reduce_dim_with_zero3() {
    check_fast_reduce(
        (&[3, 0, 2], &[2], false, false),
        FastReduceKind::Kr,
        (&[0, 2], &[3, 0], &[1]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_R_K
#[test]
fn optimize_shape_for_fast_reduce_r_k() {
    check_fast_reduce((&[10], &[0], true, false), FastReduceKind::R, (&[10], &[1], &[0]));
    check_fast_reduce(
        (&[10, 11], &[0, 1], true, false),
        FastReduceKind::R,
        (&[110], &[1, 1], &[0]),
    );
    check_fast_reduce((&[10], &[0], false, false), FastReduceKind::R, (&[10], &[], &[0]));
    check_fast_reduce((&[10, 11], &[0, 1], false, false), FastReduceKind::R, (&[110], &[], &[0]));
}

// ReductionOpTest.OptimizeShapeForFastReduce_R_empty
#[test]
fn optimize_shape_for_fast_reduce_r_empty() {
    check_fast_reduce((&[10], &[], true, false), FastReduceKind::R, (&[10], &[1], &[0]));
    check_fast_reduce((&[10, 11], &[], true, false), FastReduceKind::R, (&[110], &[1, 1], &[0]));
    check_fast_reduce((&[10], &[], false, false), FastReduceKind::R, (&[10], &[], &[0]));
    check_fast_reduce((&[10, 11], &[], false, false), FastReduceKind::R, (&[110], &[], &[0]));
}

// ReductionOpTest.OptimizeShapeForFastReduce_K_empty
#[test]
fn optimize_shape_for_fast_reduce_k_empty() {
    check_fast_reduce((&[10], &[], true, true), FastReduceKind::K, (&[10], &[10], &[]));
    check_fast_reduce((&[10, 11], &[], true, true), FastReduceKind::K, (&[110], &[10, 11], &[]));
    check_fast_reduce((&[10], &[], false, true), FastReduceKind::K, (&[10], &[10], &[]));
    check_fast_reduce((&[10, 11], &[], false, true), FastReduceKind::K, (&[110], &[10, 11], &[]));
}

// ReductionOpTest.OptimizeShapeForFastReduce_KR
#[test]
fn optimize_shape_for_fast_reduce_kr() {
    check_fast_reduce(
        (&[10, 11], &[1], true, false),
        FastReduceKind::Kr,
        (&[10, 11], &[10, 1], &[1]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[1, 2], true, false),
        FastReduceKind::Kr,
        (&[9, 110], &[9, 1, 1], &[1]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[2], true, false),
        FastReduceKind::Kr,
        (&[90, 11], &[9, 10, 1], &[1]),
    );
    check_fast_reduce(
        (&[10, 11], &[1], false, false),
        FastReduceKind::Kr,
        (&[10, 11], &[10], &[1]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[1, 2], false, false),
        FastReduceKind::Kr,
        (&[9, 110], &[9], &[1]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[2], false, false),
        FastReduceKind::Kr,
        (&[90, 11], &[9, 10], &[1]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_KR_neg
#[test]
fn optimize_shape_for_fast_reduce_kr_neg() {
    check_fast_reduce(
        (&[10, 11], &[-1], true, false),
        FastReduceKind::Kr,
        (&[10, 11], &[10, 1], &[1]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_RK
#[test]
fn optimize_shape_for_fast_reduce_rk() {
    check_fast_reduce(
        (&[10, 11], &[0], true, false),
        FastReduceKind::Rk,
        (&[10, 11], &[1, 11], &[0]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[0, 1], true, false),
        FastReduceKind::Rk,
        (&[90, 11], &[1, 1, 11], &[0]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[0], true, false),
        FastReduceKind::Rk,
        (&[9, 110], &[1, 10, 11], &[0]),
    );
    check_fast_reduce(
        (&[10, 11], &[0], false, false),
        FastReduceKind::Rk,
        (&[10, 11], &[11], &[0]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[0, 1], false, false),
        FastReduceKind::Rk,
        (&[90, 11], &[11], &[0]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[0], false, false),
        FastReduceKind::Rk,
        (&[9, 110], &[10, 11], &[0]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_KRK
#[test]
fn optimize_shape_for_fast_reduce_krk() {
    check_fast_reduce(
        (&[9, 10, 11], &[1], true, false),
        FastReduceKind::Krk,
        (&[9, 10, 11], &[9, 1, 11], &[1]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[1, 2], true, false),
        FastReduceKind::Krk,
        (&[7, 90, 11], &[7, 1, 1, 11], &[1]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[1], true, false),
        FastReduceKind::Krk,
        (&[7, 9, 110], &[7, 1, 10, 11], &[1]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[2], true, false),
        FastReduceKind::Krk,
        (&[63, 10, 11], &[7, 9, 1, 11], &[1]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[1], false, false),
        FastReduceKind::Krk,
        (&[9, 10, 11], &[9, 11], &[1]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[1, 2], false, false),
        FastReduceKind::Krk,
        (&[7, 90, 11], &[7, 11], &[1]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[1], false, false),
        FastReduceKind::Krk,
        (&[7, 9, 110], &[7, 10, 11], &[1]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[2], false, false),
        FastReduceKind::Krk,
        (&[63, 10, 11], &[7, 9, 11], &[1]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_RKR
#[test]
fn optimize_shape_for_fast_reduce_rkr() {
    check_fast_reduce(
        (&[9, 10, 11], &[0, 2], true, false),
        FastReduceKind::Rkr,
        (&[9, 10, 11], &[1, 10, 1], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[0, 3], true, false),
        FastReduceKind::Rkr,
        (&[7, 90, 11], &[1, 9, 10, 1], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[0, 2, 3], true, false),
        FastReduceKind::Rkr,
        (&[7, 9, 110], &[1, 9, 1, 1], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[0, 1, 3], true, false),
        FastReduceKind::Rkr,
        (&[63, 10, 11], &[1, 1, 10, 1], &[0, 2]),
    );
    check_fast_reduce(
        (&[9, 10, 11], &[0, 2], false, false),
        FastReduceKind::Rkr,
        (&[9, 10, 11], &[10], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[0, 3], false, false),
        FastReduceKind::Rkr,
        (&[7, 90, 11], &[9, 10], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[0, 2, 3], false, false),
        FastReduceKind::Rkr,
        (&[7, 9, 110], &[9], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[0, 1, 3], false, false),
        FastReduceKind::Rkr,
        (&[63, 10, 11], &[10], &[0, 2]),
    );
}

// ReductionOpTest.OptimizeShapeForFastReduce_NONE
#[test]
fn optimize_shape_for_fast_reduce_none() {
    check_fast_reduce(
        (&[7, 9, 10, 11], &[0, 2], false, false),
        FastReduceKind::None,
        (&[7, 9, 10, 11], &[9, 11], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11], &[1, 3], true, false),
        FastReduceKind::None,
        (&[7, 9, 10, 11], &[7, 1, 10, 1], &[1, 3]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11, 2, 3, 4, 6], &[0, 1, 4, 5], false, false),
        FastReduceKind::None,
        (&[63, 110, 6, 24], &[10, 11, 4, 6], &[0, 2]),
    );
    check_fast_reduce(
        (&[7, 9, 10, 11, 2, 3, 4, 6], &[0, 1, 4, 5], true, false),
        FastReduceKind::None,
        (&[63, 110, 6, 24], &[1, 1, 10, 11, 1, 1, 4, 6], &[0, 2]),
    );
}
