// Origin: 52c3c44572a58ef3903616ea7da036daa4e57380cedd976a4bebed8d2f882838
//! The original's tests of `test/providers/cpu/nn/lp_norm_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): L1Normalization_FP16,
//! L2Normalization_FP16.

use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester, dims};

fn l1_normalization_f32() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("p", 1);
    let input: Vec<f32> = vec![
        5.9393215, 7.436704, 6.4248705, 5.903949, 4.8128934, 6.813047, 4.938285, 9.025957,
        9.672965, 4.4509735, 8.125525, 5.760054, 6.112401, 9.33037, 1.6393245, 1.7841637,
        1.1819656, 8.493579, 8.00341, 8.83011, 9.807565, 8.192427, 5.153314, 8.024762,
    ];
    let input_dims: Vec<i64> = vec![2, 3, 4];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let expected_output: Vec<f32> = vec![
        0.2907843, 0.3976693, 0.3296719, 0.2853533, 0.2356353, 0.36431995, 0.25339246, 0.43624815,
        0.47358042, 0.23801075, 0.41693562, 0.2783985, 0.35740998, 0.3586345, 0.11079474,
        0.09572189, 0.06911299, 0.3264705, 0.54091537, 0.4737428, 0.573477, 0.31489503, 0.34828988,
        0.4305353,
    ];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l1_normalization_f64() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("p", 1);
    let input: Vec<f64> = vec![
        (5.9393215f32 as f64),
        (7.436704f32 as f64),
        (6.4248705f32 as f64),
        (5.903949f32 as f64),
        (4.8128934f32 as f64),
        (6.813047f32 as f64),
        (4.938285f32 as f64),
        (9.025957f32 as f64),
        (9.672965f32 as f64),
        (4.4509735f32 as f64),
        (8.125525f32 as f64),
        (5.760054f32 as f64),
        (6.112401f32 as f64),
        (9.33037f32 as f64),
        (1.6393245f32 as f64),
        (1.7841637f32 as f64),
        (1.1819656f32 as f64),
        (8.493579f32 as f64),
        (8.00341f32 as f64),
        (8.83011f32 as f64),
        (9.807565f32 as f64),
        (8.192427f32 as f64),
        (5.153314f32 as f64),
        (8.024762f32 as f64),
    ];
    let input_dims: Vec<i64> = vec![2, 3, 4];
    test.add_input::<f64>(&dims(&input_dims), &input);
    let expected_output: Vec<f64> = vec![
        (0.2907843f32 as f64),
        (0.3976693f32 as f64),
        (0.3296719f32 as f64),
        (0.2853533f32 as f64),
        (0.2356353f32 as f64),
        (0.36431995f32 as f64),
        (0.25339246f32 as f64),
        (0.43624815f32 as f64),
        (0.47358042f32 as f64),
        (0.23801075f32 as f64),
        (0.41693562f32 as f64),
        (0.2783985f32 as f64),
        (0.35740998f32 as f64),
        (0.3586345f32 as f64),
        (0.11079474f32 as f64),
        (0.09572189f32 as f64),
        (0.06911299f32 as f64),
        (0.3264705f32 as f64),
        (0.54091537f32 as f64),
        (0.4737428f32 as f64),
        (0.573477f32 as f64),
        (0.31489503f32 as f64),
        (0.34828988f32 as f64),
        (0.4305353f32 as f64),
    ];
    test.add_output::<f64>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l2_normalization_f32() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("p", 2);
    let input: Vec<f32> = vec![
        5.9393215, 7.436704, 6.4248705, 5.903949, 4.8128934, 6.813047, 4.938285, 9.025957,
        9.672965, 4.4509735, 8.125525, 5.760054, 6.112401, 9.33037, 1.6393245, 1.7841637,
        1.1819656, 8.493579, 8.00341, 8.83011, 9.807565, 8.192427, 5.153314, 8.024762,
    ];
    let input_dims: Vec<i64> = vec![2, 3, 4];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let expected_output: Vec<f32> = vec![
        0.4817335, 0.67457896, 0.5598715, 0.48285642, 0.39036983, 0.61800736, 0.4303285, 0.7381909,
        0.7845663, 0.40374514, 0.7080687, 0.47108796, 0.5261754, 0.6202183, 0.16971777, 0.14788607,
        0.10174744, 0.5645942, 0.82858586, 0.73191166, 0.8442671, 0.5445757, 0.53351796, 0.6651579,
    ];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l2_normalization_f64() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("p", 2);
    let input: Vec<f64> = vec![
        (5.9393215f32 as f64),
        (7.436704f32 as f64),
        (6.4248705f32 as f64),
        (5.903949f32 as f64),
        (4.8128934f32 as f64),
        (6.813047f32 as f64),
        (4.938285f32 as f64),
        (9.025957f32 as f64),
        (9.672965f32 as f64),
        (4.4509735f32 as f64),
        (8.125525f32 as f64),
        (5.760054f32 as f64),
        (6.112401f32 as f64),
        (9.33037f32 as f64),
        (1.6393245f32 as f64),
        (1.7841637f32 as f64),
        (1.1819656f32 as f64),
        (8.493579f32 as f64),
        (8.00341f32 as f64),
        (8.83011f32 as f64),
        (9.807565f32 as f64),
        (8.192427f32 as f64),
        (5.153314f32 as f64),
        (8.024762f32 as f64),
    ];
    let input_dims: Vec<i64> = vec![2, 3, 4];
    test.add_input::<f64>(&dims(&input_dims), &input);
    let expected_output: Vec<f64> = vec![
        (0.4817335f32 as f64),
        (0.67457896f32 as f64),
        (0.5598715f32 as f64),
        (0.48285642f32 as f64),
        (0.39036983f32 as f64),
        (0.61800736f32 as f64),
        (0.4303285f32 as f64),
        (0.7381909f32 as f64),
        (0.7845663f32 as f64),
        (0.40374514f32 as f64),
        (0.7080687f32 as f64),
        (0.47108796f32 as f64),
        (0.5261754f32 as f64),
        (0.6202183f32 as f64),
        (0.16971777f32 as f64),
        (0.14788607f32 as f64),
        (0.10174744f32 as f64),
        (0.5645942f32 as f64),
        (0.82858586f32 as f64),
        (0.73191166f32 as f64),
        (0.8442671f32 as f64),
        (0.5445757f32 as f64),
        (0.53351796f32 as f64),
        (0.6651579f32 as f64),
    ];
    test.add_output::<f64>(&dims(&input_dims), &expected_output);
    test.run();
}

