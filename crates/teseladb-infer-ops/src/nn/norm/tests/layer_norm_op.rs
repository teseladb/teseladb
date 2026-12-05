// Origin: ce53005ad7eca6e9d312a893535400cb5117a5ac767386f15643f045e6d2c4c1
//! The original's tests of `test/contrib_ops/layer_norm_op_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): LayerNorm_BFloat16Input,
//! LayerNorm_Scale_Bias_Broadcast_Dim0_Fp16, LayerNorm_Scale_Bias_Broadcast_Dim1_Fp16,
//! LayerNorm_Scale_Bias_Broadcast_Fp16, LayerNorm_Scale_Bias_Float16Input,
//! LayerNorm_Scale_Bias_Float16InputScaleBiasOutput, LayerNorm_Scale_Bias_Float16InputScaleBiasOutput_Initializers,
//! LayerNorm_Scale_Bias_Float16ScaleBiasOutput, LayerNorm_Scale_Bias_NoBroadcast_Fp16, LayerNorm_Scale_Float16Input,
//! LayerNorm_Scale_Float16InputScaleOutput, LayerNorm_Scale_Float16InputScaleOutput_Initializers,
//! LayerNorm_Scale_Float16ScaleOutput.

use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester, RandomValueGenerator, dims};

// LayerNormTest.LayerNorm
#[test]
fn layer_norm() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![1, 2, 3];
    test.add_input::<f32>(&dims(&dims_values), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<f32>(&[3], &[1.0, 1.0, 1.0]);
    test.add_output::<f32>(&dims(&dims_values), &[-1.2247, 0.0, 1.2247, -1.2247, 0.0, 1.2247]);
    test.run();
}

