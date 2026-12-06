// Origin: b2fae85c821549c1c627714667ad186d6326dbd0525e1c8260ebb67c03577255
//! The original's tests of `test/contrib_ops/quantize_ops_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, dims};

fn test_dequantize_linear_per_tensor_float_uint8(use_initializer_except_x: bool) {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<u8>(&dims(&dims_values), &[0, 3, 128, 255]);
    test.add_input_initializer::<f32>(&[], &[2.0], use_initializer_except_x);
    test.add_input_initializer::<u8>(&[], &[128], use_initializer_except_x);
    test.add_output::<f32>(&dims(&dims_values), &[-256.0, -2.5e2, 0.0, 254.0]);
    test.run();
}

fn test_quantize_linear_per_tensor_float_uint8(use_initializer_except_x: bool) {
    let mut test = OpTester::with_domain("QuantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![16];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[
            0.0, 2.0, 3.0, -3.0, 2.9, -2.9, 3.1, -3.1, 254.0, -256.0, 255.0, -257.0, 256.0, -258.0,
            1.0e3, -1.0e3,
        ],
    );
    test.add_input_initializer::<f32>(&[], &[2.0], use_initializer_except_x);
    test.add_input_initializer::<u8>(&[], &[128], use_initializer_except_x);
    test.add_output::<u8>(
        &dims(&dims_values),
        &[128, 129, 130, 126, 129, 127, 130, 126, 255, 0, 255, 0, 255, 0, 255, 0],
    );
    test.run();
}

// DequantizeLinearOpTest.DequantizeLinear_per_tensor_float_uint8
#[test]
fn dequantize_linear_per_tensor_float_uint8() {
    test_dequantize_linear_per_tensor_float_uint8(false);
}

// DequantizeLinearOpTest.DequantizeLinear_per_tensor_float_uint8_use_initializer_except_x
#[test]
fn dequantize_linear_per_tensor_float_uint8_use_initializer_except_x() {
    test_dequantize_linear_per_tensor_float_uint8(true);
}

// DequantizeLinearOpTest.DequantizeLinear_per_tensor_float_int8
#[test]
fn dequantize_linear_per_tensor_float_int8() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<i8>(&dims(&dims_values), &[-30, -3, 100, 127]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_output::<f32>(&dims(&dims_values), &[-4.0e1, 14.0, 2.2e2, 274.0]);
    test.run();
}

// DequantizeLinearOpTest.DequantizeLinear_per_tensor_float_int16_cpu
#[test]
fn dequantize_linear_per_tensor_float_int16_cpu() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<i16>(&dims(&dims_values), &[-300, -30, -1025, 1270]);
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<i16>(&[], &[-1024], true);
    test.add_output::<f32>(&dims(&dims_values), &[1448.0, 1988.0, -2.0, 4588.0]);
    test.run();
}

// DequantizeLinearOpTest.DequantizeLinear_per_tensor_float_uint16_cpu
#[test]
fn dequantize_linear_per_tensor_float_uint16_cpu() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<u16>(&dims(&dims_values), &[30000, 31000, 32768, 33000]);
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<u16>(&[], &[32767], true);
    test.add_output::<f32>(&dims(&dims_values), &[-5534.0, -3534.0, 2.0, 466.0]);
    test.run();
}

// DequantizeLinearOpTest.DequantizeLinear_per_tensor_float_int32_cpu
#[test]
fn dequantize_linear_per_tensor_float_int32_cpu() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<i32>(&dims(&dims_values), &[-300, -30, -1025, 1270]);
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<i32>(&[], &[0], true);
    test.add_output::<f32>(&dims(&dims_values), &[-6.0e2, -6.0e1, -2.05e3, 2.54e3]);
    test.run();
}

// DequantizeLinearOpTest.DequantizeLinearOpTest_BroadcastTensorOfOne
#[test]
fn dequantize_linear_op_test_broadcast_tensor_of_one() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i32>(&[4], &[-30, -3, 100, 127]);
    test.add_input_initializer::<f32>(&[1], &[2.0], true);
    test.add_input_initializer::<i32>(&[1], &[0], true);
    test.add_output::<f32>(&[4], &[-6.0e1, -6.0, 2.0e2, 254.0]);
    test.run();
}

// DequantizeLinearContribOpTest.DequantizeLinear_0
#[test]
fn dequantize_linear_0() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<u8>(&dims(&dims_values), &[0, 1, 2, 3, 0, 1, 2, 3, 0, 10, 20, 30]);
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 4.0]);
    test.add_input::<u8>(&[3], &[0, 0, 0]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[0.0, 1.0, 2.0, 3.0, 0.0, 2.0, 4.0, 6.0, 0.0, 4.0e1, 8.0e1, 1.2e2],
    );
    test.run();
}

// DequantizeLinearContribOpTest.DequantizeLinear_1
#[test]
fn dequantize_linear_1() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<i8>(&dims(&dims_values), &[0, 1, 2, 3, 0, 2, 4, 6, 0, 10, 20, 30]);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[4], &[1.0, 2.0, 4.0, 8.0]);
    test.add_input::<i8>(&[4], &[0, -10, -20, -30]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[0.0, 22.0, 88.0, 264.0, 0.0, 24.0, 96.0, 288.0, 0.0, 4.0e1, 1.6e2, 4.8e2],
    );
    test.run();
}

