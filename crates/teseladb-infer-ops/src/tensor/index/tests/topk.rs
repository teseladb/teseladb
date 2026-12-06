// Origin: 05e6996026306217b0e3602ef52fd102c9e0f63f4b72954a1f73cecc03a32553
//! The original's tests of `test/providers/cpu/math/topk_op_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use crate::tests::support::{ExpectResult, OpTester, dims};

macro_rules! run_test_f32 {
    ($op_set:expr, $k:expr, $input_vals:expr, $input_dimensions:expr, $expected_vals:expr, $expected_indices:expr, $expected_dimensions:expr, $axis:expr, $largest:expr, $sorted:expr, $expect_result:expr, $expected_err_str:expr) => {{
        let op_set: i64 = $op_set;
        let k: i64 = $k;
        let input_vals: &[f32] = $input_vals;
        let input_dimensions: &[i64] = $input_dimensions;
        let expected_vals: &[f32] = $expected_vals;
        let expected_indices: &[i64] = $expected_indices;
        let expected_dimensions: &[i64] = $expected_dimensions;
        let axis: i64 = $axis;
        let largest: i64 = $largest;
        let sorted: i64 = $sorted;
        let expect_result: ExpectResult = $expect_result;
        let expected_err_str: &'static str = $expected_err_str;
        let mut test = OpTester::with_opset("TopK", op_set);
        if axis != -1 {
            test.add_attribute_int("axis", axis);
        }
        if op_set <= 9 {
            test.add_attribute_int("k", k);
        }
        if op_set >= 11 && largest != 1 {
            test.add_attribute_int("largest", largest);
        }
        if op_set >= 11 && sorted != 1 {
            test.add_attribute_int("sorted", sorted);
        }
        test.add_input::<f32>(&dims(input_dimensions), input_vals);
        if op_set >= 10 {
            test.add_input::<i64>(&[1], &[k]);
        }
        if sorted == 1 {
            test.add_output::<f32>(&dims(expected_dimensions), expected_vals);
            test.add_output::<i64>(&dims(expected_dimensions), expected_indices);
        } else {
            test.add_output_sorted::<f32>(&dims(expected_dimensions), expected_vals);
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_indices);
        }
        test.run_as(expect_result, expected_err_str);
    }};
}

macro_rules! run_test_f64 {
    ($op_set:expr, $k:expr, $input_vals:expr, $input_dimensions:expr, $expected_vals:expr, $expected_indices:expr, $expected_dimensions:expr, $axis:expr, $largest:expr, $sorted:expr, $expect_result:expr, $expected_err_str:expr) => {{
        let op_set: i64 = $op_set;
        let k: i64 = $k;
        let input_vals: &[f64] = $input_vals;
        let input_dimensions: &[i64] = $input_dimensions;
        let expected_vals: &[f64] = $expected_vals;
        let expected_indices: &[i64] = $expected_indices;
        let expected_dimensions: &[i64] = $expected_dimensions;
        let axis: i64 = $axis;
        let largest: i64 = $largest;
        let sorted: i64 = $sorted;
        let expect_result: ExpectResult = $expect_result;
        let expected_err_str: &'static str = $expected_err_str;
        let mut test = OpTester::with_opset("TopK", op_set);
        if axis != -1 {
            test.add_attribute_int("axis", axis);
        }
        if op_set <= 9 {
            test.add_attribute_int("k", k);
        }
        if op_set >= 11 && largest != 1 {
            test.add_attribute_int("largest", largest);
        }
        if op_set >= 11 && sorted != 1 {
            test.add_attribute_int("sorted", sorted);
        }
        test.add_input::<f64>(&dims(input_dimensions), input_vals);
        if op_set >= 10 {
            test.add_input::<i64>(&[1], &[k]);
        }
        if sorted == 1 {
            test.add_output::<f64>(&dims(expected_dimensions), expected_vals);
            test.add_output::<i64>(&dims(expected_dimensions), expected_indices);
        } else {
            test.add_output_sorted::<f64>(&dims(expected_dimensions), expected_vals);
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_indices);
        }
        test.run_as(expect_result, expected_err_str);
    }};
}