// LayerNormTest.LayerNorm_Scale
#[test]
fn layer_norm_scale() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![2, 2, 2];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[-10.264, 8.6453, 43.1561, -0.641239, -8.2164, 0.11412, 41.3156, 3.0458],
    );
    test.add_input::<f32>(&[2], &[-0.6953, 5.1824]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[0.6953, 5.1824, -0.6953, -5.1824, 0.6953, 5.1824, -0.6953, -5.1824],
    );
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias
#[test]
fn layer_norm_scale_bias() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![1, 3, 2];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[1.2416, 0.946123, 13.1685, 0.36423, 21.145, 0.03941],
    );
    test.add_input::<f32>(&[2], &[-0.6953, 5.1824]);
    test.add_input::<f32>(&[2], &[0.6435, -0.3964]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[-0.0516, -5.5776, -0.0518, -5.5788, -0.0518, -5.5788],
    );
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_NoBroadcast
#[test]
fn layer_norm_scale_bias_no_broadcast() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![2, 2, 2];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[-1.0, 2.0, 3.0, -4.0, -10.264, 8.6453, 43.1561, -0.641239],
    );
    test.add_input::<f32>(&[2, 2, 2], &[-0.1, 1.7, -0.6953, 5.1824, -0.1, 1.7, -0.6953, 5.1824]);
    test.add_input::<f32>(&[2, 2, 2], &[-2.0, 0.3, 0.0, 0.0, -2.0, 0.3, 0.0, 0.0]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[-1.9, 2.0, -0.6953, -5.1824, -1.9, 2.0, -0.6953, -5.1824],
    );
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_Broadcast_Dim0
#[test]
fn layer_norm_scale_bias_broadcast_dim0() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![4, 2, 2];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[
            -1.0, 2.0, -10.264, 8.6453, 3.0, -4.0, 43.1561, -0.641239, -5.0, 6.0, -8.2164, 0.11412,
            7.0, 8.0, 41.3156, 3.0458,
        ],
    );
    test.add_input::<f32>(&[1, 2, 2], &[-0.1, 1.7, -0.6953, 5.1824]);
    test.add_input::<f32>(&[1, 2, 2], &[-2.0, 0.3, 0.0, 0.0]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[
            -1.9, 2.0, 0.6953, 5.1824, -2.1, -1.4, -0.6953, -5.1824, -1.9, 2.0, 0.6953, 5.1824,
            -1.9, 2.0, -0.6953, -5.1824,
        ],
    );
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_Broadcast_Dim1
#[test]
fn layer_norm_scale_bias_broadcast_dim1() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![2, 4, 2];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[
            -1.0, 2.0, 3.0, -4.0, -5.0, 6.0, 7.0, 8.0, -10.264, 8.6453, 43.1561, -0.641239,
            -8.2164, 0.11412, 41.3156, 3.0458,
        ],
    );
    test.add_input::<f32>(&[2, 1, 2], &[-0.1, 1.7, -0.6953, 5.1824]);
    test.add_input::<f32>(&[2, 1, 2], &[-2.0, 0.3, 0.0, 0.0]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[
            -1.9, 2.0, -2.1, -1.4, -1.9, 2.0, -1.9, 2.0, 0.6953, 5.1824, -0.6953, -5.1824, 0.6953,
            5.1824, -0.6953, -5.1824,
        ],
    );
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm17_opset<float>
#[test]
fn layer_norm17_opset_f32() {
    let run_test = |is_initializer: bool| {
        let mut test = OpTester::with_opset("LayerNormalization", 17);
        test.add_attribute_float("epsilon", 1.0e-5);
        let dims_values: Vec<i64> = vec![1, 2, 3];
        test.add_input::<f32>(&dims(&dims_values), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        test.add_input_initializer::<f32>(&[3], &[1.0, 1.0, 1.0], is_initializer);
        test.add_output::<f32>(&dims(&dims_values), &[-1.2247, 0.0, 1.2247, -1.2247, 0.0, 1.2247]);
        {
            test.run();
        }
    };
    run_test(false);
    run_test(true);
}

// LayerNormTest.LayerNorm17_double
#[test]
fn layer_norm17_double() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![1, 2, 3];
    test.add_input::<f64>(&dims(&dims_values), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<f64>(&[3], &[1.0, 1.0, 1.0]);
    test.add_output::<f64>(&dims(&dims_values), &[-1.2247, 0.0, 1.2247, -1.2247, 0.0, 1.2247]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_NormSize1_Valid
#[test]
fn layer_norm_norm_size1_valid() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![1, 3, 1];
    test.add_input::<f32>(&dims(&dims_values), &[1.2416, 0.946123, 13.1685]);
    test.add_input::<f32>(&[1], &[-0.6953]);
    test.add_input::<f32>(&[1], &[0.6435]);
    test.add_attribute_int("axis", 2);
    test.add_output::<f32>(&dims(&dims_values), &[0.6435, 0.6435, 0.6435]);
    test.run();
}

// LayerNormTest.LayerNorm_ValidScaleBias_Broadcast
#[test]
fn layer_norm_valid_scale_bias_broadcast() {
    let mut test = OpTester::with_opset("LayerNormalization", ORIGINAL_DEFAULT_OPSET);
    test.add_attribute_float("epsilon", 1.0e-5);
    let dims_values: Vec<i64> = vec![1, 3, 2];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[1.2416, 0.946123, 13.1685, 0.36423, 21.145, 0.03941],
    );
    test.add_input::<f32>(&[2], &[-0.6953, 5.1824]);
    test.add_input::<f32>(&[2], &[0.6435, -0.3964]);
    test.add_attribute_int("axis", 1);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[1.063606, -3.716114, 0.042961, -4.087264, -0.639629, -4.294445],
    );
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Scalar_NoBias_Axis2
#[test]
fn layer_norm_scale_scalar_no_bias_axis2() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[], &[1.5], true);
    test.add_output::<f32>(&[2, 2, 2], &[-1.5, 1.5, -1.5, 1.5, -1.5, 1.5, -1.5, 1.5]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_Scalar_Axis2
#[test]
fn layer_norm_scale_bias_scalar_axis2() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[], &[1.5], true);
    test.add_input_initializer::<f32>(&[], &[0.1], true);
    test.add_output::<f32>(&[2, 2, 2], &[-1.4, 1.6, -1.4, 1.6, -1.4, 1.6, -1.4, 1.6]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_Axis2
#[test]
fn layer_norm_scale_bias_axis2() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[2], &[1.0, 2.0], true);
    test.add_input_initializer::<f32>(&[2], &[0.0, 0.5], true);
    test.add_output::<f32>(&[2, 2, 2], &[-1.0, 2.5, -1.0, 2.5, -1.0, 2.5, -1.0, 2.5]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_4D_OuterInnerBroadcast_Axis3
#[test]
fn layer_norm_scale_bias_4_d_outer_inner_broadcast_axis3() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 3);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 2, 1, 2], &[1.0, 1.1, 1.2, 1.3], true);
    test.add_input_initializer::<f32>(&[1, 2, 1, 2], &[0.0, 0.5, 1.0, 1.5], true);
    test.add_output::<f32>(&[1, 2, 2, 2], &[-1.0, 1.6, -1.0, 1.6, -0.2, 2.8, -0.2, 2.8]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Scalar_NoBias
#[test]
fn layer_norm_scale_scalar_no_bias() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[], &[1.5], true);
    test.add_output::<f32>(&[2, 2, 2], &[-1.5, 1.5, -1.5, 1.5, -1.5, 1.5, -1.5, 1.5]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_Scalar
#[test]
fn layer_norm_scale_bias_scalar() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[], &[1.5], true);
    test.add_input_initializer::<f32>(&[], &[0.1], true);
    test.add_output::<f32>(&[2, 2, 2], &[-1.4, 1.6, -1.4, 1.6, -1.4, 1.6, -1.4, 1.6]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_PerLastDim
#[test]
fn layer_norm_scale_bias_per_last_dim() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[2], &[1.0, 2.0], true);
    test.add_input_initializer::<f32>(&[2], &[0.0, 0.5], true);
    test.add_output::<f32>(&[2, 2, 2], &[-1.0, 2.5, -1.0, 2.5, -1.0, 2.5, -1.0, 2.5]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Bias_4D_OuterInnerBroadcast
#[test]
fn layer_norm_scale_bias_4_d_outer_inner_broadcast() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 3);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 2, 1, 2], &[1.0, 1.1, 1.2, 1.3], true);
    test.add_input_initializer::<f32>(&[1, 2, 1, 2], &[0.0, 0.5, 1.0, 1.5], true);
    test.add_output::<f32>(&[1, 2, 2, 2], &[-1.0, 1.6, -1.0, 1.6, -0.2, 2.8, -0.2, 2.8]);
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_NormSize1_NoBias
#[test]
fn layer_norm_norm_size1_no_bias() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_int("axis", 2);
    test.add_attribute_float("epsilon", 1.0e-5);
    let x: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    test.add_input::<f32>(&[2, 3, 1], &x);
    test.add_input::<f32>(&[1], &[1.0]);
    let expected: Vec<f32> = vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    test.add_output::<f32>(&[2, 3, 1], &expected);
    test.add_output::<f32>(&[2, 3, 1], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    let inv_std: f32 = 1.0 / f32::sqrt(1.0e-5);
    test.add_output::<f32>(&[2, 3, 1], &[inv_std, inv_std, inv_std, inv_std, inv_std, inv_std]);
    test.run();
}

