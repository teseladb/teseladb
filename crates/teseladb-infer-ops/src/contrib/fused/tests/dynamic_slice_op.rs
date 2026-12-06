// Origin: d66c266418140720b75e8c8a2ec7d017953a375dcb541b773e25fd668a2aeffa
//! The original's `dynamic_slice_op_test.cc`: DynamicSlice of version 1, the Slice of opset 10 with its bounds in
//! inputs. The original runs them at opset 1, below the executor's range of the standard domain: they run at its
//! lowest opset, where the same version 1 of the operator resolves.

use teseladb_infer::onnx::MIN_STANDARD_OPSET;

use crate::tests::support::OpTester;

// DynamicSliceTest.dynamic_slice_varied_types (its run of strings stays out with its type)
#[test]
fn dynamic_slice_varied_types() {
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(&[3, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    test.add_input::<i32>(&[2], &[1, 1]);
    test.add_input::<i32>(&[2], &[3, 3]);
    test.add_output::<i32>(&[2, 2], &[5, 6, 8, 9]);
    test.run();
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i64>(&[3, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    test.add_input::<i32>(&[2], &[1, 1]);
    test.add_input::<i32>(&[2], &[3, 3]);
    test.add_output::<i64>(&[2, 2], &[5, 6, 8, 9]);
    test.run();
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<f32>(&[3, 3], &[1.1, 2.2, 3.3, 4.4, 5.5, 6.6, 7.7, 8.8, 9.9]);
    test.add_input::<i32>(&[2], &[1, 1]);
    test.add_input::<i32>(&[2], &[3, 3]);
    test.add_output::<f32>(&[2, 2], &[5.5, 6.6, 8.8, 9.9]);
    test.run();
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<bool>(&[3, 3], &[false, true, false, false, false, false, true, false, true]);
    test.add_input::<i32>(&[2], &[1, 1]);
    test.add_input::<i32>(&[2], &[3, 3]);
    test.add_output::<bool>(&[2, 2], &[false, false, false, true]);
    test.run();
}

// DynamicSliceTest.dynamic_slice_with_axes
#[test]
fn dynamic_slice_with_axes() {
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(&[3, 3], &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
    test.add_input::<i32>(&[1], &[1]);
    test.add_input::<i32>(&[1], &[3]);
    test.add_input::<i32>(&[1], &[-1]);
    test.add_output::<i32>(&[3, 2], &[2, 3, 5, 6, 8, 9]);
    test.run();
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(
        &[3, 3, 3],
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27,
        ],
    );
    test.add_input::<i32>(&[1], &[1]);
    test.add_input::<i32>(&[1], &[2]);
    test.add_input::<i32>(&[1], &[2]);
    test.add_output::<i32>(&[3, 3, 1], &[2, 5, 8, 11, 14, 17, 20, 23, 26]);
    test.run();
}

// DynamicSliceTest.dynamic_slice_with_negative_axes
#[test]
fn dynamic_slice_with_negative_axes() {
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(
        &[3, 3, 3],
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27,
        ],
    );
    test.add_input::<i32>(&[1], &[1]);
    test.add_input::<i32>(&[1], &[-1]);
    test.add_input::<i32>(&[1], &[1]);
    test.add_output::<i32>(&[3, 1, 3], &[4, 5, 6, 13, 14, 15, 22, 23, 24]);
    test.run();
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(
        &[3, 3, 3],
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27,
        ],
    );
    test.add_input::<i32>(&[2], &[-3, 0]);
    test.add_input::<i32>(&[2], &[-1, 2]);
    test.add_input::<i32>(&[2], &[0, 2]);
    test.add_output::<i32>(&[2, 3, 2], &[1, 2, 4, 5, 7, 8, 10, 11, 13, 14, 16, 17]);
    test.run();
}

// DynamicSliceTest.dynamic_slice_ends_out_of_bounds
#[test]
fn dynamic_slice_ends_out_of_bounds() {
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(
        &[3, 3, 3],
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27,
        ],
    );
    test.add_input::<i32>(&[2], &[0, -2]);
    test.add_input::<i32>(&[2], &[2, 1000]);
    test.add_input::<i32>(&[2], &[1, 2]);
    test.add_output::<i32>(&[3, 2, 2], &[2, 3, 5, 6, 11, 12, 14, 15, 20, 21, 23, 24]);
    test.run();
}

// DynamicSliceTest.dynamic_slice_full_axes
#[test]
fn dynamic_slice_full_axes() {
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(
        &[3, 3, 3],
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27,
        ],
    );
    test.add_input::<i32>(&[3], &[0, 1, 1]);
    test.add_input::<i32>(&[3], &[1, 3, 2]);
    test.add_input::<i32>(&[3], &[0, 1, 2]);
    test.add_output::<i32>(&[1, 2, 1], &[5, 8]);
    test.run();
    let mut test = OpTester::with_opset("DynamicSlice", MIN_STANDARD_OPSET);
    test.add_input::<i32>(
        &[3, 3, 3],
        &[
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27,
        ],
    );
    test.add_input::<i32>(&[3], &[1, 0, 1]);
    test.add_input::<i32>(&[3], &[2, 1, 3]);
    test.add_input::<i32>(&[3], &[2, 0, 1]);
    test.add_output::<i32>(&[1, 2, 1], &[5, 8]);
    test.run();
}
