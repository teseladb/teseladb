// Origin: ac73a657362706eb68a0ec0793e74745d55e132765e3f92c18a7fd42027a714f
//! The original's tests of `test/providers/cpu/nn/instance_norm_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.

use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester, dims};

// InstanceNormalizationOpTest.InstanceNorm<float>
#[test]
fn instance_norm_f32() {
    let run_test = |is_initializer: bool| {
        let mut test = OpTester::with_opset("InstanceNormalization", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_float("epsilon", 0.3);
        let input: Vec<f32> = vec![
            3.1513367, 9.283596, 1.4546119, 5.4617004, 8.519701, 1.2382338, 1.7930176, 5.1099434,
            7.9195533, 7.638727, 8.065445, 3.8082376, 2.3667817, 2.8248506, 3.7754705, 5.861325,
            5.058735, 3.2787242, 3.6843839, 9.755121, 2.7902672, 7.3974323, 8.283609, 8.488337,
        ];
        let input_dims: Vec<i64> = vec![2, 3, 4];
        test.add_input::<f32>(&dims(&input_dims), &input);
        let scale: Vec<f32> = vec![1.0, 1.0, 1.0];
        let scale_dims: Vec<i64> = vec![3];
        test.add_input_initializer::<f32>(&dims(&scale_dims), &scale, is_initializer);
        let b: Vec<f32> = vec![0.0, 0.0, 0.0];
        let b_dims: Vec<i64> = vec![3];
        test.add_input_initializer::<f32>(&dims(&b_dims), &b, is_initializer);
        let expected_output: Vec<f32> = vec![
            -0.56495476,
            1.4893005,
            -1.1333433,
            0.2089976,
            1.4668816,
            -0.98600775,
            -0.7991191,
            0.31824523,
            0.57370436,
            0.42193633,
            0.6525492,
            -1.6481899,
            -0.92380345,
            -0.60808486,
            0.04711878,
            1.4847696,
            -0.14644463,
            -0.82262874,
            -0.6685282,
            1.6376015,
            -1.6589866,
            0.27618143,
            0.6484062,
            0.734399,
        ];
        test.add_output::<f32>(&dims(&input_dims), &expected_output);
        test.run();
    };
    run_test(false);
    run_test(true);
}

// InstanceNormalizationOpTest.InstanceNormBatch1<float>
#[test]
fn instance_norm_batch1_f32() {
    let run_test = |is_initializer: bool| {
        let mut test = OpTester::with_opset("InstanceNormalization", ORIGINAL_DEFAULT_OPSET);
        test.add_attribute_float("epsilon", 0.3);
        let input: Vec<f32> = vec![
            3.1513367, 9.283596, 1.4546119, 5.4617004, 8.519701, 1.2382338, 1.7930176, 5.1099434,
            7.9195533, 7.638727, 8.065445, 3.8082376,
        ];
        let input_dims: Vec<i64> = vec![1, 3, 4];
        test.add_input::<f32>(&dims(&input_dims), &input);
        let scale: Vec<f32> = vec![1.0, 1.0, 1.0];
        let scale_dims: Vec<i64> = vec![3];
        test.add_input_initializer::<f32>(&dims(&scale_dims), &scale, is_initializer);
        let b: Vec<f32> = vec![0.0, 0.0, 0.0];
        let b_dims: Vec<i64> = vec![3];
        test.add_input_initializer::<f32>(&dims(&b_dims), &b, is_initializer);
        let expected_output: Vec<f32> = vec![
            -0.56495476,
            1.4893005,
            -1.1333433,
            0.2089976,
            1.4668816,
            -0.98600775,
            -0.7991191,
            0.31824523,
            0.57370436,
            0.42193633,
            0.6525492,
            -1.6481899,
        ];
        test.add_output::<f32>(&dims(&input_dims), &expected_output);
        test.run();
    };
    run_test(false);
    run_test(true);
}

// InstanceNormalizationOpTest.InstanceNormBatch2
#[test]
fn instance_norm_batch2() {
    let mut test = OpTester::with_opset("InstanceNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 0.3);
    let input: Vec<f32> = vec![
        3.1513367, 9.283596, 1.4546119, 5.4617004, 8.519701, 1.2382338, 1.7930176, 5.1099434,
        7.9195533, 7.638727, 8.065445, 3.8082376, 3.1513367, 9.283596, 1.4546119, 5.4617004,
        8.519701, 1.2382338, 1.7930176, 5.1099434, 7.9195533, 7.638727, 8.065445, 3.8082376,
    ];
    let input_dims: Vec<i64> = vec![2, 3, 4];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let scale: Vec<f32> = vec![1.0, 1.0, 1.0];
    let scale_dims: Vec<i64> = vec![3];
    test.add_input::<f32>(&dims(&scale_dims), &scale);
    let b: Vec<f32> = vec![0.0, 0.0, 0.0];
    let b_dims: Vec<i64> = vec![3];
    test.add_input::<f32>(&dims(&b_dims), &b);
    let expected_output: Vec<f32> = vec![
        -0.56495476,
        1.4893005,
        -1.1333433,
        0.2089976,
        1.4668816,
        -0.98600775,
        -0.7991191,
        0.31824523,
        0.57370436,
        0.42193633,
        0.6525492,
        -1.6481899,
        -0.56495476,
        1.4893005,
        -1.1333433,
        0.2089976,
        1.4668816,
        -0.98600775,
        -0.7991191,
        0.31824523,
        0.57370436,
        0.42193633,
        0.6525492,
        -1.6481899,
    ];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

// InstanceNormalizationOpTest.InstanceNorm_2
#[test]
fn instance_norm_2() {
    let mut test = OpTester::with_opset("InstanceNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 0.3);
    let input: Vec<f32> = vec![
        2.676342, 4.1100464, 4.570907, 5.8493505, 4.772751, 7.1669755, 2.8400702, 8.903057,
        1.2464883, 7.034208, 4.755743, 6.0282083, 2.2634823, 2.7829134, 8.206701, 9.7143545,
        3.8208177, 7.2309036, 8.887503, 9.05146, 1.7653979, 1.351493, 2.5284739, 8.903282,
        1.8851215, 4.7899685, 9.621006, 5.7984877, 7.226894, 3.8396406, 7.1785083, 8.511631,
        1.1645945, 7.751299, 9.89975, 7.733491,
    ];
    let input_dims: Vec<i64> = vec![2, 3, 2, 1, 3];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let scale: Vec<f32> = vec![4.753198, 7.4829206, 1.0010294];
    let scale_dims: Vec<i64> = vec![3];
    test.add_input::<f32>(&dims(&scale_dims), &scale);
    let b: Vec<f32> = vec![3.720993, 2.320803, 1.8310473];
    let b_dims: Vec<i64> = vec![3];
    test.add_input::<f32>(&dims(&b_dims), &b);
    let expected_output: Vec<f32> = vec![
        -3.1855264,
        1.3537457,
        2.8128836,
        6.860582,
        3.451944,
        11.032334,
        -4.252796,
        13.116836,
        -8.8181925,
        7.7628374,
        1.2353455,
        4.880785,
        0.6543751,
        0.83380324,
        2.7073524,
        3.2281437,
        1.1923285,
        2.3702807,
        8.316614,
        8.533577,
        -1.1079268,
        -1.6556396,
        -0.098163605,
        8.337496,
        -8.482306,
        0.1348517,
        14.466003,
        3.1265988,
        7.3639297,
        -2.684272,
        1.88028,
        2.353724,
        -0.25549555,
        2.0837004,
        2.8466992,
        2.0773761,
    ];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

// InstanceNormalizationOpTest.InstanceNormNCHW
#[test]
fn instance_norm_nchw() {
    let mut test = OpTester::with_opset("InstanceNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 0.01);
    let input: Vec<f32> = vec![1.0, 2.0, 3.0, 2.0, 2.0, 2.0];
    let input_dims: Vec<i64> = vec![1, 2, 1, 3];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let scale: Vec<f32> = vec![1.0, 1.0];
    let scale_dims: Vec<i64> = vec![2];
    test.add_input::<f32>(&dims(&scale_dims), &scale);
    let b: Vec<f32> = vec![0.0, 2.0];
    let b_dims: Vec<i64> = vec![2];
    test.add_input::<f32>(&dims(&b_dims), &b);
    let expected_output: Vec<f32> = vec![-1.21566, 0.0, 1.21566, 2.0, 2.0, 2.0];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}