// LayerNormTest.LayerNorm_NormSize1_WithBiasScale
#[test]
fn layer_norm_norm_size1_with_bias_scale() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_int("axis", 2);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_input::<f32>(&[1, 2, 1], &[1.0e1, 2.0e1]);
    test.add_input::<f32>(&[1], &[2.0]);
    test.add_input::<f32>(&[1], &[5.0]);
    test.add_output::<f32>(&[1, 2, 1], &[5.0, 5.0]);
    test.add_output::<f32>(&[1, 2, 1], &[1.0e1, 2.0e1]);
    let inv_std: f32 = 1.0 / f32::sqrt(1.0e-5);
    test.add_output::<f32>(&[1, 2, 1], &[inv_std, inv_std]);
    test.run();
}

// LayerNormTest.LayerNorm_Scale_Broadcast_Inner_Mixed
#[test]
fn layer_norm_scale_broadcast_inner_mixed() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 1);
    let dims_values: Vec<i64> = vec![1, 2, 4];
    let x: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    test.add_input::<f32>(&dims(&dims_values), &x);
    let scale: Vec<f32> = vec![1.0, 0.5, 1.0, 0.5];
    test.add_input::<f32>(&[1, 4], &scale);
    let expected_y: Vec<f32> =
        vec![-1.527524, -0.545544, -0.654653, -0.109109, 0.218218, 0.327327, 1.091088, 0.763762];
    test.add_output::<f32>(&dims(&dims_values), &expected_y);
    test.run();
}

// LayerNormTest.LayerNorm_LargeValues_NoNaN
#[test]
fn layer_norm_large_values_no_na_n() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", -1);
    let dims_values: Vec<i64> = vec![1, 4];
    test.add_input::<f32>(&dims(&dims_values), &[4.0e4, 40001.0, 40002.0, 40003.0]);
    test.add_input::<f32>(&[4], &[1.0, 1.0, 1.0, 1.0]);
    test.add_input::<f32>(&[4], &[0.0, 0.0, 0.0, 0.0]);
    test.add_output::<f32>(&dims(&dims_values), &[-1.3416355, -0.4472118, 0.4472118, 1.3416355]);
    test.set_output_rel_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_VeryLargeValues_NoNaN