// DequantizeLinearContribOpTest.DequantizeLinear_2
#[test]
fn dequantize_linear_2() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![2, 3, 2, 4];
    test.add_input::<i8>(
        &dims(&dims_values),
        &[
            7, 9, 10, 10, 5, 8, 9, 1, 8, 6, 7, 9, 10, 0, 7, 10, 8, 2, 6, 0, 5, 9, 8, 1, 2, 7, 5, 3,
            2, 4, 1, 3, 8, 7, 4, 8, 10, 1, 5, 5, 7, 7, 0, 2, 4, 4, 0, 5,
        ],
    );
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[3], &[1.0, 1.0e1, 7.0]);
    test.add_input::<i8>(&[3], &[10, 2, 1]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[
            -3.0, -1.0, 0.0, 0.0, -5.0, -2.0, -1.0, -9.0, 6.0e1, 4.0e1, 5.0e1, 7.0e1, 8.0e1,
            -2.0e1, 5.0e1, 8.0e1, 49.0, 7.0, 35.0, -7.0, 28.0, 56.0, 49.0, 0.0, -8.0, -3.0, -5.0,
            -7.0, -8.0, -6.0, -9.0, -7.0, 6.0e1, 5.0e1, 2.0e1, 6.0e1, 8.0e1, -1.0e1, 3.0e1, 3.0e1,
            42.0, 42.0, -7.0, 7.0, 21.0, 21.0, -7.0, 28.0,
        ],
    );
    test.run();
}

// DequantizeLinearContribOpTest.DequantizeLinear_3
#[test]
fn dequantize_linear_3() {
    let mut test = OpTester::with_domain("DequantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<u8>(&dims(&dims_values), &[0, 1, 2, 3, 0, 1, 2, 3, 0, 10, 20, 30]);
    test.add_attribute_int("axis", -2);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 4.0]);
    test.add_input::<u8>(&[3], &[0, 0, 0]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[0.0, 1.0, 2.0, 3.0, 0.0, 2.0, 4.0, 6.0, 0.0, 4.0e1, 8.0e1, 1.2e2],
    );
    test.run();
}

// QuantizeLinearContribOpTest.QuantizeLinear_per_tensor_float_uint8
#[test]
fn quantize_linear_per_tensor_float_uint8() {
    test_quantize_linear_per_tensor_float_uint8(false);
}

// QuantizeLinearContribOpTest.QuantizeLinear_per_tensor_float_int8
#[test]
fn quantize_linear_per_tensor_float_int8() {
    let mut test = OpTester::with_domain("QuantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![16];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[
            0.0, 2.0, 3.0, -3.0, 2.9, -2.9, 3.1, -3.1, 254.0, -256.0, 255.0, -257.0, 256.0, -258.0,
            1.0e3, -1.0e3,
        ],
    );
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<i8>(&[], &[1]);
    test.add_output::<i8>(
        &dims(&dims_values),
        &[1, 2, 3, -1, 2, 0, 3, -1, 127, -127, 127, -127, 127, -128, 127, -128],
    );
    test.run();
}

// QuantizeLinearContribOpTest.QuantizeLinear_per_tensor_float_uint16
#[test]
fn quantize_linear_per_tensor_float_uint16() {
    let mut test = OpTester::with_domain("QuantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![12];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[0.0, -128.0, 3.0, -3.0, 2.9, -2.9, 3.1, -3.1, 65536.0, -65534.0, 7.0e4, -7.0e4],
    );
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<u16>(&[], &[32767], true);
    test.add_output::<u16>(
        &dims(&dims_values),
        &[32767, 32703, 32769, 32765, 32768, 32766, 32769, 32765, 65535, 0, 65535, 0],
    );
    test.run();
}

// QuantizeLinearContribOpTest.QuantizeLinear_per_tensor_float_int16
#[test]
fn quantize_linear_per_tensor_float_int16() {
    let mut test = OpTester::with_domain("QuantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![16];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[
            0.0, -514.0, 3.0, -3.0, 2.9, -2.9, 3.1, -3.1, 65022.0, -66046.0, 65023.0, -66047.0,
            65024.0, -66048.0, 7.0e4, -7.0e4,
        ],
    );
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<i16>(&[], &[256], true);
    test.add_output::<i16>(
        &dims(&dims_values),
        &[
            256, -1, 258, 254, 257, 255, 258, 254, 32767, -32767, 32767, -32768, 32767, -32768,
            32767, -32768,
        ],
    );
    test.run();
}

// QuantizeLinearContribOpTest.QuantizeLinear_per_channel
#[test]
fn quantize_linear_per_channel() {
    let mut test = OpTester::with_domain("QuantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[0.0, 2.0, 3.0, 1.0e3, 0.0, 2.0, 3.0, 1.0e3, 0.0, 2.0, 3.0, 1.0e3],
    );
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 4.0]);
    test.add_input::<u8>(&[3], &[0, 0, 0]);
    test.add_output::<u8>(&dims(&dims_values), &[0, 2, 3, 255, 0, 1, 2, 255, 0, 0, 1, 250]);
    test.run();
}

// QuantizeLinearContribOpTest.QuantizeLinear_per_channel_negative_axis
#[test]
fn quantize_linear_per_channel_negative_axis() {
    let mut test = OpTester::with_domain("QuantizeLinear", 1, ONNX_DOMAIN_CONTRIB);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[0.0, 2.0, 3.0, 1.0e3, 0.0, 2.0, 3.0, 1.0e3, 0.0, 2.0, 3.0, 1.0e3],
    );
    test.add_attribute_int("axis", -2);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 4.0]);
    test.add_input::<u8>(&[3], &[0, 0, 0]);
    test.add_output::<u8>(&dims(&dims_values), &[0, 2, 3, 255, 0, 1, 2, 255, 0, 0, 1, 250]);
    test.run();
}