fn top_0_default_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![];
    let expected_indices: Vec<i64> = vec![];
    let expected_dimensions: Vec<i64> = vec![2, 0];
    run_test_f32!(
        opset_version,
        0,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_0_default_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![];
    let expected_indices: Vec<i64> = vec![];
    let expected_dimensions: Vec<i64> = vec![2, 0];
    run_test_f64!(
        opset_version,
        0,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_1_default_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1];
    let axis: i64 = -1;
    run_test_f32!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_1_default_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![(0.4f32 as f64), (0.3f32 as f64)];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1];
    let axis: i64 = -1;
    run_test_f64!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_default_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.4, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3, 0.4, 0.3];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    let axis: i64 = -1;
    run_test_f32!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_default_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> =
        vec![(0.4f32 as f64), (0.3f32 as f64), (0.4f32 as f64), (0.3f32 as f64)];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    let axis: i64 = -1;
    run_test_f64!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_default_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.4, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3, 0.2, 0.4, 0.3, 0.2];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 2, 1, 3];
    let expected_dimensions: Vec<i64> = vec![2, 3];
    let axis: i64 = -1;
    run_test_f32!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_default_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![
        (0.4f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 2, 1, 3];
    let expected_dimensions: Vec<i64> = vec![2, 3];
    let axis: i64 = -1;
    run_test_f64!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_all_default_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3, 0.2, 0.1, 0.3, 0.3, 0.2, 0.1];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 0, 1, 2, 3, 0];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    let axis: i64 = -1;
    run_test_f32!(
        opset_version,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_all_default_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![
        (0.4f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.1f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 0, 1, 2, 3, 0];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    let axis: i64 = -1;
    run_test_f64!(
        opset_version,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_1_explicit_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![0.3, 0.4];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![1, 2];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_1_explicit_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![(0.3f32 as f64), (0.4f32 as f64)];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![1, 2];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_explicit_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.0, 1.0, 2.0, 11.0, 8.0, 5.0, 6.0, 7.0, 4.0, 9.0, 1.0e1, 3.0];
    let input_dimensions: Vec<i64> = vec![3, 4];
    let expected_vals: Vec<f32> = vec![8.0, 9.0, 1.0e1, 11.0, 4.0, 5.0, 6.0, 7.0];
    let expected_indices: Vec<i64> = vec![1, 2, 2, 0, 2, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_explicit_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![0.0, 1.0, 2.0, 11.0, 8.0, 5.0, 6.0, 7.0, 4.0, 9.0, 10.0, 3.0];
    let input_dimensions: Vec<i64> = vec![3, 4];
    let expected_vals: Vec<f64> = vec![8.0, 9.0, 10.0, 11.0, 4.0, 5.0, 6.0, 7.0];
    let expected_indices: Vec<i64> = vec![1, 2, 2, 0, 2, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_explicit_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![0.3, 0.4, 0.2, 0.3, 0.1, 0.3];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_explicit_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
        (0.3f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_all_explicit_axis_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![0.3, 0.4, 0.2, 0.3, 0.1, 0.3, 0.1, 0.2];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2, 2, 3];
    let expected_dimensions: Vec<i64> = vec![4, 2];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_all_explicit_axis_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
        (0.3f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.1f32 as f64),
        (0.2f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2, 2, 3];
    let expected_dimensions: Vec<i64> = vec![4, 2];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_all_explicit_axis_1_d_input_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![
        93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 285.0, 527.0, 862.0,
    ];
    let input_dimensions: Vec<i64> = vec![13];
    let expected_vals: Vec<f32> = vec![
        983.0, 978.0, 971.0, 862.0, 723.0, 695.0, 531.0, 527.0, 483.0, 285.0, 247.0, 242.0, 93.0,
    ];
    let expected_indices: Vec<i64> = vec![7, 3, 2, 12, 9, 1, 8, 11, 4, 10, 5, 6, 0];
    let expected_dimensions: Vec<i64> = vec![13];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        13,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_all_explicit_axis_1_d_input_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 285.0, 527.0, 862.0,
    ];
    let input_dimensions: Vec<i64> = vec![13];
    let expected_vals: Vec<f64> = vec![
        983.0, 978.0, 971.0, 862.0, 723.0, 695.0, 531.0, 527.0, 483.0, 285.0, 247.0, 242.0, 93.0,
    ];
    let expected_indices: Vec<i64> = vec![7, 3, 2, 12, 9, 1, 8, 11, 4, 10, 5, 6, 0];
    let expected_dimensions: Vec<i64> = vec![13];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        13,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_explicit_axis_1_d_large_input_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![
        93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0,
        978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0,
        242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0,
        723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0,
        971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0,
        247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0,
        531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0,
        695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0,
    ];
    let input_dimensions: Vec<i64> = vec![100];
    let expected_vals: Vec<f32> = vec![983.0, 983.0];
    let expected_indices: Vec<i64> = vec![7, 17];
    let expected_dimensions: Vec<i64> = vec![2];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_explicit_axis_1_d_large_input_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0,
        978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0,
        242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0,
        723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0,
        971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0,
        247.0, 242.0, 983.0, 531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0,
        531.0, 723.0, 93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 93.0,
        695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0,
    ];
    let input_dimensions: Vec<i64> = vec![100];
    let expected_vals: Vec<f64> = vec![983.0, 983.0];
    let expected_indices: Vec<i64> = vec![7, 17];
    let expected_dimensions: Vec<i64> = vec![2];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_1_explicit_axis_multi_d_input_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<f32> = vec![3.0, 4.0, 7.0, 8.0];
    let expected_indices: Vec<i64> = vec![1, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_f32!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_1_explicit_axis_multi_d_input_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<f64> = vec![3.0, 4.0, 7.0, 8.0];
    let expected_indices: Vec<i64> = vec![1, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_f64!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_default_axis_smallest_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.4, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.1, 0.2, 0.1, 0.2];
    let expected_indices: Vec<i64> = vec![0, 2, 0, 3];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    let axis: i64 = -1;
    run_test_f32!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_2_default_axis_smallest_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> =
        vec![(0.1f32 as f64), (0.2f32 as f64), (0.1f32 as f64), (0.2f32 as f64)];
    let expected_indices: Vec<i64> = vec![0, 2, 0, 3];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    let axis: i64 = -1;
    run_test_f64!(
        opset_version,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_explicit_axis_smallest_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![0.1, 0.2, 0.1, 0.3, 0.2, 0.3];
    let expected_indices: Vec<i64> = vec![0, 3, 2, 0, 1, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_explicit_axis_smallest_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.2f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.3f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![0, 3, 2, 0, 1, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_explicit_aix_infinity_f32(opset_version: i64, positive: bool) {
    let inf: f32 = if positive { f32::INFINITY } else { -f32::INFINITY };
    let input_vals: Vec<f32> = vec![inf, inf, inf, inf, inf, inf, inf, inf];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![inf, inf, inf, inf, inf, inf];
    let expected_indices: Vec<i64> = vec![0, 0, 1, 1, 2, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f32!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        1,
        ExpectResult::Success,
        ""
    );
}

fn top_3_explicit_aix_infinity_f64(opset_version: i64, positive: bool) {
    let inf: f64 = if positive { f64::INFINITY } else { -f64::INFINITY };
    let input_vals: Vec<f64> = vec![inf, inf, inf, inf, inf, inf, inf, inf];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![inf, inf, inf, inf, inf, inf];
    let expected_indices: Vec<i64> = vec![0, 0, 1, 1, 2, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f64!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        1,
        ExpectResult::Success,
        ""
    );
}

fn top_1_explicit_axis_multi_d_input_smallest_f32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<f32> = vec![1.0, 2.0, 5.0, 6.0];
    let expected_indices: Vec<i64> = vec![0, 0, 0, 0];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_f32!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_1_explicit_axis_multi_d_input_smallest_f64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<f64> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<f64> = vec![1.0, 2.0, 5.0, 6.0];
    let expected_indices: Vec<i64> = vec![0, 0, 0, 0];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_f64!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

macro_rules! run_test_i32 {
    ($op_set:expr, $k:expr, $input_vals:expr, $input_dimensions:expr, $expected_vals:expr, $expected_indices:expr, $expected_dimensions:expr, $axis:expr, $largest:expr, $sorted:expr, $expect_result:expr, $expected_err_str:expr) => {{
        let op_set: i64 = $op_set;
        let k: i64 = $k;
        let input_vals: &[i32] = $input_vals;
        let input_dimensions: &[i64] = $input_dimensions;
        let expected_vals: &[i32] = $expected_vals;
        let expected_indices: &[i64] = $expected_indices;
        let expected_dimensions: &[i64] = $expected_dimensions;
        let axis: i64 = $axis;
        let largest: i64 = $largest;
        let sorted: i64 = $sorted;
        let expect_result: ExpectResult = $expect_result;
        let expected_err_str: &'static str = $expected_err_str;
        let mut test = OpTester::with_opset("TopK", op_set);
        if axis != -1 {
            test.add_attribute_int("axis", axis);
        }
        if op_set <= 9 {
            test.add_attribute_int("k", k);
        }
        if op_set >= 11 && largest != 1 {
            test.add_attribute_int("largest", largest);
        }
        if op_set >= 11 && sorted != 1 {
            test.add_attribute_int("sorted", sorted);
        }
        test.add_input::<i32>(&dims(input_dimensions), input_vals);
        if op_set >= 10 {
            test.add_input::<i64>(&[1], &[k]);
        }
        if sorted == 1 {
            test.add_output::<i32>(&dims(expected_dimensions), expected_vals);
            test.add_output::<i64>(&dims(expected_dimensions), expected_indices);
        } else {
            test.add_output_sorted::<i32>(&dims(expected_dimensions), expected_vals);
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_indices);
        }
        test.run_as(expect_result, expected_err_str);
    }};
}

fn top_1_explicit_axis_multi_d_input_smallest_i32(opset_version: i64, sorted: i64) {
    let input_vals: Vec<i32> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<i32> = vec![1, 2, 5, 6];
    let expected_indices: Vec<i64> = vec![0, 0, 0, 0];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_i32!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

macro_rules! run_test_i64 {
    ($op_set:expr, $k:expr, $input_vals:expr, $input_dimensions:expr, $expected_vals:expr, $expected_indices:expr, $expected_dimensions:expr, $axis:expr, $largest:expr, $sorted:expr, $expect_result:expr, $expected_err_str:expr) => {{
        let op_set: i64 = $op_set;
        let k: i64 = $k;
        let input_vals: &[i64] = $input_vals;
        let input_dimensions: &[i64] = $input_dimensions;
        let expected_vals: &[i64] = $expected_vals;
        let expected_indices: &[i64] = $expected_indices;
        let expected_dimensions: &[i64] = $expected_dimensions;
        let axis: i64 = $axis;
        let largest: i64 = $largest;
        let sorted: i64 = $sorted;
        let expect_result: ExpectResult = $expect_result;
        let expected_err_str: &'static str = $expected_err_str;
        let mut test = OpTester::with_opset("TopK", op_set);
        if axis != -1 {
            test.add_attribute_int("axis", axis);
        }
        if op_set <= 9 {
            test.add_attribute_int("k", k);
        }
        if op_set >= 11 && largest != 1 {
            test.add_attribute_int("largest", largest);
        }
        if op_set >= 11 && sorted != 1 {
            test.add_attribute_int("sorted", sorted);
        }
        test.add_input::<i64>(&dims(input_dimensions), input_vals);
        if op_set >= 10 {
            test.add_input::<i64>(&[1], &[k]);
        }
        if sorted == 1 {
            test.add_output::<i64>(&dims(expected_dimensions), expected_vals);
            test.add_output::<i64>(&dims(expected_dimensions), expected_indices);
        } else {
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_vals);
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_indices);
        }
        test.run_as(expect_result, expected_err_str);
    }};
}

fn top_1_explicit_axis_multi_d_input_smallest_i64(opset_version: i64, sorted: i64) {
    let input_vals: Vec<i64> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<i64> = vec![1, 2, 5, 6];
    let expected_indices: Vec<i64> = vec![0, 0, 0, 0];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_i64!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

macro_rules! run_test_i8 {
    ($op_set:expr, $k:expr, $input_vals:expr, $input_dimensions:expr, $expected_vals:expr, $expected_indices:expr, $expected_dimensions:expr, $axis:expr, $largest:expr, $sorted:expr, $expect_result:expr, $expected_err_str:expr) => {{
        let op_set: i64 = $op_set;
        let k: i64 = $k;
        let input_vals: &[i8] = $input_vals;
        let input_dimensions: &[i64] = $input_dimensions;
        let expected_vals: &[i8] = $expected_vals;
        let expected_indices: &[i64] = $expected_indices;
        let expected_dimensions: &[i64] = $expected_dimensions;
        let axis: i64 = $axis;
        let largest: i64 = $largest;
        let sorted: i64 = $sorted;
        let expect_result: ExpectResult = $expect_result;
        let expected_err_str: &'static str = $expected_err_str;
        let mut test = OpTester::with_opset("TopK", op_set);
        if axis != -1 {
            test.add_attribute_int("axis", axis);
        }
        if op_set <= 9 {
            test.add_attribute_int("k", k);
        }
        if op_set >= 11 && largest != 1 {
            test.add_attribute_int("largest", largest);
        }
        if op_set >= 11 && sorted != 1 {
            test.add_attribute_int("sorted", sorted);
        }
        test.add_input::<i8>(&dims(input_dimensions), input_vals);
        if op_set >= 10 {
            test.add_input::<i64>(&[1], &[k]);
        }
        if sorted == 1 {
            test.add_output::<i8>(&dims(expected_dimensions), expected_vals);
            test.add_output::<i64>(&dims(expected_dimensions), expected_indices);
        } else {
            test.add_output_sorted::<i8>(&dims(expected_dimensions), expected_vals);
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_indices);
        }
        test.run_as(expect_result, expected_err_str);
    }};
}

fn top_1_explicit_axis_multi_d_input_smallest_i8(opset_version: i64, sorted: i64) {
    let input_vals: Vec<i8> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<i8> = vec![1, 2, 5, 6];
    let expected_indices: Vec<i64> = vec![0, 0, 0, 0];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_i8!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

macro_rules! run_test_i16 {
    ($op_set:expr, $k:expr, $input_vals:expr, $input_dimensions:expr, $expected_vals:expr, $expected_indices:expr, $expected_dimensions:expr, $axis:expr, $largest:expr, $sorted:expr, $expect_result:expr, $expected_err_str:expr) => {{
        let op_set: i64 = $op_set;
        let k: i64 = $k;
        let input_vals: &[i16] = $input_vals;
        let input_dimensions: &[i64] = $input_dimensions;
        let expected_vals: &[i16] = $expected_vals;
        let expected_indices: &[i64] = $expected_indices;
        let expected_dimensions: &[i64] = $expected_dimensions;
        let axis: i64 = $axis;
        let largest: i64 = $largest;
        let sorted: i64 = $sorted;
        let expect_result: ExpectResult = $expect_result;
        let expected_err_str: &'static str = $expected_err_str;
        let mut test = OpTester::with_opset("TopK", op_set);
        if axis != -1 {
            test.add_attribute_int("axis", axis);
        }
        if op_set <= 9 {
            test.add_attribute_int("k", k);
        }
        if op_set >= 11 && largest != 1 {
            test.add_attribute_int("largest", largest);
        }
        if op_set >= 11 && sorted != 1 {
            test.add_attribute_int("sorted", sorted);
        }
        test.add_input::<i16>(&dims(input_dimensions), input_vals);
        if op_set >= 10 {
            test.add_input::<i64>(&[1], &[k]);
        }
        if sorted == 1 {
            test.add_output::<i16>(&dims(expected_dimensions), expected_vals);
            test.add_output::<i64>(&dims(expected_dimensions), expected_indices);
        } else {
            test.add_output_sorted::<i16>(&dims(expected_dimensions), expected_vals);
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_indices);
        }
        test.run_as(expect_result, expected_err_str);
    }};
}

fn top_1_explicit_axis_multi_d_input_smallest_i16(opset_version: i64, sorted: i64) {
    let input_vals: Vec<i16> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<i16> = vec![1, 2, 5, 6];
    let expected_indices: Vec<i64> = vec![0, 0, 0, 0];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_i16!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

macro_rules! run_test_u8 {
    ($op_set:expr, $k:expr, $input_vals:expr, $input_dimensions:expr, $expected_vals:expr, $expected_indices:expr, $expected_dimensions:expr, $axis:expr, $largest:expr, $sorted:expr, $expect_result:expr, $expected_err_str:expr) => {{
        let op_set: i64 = $op_set;
        let k: i64 = $k;
        let input_vals: &[u8] = $input_vals;
        let input_dimensions: &[i64] = $input_dimensions;
        let expected_vals: &[u8] = $expected_vals;
        let expected_indices: &[i64] = $expected_indices;
        let expected_dimensions: &[i64] = $expected_dimensions;
        let axis: i64 = $axis;
        let largest: i64 = $largest;
        let sorted: i64 = $sorted;
        let expect_result: ExpectResult = $expect_result;
        let expected_err_str: &'static str = $expected_err_str;
        let mut test = OpTester::with_opset("TopK", op_set);
        if axis != -1 {
            test.add_attribute_int("axis", axis);
        }
        if op_set <= 9 {
            test.add_attribute_int("k", k);
        }
        if op_set >= 11 && largest != 1 {
            test.add_attribute_int("largest", largest);
        }
        if op_set >= 11 && sorted != 1 {
            test.add_attribute_int("sorted", sorted);
        }
        test.add_input::<u8>(&dims(input_dimensions), input_vals);
        if op_set >= 10 {
            test.add_input::<i64>(&[1], &[k]);
        }
        if sorted == 1 {
            test.add_output::<u8>(&dims(expected_dimensions), expected_vals);
            test.add_output::<i64>(&dims(expected_dimensions), expected_indices);
        } else {
            test.add_output_sorted::<u8>(&dims(expected_dimensions), expected_vals);
            test.add_output_sorted::<i64>(&dims(expected_dimensions), expected_indices);
        }
        test.run_as(expect_result, expected_err_str);
    }};
}

fn top_1_explicit_axis_multi_d_input_smallest_u8(opset_version: i64, sorted: i64) {
    let input_vals: Vec<u8> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<u8> = vec![1, 2, 5, 6];
    let expected_indices: Vec<i64> = vec![0, 0, 0, 0];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_u8!(
        opset_version,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        0,
        sorted,
        ExpectResult::Success,
        ""
    );
}

fn top_3_all_same_f32(opset_version: i64, largest: i64) {
    let input_vals: Vec<f32> = vec![0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.1, 0.1, 0.1, 0.1, 0.1, 0.1];
    let expected_indices: Vec<i64> = vec![0, 1, 2, 0, 1, 2];
    let expected_dimensions: Vec<i64> = vec![2, 3];
    run_test_f32!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        largest,
        1,
        ExpectResult::Success,
        ""
    );
}

fn top_3_all_same_f64(opset_version: i64, largest: i64) {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
        (0.1f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![0, 1, 2, 0, 1, 2];
    let expected_dimensions: Vec<i64> = vec![2, 3];
    run_test_f64!(
        opset_version,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        largest,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.EmptyOuterDimension (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn empty_outer_dimension() {
    for opset in [9, 11] {
        let mut test = OpTester::with_opset("TopK", opset);
        test.add_attribute_int("axis", 1);
        if opset == 9 {
            test.add_attribute_int("k", 1);
        }
        test.add_input::<f32>(&[0, 5], &[]);
        if opset >= 10 {
            test.add_input::<i64>(&[1], &[1]);
        }
        test.add_output::<f32>(&[0, 1], &[]);
        test.add_output::<i64>(&[0, 1], &[]);
        test.run();
    }
}

// TopKOperator.Top1DefaultAxisOpset9
#[test]
fn top1_default_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1];
    run_test_f32!(
        9,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top1DefaultAxisOpset9_double
#[test]
fn top1_default_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![0.4, 0.3];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1];
    run_test_f64!(
        9,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top2DefaultAxisOpset9
#[test]
fn top2_default_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.4, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3, 0.4, 0.3];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_f32!(
        9,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top2DefaultAxisOpset9_double
#[test]
fn top2_default_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> =
        vec![(0.4f32 as f64), (0.3f32 as f64), (0.4f32 as f64), (0.3f32 as f64)];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_f64!(
        9,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top3DefaultAxisOpset9
#[test]
fn top3_default_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.4, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3, 0.2, 0.4, 0.3, 0.2];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 2, 1, 3];
    let expected_dimensions: Vec<i64> = vec![2, 3];
    run_test_f32!(
        9,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top3DefaultAxisOpset9_double
#[test]
fn top3_default_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![
        (0.4f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 2, 1, 3];
    let expected_dimensions: Vec<i64> = vec![2, 3];
    run_test_f64!(
        9,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopAllDefaultAxisOpset9
#[test]
fn top_all_default_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3, 0.2, 0.1, 0.3, 0.3, 0.2, 0.1];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 0, 1, 2, 3, 0];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    run_test_f32!(
        9,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopAllDefaultAxisOpset9_double
#[test]
fn top_all_default_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![
        (0.4f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.1f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 0, 1, 2, 3, 0];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    run_test_f64!(
        9,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top1ExplicitAxisOpset9
#[test]
fn top1_explicit_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![0.3, 0.4];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![1, 2];
    let axis: i64 = 0;
    run_test_f32!(
        9,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top1ExplicitAxisOpset9_double
#[test]
fn top1_explicit_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![(0.3f32 as f64), (0.4f32 as f64)];
    let expected_indices: Vec<i64> = vec![3, 1];
    let expected_dimensions: Vec<i64> = vec![1, 2];
    let axis: i64 = 0;
    run_test_f64!(
        9,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top2ExplicitAxisOpset9
#[test]
fn top2_explicit_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.0, 1.0, 2.0, 11.0, 8.0, 5.0, 6.0, 7.0, 4.0, 9.0, 1.0e1, 3.0];
    let input_dimensions: Vec<i64> = vec![3, 4];
    let expected_vals: Vec<f32> = vec![8.0, 9.0, 1.0e1, 11.0, 4.0, 5.0, 6.0, 7.0];
    let expected_indices: Vec<i64> = vec![1, 2, 2, 0, 2, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    let axis: i64 = 0;
    run_test_f32!(
        9,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top2ExplicitAxisOpset9_double
#[test]
fn top2_explicit_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![0.0, 1.0, 2.0, 11.0, 8.0, 5.0, 6.0, 7.0, 4.0, 9.0, 10.0, 3.0];
    let input_dimensions: Vec<i64> = vec![3, 4];
    let expected_vals: Vec<f64> = vec![8.0, 9.0, 10.0, 11.0, 4.0, 5.0, 6.0, 7.0];
    let expected_indices: Vec<i64> = vec![1, 2, 2, 0, 2, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    let axis: i64 = 0;
    run_test_f64!(
        9,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top3ExplicitAxisOpset9
#[test]
fn top3_explicit_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![0.3, 0.4, 0.2, 0.3, 0.1, 0.3];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f32!(
        9,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top3ExplicitAxisOpset9_double
#[test]
fn top3_explicit_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
        (0.3f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2];
    let expected_dimensions: Vec<i64> = vec![3, 2];
    let axis: i64 = 0;
    run_test_f64!(
        9,
        3,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopAllExplicitAxisOpset9
#[test]
fn top_all_explicit_axis_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f32> = vec![0.3, 0.4, 0.2, 0.3, 0.1, 0.3, 0.1, 0.2];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2, 2, 3];
    let expected_dimensions: Vec<i64> = vec![4, 2];
    let axis: i64 = 0;
    run_test_f32!(
        9,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopAllExplicitAxisOpset9_double
#[test]
fn top_all_explicit_axis_opset9_double() {
    let input_vals: Vec<f64> = vec![
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
        (0.4f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.3f32 as f64),
        (0.2f32 as f64),
    ];
    let input_dimensions: Vec<i64> = vec![4, 2];
    let expected_vals: Vec<f64> = vec![
        (0.3f32 as f64),
        (0.4f32 as f64),
        (0.2f32 as f64),
        (0.3f32 as f64),
        (0.1f32 as f64),
        (0.3f32 as f64),
        (0.1f32 as f64),
        (0.2f32 as f64),
    ];
    let expected_indices: Vec<i64> = vec![3, 1, 1, 0, 0, 2, 2, 3];
    let expected_dimensions: Vec<i64> = vec![4, 2];
    let axis: i64 = 0;
    run_test_f64!(
        9,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopAllExplicitAxis1DInputOpset9
#[test]
fn top_all_explicit_axis1_d_input_opset9() {
    let input_vals: Vec<f32> = vec![
        93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 285.0, 527.0, 862.0,
    ];
    let input_dimensions: Vec<i64> = vec![13];
    let expected_vals: Vec<f32> = vec![
        983.0, 978.0, 971.0, 862.0, 723.0, 695.0, 531.0, 527.0, 483.0, 285.0, 247.0, 242.0, 93.0,
    ];
    let expected_indices: Vec<i64> = vec![7, 3, 2, 12, 9, 1, 8, 11, 4, 10, 5, 6, 0];
    let expected_dimensions: Vec<i64> = vec![13];
    let axis: i64 = 0;
    run_test_f32!(
        9,
        13,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopAllExplicitAxis1DInputOpset9_double
#[test]
fn top_all_explicit_axis1_d_input_opset9_double() {
    let input_vals: Vec<f64> = vec![
        93.0, 695.0, 971.0, 978.0, 483.0, 247.0, 242.0, 983.0, 531.0, 723.0, 285.0, 527.0, 862.0,
    ];
    let input_dimensions: Vec<i64> = vec![13];
    let expected_vals: Vec<f64> = vec![
        983.0, 978.0, 971.0, 862.0, 723.0, 695.0, 531.0, 527.0, 483.0, 285.0, 247.0, 242.0, 93.0,
    ];
    let expected_indices: Vec<i64> = vec![7, 3, 2, 12, 9, 1, 8, 11, 4, 10, 5, 6, 0];
    let expected_dimensions: Vec<i64> = vec![13];
    let axis: i64 = 0;
    run_test_f64!(
        9,
        13,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top1ExplicitAxisMultiDInputOpset9
#[test]
fn top1_explicit_axis_multi_d_input_opset9() {
    let input_vals: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<f32> = vec![3.0, 4.0, 7.0, 8.0];
    let expected_indices: Vec<i64> = vec![1, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_f32!(
        9,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top1ExplicitAxisMultiDInputOpset9_double
#[test]
fn top1_explicit_axis_multi_d_input_opset9_double() {
    let input_vals: Vec<f64> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<f64> = vec![3.0, 4.0, 7.0, 8.0];
    let expected_indices: Vec<i64> = vec![1, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_f64!(
        9,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.InvalidKOpset9
#[test]
fn invalid_k_opset9() {
    let input_vals: Vec<f32> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f32> = vec![0.4, 0.3, 0.2, 0.1, 0.3, 0.3, 0.2, 0.1];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 0, 1, 2, 3, 0];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    run_test_f32!(
        9,
        0,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        1,
        1,
        1,
        ExpectResult::Failure,
        "Invalid value for attribute k"
    );
}

// TopKOperator.InvalidKOpset9_double
#[test]
fn invalid_k_opset9_double() {
    let input_vals: Vec<f64> = vec![0.1, 0.3, 0.2, 0.4, 0.1, 0.3, 0.3, 0.2];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<f64> = vec![0.4, 0.3, 0.2, 0.1, 0.3, 0.3, 0.2, 0.1];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 0, 1, 2, 3, 0];
    let expected_dimensions: Vec<i64> = vec![2, 4];
    run_test_f64!(
        9,
        0,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        1,
        1,
        1,
        ExpectResult::Failure,
        "Invalid value for attribute k"
    );
}

// TopKOperator.Top0DefaultAxisLargestElements
#[test]
fn top0_default_axis_largest_elements() {
    top_0_default_axis_f32(10, 1);
    top_0_default_axis_f32(11, 1);
    top_0_default_axis_f32(11, 0);
    top_0_default_axis_f64(10, 1);
    top_0_default_axis_f64(11, 1);
    top_0_default_axis_f64(11, 0);
}

// TopKOperator.Top1DefaultAxisLargestElements
#[test]
fn top1_default_axis_largest_elements() {
    top_1_default_axis_f32(10, 1);
    top_1_default_axis_f32(11, 1);
    top_1_default_axis_f32(11, 0);
    top_1_default_axis_f64(10, 1);
    top_1_default_axis_f64(11, 1);
    top_1_default_axis_f64(11, 0);
}

// TopKOperator.Top2DefaultAxisLargestElements
#[test]
fn top2_default_axis_largest_elements() {
    top_2_default_axis_f32(10, 1);
    top_2_default_axis_f32(11, 1);
    top_2_default_axis_f32(11, 0);
    top_2_default_axis_f64(10, 1);
    top_2_default_axis_f64(11, 1);
    top_2_default_axis_f64(11, 0);
}

// TopKOperator.Top3DefaultAxisLargestElements
#[test]
fn top3_default_axis_largest_elements() {
    top_3_default_axis_f32(10, 1);
    top_3_default_axis_f32(11, 1);
    top_3_default_axis_f32(11, 0);
    top_3_default_axis_f64(10, 1);
    top_3_default_axis_f64(11, 1);
    top_3_default_axis_f64(11, 0);
}

// TopKOperator.TopAllDefaultAxisLargestElements
#[test]
fn top_all_default_axis_largest_elements() {
    top_all_default_axis_f32(10, 1);
    top_all_default_axis_f32(11, 1);
    top_all_default_axis_f32(11, 0);
    top_all_default_axis_f64(10, 1);
    top_all_default_axis_f64(11, 1);
    top_all_default_axis_f64(11, 0);
}

// TopKOperator.Top1ExplicitAxisLargestElements
#[test]
fn top1_explicit_axis_largest_elements() {
    top_1_explicit_axis_f32(10, 1);
    top_1_explicit_axis_f32(11, 1);
    top_1_explicit_axis_f32(11, 0);
    top_1_explicit_axis_f64(10, 1);
    top_1_explicit_axis_f64(11, 1);
    top_1_explicit_axis_f64(11, 0);
}

// TopKOperator.Top2ExplicitAxisLargestElements
#[test]
fn top2_explicit_axis_largest_elements() {
    top_2_explicit_axis_f32(10, 1);
    top_2_explicit_axis_f32(11, 1);
    top_2_explicit_axis_f32(11, 0);
    top_2_explicit_axis_f64(10, 1);
    top_2_explicit_axis_f64(11, 1);
    top_2_explicit_axis_f64(11, 0);
}

// TopKOperator.Top3ExplicitAxisLargestElements
#[test]
fn top3_explicit_axis_largest_elements() {
    top_3_explicit_axis_f32(10, 1);
    top_3_explicit_axis_f32(11, 1);
    top_3_explicit_axis_f32(11, 0);
    top_3_explicit_axis_f64(10, 1);
    top_3_explicit_axis_f64(11, 1);
    top_3_explicit_axis_f64(11, 0);
}

// TopKOperator.TopAllExplicitAxisLargestElements
#[test]
fn top_all_explicit_axis_largest_elements() {
    top_all_explicit_axis_f32(10, 1);
    top_all_explicit_axis_f32(11, 1);
    top_all_explicit_axis_f32(11, 0);
    top_all_explicit_axis_f64(10, 1);
    top_all_explicit_axis_f64(11, 1);
    top_all_explicit_axis_f64(11, 0);
}

// TopKOperator.TopAllExplicitAxis1DInputLargestElements
#[test]
fn top_all_explicit_axis1_d_input_largest_elements() {
    top_all_explicit_axis_1_d_input_f32(10, 1);
    top_all_explicit_axis_1_d_input_f32(11, 1);
    top_all_explicit_axis_1_d_input_f32(11, 0);
    top_all_explicit_axis_1_d_input_f64(10, 1);
    top_all_explicit_axis_1_d_input_f64(11, 1);
    top_all_explicit_axis_1_d_input_f64(11, 0);
}

// TopKOperator.TopAllExplicitAxis1DLargeInputLargestElements
#[test]
fn top_all_explicit_axis1_d_large_input_largest_elements() {
    top_2_explicit_axis_1_d_large_input_f32(10, 1);
    top_2_explicit_axis_1_d_large_input_f32(11, 1);
    top_2_explicit_axis_1_d_large_input_f32(11, 0);
    top_2_explicit_axis_1_d_large_input_f64(10, 1);
    top_2_explicit_axis_1_d_large_input_f64(11, 1);
    top_2_explicit_axis_1_d_large_input_f64(11, 0);
}

// TopKOperator.Top1ExplicitAxisMultiDInputLargestElements
#[test]
fn top1_explicit_axis_multi_d_input_largest_elements() {
    top_1_explicit_axis_multi_d_input_f32(10, 1);
    top_1_explicit_axis_multi_d_input_f32(11, 1);
    top_1_explicit_axis_multi_d_input_f32(11, 0);
    top_1_explicit_axis_multi_d_input_f64(10, 1);
    top_1_explicit_axis_multi_d_input_f64(11, 1);
    top_1_explicit_axis_multi_d_input_f64(11, 0);
}

// TopKOperator.Top2DefaultAxisSmallestElements
#[test]
fn top2_default_axis_smallest_elements() {
    top_2_default_axis_smallest_f32(11, 1);
    top_2_default_axis_smallest_f32(11, 0);
    top_2_default_axis_smallest_f64(11, 1);
    top_2_default_axis_smallest_f64(11, 0);
}

// TopKOperator.Top3ExplicitAxisSmallestElements
#[test]
fn top3_explicit_axis_smallest_elements() {
    top_3_explicit_axis_smallest_f32(11, 1);
    top_3_explicit_axis_smallest_f32(11, 0);
    top_3_explicit_axis_smallest_f64(11, 1);
    top_3_explicit_axis_smallest_f64(11, 0);
}

// TopKOperator.Top3ExplicitAxisInfinity
#[test]
fn top3_explicit_axis_infinity() {
    top_3_explicit_aix_infinity_f32(11, true);
    top_3_explicit_aix_infinity_f32(11, false);
    top_3_explicit_aix_infinity_f64(11, true);
    top_3_explicit_aix_infinity_f64(11, false);
}

// TopKOperator.Top1ExplicitAxisMultiDInputSmallestElements
#[test]
fn top1_explicit_axis_multi_d_input_smallest_elements() {
    top_1_explicit_axis_multi_d_input_smallest_f32(11, 1);
    top_1_explicit_axis_multi_d_input_smallest_f32(11, 0);
    top_1_explicit_axis_multi_d_input_smallest_f64(11, 1);
    top_1_explicit_axis_multi_d_input_smallest_f64(11, 0);
    top_1_explicit_axis_multi_d_input_smallest_i32(11, 1);
    top_1_explicit_axis_multi_d_input_smallest_i32(11, 0);
    top_1_explicit_axis_multi_d_input_smallest_i64(11, 1);
    top_1_explicit_axis_multi_d_input_smallest_i64(11, 0);
    top_1_explicit_axis_multi_d_input_smallest_i8(11, 1);
    top_1_explicit_axis_multi_d_input_smallest_i8(11, 0);
    top_1_explicit_axis_multi_d_input_smallest_i16(11, 1);
    top_1_explicit_axis_multi_d_input_smallest_i16(11, 0);
    top_1_explicit_axis_multi_d_input_smallest_u8(11, 1);
    top_1_explicit_axis_multi_d_input_smallest_u8(11, 0);
}

// TopKOperator.NthElement
#[test]
fn nth_element() {
    let input_vals: Vec<f32> = vec![1.0e1, 8.0, 7.0, 4.0, 5.0, 6.0];
    let input_dimensions: Vec<i64> = vec![6];
    let expected_vals: Vec<f32> = vec![1.0e1, 8.0, 7.0, 6.0];
    let expected_indices: Vec<i64> = vec![0, 1, 2, 5];
    let expected_dimensions: Vec<i64> = vec![4];
    run_test_f32!(
        11,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.NthElement_double
#[test]
fn nth_element_double() {
    let input_vals: Vec<f64> = vec![10.0, 8.0, 7.0, 4.0, 5.0, 6.0];
    let input_dimensions: Vec<i64> = vec![6];
    let expected_vals: Vec<f64> = vec![10.0, 8.0, 7.0, 6.0];
    let expected_indices: Vec<i64> = vec![0, 1, 2, 5];
    let expected_dimensions: Vec<i64> = vec![4];
    run_test_f64!(
        11,
        4,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.SmallArrayTopKSorted
#[test]
fn small_array_top_k_sorted() {
    let input_vals: Vec<f32> = vec![0.0; 400];
    let input_vals: Vec<f32> = (0..input_vals.len()).map(|i| i as f32).collect();
    let input_dimensions: Vec<i64> = vec![400];
    let expected_vals: Vec<f32> = vec![0.0; 400];
    let expected_vals: Vec<f32> = (0..expected_vals.len()).map(|i| i as f32).collect();
    let expected_vals: Vec<f32> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 400];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![400];
    run_test_f32!(
        11,
        400,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.SmallArrayTopKSorted_double
#[test]
fn small_array_top_k_sorted_double() {
    let input_vals: Vec<f64> = vec![0.0; 400];
    let input_vals: Vec<f64> = (0..input_vals.len()).map(|i| i as f64).collect();
    let input_dimensions: Vec<i64> = vec![400];
    let expected_vals: Vec<f64> = vec![0.0; 400];
    let expected_vals: Vec<f64> = (0..expected_vals.len()).map(|i| i as f64).collect();
    let expected_vals: Vec<f64> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 400];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![400];
    run_test_f64!(
        11,
        400,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.MediumArrayTopKSorted
#[test]
fn medium_array_top_k_sorted() {
    let input_vals: Vec<f32> = vec![0.0; 1000];
    let input_vals: Vec<f32> = (0..input_vals.len()).map(|i| i as f32).collect();
    let input_dimensions: Vec<i64> = vec![1000];
    let expected_vals: Vec<f32> = vec![0.0; 100];
    let expected_vals: Vec<f32> = (0..expected_vals.len()).map(|i| i as f32 + 9.0e2).collect();
    let expected_vals: Vec<f32> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 100];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64 + 900).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![100];
    run_test_f32!(
        11,
        100,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        0,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.MediumArrayTopKSorted_double
#[test]
fn medium_array_top_k_sorted_double() {
    let input_vals: Vec<f64> = vec![0.0; 1000];
    let input_vals: Vec<f64> = (0..input_vals.len()).map(|i| i as f64).collect();
    let input_dimensions: Vec<i64> = vec![1000];
    let expected_vals: Vec<f64> = vec![0.0; 100];
    let expected_vals: Vec<f64> = (0..expected_vals.len()).map(|i| i as f64 + 900.0).collect();
    let expected_vals: Vec<f64> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 100];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64 + 900).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![100];
    run_test_f64!(
        11,
        100,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        0,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.BigArrayTopKSorted
#[test]
fn big_array_top_k_sorted() {
    let input_vals: Vec<f32> = vec![0.0; 10000];
    let input_vals: Vec<f32> = (0..input_vals.len()).map(|i| i as f32).collect();
    let input_dimensions: Vec<i64> = vec![10000];
    let expected_vals: Vec<f32> = vec![0.0; 1000];
    let expected_vals: Vec<f32> = (0..expected_vals.len()).map(|i| i as f32 + 9.0e3).collect();
    let expected_vals: Vec<f32> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 1000];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64 + 9000).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![1000];
    run_test_f32!(
        11,
        1000,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        0,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.BigArrayTopKSorted_double
#[test]
fn big_array_top_k_sorted_double() {
    let input_vals: Vec<f64> = vec![0.0; 10000];
    let input_vals: Vec<f64> = (0..input_vals.len()).map(|i| i as f64).collect();
    let input_dimensions: Vec<i64> = vec![10000];
    let expected_vals: Vec<f64> = vec![0.0; 1000];
    let expected_vals: Vec<f64> = (0..expected_vals.len()).map(|i| i as f64 + 9000.0).collect();
    let expected_vals: Vec<f64> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 1000];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64 + 9000).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![1000];
    run_test_f64!(
        11,
        1000,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        0,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.BigArrayBigTopKSorted
#[test]
fn big_array_big_top_k_sorted() {
    let input_vals: Vec<f32> = vec![0.0; 10000];
    let input_vals: Vec<f32> = (0..input_vals.len()).map(|i| i as f32).collect();
    let input_dimensions: Vec<i64> = vec![10000];
    let expected_vals: Vec<f32> = vec![0.0; 9000];
    let expected_vals: Vec<f32> = (0..expected_vals.len()).map(|i| i as f32 + 1.0e3).collect();
    let expected_vals: Vec<f32> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 9000];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64 + 1000).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![9000];
    run_test_f32!(
        11,
        9000,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        0,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.BigArrayBigTopKSorted_double
#[test]
fn big_array_big_top_k_sorted_double() {
    let input_vals: Vec<f64> = vec![0.0; 10000];
    let input_vals: Vec<f64> = (0..input_vals.len()).map(|i| i as f64).collect();
    let input_dimensions: Vec<i64> = vec![10000];
    let expected_vals: Vec<f64> = vec![0.0; 9000];
    let expected_vals: Vec<f64> = (0..expected_vals.len()).map(|i| i as f64 + 1000.0).collect();
    let expected_vals: Vec<f64> = expected_vals.into_iter().rev().collect();
    let expected_indices: Vec<i64> = vec![0; 9000];
    let expected_indices: Vec<i64> = (0..expected_indices.len()).map(|i| i as i64 + 1000).collect();
    let expected_indices: Vec<i64> = expected_indices.into_iter().rev().collect();
    let expected_dimensions: Vec<i64> = vec![9000];
    run_test_f64!(
        11,
        9000,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        0,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.Top3AllSame
#[test]
fn top3_all_same() {
    top_3_all_same_f32(10, 1);
    top_3_all_same_f32(11, 1);
    top_3_all_same_f32(10, 0);
    top_3_explicit_axis_f32(11, 0);
    top_3_all_same_f64(10, 1);
    top_3_all_same_f64(11, 1);
    top_3_all_same_f64(10, 0);
    top_3_explicit_axis_f64(11, 0);
}

// TopKOperator.TopK_Int8
#[test]
fn top_k_int8() {
    let input_vals: Vec<i8> = vec![10, 30, 20, 40, 10, 30, 40, 20];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<i8> = vec![40, 30, 40, 30];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_i8!(
        11,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopK_Int8_Negative
#[test]
fn top_k_int8_negative() {
    let input_vals: Vec<i8> = vec![-10, -30, -20, -40, -10, -30, -40, -20];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<i8> = vec![-10, -20, -10, -20];
    let expected_indices: Vec<i64> = vec![0, 2, 0, 3];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_i8!(
        11,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopK_Int8_Smallest
#[test]
fn top_k_int8_smallest() {
    let input_vals: Vec<i8> = vec![10, 30, 20, 40, 10, 30, 40, 20];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<i8> = vec![10, 20, 10, 20];
    let expected_indices: Vec<i64> = vec![0, 2, 0, 3];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_i8!(
        11,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        0,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopK_Int16
#[test]
fn top_k_int16() {
    let input_vals: Vec<i16> = vec![100, 300, 200, 400, 100, 300, 400, 200];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<i16> = vec![400, 300, 400, 300];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_i16!(
        11,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopK_Uint8
#[test]
fn top_k_uint8() {
    let input_vals: Vec<u8> = vec![10, 30, 20, 40, 10, 30, 40, 20];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<u8> = vec![40, 30, 40, 30];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_u8!(
        11,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopK_Int8_ExplicitAxis
#[test]
fn top_k_int8_explicit_axis() {
    let input_vals: Vec<i8> = vec![1, 2, 3, 4, 5, 6, 7, 8];
    let input_dimensions: Vec<i64> = vec![2, 2, 2];
    let expected_vals: Vec<i8> = vec![3, 4, 7, 8];
    let expected_indices: Vec<i64> = vec![1, 1, 1, 1];
    let expected_dimensions: Vec<i64> = vec![2, 1, 2];
    let axis: i64 = 1;
    run_test_i8!(
        11,
        1,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        axis,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopK_Int8_Opset24
#[test]
fn top_k_int8_opset24() {
    let input_vals: Vec<i8> = vec![10, 30, 20, 40, 10, 30, 40, 20];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<i8> = vec![40, 30, 40, 30];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_i8!(
        24,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// TopKOperator.TopK_Uint8_Opset24
#[test]
fn top_k_uint8_opset24() {
    let input_vals: Vec<u8> = vec![10, 30, 20, 40, 10, 30, 40, 20];
    let input_dimensions: Vec<i64> = vec![2, 4];
    let expected_vals: Vec<u8> = vec![40, 30, 40, 30];
    let expected_indices: Vec<i64> = vec![3, 1, 2, 1];
    let expected_dimensions: Vec<i64> = vec![2, 2];
    run_test_u8!(
        24,
        2,
        &input_vals,
        &input_dimensions,
        &expected_vals,
        &expected_indices,
        &expected_dimensions,
        -1,
        1,
        1,
        ExpectResult::Success,
        ""
    );
}

// NthElementHalf, NthElementHalf_NegtiveVals, NthElementBFloat16, NthElementBFloat16_NegativeVals and TopKBFloat16_2D
// are out with their types (16-bit floats are not element types of the executor).

/// The original's `TestThreaded<T>(k, n, batch_size)`: `n` rows of 0, 1, 2..., the `k` largest of each row in
/// descending order, run through `$run`, the original's `RunTest<T>` of the element type.
macro_rules! test_threaded {
    ($run:ident, $t:ty, $k:expr, $n:expr, $batch_size:expr) => {{
        let (k, n, batch_size): (i64, i64, i64) = ($k, $n, $batch_size);
        let input_vals: Vec<$t> = (0..n * batch_size).map(|i| i as $t).collect();
        let mut expected_vals: Vec<$t> = Vec::new();
        let mut expected_indices: Vec<i64> = Vec::new();
        for i in 0..n {
            let first = (i + 1) * batch_size - k;
            expected_vals.extend((0..k).rev().map(|j| (first + j) as $t));
            expected_indices.extend((0..k).rev().map(|j| batch_size - k + j));
        }
        $run!(
            11,
            k,
            &input_vals,
            &[n, batch_size],
            &expected_vals,
            &expected_indices,
            &[n, k],
            -1,
            1,
            1,
            ExpectResult::Success,
            ""
        );
    }};
}

// TopKOperator.PriorityQueueThreaded
#[test]
fn priority_queue_threaded() {
    test_threaded!(run_test_f32, f32, 200, 2, 1000);
    test_threaded!(run_test_f64, f64, 200, 2, 1000);
}

// TopKOperator.SelectTopKThreaded
#[test]
fn select_top_k_threaded() {
    test_threaded!(run_test_f32, f32, 400, 2, 500);
    test_threaded!(run_test_f64, f64, 400, 2, 500);
}