fn lp_normalization_default_axis_and_p_f32() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    let input: Vec<f32> =
        vec![0.0, 0.5, 2.0, 2.0, 1.0, 0.5, 2.0, 2.5, 1.0, 1.5, 3.0, 3.0, 1.5, 2.0, 3.5, 3.5];
    let input_dims: Vec<i64> = vec![16];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let expected_output: Vec<f32> = vec![
        0.0,
        0.059028134,
        0.23611253,
        0.23611253,
        0.11805627,
        0.059028134,
        0.23611253,
        0.29514065,
        0.11805627,
        0.1770844,
        0.3541688,
        0.3541688,
        0.1770844,
        0.23611253,
        0.41319692,
        0.41319692,
    ];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

fn lp_normalization_default_axis_and_p_f64() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    let input: Vec<f64> =
        vec![0.0, 0.5, 2.0, 2.0, 1.0, 0.5, 2.0, 2.5, 1.0, 1.5, 3.0, 3.0, 1.5, 2.0, 3.5, 3.5];
    let input_dims: Vec<i64> = vec![16];
    test.add_input::<f64>(&dims(&input_dims), &input);
    let expected_output: Vec<f64> = vec![
        0.0,
        (0.059028134f32 as f64),
        (0.23611253f32 as f64),
        (0.23611253f32 as f64),
        (0.11805627f32 as f64),
        (0.059028134f32 as f64),
        (0.23611253f32 as f64),
        (0.29514065f32 as f64),
        (0.11805627f32 as f64),
        (0.1770844f32 as f64),
        (0.3541688f32 as f64),
        (0.3541688f32 as f64),
        (0.1770844f32 as f64),
        (0.23611253f32 as f64),
        (0.41319692f32 as f64),
        (0.41319692f32 as f64),
    ];
    test.add_output::<f64>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l1_normalization_with_valid_negative_axis_f32() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", -2);
    test.add_attribute_int("p", 1);
    let input: Vec<f32> = vec![
        5.9393215, 7.436704, 6.4248705, 5.903949, 4.8128934, 6.813047, 4.938285, 9.025957,
        9.672965, 4.4509735, 8.125525, 5.760054, 6.112401, 9.33037, 1.6393245, 1.7841637,
        1.1819656, 8.493579, 8.00341, 8.83011, 9.807565, 8.192427, 5.153314, 8.024762,
    ];
    let input_dims: Vec<i64> = vec![2, 3, 4];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let expected_output: Vec<f32> = vec![
        0.2907843, 0.3976693, 0.3296719, 0.2853533, 0.2356353, 0.36431995, 0.25339246, 0.43624815,
        0.47358042, 0.23801075, 0.41693562, 0.2783985, 0.35740998, 0.3586345, 0.11079474,
        0.09572189, 0.06911299, 0.3264705, 0.54091537, 0.4737428, 0.573477, 0.31489503, 0.34828988,
        0.4305353,
    ];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l1_normalization_with_valid_negative_axis_f64() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", -2);
    test.add_attribute_int("p", 1);
    let input: Vec<f64> = vec![
        (5.9393215f32 as f64),
        (7.436704f32 as f64),
        (6.4248705f32 as f64),
        (5.903949f32 as f64),
        (4.8128934f32 as f64),
        (6.813047f32 as f64),
        (4.938285f32 as f64),
        (9.025957f32 as f64),
        (9.672965f32 as f64),
        (4.4509735f32 as f64),
        (8.125525f32 as f64),
        (5.760054f32 as f64),
        (6.112401f32 as f64),
        (9.33037f32 as f64),
        (1.6393245f32 as f64),
        (1.7841637f32 as f64),
        (1.1819656f32 as f64),
        (8.493579f32 as f64),
        (8.00341f32 as f64),
        (8.83011f32 as f64),
        (9.807565f32 as f64),
        (8.192427f32 as f64),
        (5.153314f32 as f64),
        (8.024762f32 as f64),
    ];
    let input_dims: Vec<i64> = vec![2, 3, 4];
    test.add_input::<f64>(&dims(&input_dims), &input);
    let expected_output: Vec<f64> = vec![
        (0.2907843f32 as f64),
        (0.3976693f32 as f64),
        (0.3296719f32 as f64),
        (0.2853533f32 as f64),
        (0.2356353f32 as f64),
        (0.36431995f32 as f64),
        (0.25339246f32 as f64),
        (0.43624815f32 as f64),
        (0.47358042f32 as f64),
        (0.23801075f32 as f64),
        (0.41693562f32 as f64),
        (0.2783985f32 as f64),
        (0.35740998f32 as f64),
        (0.3586345f32 as f64),
        (0.11079474f32 as f64),
        (0.09572189f32 as f64),
        (0.06911299f32 as f64),
        (0.3264705f32 as f64),
        (0.54091537f32 as f64),
        (0.4737428f32 as f64),
        (0.573477f32 as f64),
        (0.31489503f32 as f64),
        (0.34828988f32 as f64),
        (0.4305353f32 as f64),
    ];
    test.add_output::<f64>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l1_normalization_with_zero_norm_f32() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("p", 1);
    let input: Vec<f32> = vec![2.0, 2.0, 0.0, 0.0];
    let input_dims: Vec<i64> = vec![2, 2];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let expected_output: Vec<f32> = vec![0.5, 0.5, 0.0, 0.0];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l1_normalization_with_zero_norm_f64() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("p", 1);
    let input: Vec<f64> = vec![2.0, 2.0, 0.0, 0.0];
    let input_dims: Vec<i64> = vec![2, 2];
    test.add_input::<f64>(&dims(&input_dims), &input);
    let expected_output: Vec<f64> = vec![0.5, 0.5, 0.0, 0.0];
    test.add_output::<f64>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l2_normalization_with_zero_norm_f32() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    let input: Vec<f32> = vec![1.0, 0.0, 0.0, 0.0];
    let input_dims: Vec<i64> = vec![2, 2];
    test.add_input::<f32>(&dims(&input_dims), &input);
    let expected_output: Vec<f32> = vec![1.0, 0.0, 0.0, 0.0];
    test.add_output::<f32>(&dims(&input_dims), &expected_output);
    test.run();
}