#[test]
fn layer_norm_very_large_values_no_na_n() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", -1);
    let dims_values: Vec<i64> = vec![1, 4];
    test.add_input::<f32>(&dims(&dims_values), &[8.0e4, 80001.0, 80002.0, 80003.0]);
    test.add_input::<f32>(&[4], &[1.0, 1.0, 1.0, 1.0]);
    test.add_input::<f32>(&[4], &[0.0, 0.0, 0.0, 0.0]);
    test.add_output::<f32>(&dims(&dims_values), &[-1.3416355, -0.4472118, 0.4472118, 1.3416355]);
    test.set_output_rel_err(0.0001f32 as f64);
    test.run();
}

// LayerNormTest.LayerNorm_ZeroVariance
#[test]
fn layer_norm_zero_variance() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", -1);
    let dims_values: Vec<i64> = vec![1, 4];
    test.add_input::<f32>(&dims(&dims_values), &[5.0, 5.0, 5.0, 5.0]);
    test.add_input::<f32>(&[4], &[1.0, 1.0, 1.0, 1.0]);
    test.add_input::<f32>(&[4], &[0.5, 0.5, 0.5, 0.5]);
    test.add_output::<f32>(&dims(&dims_values), &[0.5, 0.5, 0.5, 0.5]);
    test.run();
}

// LayerNormTest.LayerNorm_ConstantWeights_LargeInput
#[test]
fn layer_norm_constant_weights_large_input() {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", -1);
    let dims_values: Vec<i64> = vec![1, 4];
    test.add_input::<f32>(&dims(&dims_values), &[2396.814, 2396.814, 2396.814, 2396.814]);
    test.add_input::<f32>(&[4], &[0.1, 0.1, 0.1, 0.1]);
    test.add_input::<f32>(&[4], &[0.1, 0.1, 0.1, 0.1]);
    test.add_output::<f32>(&dims(&dims_values), &[0.1, 0.1, 0.1, 0.1]);
    test.run();
}

/// The expected outputs of `BERTLayerNorm` and `BERTLayerNorm_NoBias`. The original takes them from running the
/// reference graphs `testdata/layernorm.onnx` and `testdata/layernorm_no_bias.onnx`, layer normalization written out
/// in elementary operators; here the same operators run in the test: the mean and the variance of each row of 128, the
/// row centred and divided by the root of the variance plus `epsilon`, times the scale, plus the bias when there is one.
fn reference_layer_norm(x: &[f32], scale: &[f32], bias: Option<&[f32]>, epsilon: f32) -> Vec<f32> {
    let width = scale.len();
    x.chunks(width)
        .flat_map(|row| {
            let mean = row.iter().sum::<f32>() / width as f32;
            let variance = row.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / width as f32;
            let denominator = (variance + epsilon).sqrt();
            row.iter()
                .enumerate()
                .map(|(i, v)| (v - mean) / denominator * scale[i] + bias.map_or(0.0, |b| b[i]))
                .collect::<Vec<f32>>()
        })
        .collect()
}

/// The original's `BERTLayerNorm` with its bias or without it (`BERTLayerNorm_NoBias`), the inputs drawn uniformly in
/// `[0, 1)` (the original seeds its generator from the clock; the seed here is fixed).
fn bert_layer_norm(with_bias: bool) {
    let mut test = OpTester::with_opset("LayerNormalization", 17);
    test.add_attribute_int("axis", -1);
    test.add_attribute_float("epsilon", 1e-12);
    let mut random = RandomValueGenerator::new(0);
    let x = random.uniform(4 * 128, 0.0, 1.0);
    test.add_input::<f32>(&[4, 128], &x);
    let scale = random.uniform(128, 0.0, 1.0);
    test.add_input::<f32>(&[128], &scale);
    let bias = with_bias.then(|| random.uniform(128, 0.0, 1.0));
    if let Some(bias) = &bias {
        test.add_input::<f32>(&[128], bias);
    }
    let expected = reference_layer_norm(&x, &scale, bias.as_deref(), 1e-12);
    test.add_output::<f32>(&[4, 128], &expected);
    test.run();
}

// LayerNormTest.BERTLayerNorm
#[test]
fn bert_layer_norm_with_bias() {
    bert_layer_norm(true);
}

// LayerNormTest.BERTLayerNorm_NoBias
#[test]
fn bert_layer_norm_no_bias() {
    bert_layer_norm(false);
}
