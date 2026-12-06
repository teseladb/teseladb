// Origin: 95db50b59df453442c6634ba34e740d3611e3f233c6f4efba315021574eb1868
//! The original's tests of `test/providers/cpu/tensor/gather_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor):
//! Gather_axis1_indices2d_string.

use crate::tests::miri_sample::size;
use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester};

fn test_gather_axis1_indices2_d_int_data_i64() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<i64>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<i64>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

fn test_gather_axis1_indices2_d_int_data_u64() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<u64>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<u64>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

fn test_gather_axis1_indices2_d_int_data_i32() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<i32>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<i32>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

fn test_gather_axis1_indices2_d_int_data_u32() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<u32>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<u32>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

fn test_gather_axis1_indices2_d_int_data_i16() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<i16>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<i16>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

fn test_gather_axis1_indices2_d_int_data_u16() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<u16>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<u16>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

fn test_gather_axis1_indices2_d_int_data_i8() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<i8>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<i8>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

// GatherOpTest.Gather_invalid_axis
#[test]
fn gather_invalid_axis() {
    let run_test = |indices_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("axis", -10);
        test.add_input::<f32>(
            &[2, 3, 4],
            &[
                0.0, 0.1, 0.2, 0.3, 1.0, 1.1, 1.2, 1.3, 2.0, 2.1, 2.2, 2.3, 1.0e1, 10.1, 10.2,
                10.3, 11.0, 11.1, 11.2, 11.3, 12.0, 12.1, 12.2, 12.3,
            ],
        );
        test.add_input_initializer::<i64>(&[1], &[1], indices_is_initializer);
        test.add_output::<f32>(
            &[1, 3, 4],
            &[1.0e1, 10.1, 10.2, 10.3, 11.0, 11.1, 11.2, 11.3, 12.0, 12.1, 12.2, 12.3],
        );
        test.run_expect_failure("axis must be in [-r, r-1]");
    };
    run_test(false);
    run_test(true);
}

// GatherOpTest.Gather_invalid_index_cpu
#[test]
fn gather_invalid_index_cpu() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(
        &[3, 4],
        &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0],
    );
    test.add_input::<i32>(&[3], &[0, 1, 1000]);
    test.add_output::<f32>(&[1], &[1.0]);
    test.run_expect_failure(
        "indices element out of data bounds, idx=1000 must be within the inclusive range [-3,2]",
    );
}

// GatherOpTest.Gather_axis1
#[test]
fn gather_axis1() {
    let run_test = |indices_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("axis", 1);
        test.add_input::<f32>(
            &[2, 3, 4],
            &[
                0.0, 0.1, 0.2, 0.3, 1.0, 1.1, 1.2, 1.3, 2.0, 2.1, 2.2, 2.3, 1.0e1, 10.1, 10.2,
                10.3, 11.0, 11.1, 11.2, 11.3, 12.0, 12.1, 12.2, 12.3,
            ],
        );
        test.add_input_initializer::<i64>(&[2], &[2, 0], indices_is_initializer);
        test.add_output::<f32>(
            &[2, 2, 4],
            &[
                2.0, 2.1, 2.2, 2.3, 0.0, 0.1, 0.2, 0.3, 12.0, 12.1, 12.2, 12.3, 1.0e1, 10.1, 10.2,
                10.3,
            ],
        );
        test.run();
    };
    run_test(false);
    run_test(true);
}

// GatherOpTest.Gather_axis2
#[test]
fn gather_axis2() {
    let run_test = |indices_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("axis", 2);
        test.add_input::<f32>(
            &[2, 3, 4],
            &[
                0.0, 0.1, 0.2, 0.3, 1.0, 1.1, 1.2, 1.3, 2.0, 2.1, 2.2, 2.3, 1.0e1, 10.1, 10.2,
                10.3, 11.0, 11.1, 11.2, 11.3, 12.0, 12.1, 12.2, 12.3,
            ],
        );
        test.add_input_initializer::<i64>(&[3], &[1, 0, 2], indices_is_initializer);
        test.add_output::<f32>(
            &[2, 3, 3],
            &[
                0.1, 0.0, 0.2, 1.1, 1.0, 1.2, 2.1, 2.0, 2.2, 10.1, 1.0e1, 10.2, 11.1, 11.0, 11.2,
                12.1, 12.0, 12.2,
            ],
        );
        test.run();
    };
    run_test(false);
    run_test(true);
}

// GatherOpTest.Gather_axis0_indices2d
#[test]
fn gather_axis0_indices2d() {
    let run_test = |indices_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("axis", 0);
        test.add_input::<f32>(&[3, 3], &[0.0, 0.1, 0.2, 1.0, 1.1, 1.2, 2.0, 2.1, 2.2]);
        test.add_input_initializer::<i64>(&[2, 2], &[1, 0, 2, 1], indices_is_initializer);
        test.add_output::<f32>(
            &[2, 2, 3],
            &[1.0, 1.1, 1.2, 0.0, 0.1, 0.2, 2.0, 2.1, 2.2, 1.0, 1.1, 1.2],
        );
        test.run();
    };
    run_test(false);
    run_test(true);
}

