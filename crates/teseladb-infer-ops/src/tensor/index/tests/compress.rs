// Origin: 6eaf1befb29564b71c74a5e19e23f6aa56c619a7ecf6e4810d5fb08ee0c4021f
//! The original's tests of `test/providers/cpu/tensor/compress_op.test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): Compress0_string,
//! Compress_default_axis_string.

use crate::tests::support::OpTester;

// CompressTest.Compress0
#[test]
fn compress0() {
    let mut test = OpTester::with_opset("Compress", 9);
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(&[3, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<bool>(&[3], &[false, true, true]);
    test.add_output::<f32>(&[2, 2], &[3.0, 4.0, 5.0, 6.0]);
    test.run();
}

// CompressTest.Compress1
#[test]
fn compress1() {
    let mut test = OpTester::with_opset("Compress", 9);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[3, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<bool>(&[2], &[false, true]);
    test.add_output::<f32>(&[3, 1], &[2.0, 4.0, 6.0]);
    test.run();
}

// CompressTest.Compress_3dims
#[test]
fn compress_3dims() {
    let mut test = OpTester::with_opset("Compress", 9);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(
        &[2, 2, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input::<bool>(&[2], &[false, true]);
    test.add_output::<f32>(&[2, 1, 3], &[4.0, 5.0, 6.0, 1.0e1, 11.0, 12.0]);
    test.run();
}

// CompressTest.Compress_condition_all_false
#[test]
fn compress_condition_all_false() {
    let mut test = OpTester::with_opset("Compress", 9);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(
        &[2, 2, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input::<bool>(&[2], &[false, false]);
    test.add_output::<f32>(&[2, 0, 3], &[]);
    test.run();
}

// CompressTest.Compress_3dims_has_extra_condition
#[test]
fn compress_3dims_has_extra_condition() {
    let mut test = OpTester::with_opset("Compress", 9);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(
        &[2, 2, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input::<bool>(&[3], &[false, true, true]);
    test.add_output::<f32>(&[2, 1, 3], &[4.0, 5.0, 6.0, 1.0e1, 11.0, 12.0]);
    test.run();
}

// CompressTest.Compress_3dims_has_extra_input
#[test]
fn compress_3dims_has_extra_input() {
    let mut test = OpTester::with_opset("Compress", 9);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(
        &[2, 3, 3],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0,
        ],
    );
    test.add_input::<bool>(&[2], &[false, true]);
    test.add_output::<f32>(&[2, 1, 3], &[4.0, 5.0, 6.0, 13.0, 14.0, 15.0]);
    test.run();
}

// CompressTest.Compress_default_axis
#[test]
fn compress_default_axis() {
    let mut test = OpTester::with_opset("Compress", 9);
    test.add_input::<f32>(&[3, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<bool>(&[5], &[false, true, false, false, true]);
    test.add_output::<f32>(&[2], &[2.0, 5.0]);
    test.run();
}

// CompressTest.Compress_3dims_neg_axis
#[test]
fn compress_3dims_neg_axis() {
    let mut test = OpTester::with_opset("Compress", 11);
    test.add_attribute_int("axis", -2);
    test.add_input::<f32>(
        &[2, 2, 3],
        &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0],
    );
    test.add_input::<bool>(&[2], &[false, true]);
    test.add_output::<f32>(&[2, 1, 3], &[4.0, 5.0, 6.0, 1.0e1, 11.0, 12.0]);
    test.run();
}

// CompressTest.Compress_default_axis_issue_9247_cumulative_sum_overflow
#[test]
fn compress_default_axis_issue_9247_cumulative_sum_overflow() {
    let mut test = OpTester::with_opset("Compress", 9);
    // An input longer than 127, all of it selected.
    let elements = 150;
    let input: Vec<f32> = (0..elements).map(|i| i as f32).collect();
    test.add_input::<f32>(&[2, 75], &input);
    test.add_input::<bool>(&[elements], &vec![true; elements]);
    test.add_output::<f32>(&[elements], &input);
    test.run();
}