fn l2_normalization_with_zero_norm_f64() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    let input: Vec<f64> = vec![1.0, 0.0, 0.0, 0.0];
    let input_dims: Vec<i64> = vec![2, 2];
    test.add_input::<f64>(&dims(&input_dims), &input);
    let expected_output: Vec<f64> = vec![1.0, 0.0, 0.0, 0.0];
    test.add_output::<f64>(&dims(&input_dims), &expected_output);
    test.run();
}

// LpNormalizationTest.L1Normalization
#[test]
fn l1_normalization() {
    l1_normalization_f32();
    l1_normalization_f64();
}

// LpNormalizationTest.L2Normalization
#[test]
fn l2_normalization() {
    l2_normalization_f32();
    l2_normalization_f64();
}

fn lp_normalization_zero_extent_axis<T: teseladb_infer::tensor::Element>(p: i64) {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("p", p);
    let input_dims: Vec<i64> = vec![2, 0, 3];
    test.add_input::<T>(&dims(&input_dims), &[]);
    test.add_output::<T>(&dims(&input_dims), &[]);
    test.run();
}

// LpNormalizationTest.ZeroExtentAxis (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn zero_extent_axis() {
    lp_normalization_zero_extent_axis::<f32>(1);
    lp_normalization_zero_extent_axis::<f32>(2);
    lp_normalization_zero_extent_axis::<f64>(1);
    lp_normalization_zero_extent_axis::<f64>(2);
}