// GatherOpTest.Gather_axis1_indices2d_int64
#[test]
fn gather_axis1_indices2d_int64() {
    test_gather_axis1_indices2_d_int_data_i64();
}

// GatherOpTest.Gather_axis1_indices2d_uint64
#[test]
fn gather_axis1_indices2d_uint64() {
    test_gather_axis1_indices2_d_int_data_u64();
}

// GatherOpTest.Gather_axis1_indices2d_int32
#[test]
fn gather_axis1_indices2d_int32() {
    test_gather_axis1_indices2_d_int_data_i32();
}

// GatherOpTest.Gather_axis1_indices2d_uint32
#[test]
fn gather_axis1_indices2d_uint32() {
    test_gather_axis1_indices2_d_int_data_u32();
}

// GatherOpTest.Gather_axis1_indices2d_int16
#[test]
fn gather_axis1_indices2d_int16() {
    test_gather_axis1_indices2_d_int_data_i16();
}

// GatherOpTest.Gather_axis1_indices2d_uint16
#[test]
fn gather_axis1_indices2d_uint16() {
    test_gather_axis1_indices2_d_int_data_u16();
}

// GatherOpTest.Gather_axis1_indices2d_int8
#[test]
fn gather_axis1_indices2d_int8() {
    test_gather_axis1_indices2_d_int_data_i8();
}

// GatherOpTest.Gather_axis1_indices2d_bool
#[test]
fn gather_axis1_indices2d_bool() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<bool>(&[3, 3], &[true, false, true, true, true, false, false, true, false]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<bool>(
        &[3, 2, 2],
        &[false, true, true, false, true, true, false, true, true, false, false, true],
    );
    test.run();
}

// GatherOpTest.Gather_axis1_indices2d_uint8
#[test]
fn gather_axis1_indices2d_uint8() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<u8>(&[3, 3], &[10, 20, 30, 40, 50, 60, 70, 80, 90]);
    test.add_input::<i32>(&[2, 2], &[1, 0, 2, 1]);
    test.add_output::<u8>(&[3, 2, 2], &[20, 10, 30, 20, 50, 40, 60, 50, 80, 70, 90, 80]);
    test.run();
}

// GatherOpTest.Gather_perf
#[test]
fn gather_perf() {
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    // 50000 rows of 100 and 800 indices, 10 rows and 8 indices under Miri.
    let (rows, picks) = (size(50000, 10), size(800, 8));
    let input: Vec<i32> = vec![1; rows * 100];
    let indices: Vec<i32> = vec![5; picks];
    let output: Vec<i32> = vec![1; picks * 100];
    test.add_input::<i32>(&[rows, 100], &input);
    test.add_input::<i32>(&[picks, 1], &indices);
    test.add_output::<i32>(&[picks, 1, 100], &output);
    test.run();
}

// GatherOpTest.Gather_axis1_neg_indices2d_int8
#[test]
fn gather_axis1_neg_indices2d_int8() {
    let mut test = OpTester::with_opset("Gather", 11);
    test.add_attribute_int("axis", 1);
    test.add_input::<i8>(&[3, 3], &[0, 1, 2, 10, 11, 12, 20, 21, 22]);
    test.add_input::<i32>(&[2, 2], &[-2, -3, -1, -2]);
    test.add_output::<i8>(&[3, 2, 2], &[1, 0, 2, 1, 11, 10, 12, 11, 21, 20, 22, 21]);
    test.run();
}

// GatherOpTest.Gather_axis0_scalar_indices
#[test]
fn gather_axis0_scalar_indices() {
    let run_test = |indices_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("axis", 0);
        test.add_input::<f32>(&[2, 2, 2], &[0.0, 0.01, 0.1, 0.11, 1.0, 1.01, 1.1, 1.11]);
        test.add_input_initializer::<i64>(&[], &[1], indices_is_initializer);
        test.add_output::<f32>(&[2, 2], &[1.0, 1.01, 1.1, 1.11]);
        test.run();
    };
    run_test(false);
    run_test(true);
}

// GatherOpTest.Gather_axis1_scalar_indices
#[test]
fn gather_axis1_scalar_indices() {
    let run_test = |indices_is_initializer: bool| {
        let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_int("axis", 1);
        test.add_input::<f32>(&[2, 2, 2], &[0.0, 0.01, 0.1, 0.11, 1.0, 1.01, 1.1, 1.11]);
        test.add_input_initializer::<i64>(&[], &[1], indices_is_initializer);
        test.add_output::<f32>(&[2, 2], &[0.1, 0.11, 1.1, 1.11]);
        test.run();
    };
    run_test(false);
    run_test(true);
}

// GatherOpTest.Gather_overflow_check: an output of 46341 by 46341 bytes, beyond 2^31 elements.
#[test]
fn gather_overflow_check() {
    // Past 2^31 output elements natively; under Miri the same gather of a few rows, its path without the size.
    let dim_val = size(46341, 3);
    let mut test = OpTester::with_opset("Gather", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_input::<u8>(&[dim_val, 2], &vec![1; dim_val * 2]);
    test.add_input::<i64>(&[dim_val], &vec![1; dim_val]);
    test.add_output::<u8>(&[dim_val, dim_val], &vec![1; dim_val * dim_val]);
    test.run();
}
