// Origin: fa97c211255058172009406d56529980c6c38a1415edb11e6f4972e482b1d7de
//! The original's tests of `test/providers/cpu/nn/rms_norm_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor): RMSNorm_Scale_Float16,
//! RMSNorm_Scale_Float16_OuterBroadcast_BxSx1_Axis2, RMSNorm_Scale_Float16_OuterInnerBroadcast_Axis1, RMSNorm_float16.

use crate::tests::support::{OpTester, dims};

// RMSNormalizationOpTest.RMSNorm
#[test]
fn rms_norm() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    let input_dims: Vec<i64> = vec![1, 2, 3];
    test.add_input::<f32>(&dims(&input_dims), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    let scale_dims: Vec<i64> = vec![3];
    test.add_input::<f32>(&dims(&scale_dims), &[1.0, 1.0, 1.0]);
    test.add_output::<f32>(&dims(&input_dims), &[0.4629, 0.9258, 1.3887, 0.7895, 0.9869, 1.1843]);
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale
#[test]
fn rms_norm_scale() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    let input_dims: Vec<i64> = vec![2, 2, 2];
    test.add_input::<f32>(
        &dims(&input_dims),
        &[-10.264, 8.6453, 43.1561, -0.641239, -8.2164, 0.11412, 41.3156, 3.0458],
    );
    let scale_dims: Vec<i64> = vec![2];
    test.add_input::<f32>(&dims(&scale_dims), &[-0.6953, 5.1824]);
    test.add_output::<f32>(
        &dims(&input_dims),
        &[0.7521, 4.7215, -0.9832, -0.1089, 0.9832, 0.1018, -0.9806, 0.5388],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_Scalar_Axis2
#[test]
fn rms_norm_scale_scalar_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 30];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 5, 3], &x);
    test.add_input_initializer::<f32>(&[], &[1.5], true);
    test.add_output::<f32>(
        &[2, 5, 3],
        &[
            0.0, 1.1619, 2.3238, 1.1023, 1.4697, 1.8371, 1.2771, 1.4899, 1.7027, 1.3455, 1.495,
            1.6445, 1.3819, 1.4971, 1.6122, 1.4044, 1.4981, 1.5917, 1.4197, 1.4986, 1.5775, 1.4308,
            1.499, 1.5671, 1.4392, 1.4992, 1.5592, 1.4458, 1.4994, 1.5529,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1x1x1_Axis2
#[test]
fn rms_norm_scale_1x1x1_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 1, 1], &[1.0], true);
    test.add_output::<f32>(
        &[2, 2, 2],
        &[0.0, (14142.0 / 10000.0), 0.7845, 1.1767, 0.8835, 1.1043, 0.9204, 1.0738],
    );
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_Vector3_Axis2
#[test]
fn rms_norm_scale_vector3_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 30];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 5, 3], &x);
    test.add_input_initializer::<f32>(&[3], &[1.5, 1.5, 1.5], true);
    test.add_output::<f32>(
        &[2, 5, 3],
        &[
            0.0, 1.1619, 2.3238, 1.1023, 1.4697, 1.8371, 1.2771, 1.4899, 1.7027, 1.3455, 1.495,
            1.6445, 1.3819, 1.4971, 1.6122, 1.4044, 1.4981, 1.5917, 1.4197, 1.4986, 1.5775, 1.4308,
            1.499, 1.5671, 1.4392, 1.4992, 1.5592, 1.4458, 1.4994, 1.5529,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1x1x3_Axis2
#[test]
fn rms_norm_scale_1x1x3_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 30];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 5, 3], &x);
    test.add_input_initializer::<f32>(&[1, 1, 3], &[1.5, 1.5, 1.5], true);
    test.add_output::<f32>(
        &[2, 5, 3],
        &[
            0.0, 1.1619, 2.3238, 1.1023, 1.4697, 1.8371, 1.2771, 1.4899, 1.7027, 1.3455, 1.495,
            1.6445, 1.3819, 1.4971, 1.6122, 1.4044, 1.4981, 1.5917, 1.4197, 1.4986, 1.5775, 1.4308,
            1.499, 1.5671, 1.4392, 1.4992, 1.5592, 1.4458, 1.4994, 1.5529,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_Bx1x3_Axis2
#[test]
fn rms_norm_scale_bx1x3_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 18];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[3, 2, 3], &x);
    test.add_input_initializer::<f32>(
        &[3, 1, 3],
        &[1.0, 1.0, 1.0, 1.2, 1.2, 1.2, 1.4, 1.4, 1.4],
        true,
    );
    test.add_output::<f32>(
        &[3, 2, 3],
        &[
            0.0, 0.7746, 1.5492, 0.7348, 0.9798, 1.2247, 1.0216, 1.1919, 1.3622, 1.0764, 1.196,
            1.3156, 1.2898, 1.3972, 1.5047, 1.3108, 1.3982, 1.4856,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1xSx3_Axis2
#[test]
fn rms_norm_scale_1x_sx3_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 24];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 4, 3], &x);
    test.add_input_initializer::<f32>(
        &[1, 4, 3],
        &[1.1, 1.1, 1.1, 1.2, 1.2, 1.2, 1.3, 1.3, 1.3, 1.4, 1.4, 1.4],
        true,
    );
    test.add_output::<f32>(
        &[2, 4, 3],
        &[
            0.0, 0.8521, 1.7041, 0.8818, 1.1758, 1.4697, 1.1068, 1.2912, 1.4757, 1.2558, 1.3954,
            1.5349, 1.0134, 1.0978, 1.1823, 1.1235, 1.1984, 1.2733, 1.2304, 1.2988, 1.3672, 1.3354,
            1.399, 1.4626,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_NoBroadcast_BxSx3_Axis2
#[test]
fn rms_norm_scale_no_broadcast_bx_sx3_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 30];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 5, 3], &x);
    let scale: Vec<f32> = vec![1.5; 30];
    test.add_input_initializer::<f32>(&[2, 5, 3], &scale, true);
    test.add_output::<f32>(
        &[2, 5, 3],
        &[
            0.0, 1.1619, 2.3238, 1.1023, 1.4697, 1.8371, 1.2771, 1.4899, 1.7027, 1.3455, 1.495,
            1.6445, 1.3819, 1.4971, 1.6122, 1.4044, 1.4981, 1.5917, 1.4197, 1.4986, 1.5775, 1.4308,
            1.499, 1.5671, 1.4392, 1.4992, 1.5592, 1.4458, 1.4994, 1.5529,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1xCx1x1_Axis1
#[test]
fn rms_norm_scale_1x_cx1x1_axis1() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 1);
    let mut x: Vec<f32> = vec![0.0; 16];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 4, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 4, 1, 1], &[1.1, 1.2, 1.3, 1.4], true);
    test.add_output::<f32>(
        &[1, 4, 2, 2],
        &[
            0.0, 0.1249516, 0.2499032, 0.3748548, 0.5452434, 0.6815542, 0.8178651, 0.9541759,
            1.1813605, 1.3290305, 1.4767007, 1.6243708, 1.9083518, 2.0673811, 2.2264102, 2.3854396,
        ],
    );
    test.set_output_abs_err(0.0001f32 as f64);
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1xCx1_Axis1
#[test]
fn rms_norm_scale_1x_cx1_axis1() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 1);
    let mut x: Vec<f32> = vec![0.0; 12];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 3, 2], &x);
    test.add_input_initializer::<f32>(&[1, 3, 1], &[1.0, 1.2, 1.4], true);
    test.add_output::<f32>(
        &[2, 3, 2],
        &[
            0.0, 0.33028895, 0.7926935, 1.1890403, 1.8496181, 2.3120227, 0.69205177, 0.8073937,
            1.107283, 1.2456933, 1.6147875, 1.7762662,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1x3x2x1_Axis1
#[test]
fn rms_norm_scale_1x3x2x1_axis1() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 1);
    let mut x: Vec<f32> = vec![0.0; 12];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 3, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 3, 2, 1], &[1.0, 1.1, 1.2, 1.3, 1.4, 1.5], true);
    test.add_output::<f32>(
        &[1, 3, 2, 2],
        &[
            0.0, 0.15399808, 0.33879578, 0.5081937, 0.7391908, 0.9239885, 1.201185, 1.4013826,
            1.7247784, 1.9403758, 2.309971, 2.5409684,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1xSx1xW_Axis2
#[test]
fn rms_norm_scale_1x_sx1x_w_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 2, 1, 2], &[1.0, 1.2, 1.4, 1.6], true);
    test.add_output::<f32>(
        &[1, 2, 2, 2],
        &[0.0, 0.6414, 1.069, 1.9243, 0.9978, 1.4254, 1.4967, 1.9956],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1x1xHx1_Axis2
#[test]
fn rms_norm_scale_1x1x_hx1_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 1, 2, 1], &[1.0, 1.3], true);
    test.add_output::<f32>(
        &[1, 2, 2, 2],
        &[0.0, 0.5345, 1.3898, 2.0846, 0.7127, 0.8909, 1.3898, 1.6214],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1x1x1xW_Axis2
#[test]
fn rms_norm_scale_1x1x1x_w_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 12];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 2, 2, 3], &x);
    test.add_input_initializer::<f32>(&[1, 1, 1, 3], &[1.0, 1.2, 1.4], true);
    test.add_output::<f32>(
        &[1, 2, 2, 3],
        &[
            0.0, 0.3963, 0.9248, 0.9909, 1.5854, 2.312, 0.6921, 0.9689, 1.2918, 1.0381, 1.3841,
            1.7763,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1xSx1x1_Axis2
#[test]
fn rms_norm_scale_1x_sx1x1_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 12];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 3, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 3, 1, 1], &[1.0, 1.2, 1.4], true);
    test.add_output::<f32>(
        &[1, 3, 2, 2],
        &[
            0.0, 0.5345, 1.069, 1.6036, 0.8552, 1.069, 1.2829, 1.4967, 1.1709, 1.3172, 1.4636,
            1.6099,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_Bx1x1xW_Axis2
#[test]
fn rms_norm_scale_bx1x1x_w_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[2, 1, 2, 2], &x);
    test.add_input_initializer::<f32>(&[2, 1, 1, 2], &[1.0, 1.1, 1.3, 1.4], true);
    test.add_output::<f32>(
        &[2, 1, 2, 2],
        &[0.0, 0.588, 1.069, 1.7639, 0.9265, 1.2472, 1.3898, 1.7461],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1x1xHxW_Axis2
#[test]
fn rms_norm_scale_1x1x_hx_w_axis2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 2);
    test.add_input::<f32>(
        &[1, 2, 2, 3],
        &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0],
    );
    test.add_input_initializer::<f32>(&[1, 1, 2, 3], &[1.0, 1.1, 1.2, 1.3, 1.4, 1.5], true);
    test.add_output::<f32>(
        &[1, 2, 2, 3],
        &[
            0.0, 0.3633, 0.7927, 1.2881, 1.8496, 2.4772, 0.6921, 0.8881, 1.1073, 1.3495, 1.6148,
            1.9031,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1xSx1xW_AxisNeg2
#[test]
fn rms_norm_scale_1x_sx1x_w_axis_neg2() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", -2);
    let mut x: Vec<f32> = vec![0.0; 8];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[1, 2, 2, 2], &x);
    test.add_input_initializer::<f32>(&[1, 2, 1, 2], &[1.0, 1.2, 1.4, 1.6], true);
    test.add_output::<f32>(
        &[1, 2, 2, 2],
        &[0.0, 0.6414, 1.069, 1.9243, 0.9978, 1.4254, 1.4967, 1.9956],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_1xSx1x1xC_Axis3
#[test]
fn rms_norm_scale_1x_sx1x1x_c_axis3() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 3);
    let b: i64 = 1;
    let s: i64 = 2;
    let h: i64 = 2;
    let w: i64 = 2;
    let c: i64 = 3;
    let mut x: Vec<f32> = vec![0.0; b as usize * s as usize * h as usize * w as usize * c as usize];
    for i in 0..(x.len() as usize) {
        x[i] = i as f32;
    }
    test.add_input::<f32>(&[b as usize, s as usize, h as usize, w as usize, c as usize], &x);
    test.add_input_initializer::<f32>(
        &[1, s as usize, 1, 1, c as usize],
        &[1.0, 1.1, 1.2, 1.3, 1.4, 1.5],
        true,
    );
    test.add_output::<f32>(
        &[b as usize, s as usize, h as usize, w as usize, c as usize],
        &[
            0.0, 0.3633, 0.7927, 0.9909, 1.4533, 1.9817, 0.6921, 0.8881, 1.1073, 1.0381, 1.2688,
            1.5225, 1.0685, 1.2466, 1.4383, 1.3356, 1.5342, 1.7465, 1.1375, 1.2931, 1.4584, 1.3271,
            1.4973, 1.6771,
        ],
    );
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_Scale_Broadcast_Inner_Mixed
#[test]
fn rms_norm_scale_broadcast_inner_mixed() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 1);
    let dims_values: Vec<i64> = vec![1, 2, 4];
    let x: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    test.add_input::<f32>(&dims(&dims_values), &x);
    let scale: Vec<f32> = vec![1.0, 0.5, 1.0, 0.5];
    test.add_input::<f32>(&[1, 4], &scale);
    let expected: Vec<f32> =
        vec![0.0, 0.119527, 0.478108, 0.358581, 0.956216, 0.597635, 1.434324, 0.836689];
    test.add_output::<f32>(&dims(&dims_values), &expected);
    test.run();
}

// RMSNormalizationOpTest.RMSNorm_InvalidScaleRank_GreaterThanInputRank_ShouldFail
#[test]
fn rms_norm_invalid_scale_rank_greater_than_input_rank_should_fail() {
    let mut test = OpTester::with_opset("RMSNormalization", 23);
    test.add_attribute_float("epsilon", 1.0e-5);
    test.add_attribute_int("axis", 1);
    let x_dims: Vec<i64> = vec![2, 4];
    let x: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    test.add_input::<f32>(&dims(&x_dims), &x);
    let scale_dims: Vec<i64> = vec![1, 2, 4];
    let scale: Vec<f32> = vec![1.0; 8];
    test.add_input::<f32>(&dims(&scale_dims), &scale);
    let dummy_y: Vec<f32> = vec![0.0; x.len()];
    test.add_output::<f32>(&dims(&x_dims), &dummy_y);
    test.run_expect_failure("Scale/Bias rank cannot exceed Input rank.");
}
