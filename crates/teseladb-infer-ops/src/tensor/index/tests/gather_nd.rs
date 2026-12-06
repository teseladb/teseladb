// Origin: b435c35f37d2d829df6657415bf3a7a063d014667d15a3ab0d800b8d0078eb2c
//! The original's tests of `test/providers/cpu/tensor/gather_nd_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): GatherND_slice_half, string.
//! Out with their domain (the original's contrib operators, outside the standard domain): ContribOpInt32Indices, bool,
//! double, float, int16_t, int64_t, int8_t, uint32_t.

use crate::tests::support::{OpTester, value_range};

// GatherNDOpTest.GatherND_slice_float_default_batch_dims
#[test]
fn gather_nd_slice_float_default_batch_dims() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<f32>(&[2, 3, 4], &value_range::<f32>(24, 1.0, 1.0));
    test.add_input::<i64>(&[3, 2, 2], &[0, 1, 0, 2, 1, 0, 0, 0, 1, 1, 1, 2]);
    test.add_output::<f32>(
        &[3, 2, 4],
        &[
            5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 1.0, 2.0, 3.0, 4.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.run();
}

// GatherNDOpTest.GatherND_slice_float_batch_dims_zero
#[test]
fn gather_nd_slice_float_batch_dims_zero() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 0);
    test.add_input::<f32>(&[2, 3, 4], &value_range::<f32>(24, 1.0, 1.0));
    test.add_input::<i64>(&[3, 2, 2], &[0, 1, 0, 2, 1, 0, 0, 0, 1, 1, 1, 2]);
    test.add_output::<f32>(
        &[3, 2, 4],
        &[
            5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 1.0, 2.0, 3.0, 4.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.run();
}

// GatherNDOpTest.GatherND_slice_float_batch_dims_one_1
#[test]
fn gather_nd_slice_float_batch_dims_one_1() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f32>(&[2, 3, 4], &value_range::<f32>(24, 1.0, 1.0));
    test.add_input::<i64>(&[2, 2, 2], &[0, 1, 0, 2, 1, 0, 0, 0]);
    test.add_output::<f32>(&[2, 2], &[2.0, 3.0, 17.0, 13.0]);
    test.run();
}

// GatherNDOpTest.GatherND_slice_float_batch_dims_one_2
#[test]
fn gather_nd_slice_float_batch_dims_one_2() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f32>(&[2, 2, 2], &value_range::<f32>(8, 0.0, 0.1));
    test.add_input::<i64>(&[2, 1], &[1, 0]);
    test.add_output::<f32>(&[2, 2], &[0.2, 0.3, 0.4, 0.5]);
    test.run();
}

// GatherNDOpTest.GatherND_slice_float_batch_dims_one_3
#[test]
fn gather_nd_slice_float_batch_dims_one_3() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f32>(&[2, 2, 2], &value_range::<f32>(8, 0.0, 0.1));
    test.add_input::<i64>(&[2, 1, 2], &[1, 0, 0, 1]);
    test.add_output::<f32>(&[2, 1], &[0.2, 0.5]);
    test.run();
}

// GatherNDOpTest.GatherND_slice_float_batch_dims_two
#[test]
fn gather_nd_slice_float_batch_dims_two() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 2);
    test.add_input::<f32>(&[2, 1, 3, 5], &value_range::<f32>(30, 0.0, 0.1));
    test.add_input::<i64>(&[2, 1, 3, 2], &[0, 0, 0, 1, 1, 0, 1, 1, 0, 4, 2, 4]);
    test.add_output::<f32>(&[2, 1, 3], &[0.0, 0.1, 0.5, 2.1, 1.9, 2.9]);
    test.run();
}

// GatherNDOpTest.GatherND_negative_slice_float_batch_dims_one
#[test]
fn gather_nd_negative_slice_float_batch_dims_one() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f32>(&[2, 3, 4], &value_range::<f32>(24, 1.0, 1.0));
    test.add_input::<i64>(&[2, 2, 2], &[0, -3, -1, 2, -1, 0, 0, -2]);
    test.add_output::<f32>(&[2, 2], &[2.0, 11.0, 21.0, 15.0]);
    test.run();
}

// GatherNDOpTest.GatherND_negative_slice_float_batch_dims_two
#[test]
fn gather_nd_negative_slice_float_batch_dims_two() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 2);
    test.add_input::<f32>(&[2, 1, 3, 5], &value_range::<f32>(30, 0.0, 0.1));
    test.add_input::<i64>(&[2, 1, 3, 2], &[0, -5, -3, 1, -2, 0, -2, -4, 0, -1, 2, -1]);
    test.add_output::<f32>(&[2, 1, 3], &[0.0, 0.1, 0.5, 2.1, 1.9, 2.9]);
    test.run();
}