// LpNormalizationTest.LpNormalizationDefaultAxisAndP
#[test]
fn lp_normalization_default_axis_and_p() {
    lp_normalization_default_axis_and_p_f32();
    lp_normalization_default_axis_and_p_f64();
}

// LpNormalizationTest.L1NormalizationWithValidNegativeAxis
#[test]
fn l1_normalization_with_valid_negative_axis() {
    l1_normalization_with_valid_negative_axis_f32();
    l1_normalization_with_valid_negative_axis_f64();
}

// LpNormalizationTest.L1NormalizationWithZeroNorm
#[test]
fn l1_normalization_with_zero_norm() {
    l1_normalization_with_zero_norm_f32();
    l1_normalization_with_zero_norm_f64();
}

// LpNormalizationTest.L2NormalizationWithZeroNorm
#[test]
fn l2_normalization_with_zero_norm() {
    l2_normalization_with_zero_norm_f32();
    l2_normalization_with_zero_norm_f64();
}

// LpNormalizationTest.L2Normalization_LastAxis
#[test]
fn l2_normalization_last_axis() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", -1);
    test.add_attribute_int("p", 2);
    let input: Vec<f32> = vec![3.0, 4.0, 0.0, 0.0, 1.0, 2.0, 2.0, 0.0];
    let dims_values: Vec<i64> = vec![2, 4];
    test.add_input::<f32>(&dims(&dims_values), &input);
    let expected: Vec<f32> = vec![0.6, 0.8, 0.0, 0.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0, 0.0];
    test.add_output::<f32>(&dims(&dims_values), &expected);
    test.run();
}

// LpNormalizationTest.L2Normalization_Axis0
#[test]
fn l2_normalization_axis0() {
    let mut test = OpTester::with_opset("LpNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_int("axis", 0);
    test.add_attribute_int("p", 2);
    let input: Vec<f32> = vec![3.0, 1.0, 4.0, 2.0];
    let dims_values: Vec<i64> = vec![2, 2];
    test.add_input::<f32>(&dims(&dims_values), &input);
    let s5: f32 = f32::sqrt(5.0);
    let expected: Vec<f32> = vec![3.0 / 5.0, 1.0 / s5, 4.0 / 5.0, 2.0 / s5];
    test.add_output::<f32>(&dims(&dims_values), &expected);
    test.run();
}