// GatherNDOpTest.GatherND_slice_double_batch_dims_one_1
#[test]
fn gather_nd_slice_double_batch_dims_one_1() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f64>(&[2, 2, 2], &value_range::<f64>(8, 0.0, 0.1));
    test.add_input::<i64>(&[2, 1, 1], &[1, 0]);
    test.add_output::<f64>(&[2, 1, 2], &[(0.2f32 as f64), (0.3f32 as f64), (0.4f32 as f64), 0.5]);
    test.run();
}

// GatherNDOpTest.GatherND_slice_double_default_batch_dims
#[test]
fn gather_nd_slice_double_default_batch_dims() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<f64>(&[2, 2], &[0.0, (0.1f32 as f64), (0.2f32 as f64), (0.3f32 as f64)]);
    test.add_input::<i64>(&[2, 1], &[1, 0]);
    test.add_output::<f64>(&[2, 2], &[(0.2f32 as f64), (0.3f32 as f64), 0.0, (0.1f32 as f64)]);
    test.run();
}

// GatherNDOpTest.GatherND_slice_double_batch_dims_one_2
#[test]
fn gather_nd_slice_double_batch_dims_one_2() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f64>(&[2, 2, 2], &value_range::<f64>(8, 0.0, 0.1));
    test.add_input::<i64>(&[2, 1, 1], &[1, 0]);
    test.add_output::<f64>(&[2, 1, 2], &[(0.2f32 as f64), (0.3f32 as f64), (0.4f32 as f64), 0.5]);
    test.run();
}

// GatherNDOpTest.GatherND_batch_dims_of_2
#[test]
fn gather_nd_batch_dims_of_2() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 2);
    test.add_input::<i32>(&[2, 2, 2, 2, 3], &value_range::<i32>(48, 0, 1));
    test.add_input::<i64>(&[2, 2, 1, 2], &[0, 0, 1, 0, 1, 1, 0, 1]);
    test.add_output::<i32>(&[2, 2, 1, 3], &[0, 1, 2, 18, 19, 20, 33, 34, 35, 39, 40, 41]);
    test.run();
}

// GatherNDOpTest.GatherND_slice_int64_t
#[test]
fn gather_nd_slice_int64_t() {
    let mut test = OpTester::with_opset("GatherND", 12);
    let data: Vec<i64> = vec![0, 1, 2, 3];
    let outputs: Vec<i64> = vec![2, 3, 0, 1];
    test.add_input::<i64>(&[2, 2], &data);
    test.add_input::<i64>(&[2, 1], &[1, 0]);
    test.add_output::<i64>(&[2, 2], &outputs);
    test.run();
}

// GatherNDOpTest.GatherND_batch_dims_mismatch_error
#[test]
fn gather_nd_batch_dims_mismatch_error() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f32>(&[3, 3], &[0.0, 1.0, 2.0, 1.0e1, 11.0, 12.0, 2.0e1, 21.0, 22.0]);
    test.add_input::<i64>(&[2, 1], &[1, 2]);
    test.add_output::<f32>(&[2], &[0.0, 0.0]);
    test.run_expect_failure(
        "GatherND: indices batch size (2) is not divisible by input batch size (3)",
    );
}

// GatherNDOpTest.GatherND_zero_batch_dims_error
#[test]
fn gather_nd_zero_batch_dims_error() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_attribute_int("batch_dims", 1);
    test.add_input::<f32>(&[0, 3], &[]);
    test.add_input::<i64>(&[2, 1], &[1, 2]);
    test.add_output::<f32>(&[2], &[0.0, 0.0]);
    test.run_expect_failure("GatherND: input tensor batch dimensions cannot be zero");
}

// GatherNDOpTest.GatherND_zero_dim_error
#[test]
fn gather_nd_zero_dim_error() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_input::<f32>(&[2, 0, 3], &[]);
    test.add_input::<i64>(&[1, 2], &[0, 0]);
    test.add_output::<f32>(&[1, 3], &[0.0, 0.0, 0.0]);
    test.run_expect_failure("invalid index found, index = 0");
}

// GatherNDOpTest.GatherND_runtime_scalar_indices_error (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn gather_nd_runtime_scalar_indices_error() {
    let mut test = OpTester::with_opset("GatherND", 12);
    test.add_shape_to_tensor_data(false);
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<i64>(&[], &[0]);
    test.add_output::<f32>(&[], &[0.0]);
    test.run_expect_failure("indices tensor must has rank larger than 0");
}
