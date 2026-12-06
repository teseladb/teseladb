// Origin: 573ae75529060846633c98985f89041185f77966e79c18db7c36f32d4719bc90
//! The original's tests of `test/providers/cpu/tensor/quantize_linear_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with their types (the inventory leaves out Float8, Int2x4, Int4x2, MLFloat16, UInt2x4, UInt4x2): Float8,
//! Float8_NoZeroPoint_FirstAxis, Float8_NoZeroPoint_LastAxis, Float8_NoZeroPoint_MiddleAxis,
//! IncompatibleBlockSizeWithX_Float8, IncompatibleBlockSizeWithX_Int_Cuda, Int2, Int2NoZeroPoint,
//! Int2_LargeInitializerInput, Int4, Int4NoZeroPoint, Int4_LargeInitializerInput, Large_Int2, Large_UInt2,
//! NagativeBlockSize_Float8, NagativeBlockSize_Int_Cuda, OddLarge_Int2, OddLarge_Int4, OddLarge_UInt2, OddLarge_UInt4,
//! Scalar, ScaleShapeUnmatchZeroPoint_Float8, ScaleShapeUnmatchZeroPoint_Int_Cuda, SignedInt4_NoZeroPoint_FirstAxis,
//! SignedInt4_NoZeroPoint_FirstAxis_Cuda, SignedInt4_NoZeroPoint_LastAxis, SignedInt4_NoZeroPoint_LastAxis_Cuda,
//! SignedInt4_NoZeroPoint_MiddleAxis, SignedInt4_NoZeroPoint_MiddleAxis_Cuda, SignedInt4_UseZeroPoint_FirstAxis,
//! SignedInt4_UseZeroPoint_FirstAxis_Cuda, SignedInt4_UseZeroPoint_LastAxis, SignedInt4_UseZeroPoint_LastAxis_Cuda,
//! SignedInt4_UseZeroPoint_MiddleAxis, SignedInt4_UseZeroPoint_MiddleAxis_Cuda, SignedInt_NoZeroPoint_FirstAxis_Cuda,
//! SignedInt_NoZeroPoint_LastAxis_Cuda, SignedInt_NoZeroPoint_MiddleAxis_Cuda, SignedInt_UseZeroPoint_FirstAxis_Cuda,
//! SignedInt_UseZeroPoint_LastAxis_Cuda, SignedInt_UseZeroPoint_MiddleAxis_Cuda, UInt2, UInt2NoZeroPoint, UInt4,
//! UInt4NoZeroPoint, Uint8, UnsignedInt4_NoZeroPoint_FirstAxis, UnsignedInt4_NoZeroPoint_FirstAxis_Cuda,
//! UnsignedInt4_NoZeroPoint_LastAxis, UnsignedInt4_NoZeroPoint_LastAxis_Cuda, UnsignedInt4_NoZeroPoint_MiddleAxis,
//! UnsignedInt4_NoZeroPoint_MiddleAxis_Cuda, UnsignedInt4_UseZeroPoint_FirstAxis,
//! UnsignedInt4_UseZeroPoint_FirstAxis_Cuda, UnsignedInt4_UseZeroPoint_LastAxis,
//! UnsignedInt4_UseZeroPoint_LastAxis_Cuda, UnsignedInt4_UseZeroPoint_MiddleAxis,
//! UnsignedInt4_UseZeroPoint_MiddleAxis_Cuda, UnsignedInt_NoZeroPoint_FirstAxis_Cuda,
//! UnsignedInt_NoZeroPoint_LastAxis_Cuda, UnsignedInt_NoZeroPoint_MiddleAxis_Cuda,
//! UnsignedInt_UseZeroPoint_FirstAxis_Cuda, UnsignedInt_UseZeroPoint_LastAxis_Cuda,
//! UnsignedInt_UseZeroPoint_MiddleAxis_Cuda.
//! The tests that call their helper with several types keep the calls whose types the inventory holds; those with
//! Int4x2, MLFloat16, UInt4x2 are out.
//! Out with their execution provider (they run only on another provider of the original):
//! Int8_5D_WithZeroPoint_Opset21_DML, Uint8_5D_NoZeroPoint_Opset21_DML.

use teseladb_infer::tensor::Element;

use crate::tests::support::{ExpectResult, OpTester, dims};

/// The original's `static_cast<T>(int)` into a quantized element type.
trait FromInt: Element {
    fn from_int(v: i64) -> Self;
}

macro_rules! from_int {
    ($($t:ty),*) => {$(
        impl FromInt for $t {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            fn from_int(v: i64) -> Self {
                v as $t
            }
        }
    )*};
}

from_int!(u8, i8, u16, i16, i32);

/// The original's `DequantizeLinearOp21BlockedTest_InvalidBlockSize_Int`: a blocked DequantizeLinear of opset 21 over
/// a 2 by 4 input whose block size or scale shape does not fit, which fails.
fn dequantize_linear_op21_blocked_test_invalid_block_size_int<
    Tin: FromInt,
    Tout: Element + From<f32>,
>(
    block_size: i64,
    scale_block_count: i64,
    zero_point_block_count: i64,
) {
    let mut test = OpTester::with_opset("DequantizeLinear", 21);
    let x_dims: [i64; 2] = [2, 4];
    let x_zero_point: Vec<Tin> =
        (0..2 * zero_point_block_count).map(|_| Tin::from_int(0)).collect();
    let x_scale: Vec<Tout> = (0..2 * scale_block_count).map(|_| Tout::from(2.0)).collect();
    let x: Vec<Tin> = (0..8i64).map(Tin::from_int).collect();
    let y: Vec<Tout> = (0..8u8).map(|i| Tout::from(f32::from(i) * 2.0)).collect();
    test.add_input::<Tin>(&dims(&x_dims), &x);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("block_size", block_size);
    test.add_input::<Tout>(&dims(&[2, scale_block_count]), &x_scale);
    test.add_input::<Tin>(&dims(&[2, zero_point_block_count]), &x_zero_point);
    test.add_output::<Tout>(&dims(&x_dims), &y);
    test.run_as(ExpectResult::Failure, "");
}

/// The original's `QuantizeLinearOp21BlockedTest_InvalidBlockSize_Int`: a blocked QuantizeLinear of opset 21 over a
/// 2 by 4 input whose block size or scale shape does not fit, which fails.
fn quantize_linear_op21_blocked_test_invalid_block_size_int<
    Tout: FromInt,
    Tin: Element + From<f32>,
>(
    block_size: i64,
    scale_block_count: i64,
    zero_point_block_count: i64,
) {
    let mut test = OpTester::with_opset("QuantizeLinear", 21);
    let x_dims: [i64; 2] = [2, 4];
    let x_zero_point: Vec<Tout> =
        (0..2 * zero_point_block_count).map(|_| Tout::from_int(0)).collect();
    let x_scale: Vec<Tin> = (0..2 * scale_block_count).map(|_| Tin::from(2.0)).collect();
    let x: Vec<Tin> = (0..8u8).map(|i| Tin::from(f32::from(i) * 2.0)).collect();
    let y: Vec<Tout> = (0..8i64).map(Tout::from_int).collect();
    test.add_input::<Tin>(&dims(&x_dims), &x);
    test.add_attribute_int("axis", 1);
    test.add_attribute_int("block_size", block_size);
    test.add_input::<Tin>(&dims(&[2, scale_block_count]), &x_scale);
    test.add_input::<Tout>(&dims(&[2, zero_point_block_count]), &x_zero_point);
    test.add_output::<Tout>(&dims(&x_dims), &y);
    test.run_as(ExpectResult::Failure, "");
}

/// The shape of a blocked scale: the dimensions of the input, with that of `axis` split in blocks of `block_size`.
fn blocked_scale_shape(x_dims: &[i64], axis: i64, block_size: i64) -> Vec<i64> {
    let non_neg_axis = if axis < 0 { axis + x_dims.len() as i64 } else { axis };
    x_dims
        .iter()
        .enumerate()
        .map(|(i, &d)| if i as i64 == non_neg_axis { (d + block_size - 1) / block_size } else { d })
        .collect()
}

/// The original's `DequantizeLinearOp21BlockedTest_Int_Succeed`: a blocked DequantizeLinear of opset 21, with a zero
/// point when `x_zero_point_` has values, that gives `y_`.
fn dequantize_linear_op21_blocked_test_int_succeed<Tin: FromInt, Tout: Element + From<f32>>(
    x_dims: &[i64],
    axis: i64,
    block_size: i64,
    x_: &[i64],
    x_scale_: &[f32],
    x_zero_point_: &[i64],
    y_: &[f32],
) {
    let mut test = OpTester::with_opset("DequantizeLinear", 21);
    let x_scale_shape = blocked_scale_shape(x_dims, axis, block_size);
    let use_zero_point = !x_zero_point_.is_empty();
    let y: Vec<Tout> = y_.iter().map(|&v| Tout::from(v)).collect();
    let x_scale: Vec<Tout> = x_scale_.iter().map(|&v| Tout::from(v)).collect();
    let x: Vec<Tin> = x_.iter().map(|&v| Tin::from_int(v)).collect();
    let x_zero_point: Vec<Tin> = x_zero_point_.iter().map(|&v| Tin::from_int(v)).collect();
    test.add_input::<Tin>(&dims(x_dims), &x);
    test.add_attribute_int("axis", axis);
    test.add_attribute_int("block_size", block_size);
    test.add_input::<Tout>(&dims(&x_scale_shape), &x_scale);
    if use_zero_point {
        test.add_input::<Tin>(&dims(&x_scale_shape), &x_zero_point);
    }
    test.add_output::<Tout>(&dims(x_dims), &y);
    test.run();
}

/// The original's `QuantizeLinearOp21BlockedTest_Int_Succeed`: a blocked QuantizeLinear of opset 21, with a zero
/// point when `zero_point_` has values, that gives `y_`.
fn quantize_linear_op21_blocked_test_int_succeed<Tout: FromInt, Tin: Element + From<f32>>(
    x_dims: &[i64],
    axis: i64,
    block_size: i64,
    x_: &[f32],
    scale_: &[f32],
    zero_point_: &[i64],
    y_: &[i64],
) {
    let mut test = OpTester::with_opset("QuantizeLinear", 21);
    let scale_shape = blocked_scale_shape(x_dims, axis, block_size);
    let use_zero_point = !zero_point_.is_empty();
    let x: Vec<Tin> = x_.iter().map(|&v| Tin::from(v)).collect();
    let scale: Vec<Tin> = scale_.iter().map(|&v| Tin::from(v)).collect();
    let y: Vec<Tout> = y_.iter().map(|&v| Tout::from_int(v)).collect();
    let zero_point: Vec<Tout> = zero_point_.iter().map(|&v| Tout::from_int(v)).collect();
    test.add_input::<Tin>(&dims(x_dims), &x);
    test.add_attribute_int("axis", axis);
    test.add_attribute_int("block_size", block_size);
    test.add_input::<Tin>(&dims(&scale_shape), &scale);
    if use_zero_point {
        test.add_input::<Tout>(&dims(&scale_shape), &zero_point);
    }
    test.add_output::<Tout>(&dims(x_dims), &y);
    test.run();
}

// DequantizeLinearOpTest.Uint8
#[test]
fn uint8() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<u8>(&dims(&dims_values), &[0, 3, 128, 255]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<u8>(&[], &[128]);
    test.add_output::<f32>(&dims(&dims_values), &[-256.0, -2.5e2, 0.0, 254.0]);
    test.run();
}

// DequantizeLinearOpTest.Int8
#[test]
fn int8() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<i8>(&dims(&dims_values), &[-30, -3, 100, 127]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_output::<f32>(&dims(&dims_values), &[-4.0e1, 14.0, 2.2e2, 274.0]);
    test.run();
}

// DequantizeLinearOpTest.Uint8_Large
#[test]
fn uint8_large() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let dims_values: Vec<i64> = vec![1, 1039];
    test.add_input::<u8>(&dims(&dims_values), &vec![1; 1039]);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_input::<u8>(&[], &[1]);
    test.add_output::<f32>(&dims(&dims_values), &vec![0.0; 1039]);
    test.run();
}

// DequantizeLinearOpTest.Int8_Large
#[test]
fn int8_large() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let dims_values: Vec<i64> = vec![1, 1039];
    test.add_input::<i8>(&dims(&dims_values), &vec![1; 1039]);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_input::<i8>(&[], &[1]);
    test.add_output::<f32>(&dims(&dims_values), &vec![0.0; 1039]);
    test.run();
}

// DequantizeLinearOpTest.Int8_NonAlignedSize_Initializer
#[test]
fn int8_non_aligned_size_initializer() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let k_num_elements: i64 = 135;
    let mut x_data: Vec<i8> = vec![0; k_num_elements as usize];
    let mut y_expected: Vec<f32> = vec![0.0; k_num_elements as usize];
    let scale: f32 = 0.5;
    let zero_point: i8 = 0;
    for i in 0..k_num_elements as usize {
        x_data[i] = (i % 127) as i8;
        y_expected[i] = f32::from(x_data[i] - zero_point) * scale;
    }
    test.add_input_initializer::<i8>(&[k_num_elements as usize], &x_data, true);
    test.add_input_initializer::<f32>(&[1], &[scale], true);
    test.add_input_initializer::<i8>(&[1], &[zero_point], true);
    test.add_output::<f32>(&[k_num_elements as usize], &y_expected);
    test.run();
}

// DequantizeLinearOpTest.Int16
#[test]
fn int16() {
    let mut test = OpTester::with_opset("DequantizeLinear", 21);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<i16>(&dims(&dims_values), &[-300, -30, -1025, 1270]);
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<i16>(&[], &[-1024], true);
    test.add_output::<f32>(&dims(&dims_values), &[1448.0, 1988.0, -2.0, 4588.0]);
    test.run();
}

// DequantizeLinearOpTest.Uint16
#[test]
fn uint16() {
    let mut test = OpTester::with_opset("DequantizeLinear", 21);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<u16>(&dims(&dims_values), &[30000, 31000, 32768, 33000]);
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<u16>(&[], &[32767], true);
    test.add_output::<f32>(&dims(&dims_values), &[-5534.0, -3534.0, 2.0, 466.0]);
    test.run();
}

// DequantizeLinearOpTest.Int32
#[test]
fn int32() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<i32>(&dims(&dims_values), &[-30, -3, 100, 127]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&dims(&dims_values), &[-6.0e1, -6.0, 2.0e2, 254.0]);
    test.run();
}

// DequantizeLinearOpTest.Int32_Non_Zero_Zero_Point
#[test]
fn int32_non_zero_zero_point() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let dims_values: Vec<i64> = vec![4];
    test.add_input::<i32>(&dims(&dims_values), &[-30, -3, 100, 127]);
    test.add_input_initializer::<f32>(&[], &[2.0], true);
    test.add_input_initializer::<i32>(&[], &[1], true);
    test.add_output::<f32>(&dims(&dims_values), &[-62.0, -8.0, 198.0, 252.0]);
    test.run();
}

// DequantizeLinearOpTest_BroadcastTensor.Int32
#[test]
fn dequantize_linear_op_test_broadcast_tensor_int32() {
    let mut test = OpTester::with_opset("DequantizeLinear", 13);
    test.add_input::<i32>(&[4], &[-30, -3, 100, 127]);
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(&[1], &[2.0]);
    test.add_input::<i32>(&[1], &[0]);
    test.add_output::<f32>(&[4], &[-6.0e1, -6.0, 2.0e2, 254.0]);
    test.run();
}

// DequantizeLinearOpTest.2D
#[test]
fn v2_d() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<u8>(&dims(&dims_values), &[0, 1, 2, 3, 0, 1, 2, 3, 0, 10, 20, 30]);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[0.0, 1.0, 2.0, 3.0, 0.0, 1.0, 2.0, 3.0, 0.0, 1.0e1, 2.0e1, 3.0e1],
    );
    test.run();
}

// DequantizeLinearOpTest.Scalar
#[test]
fn scalar() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    test.add_input::<i8>(&[], &[100]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_output::<f32>(&[], &[2.2e2]);
    test.run();
}

// DequantizeLinearOpTest.Without_Zero_Point
#[test]
fn without_zero_point() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    test.add_input::<i8>(&[], &[100]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[], &[2.0e2]);
    test.run();
}

// DequantizeLinearOpTest.No_Zero_Point_int8
#[test]
fn no_zero_point_int8() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    test.add_input::<i8>(&[1, 8], &[-10, 50, 100, 120, -9, 49, 99, 119]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[1, 8], &[-2.0e1, 1.0e2, 2.0e2, 2.4e2, -18.0, 98.0, 198.0, 238.0]);
    test.run();
}

// DequantizeLinearOpTest.No_Zero_Point_uint8
#[test]
fn no_zero_point_uint8() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    test.add_input::<u8>(&[1, 8], &[10, 50, 100, 180, 9, 49, 99, 179]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<f32>(&[1, 8], &[2.0e1, 1.0e2, 2.0e2, 3.6e2, 18.0, 98.0, 198.0, 358.0]);
    test.run();
}

// DequantizeLinearOpTest.Zero_Point_int8
#[test]
fn zero_point_int8() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    test.add_input::<i8>(&[1, 8], &[-10, 50, 100, 120, -9, 49, 99, 119]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_output::<f32>(&[1, 8], &[0.0, 1.2e2, 2.2e2, 2.6e2, 2.0, 118.0, 218.0, 258.0]);
    test.run();
}

// DequantizeLinearOpTest.Zero_Point_uint8
#[test]
fn zero_point_uint8() {
    let mut test = OpTester::with_opset("DequantizeLinear", 10);
    test.add_input::<u8>(&[1, 8], &[10, 50, 100, 180, 9, 49, 99, 119]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<u8>(&[], &[10]);
    test.add_output::<f32>(&[1, 8], &[0.0, 8.0e1, 1.8e2, 3.4e2, -2.0, 78.0, 178.0, 218.0]);
    test.run();
}

// DequantizeLinearOpTest.Per_Channel_Axis_Default
#[test]
fn per_channel_axis_default() {
    let mut test = OpTester::with_opset("DequantizeLinear", 13);
    let dims_values: Vec<i64> = vec![2, 3, 2, 4];
    test.add_input::<i8>(
        &dims(&dims_values),
        &[
            7, 9, 10, 10, 5, 8, 9, 1, 8, 6, 7, 9, 10, 0, 7, 10, 8, 2, 6, 0, 5, 9, 8, 1, 2, 7, 5, 3,
            2, 4, 1, 3, 8, 7, 4, 8, 10, 1, 5, 5, 7, 7, 0, 2, 4, 4, 0, 5,
        ],
    );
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

// DequantizeLinearOpTest.Per_Channel_Axis_0
#[test]
fn per_channel_axis_0() {
    let mut test = OpTester::with_opset("DequantizeLinear", 13);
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

// DequantizeLinearOpTest.Per_Channel_Axis_1_int8
#[test]
fn per_channel_axis_1_int8() {
    let mut test = OpTester::with_opset("DequantizeLinear", 13);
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

// DequantizeLinearOpTest.Per_Channel_Axis_1_int32
#[test]
fn per_channel_axis_1_int32() {
    let mut test = OpTester::with_opset("DequantizeLinear", 13);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<i32>(&dims(&dims_values), &[0, 1, 2, 3, 0, 2, 4, 6, 0, 10, 20, 30]);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[4], &[1.0, 2.0, 4.0, 8.0]);
    test.add_input::<i32>(&[4], &[0, 0, 0, 0]);
    test.add_output::<f32>(
        &dims(&dims_values),
        &[0.0, 2.0, 8.0, 24.0, 0.0, 4.0, 16.0, 48.0, 0.0, 2.0e1, 8.0e1, 2.4e2],
    );
    test.run();
}

// DequantizeLinearOpTest.Per_Channel_Neg_2
#[test]
fn per_channel_neg_2() {
    let mut test = OpTester::with_opset("DequantizeLinear", 13);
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

// QuantizeLinearOpTest.Uint8
#[test]
fn quantize_linear_op_test_uint8() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    let dims_values: Vec<i64> = vec![6];
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 2.0, 3.0, 1.0e3, -254.0, -1.0e3]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<u8>(&[], &[128]);
    test.add_output::<u8>(&dims(&dims_values), &[128, 129, 130, 255, 1, 0]);
    test.run();
}

// QuantizeLinearOpTest.Int8
#[test]
fn quantize_linear_op_test_int8() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    let dims_values: Vec<i64> = vec![6];
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 2.0, 3.0, 5.0, -2.0, -5.0]);
    test.add_input::<f32>(&[], &[0.039215688]);
    test.add_input::<i8>(&[], &[0]);
    test.add_output::<i8>(&dims(&dims_values), &[0, 51, 76, 127, -51, -127]);
    test.run();
}

// QuantizeLinearOpTest.Uint16
#[test]
fn quantize_linear_op_test_uint16() {
    let mut test = OpTester::with_opset("QuantizeLinear", 21);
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

// QuantizeLinearOpTest.Int16
#[test]
fn quantize_linear_op_test_int16() {
    let mut test = OpTester::with_opset("QuantizeLinear", 21);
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

// QuantizeLinearOpTest.Int8_NegativeZeroPoint
#[test]
fn int8_negative_zero_point() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    let dims_values: Vec<i64> = vec![8];
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 2.0, 3.0, 5.0, 6.0, -2.0, -5.0, -6.0]);
    test.add_input::<f32>(&[], &[0.039215688]);
    test.add_input::<i8>(&[], &[-23]);
    test.add_output::<i8>(&dims(&dims_values), &[-23, 28, 53, 104, 127, -74, -128, -128]);
    test.run();
}

// QuantizeLinearOpTest.Int8_PositiveZeroPoint
#[test]
fn int8_positive_zero_point() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    let dims_values: Vec<i64> = vec![8];
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 2.0, 3.0, 5.0, 6.0, -2.0, -5.0, -6.0]);
    test.add_input::<f32>(&[], &[0.039215688]);
    test.add_input::<i8>(&[], &[23]);
    test.add_output::<i8>(&dims(&dims_values), &[23, 74, 99, 127, 127, -28, -104, -128]);
    test.run();
}

// QuantizeLinearOpTest.2D
#[test]
fn quantize_linear_op_test_v2_d() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[0.0, 2.0, 3.0, 1.0e3, 0.0, 2.0, 3.0, 1.0e3, 0.0, 2.0, 3.0, 1.0e3],
    );
    test.add_input::<f32>(&[], &[4.0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<u8>(&dims(&dims_values), &[0, 0, 1, 250, 0, 0, 1, 250, 0, 0, 1, 250]);
    test.run();
}

// QuantizeLinearOpTest.Scalar
#[test]
fn quantize_linear_op_test_scalar() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    test.add_input::<f32>(&[], &[3.0]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<u8>(&[], &[128]);
    test.add_output::<u8>(&[], &[130]);
    test.run();
}

// QuantizeLinearOpTest.QuantizeLinear_Without_Zero_Point_Opset10
#[test]
fn quantize_linear_without_zero_point_opset10() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    test.add_input::<f32>(&[], &[3.0]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<u8>(&[], &[2]);
    test.run();
}

// QuantizeLinearOpTest.QuantizeLinear_Without_Zero_Point_Opset13
#[test]
fn quantize_linear_without_zero_point_opset13() {
    let mut test = OpTester::with_opset("QuantizeLinear", 13);
    test.add_input::<f32>(&[], &[3.0]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_output::<u8>(&[], &[2]);
    test.run();
}

// QuantizeLinearOpTest.QuantizeLinear_With_Zero_Point0
#[test]
fn quantize_linear_with_zero_point0() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    test.add_input::<f32>(&[], &[3.0]);
    test.add_input::<f32>(&[], &[2.0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_output::<u8>(&[], &[2]);
    test.run();
}

// QuantizeLinearOpTest.QuantizeLinear_With_Zero_Dim1
#[test]
fn quantize_linear_with_zero_dim1() {
    let mut test = OpTester::with_opset("QuantizeLinear", 10);
    test.add_input::<f32>(&[1], &[3.0]);
    test.add_input::<f32>(&[1], &[2.0]);
    test.add_output::<u8>(&[1], &[2]);
    test.run();
}

// QuantizeLinearOpTest.Per_Channel_Axis_Default
#[test]
fn quantize_linear_op_test_per_channel_axis_default() {
    let mut test = OpTester::with_opset("QuantizeLinear", 13);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[0.0, 2.0, 1.0, 1001.0, 1.0, 1.0, 2.0, 1.1e3, 2.0, 4.2, 3.0, 1.2e3],
    );
    test.add_input::<f32>(&[4], &[1.0, 2.0, 3.0, 2.0e1]);
    test.add_input::<u8>(&[4], &[64, 100, 127, 127]);
    test.add_output::<u8>(
        &dims(&dims_values),
        &[64, 101, 127, 177, 65, 100, 128, 182, 66, 102, 128, 187],
    );
    test.run();
}

// QuantizeLinearOpTest.Per_Channel_Axis_0
#[test]
fn quantize_linear_op_test_per_channel_axis_0() {
    let mut test = OpTester::with_opset("QuantizeLinear", 13);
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

// QuantizeLinearOpTest.Per_Channel_Axis_neg
#[test]
fn per_channel_axis_neg() {
    let mut test = OpTester::with_opset("QuantizeLinear", 13);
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

// DequantizeLinearOp21BlockedTest.NagativeBlockSize_Int
#[test]
fn nagative_block_size_int() {
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i8, f32>(-3, 2, 2);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<u8, f32>(-4, 2, 2);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i16, f32>(-5, 2, 2);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<u16, f32>(-6, 2, 2);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i32, f32>(-1, 2, 2);
}

// DequantizeLinearOp21BlockedTest.IncompatibleBlockSizeWithX_Int
#[test]
fn incompatible_block_size_with_x_int() {
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i8, f32>(3, 1, 1);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<u8, f32>(3, 3, 3);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i16, f32>(3, 1, 1);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<u16, f32>(3, 3, 3);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i32, f32>(3, 3, 3);
}

// DequantizeLinearOp21BlockedTest.ScaleShapeUnmatchZeroPoint_Int
#[test]
fn scale_shape_unmatch_zero_point_int() {
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i8, f32>(3, 2, 1);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<u8, f32>(3, 2, 3);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i16, f32>(3, 2, 1);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<u16, f32>(3, 2, 3);
    dequantize_linear_op21_blocked_test_invalid_block_size_int::<i32, f32>(3, 2, 3);
}

// DequantizeLinearOp21BlockedTest.SignedInt_NoZeroPoint_FirstAxis
#[test]
fn signed_int_no_zero_point_first_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = Vec::new();
    let x: Vec<i64> = vec![-7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, -8];
    let y_2: Vec<f32> = vec![
        14.0, 24.0, -17.5, -4.0, 6.0, 8.0, -3.5, 0.0, 2.0, 8.0, -10.5, -4.0, 1.0e1, 24.0, -24.5,
        8.0,
    ];
    let y_3: Vec<f32> = vec![
        14.0, 24.0, -17.5, -4.0, 6.0, 8.0, -3.5, 0.0, -2.0, -8.0, 10.5, 4.0, 1.0e1, 24.0, -24.5,
        8.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i32, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i32, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.SignedInt_UseZeroPoint_FirstAxis
#[test]
fn signed_int_use_zero_point_first_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![-6, -4, -3, -1, 0, 2, 4, 7];
    let x: Vec<i64> = vec![-7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, -8];
    let y_2: Vec<f32> = vec![
        2.0, 8.0, -7.0, -3.0, -6.0, -8.0, 7.0, 1.0, 2.0, 0.0, 3.5, 3.0, 1.0e1, 16.0, -10.5, 15.0,
    ];
    let y_3: Vec<f32> = vec![
        2.0, 8.0, -7.0, -3.0, -6.0, -8.0, 7.0, 1.0, -14.0, -24.0, 21.0, 5.0, 1.0e1, 16.0, -10.5,
        15.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.SignedInt_NoZeroPoint_MiddleAxis
#[test]
fn signed_int_no_zero_point_middle_axis() {
    let zero_point: Vec<i64> = vec![];
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let x: Vec<i64> = vec![-7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, -8];
    let y_2: Vec<f32> = vec![
        14.0, 24.0, 1.0e1, 16.0, -10.5, -2.0, -3.5, 0.0, 2.0, 8.0, 6.0, 16.0, -17.5, -6.0, -24.5,
        8.0,
    ];
    let y_3: Vec<f32> = vec![
        14.0, 24.0, 1.0e1, 16.0, 6.0, 8.0, -3.5, 0.0, 2.0, 8.0, 6.0, 16.0, 1.0e1, 24.0, -24.5, 8.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i32, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i32, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.SignedInt_UseZeroPoint_MiddleAxis
#[test]
fn signed_int_use_zero_point_middle_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![-6, -4, -3, -1, 0, 2, 4, 7];
    let x: Vec<i64> = vec![-7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, -8];
    let y_2: Vec<f32> =
        vec![2.0, 8.0, -2.0, 0.0, 0.0, -1.0, 7.0, 1.0, 2.0, 0.0, 6.0, 8.0, -3.5, 1.0, -10.5, 15.0];
    let y_3: Vec<f32> = vec![
        2.0, 8.0, -2.0, 0.0, -6.0, -8.0, 7.0, 1.0, 2.0, 0.0, 6.0, 8.0, 1.0e1, 16.0, -10.5, 15.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.SignedInt_NoZeroPoint_LastAxis
#[test]
fn signed_int_no_zero_point_last_axis() {
    let zero_point: Vec<i64> = vec![];
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let x: Vec<i64> = vec![-7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, -8];
    let y_2: Vec<f32> = vec![
        14.0, 12.0, 2.0e1, 16.0, -10.5, -7.0, -1.0, 0.0, 2.0, 4.0, 12.0, 16.0, -17.5, -21.0, -7.0,
        8.0,
    ];
    let y_3: Vec<f32> = vec![
        14.0, 12.0, 1.0e1, 16.0, -10.5, -7.0, -3.5, 0.0, 2.0, 4.0, 6.0, 16.0, -17.5, -21.0, -24.5,
        8.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i32, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i32, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.SignedInt_UseZeroPoint_LastAxis
#[test]
fn signed_int_use_zero_point_last_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![-6, -4, -3, -1, 0, 2, 4, 7];
    let x: Vec<i64> = vec![-7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, -8];
    let y_2: Vec<f32> =
        vec![2.0, 0.0, 4.0, 0.0, 0.0, 3.5, 0.0, 1.0, 2.0, 4.0, 4.0, 8.0, -3.5, -7.0, 0.0, 15.0];
    let y_3: Vec<f32> =
        vec![2.0, 0.0, -2.0, 0.0, 0.0, 3.5, 7.0, 1.0, 2.0, 4.0, 6.0, 8.0, -3.5, -7.0, -10.5, 15.0];
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.UnsignedInt_NoZeroPoint_FirstAxis
#[test]
fn unsigned_int_no_zero_point_first_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![];
    let x: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let y_2: Vec<f32> = vec![
        0.0, -4.0, 7.0, 3.0, -8.0, -2.0e1, 21.0, 7.0, 16.0, 36.0, -35.0, -11.0, 24.0, 52.0, -49.0,
        -15.0,
    ];
    let y_3: Vec<f32> = vec![
        0.0, -4.0, 7.0, 3.0, -8.0, -2.0e1, 21.0, 7.0, -16.0, -36.0, 35.0, 11.0, 24.0, 52.0, -49.0,
        -15.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.UnsignedInt_UseZeroPoint_FirstAxis
#[test]
fn unsigned_int_use_zero_point_first_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![2, 0, 1, 9, 13, 5, 11, 6];
    let x: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let y_2: Vec<f32> = vec![
        4.0, -4.0, 3.5, -6.0, -4.0, -2.0e1, 17.5, -2.0, -1.0e1, 16.0, 3.5, -5.0, -2.0, 32.0, -10.5,
        -9.0,
    ];
    let y_3: Vec<f32> = vec![
        4.0, -4.0, 3.5, -6.0, -4.0, -2.0e1, 17.5, -2.0, -12.0, -36.0, 31.5, 2.0, -2.0, 32.0, -10.5,
        -9.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 2, 2],
        0,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 2, 2],
        0,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.UnsignedInt_NoZeroPoint_MiddleAxis
#[test]
fn unsigned_int_no_zero_point_middle_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![];
    let x: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let y_2: Vec<f32> = vec![
        0.0, -4.0, -4.0, -12.0, 14.0, 5.0, 21.0, 7.0, 16.0, 36.0, 2.0e1, 44.0, -42.0, -13.0, -49.0,
        -15.0,
    ];
    let y_3: Vec<f32> = vec![
        0.0, -4.0, -4.0, -12.0, -8.0, -2.0e1, 21.0, 7.0, 16.0, 36.0, 2.0e1, 44.0, 24.0, 52.0,
        -49.0, -15.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.UnsignedInt_UseZeroPoint_MiddleAxis
#[test]
fn unsigned_int_use_zero_point_middle_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![2, 0, 1, 9, 13, 5, 11, 6];
    let x: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let y_2: Vec<f32> = vec![
        4.0, -4.0, 0.0, -12.0, 10.5, -4.0, 17.5, -2.0, -1.0e1, 16.0, -6.0, 24.0, -3.5, -7.0, -10.5,
        -9.0,
    ];
    let y_3: Vec<f32> = vec![
        4.0, -4.0, 0.0, -12.0, -4.0, -2.0e1, 17.5, -2.0, -1.0e1, 16.0, -6.0, 24.0, -2.0, 32.0,
        -10.5, -9.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 2],
        1,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 2],
        1,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.UnsignedInt_NoZeroPoint_LastAxis
#[test]
fn unsigned_int_no_zero_point_last_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![];
    let x: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let y_2: Vec<f32> = vec![
        0.0, -2.0, -8.0, -12.0, 14.0, 17.5, 6.0, 7.0, 16.0, 18.0, 4.0e1, 44.0, -42.0, -45.5, -14.0,
        -15.0,
    ];
    let y_3: Vec<f32> = vec![
        0.0, -2.0, -4.0, -12.0, 14.0, 17.5, 21.0, 7.0, 16.0, 18.0, 2.0e1, 44.0, -42.0, -45.5,
        -49.0, -15.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// DequantizeLinearOp21BlockedTest.UnsignedInt_UseZeroPoint_LastAxis
#[test]
fn unsigned_int_use_zero_point_last_axis() {
    let x_scale: Vec<f32> = vec![-2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0];
    let zero_point: Vec<i64> = vec![2, 0, 1, 9, 13, 5, 11, 6];
    let x: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let y_2: Vec<f32> = vec![
        4.0, 2.0, -8.0, -12.0, 10.5, 14.0, -3.0, -2.0, -1.0e1, -8.0, 2.0e1, 24.0, -3.5, -7.0, -8.0,
        -9.0,
    ];
    let y_3: Vec<f32> = vec![
        4.0, 2.0, 0.0, -12.0, 10.5, 14.0, 17.5, -2.0, -1.0e1, -8.0, -6.0, 24.0, -3.5, -7.0, -10.5,
        -9.0,
    ];
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 2, 4],
        2,
        2,
        &x,
        &x_scale,
        &zero_point,
        &y_2,
    );
    dequantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 2, 4],
        2,
        3,
        &x,
        &x_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.NagativeBlockSize_Int
#[test]
fn quantize_linear_op21_blocked_test_nagative_block_size_int() {
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i8, f32>(-3, 2, 2);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<u8, f32>(-4, 2, 2);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i16, f32>(-5, 2, 2);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<u16, f32>(-6, 2, 2);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i32, f32>(-1, 2, 2);
}

// QuantizeLinearOp21BlockedTest.IncompatibleBlockSizeWithX_Int
#[test]
fn quantize_linear_op21_blocked_test_incompatible_block_size_with_x_int() {
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i8, f32>(3, 1, 1);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<u8, f32>(3, 3, 3);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i16, f32>(3, 1, 1);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<u16, f32>(3, 3, 3);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i32, f32>(3, 3, 3);
}

// QuantizeLinearOp21BlockedTest.ScaleShapeUnmatchZeroPoint_Int
#[test]
fn quantize_linear_op21_blocked_test_scale_shape_unmatch_zero_point_int() {
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i8, f32>(3, 2, 1);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<u8, f32>(3, 2, 3);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i16, f32>(3, 2, 1);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<u16, f32>(3, 2, 3);
    quantize_linear_op21_blocked_test_invalid_block_size_int::<i32, f32>(3, 2, 3);
}

// QuantizeLinearOp21BlockedTest.SignedInt_NoZeroPoint_FirstAxis
#[test]
fn quantize_linear_op21_blocked_test_signed_int_no_zero_point_first_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0,
        2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0,
    ];
    let x: Vec<f32> = vec![
        14.0, 24.0, -17.5, -4.0, 14.0, 24.0, -17.5, -4.0, 14.0, 24.0, -17.5, -4.0, 14.0, 24.0,
        -17.5, -4.0, 6.0, 8.0, -3.5, 0.0, 6.0, 8.0, -3.5, 0.0, 6.0, 8.0, -3.5, 0.0, 6.0, 8.0, -3.5,
        0.0, 2.0, 8.0, -10.5, -4.0, 2.0, 8.0, -10.5, -4.0, 2.0, 8.0, -10.5, -4.0, 2.0, 8.0, -10.5,
        -4.0, 1.0e1, 24.0, -24.5, 8.0, 1.0e1, 24.0, -24.5, 8.0, 1.0e1, 24.0, -24.5, 8.0, 1.0e1,
        24.0, -24.5, 8.0,
    ];
    let y_2: Vec<i64> = vec![
        -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -3, -2, -1, 0, -3, -2, -1,
        0, -3, -2, -1, 0, -3, -2, -1, 0, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7,
        -8, 5, 6, 7, -8, 5, 6, 7, -8, 5, 6, 7, -8,
    ];
    let y_3: Vec<i64> = vec![
        -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -3, -2, -1, 0, -3, -2, -1,
        0, -3, -2, -1, 0, -3, -2, -1, 0, -1, -2, -3, -4, -1, -2, -3, -4, -1, -2, -3, -4, -1, -2,
        -3, -4, 5, 6, 7, -8, 5, 6, 7, -8, 5, 6, 7, -8, 5, 6, 7, -8,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.SignedInt_UseZeroPoint_FirstAxis
#[test]
fn quantize_linear_op21_blocked_test_signed_int_use_zero_point_first_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0,
        2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![
        -6, -4, -3, -1, -6, -4, -3, -1, -6, -4, -3, -1, -6, -4, -3, -1, 0, 2, 4, 7, 0, 2, 4, 7, 0,
        2, 4, 7, 0, 2, 4, 7,
    ];
    let x: Vec<f32> = vec![
        2.0, 8.0, -7.0, -3.0, 2.0, 8.0, -7.0, -3.0, 2.0, 8.0, -7.0, -3.0, 2.0, 8.0, -7.0, -3.0,
        -6.0, -8.0, 7.0, 1.0, -6.0, -8.0, 7.0, 1.0, -6.0, -8.0, 7.0, 1.0, -6.0, -8.0, 7.0, 1.0,
        2.0, 0.0, 3.5, 3.0, 2.0, 0.0, 3.5, 3.0, 2.0, 0.0, 3.5, 3.0, 2.0, 0.0, 3.5, 3.0, 1.0e1,
        16.0, -10.5, 15.0, 1.0e1, 16.0, -10.5, 15.0, 1.0e1, 16.0, -10.5, 15.0, 1.0e1, 16.0, -10.5,
        15.0,
    ];
    let y_2: Vec<i64> = vec![
        -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -3, -2, -1, 0, -3, -2, -1,
        0, -3, -2, -1, 0, -3, -2, -1, 0, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 5, 6, 7,
        -8, 5, 6, 7, -8, 5, 6, 7, -8, 5, 6, 7, -8,
    ];
    let y_3: Vec<i64> = vec![
        -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -7, -6, -5, -4, -3, -2, -1, 0, -3, -2, -1,
        0, -3, -2, -1, 0, -3, -2, -1, 0, -7, -4, -2, 2, -7, -4, -2, 2, -7, -4, -2, 2, -7, -4, -2,
        2, 5, 6, 7, -8, 5, 6, 7, -8, 5, 6, 7, -8, 5, 6, 7, -8,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.SignedInt_NoZeroPoint_MiddleAxis
#[test]
fn quantize_linear_op21_blocked_test_signed_int_no_zero_point_middle_axis() {
    let zero_point: Vec<i64> = vec![
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0,
    ];
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, -2.0, -4.0, -2.0, -4.0, -2.0, -4.0, 3.5, 1.0, 3.5, 1.0, 3.5, 1.0, 3.5, 1.0,
        2.0, 4.0, 2.0, 4.0, 2.0, 4.0, 2.0, 4.0, -3.5, -1.0, -3.5, -1.0, -3.5, -1.0, -3.5, -1.0,
    ];
    let x: Vec<f32> = vec![
        14.0, 24.0, 14.0, 24.0, 14.0, 24.0, 14.0, 24.0, 1.0e1, 16.0, 1.0e1, 16.0, 1.0e1, 16.0,
        1.0e1, 16.0, -10.5, -2.0, -10.5, -2.0, -10.5, -2.0, -10.5, -2.0, -3.5, 0.0, -3.5, 0.0,
        -3.5, 0.0, -3.5, 0.0, 2.0, 8.0, 2.0, 8.0, 2.0, 8.0, 2.0, 8.0, 6.0, 16.0, 6.0, 16.0, 6.0,
        16.0, 6.0, 16.0, -17.5, -6.0, -17.5, -6.0, -17.5, -6.0, -17.5, -6.0, -24.5, 8.0, -24.5,
        8.0, -24.5, 8.0, -24.5, 8.0,
    ];
    let y_2: Vec<i64> = vec![
        -7, -6, -7, -6, -7, -6, -7, -6, -5, -4, -5, -4, -5, -4, -5, -4, -3, -2, -3, -2, -3, -2, -3,
        -2, -1, 0, -1, 0, -1, 0, -1, 0, 1, 2, 1, 2, 1, 2, 1, 2, 3, 4, 3, 4, 3, 4, 3, 4, 5, 6, 5, 6,
        5, 6, 5, 6, 7, -8, 7, -8, 7, -8, 7, -8,
    ];
    let y_3: Vec<i64> = vec![
        -7, -6, -7, -6, -7, -6, -7, -6, -5, -4, -5, -4, -5, -4, -5, -4, 5, 0, 5, 0, 5, 0, 5, 0, -1,
        0, -1, 0, -1, 0, -1, 0, 1, 2, 1, 2, 1, 2, 1, 2, 3, 4, 3, 4, 3, 4, 3, 4, -9, -2, -9, -2, -9,
        -2, -9, -2, 7, -8, 7, -8, 7, -8, 7, -8,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.SignedInt_UseZeroPoint_MiddleAxis
#[test]
fn quantize_linear_op21_blocked_test_signed_int_use_zero_point_middle_axis() {
    let zero_point: Vec<i64> = vec![
        -6, -4, -6, -4, -6, -4, -6, -4, -3, -1, -3, -1, -3, -1, -3, -1, 0, 2, 0, 2, 0, 2, 0, 2, 4,
        7, 4, 7, 4, 7, 4, 7,
    ];
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, -2.0, -4.0, -2.0, -4.0, -2.0, -4.0, 3.5, 1.0, 3.5, 1.0, 3.5, 1.0, 3.5, 1.0,
        2.0, 4.0, 2.0, 4.0, 2.0, 4.0, 2.0, 4.0, -3.5, -1.0, -3.5, -1.0, -3.5, -1.0, -3.5, -1.0,
    ];
    let x: Vec<f32> = vec![
        2.0, 8.0, 2.0, 8.0, 2.0, 8.0, 2.0, 8.0, -2.0, 0.0, -2.0, 0.0, -2.0, 0.0, -2.0, 0.0, 0.0,
        -1.0, 0.0, -1.0, 0.0, -1.0, 0.0, -1.0, 7.0, 1.0, 7.0, 1.0, 7.0, 1.0, 7.0, 1.0, 2.0, 0.0,
        2.0, 0.0, 2.0, 0.0, 2.0, 0.0, 6.0, 8.0, 6.0, 8.0, 6.0, 8.0, 6.0, 8.0, -3.5, 1.0, -3.5, 1.0,
        -3.5, 1.0, -3.5, 1.0, -10.5, 15.0, -10.5, 15.0, -10.5, 15.0, -10.5, 15.0,
    ];
    let y_2: Vec<i64> = vec![
        -7, -6, -7, -6, -7, -6, -7, -6, -5, -4, -5, -4, -5, -4, -5, -4, -3, -2, -3, -2, -3, -2, -3,
        -2, -1, 0, -1, 0, -1, 0, -1, 0, 1, 2, 1, 2, 1, 2, 1, 2, 3, 4, 3, 4, 3, 4, 3, 4, 5, 6, 5, 6,
        5, 6, 5, 6, 7, -8, 7, -8, 7, -8, 7, -8,
    ];
    let y_3: Vec<i64> = vec![
        -7, -6, -7, -6, -7, -6, -7, -6, -5, -4, -5, -4, -5, -4, -5, -4, -6, -4, -6, -4, -6, -4, -6,
        -4, -1, 0, -1, 0, -1, 0, -1, 0, 1, 2, 1, 2, 1, 2, 1, 2, 3, 4, 3, 4, 3, 4, 3, 4, -2, 2, -2,
        2, -2, 2, -2, 2, 7, -8, 7, -8, 7, -8, 7, -8,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.SignedInt_NoZeroPoint_LastAxis
#[test]
fn quantize_linear_op21_blocked_test_signed_int_no_zero_point_last_axis() {
    let zero_point: Vec<i64> = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, -2.0, -4.0, 3.5, 1.0, 3.5, 1.0, 2.0, 4.0, 2.0, 4.0, -3.5, -1.0, -3.5, -1.0,
    ];
    let x: Vec<f32> = vec![
        14.0, 12.0, 14.0, 12.0, 2.0e1, 16.0, 2.0e1, 16.0, 14.0, 12.0, 14.0, 12.0, 2.0e1, 16.0,
        2.0e1, 16.0, -10.5, -7.0, -10.5, -7.0, -1.0, 0.0, -1.0, 0.0, -10.5, -7.0, -10.5, -7.0,
        -1.0, 0.0, -1.0, 0.0, 2.0, 4.0, 2.0, 4.0, 12.0, 16.0, 12.0, 16.0, 2.0, 4.0, 2.0, 4.0, 12.0,
        16.0, 12.0, 16.0, -17.5, -21.0, -17.5, -21.0, -7.0, 8.0, -7.0, 8.0, -17.5, -21.0, -17.5,
        -21.0, -7.0, 8.0, -7.0, 8.0,
    ];
    let y_2: Vec<i64> = vec![
        -7, -6, -7, -6, -5, -4, -5, -4, -7, -6, -7, -6, -5, -4, -5, -4, -3, -2, -3, -2, -1, 0, -1,
        0, -3, -2, -3, -2, -1, 0, -1, 0, 1, 2, 1, 2, 3, 4, 3, 4, 1, 2, 1, 2, 3, 4, 3, 4, 5, 6, 5,
        6, 7, -8, 7, -8, 5, 6, 5, 6, 7, -8, 7, -8,
    ];
    let y_3: Vec<i64> = vec![
        -7, -6, -7, -6, -10, -4, -5, -4, -7, -6, -7, -6, -10, -4, -5, -4, -3, -2, -3, -2, 0, 0, -1,
        0, -3, -2, -3, -2, 0, 0, -1, 0, 1, 2, 1, 2, 6, 4, 3, 4, 1, 2, 1, 2, 6, 4, 3, 4, 5, 6, 5, 6,
        2, -8, 7, -8, 5, 6, 5, 6, 2, -8, 7, -8,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.SignedInt_UseZeroPoint_LastAxis
#[test]
fn quantize_linear_op21_blocked_test_signed_int_use_zero_point_last_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, -2.0, -4.0, 3.5, 1.0, 3.5, 1.0, 2.0, 4.0, 2.0, 4.0, -3.5, -1.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![-6, -4, -6, -4, -3, -1, -3, -1, 0, 2, 0, 2, 4, 7, 4, 7];
    let x: Vec<f32> = vec![
        2.0, 0.0, 2.0, 0.0, 4.0, 0.0, 4.0, 0.0, 2.0, 0.0, 2.0, 0.0, 4.0, 0.0, 4.0, 0.0, 0.0, 3.5,
        0.0, 3.5, 0.0, 1.0, 0.0, 1.0, 0.0, 3.5, 0.0, 3.5, 0.0, 1.0, 0.0, 1.0, 2.0, 4.0, 2.0, 4.0,
        4.0, 8.0, 4.0, 8.0, 2.0, 4.0, 2.0, 4.0, 4.0, 8.0, 4.0, 8.0, -3.5, -7.0, -3.5, -7.0, 0.0,
        15.0, 0.0, 15.0, -3.5, -7.0, -3.5, -7.0, 0.0, 15.0, 0.0, 15.0,
    ];
    let y_2: Vec<i64> = vec![
        -7, -6, -7, -6, -5, -4, -5, -4, -7, -6, -7, -6, -5, -4, -5, -4, -3, -2, -3, -2, -1, 0, -1,
        0, -3, -2, -3, -2, -1, 0, -1, 0, 1, 2, 1, 2, 3, 4, 3, 4, 1, 2, 1, 2, 3, 4, 3, 4, 5, 6, 5,
        6, 7, -8, 7, -8, 5, 6, 5, 6, 7, -8, 7, -8,
    ];
    let y_3: Vec<i64> = vec![
        -7, -6, -7, -6, -8, -4, -5, -4, -7, -6, -7, -6, -8, -4, -5, -4, -3, -2, -3, -2, -3, 0, -1,
        0, -3, -2, -3, -2, -3, 0, -1, 0, 1, 2, 1, 2, 2, 4, 3, 4, 1, 2, 1, 2, 2, 4, 3, 4, 5, 6, 5,
        6, 4, -8, 7, -8, 5, 6, 5, 6, 4, -8, 7, -8,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i8, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<i16, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.UnsignedInt_NoZeroPoint_FirstAxis
#[test]
fn quantize_linear_op21_blocked_test_unsigned_int_no_zero_point_first_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0,
        2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0,
    ];
    let x: Vec<f32> = vec![
        0.0, -4.0, 7.0, 3.0, 0.0, -4.0, 7.0, 3.0, 0.0, -4.0, 7.0, 3.0, 0.0, -4.0, 7.0, 3.0, -8.0,
        -2.0e1, 21.0, 7.0, -8.0, -2.0e1, 21.0, 7.0, -8.0, -2.0e1, 21.0, 7.0, -8.0, -2.0e1, 21.0,
        7.0, 16.0, 36.0, -35.0, -11.0, 16.0, 36.0, -35.0, -11.0, 16.0, 36.0, -35.0, -11.0, 16.0,
        36.0, -35.0, -11.0, 24.0, 52.0, -49.0, -15.0, 24.0, 52.0, -49.0, -15.0, 24.0, 52.0, -49.0,
        -15.0, 24.0, 52.0, -49.0, -15.0,
    ];
    let y_2: Vec<i64> = vec![
        0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5,
        6, 7, 8, 9, 10, 11, 8, 9, 10, 11, 8, 9, 10, 11, 8, 9, 10, 11, 12, 13, 14, 15, 12, 13, 14,
        15, 12, 13, 14, 15, 12, 13, 14, 15,
    ];
    let y_3: Vec<i64> = vec![
        0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5,
        6, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 12, 13, 14, 15, 12, 13, 14, 15, 12,
        13, 14, 15, 12, 13, 14, 15,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.UnsignedInt_UseZeroPoint_FirstAxis
#[test]
fn quantize_linear_op21_blocked_test_unsigned_int_use_zero_point_first_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0, -2.0, -4.0, 3.5, 1.0,
        2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0, 2.0, 4.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![
        2, 0, 1, 9, 2, 0, 1, 9, 2, 0, 1, 9, 2, 0, 1, 9, 13, 5, 11, 6, 13, 5, 11, 6, 13, 5, 11, 6,
        13, 5, 11, 6,
    ];
    let x: Vec<f32> = vec![
        4.0, -4.0, 3.5, -6.0, 4.0, -4.0, 3.5, -6.0, 4.0, -4.0, 3.5, -6.0, 4.0, -4.0, 3.5, -6.0,
        -4.0, -2.0e1, 17.5, -2.0, -4.0, -2.0e1, 17.5, -2.0, -4.0, -2.0e1, 17.5, -2.0, -4.0, -2.0e1,
        17.5, -2.0, -1.0e1, 16.0, 3.5, -5.0, -1.0e1, 16.0, 3.5, -5.0, -1.0e1, 16.0, 3.5, -5.0,
        -1.0e1, 16.0, 3.5, -5.0, -2.0, 32.0, -10.5, -9.0, -2.0, 32.0, -10.5, -9.0, -2.0, 32.0,
        -10.5, -9.0, -2.0, 32.0, -10.5, -9.0,
    ];
    let y_2: Vec<i64> = vec![
        0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5,
        6, 7, 8, 9, 10, 11, 8, 9, 10, 11, 8, 9, 10, 11, 8, 9, 10, 11, 12, 13, 14, 15, 12, 13, 14,
        15, 12, 13, 14, 15, 12, 13, 14, 15,
    ];
    let y_3: Vec<i64> = vec![
        0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5, 6, 7, 4, 5,
        6, 7, 7, 0, 2, 4, 7, 0, 2, 4, 7, 0, 2, 4, 7, 0, 2, 4, 12, 13, 14, 15, 12, 13, 14, 15, 12,
        13, 14, 15, 12, 13, 14, 15,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 8, 2],
        0,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[4, 8, 2],
        0,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.UnsignedInt_NoZeroPoint_MiddleAxis
#[test]
fn quantize_linear_op21_blocked_test_unsigned_int_no_zero_point_middle_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0, -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0,
        -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0, -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0,
    ];
    let x: Vec<f32> = vec![
        0.0, -4.0, -4.0, -12.0, 14.0, 5.0, 21.0, 7.0, 16.0, 36.0, 2.0e1, 44.0, -42.0, -13.0, -49.0,
        -15.0, 0.0, -4.0, -4.0, -12.0, 14.0, 5.0, 21.0, 7.0, 16.0, 36.0, 2.0e1, 44.0, -42.0, -13.0,
        -49.0, -15.0, 0.0, -4.0, -4.0, -12.0, 14.0, 5.0, 21.0, 7.0, 16.0, 36.0, 2.0e1, 44.0, -42.0,
        -13.0, -49.0, -15.0, 0.0, -4.0, -4.0, -12.0, 14.0, 5.0, 21.0, 7.0, 16.0, 36.0, 2.0e1, 44.0,
        -42.0, -13.0, -49.0, -15.0,
    ];
    let y_2: Vec<i64> = vec![
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
        12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6,
        7, 8, 9, 10, 11, 12, 13, 14, 15,
    ];
    let y_3: Vec<i64> = vec![
        0, 1, 2, 3, 0, 0, 6, 7, 8, 9, 10, 11, 0, 0, 14, 15, 0, 1, 2, 3, 0, 0, 6, 7, 8, 9, 10, 11,
        0, 0, 14, 15, 0, 1, 2, 3, 0, 0, 6, 7, 8, 9, 10, 11, 0, 0, 14, 15, 0, 1, 2, 3, 0, 0, 6, 7,
        8, 9, 10, 11, 0, 0, 14, 15,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[8, 4, 2],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[8, 4, 2],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[8, 4, 2],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[8, 4, 2],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.UnsignedInt_UseZeroPoint_MiddleAxis
#[test]
fn quantize_linear_op21_blocked_test_unsigned_int_use_zero_point_middle_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0, -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0,
        -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0, -2.0, -4.0, 3.5, 1.0, 2.0, 4.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![
        2, 0, 1, 9, 13, 5, 11, 6, 2, 0, 1, 9, 13, 5, 11, 6, 2, 0, 1, 9, 13, 5, 11, 6, 2, 0, 1, 9,
        13, 5, 11, 6,
    ];
    let x: Vec<f32> = vec![
        4.0, -4.0, 0.0, -12.0, 10.5, -4.0, 17.5, -2.0, -1.0e1, 16.0, -6.0, 24.0, -3.5, -7.0, -10.5,
        -9.0, 4.0, -4.0, 0.0, -12.0, 10.5, -4.0, 17.5, -2.0, -1.0e1, 16.0, -6.0, 24.0, -3.5, -7.0,
        -10.5, -9.0, 4.0, -4.0, 0.0, -12.0, 10.5, -4.0, 17.5, -2.0, -1.0e1, 16.0, -6.0, 24.0, -3.5,
        -7.0, -10.5, -9.0, 4.0, -4.0, 0.0, -12.0, 10.5, -4.0, 17.5, -2.0, -1.0e1, 16.0, -6.0, 24.0,
        -3.5, -7.0, -10.5, -9.0,
    ];
    let y_2: Vec<i64> = vec![
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11,
        12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6,
        7, 8, 9, 10, 11, 12, 13, 14, 15,
    ];
    let y_3: Vec<i64> = vec![
        0, 1, 2, 3, 0, 1, 6, 7, 8, 9, 10, 11, 11, 3, 14, 15, 0, 1, 2, 3, 0, 1, 6, 7, 8, 9, 10, 11,
        11, 3, 14, 15, 0, 1, 2, 3, 0, 1, 6, 7, 8, 9, 10, 11, 11, 3, 14, 15, 0, 1, 2, 3, 0, 1, 6, 7,
        8, 9, 10, 11, 11, 3, 14, 15,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[8, 4, 2],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[8, 4, 2],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[8, 4, 2],
        1,
        2,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[8, 4, 2],
        1,
        3,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.UnsignedInt_NoZeroPoint_LastAxis
#[test]
fn quantize_linear_op21_blocked_test_unsigned_int_no_zero_point_last_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, -2.0, -4.0, 3.5, 1.0, 3.5, 1.0, 2.0, 4.0, 2.0, 4.0, -3.5, -1.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let x: Vec<f32> = vec![
        0.0, -2.0, 0.0, -2.0, -8.0, -12.0, -8.0, -12.0, 0.0, -2.0, 0.0, -2.0, -8.0, -12.0, -8.0,
        -12.0, 14.0, 17.5, 14.0, 17.5, 6.0, 7.0, 6.0, 7.0, 14.0, 17.5, 14.0, 17.5, 6.0, 7.0, 6.0,
        7.0, 16.0, 18.0, 16.0, 18.0, 4.0e1, 44.0, 4.0e1, 44.0, 16.0, 18.0, 16.0, 18.0, 4.0e1, 44.0,
        4.0e1, 44.0, -42.0, -45.5, -42.0, -45.5, -14.0, -15.0, -14.0, -15.0, -42.0, -45.5, -42.0,
        -45.5, -14.0, -15.0, -14.0, -15.0,
    ];
    let y_2: Vec<i64> = vec![
        0, 1, 0, 1, 2, 3, 2, 3, 0, 1, 0, 1, 2, 3, 2, 3, 4, 5, 4, 5, 6, 7, 6, 7, 4, 5, 4, 5, 6, 7,
        6, 7, 8, 9, 8, 9, 10, 11, 10, 11, 8, 9, 8, 9, 10, 11, 10, 11, 12, 13, 12, 13, 14, 15, 14,
        15, 12, 13, 12, 13, 14, 15, 14, 15,
    ];
    let y_3: Vec<i64> = vec![
        0, 1, 0, 1, 4, 3, 2, 3, 0, 1, 0, 1, 4, 3, 2, 3, 4, 5, 4, 5, 2, 7, 6, 7, 4, 5, 4, 5, 2, 7,
        6, 7, 8, 9, 8, 9, 20, 11, 10, 11, 8, 9, 8, 9, 20, 11, 10, 11, 12, 13, 12, 13, 4, 15, 14,
        15, 12, 13, 12, 13, 4, 15, 14, 15,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}

// QuantizeLinearOp21BlockedTest.UnsignedInt_UseZeroPoint_LastAxis
#[test]
fn quantize_linear_op21_blocked_test_unsigned_int_use_zero_point_last_axis() {
    let y_scale: Vec<f32> = vec![
        -2.0, -4.0, -2.0, -4.0, 3.5, 1.0, 3.5, 1.0, 2.0, 4.0, 2.0, 4.0, -3.5, -1.0, -3.5, -1.0,
    ];
    let zero_point: Vec<i64> = vec![2, 0, 2, 0, 1, 9, 1, 9, 13, 5, 13, 5, 11, 6, 11, 6];
    let x: Vec<f32> = vec![
        4.0, 2.0, 4.0, 2.0, -8.0, -12.0, -8.0, -12.0, 4.0, 2.0, 4.0, 2.0, -8.0, -12.0, -8.0, -12.0,
        10.5, 14.0, 10.5, 14.0, -3.0, -2.0, -3.0, -2.0, 10.5, 14.0, 10.5, 14.0, -3.0, -2.0, -3.0,
        -2.0, -1.0e1, -8.0, -1.0e1, -8.0, 2.0e1, 24.0, 2.0e1, 24.0, -1.0e1, -8.0, -1.0e1, -8.0,
        2.0e1, 24.0, 2.0e1, 24.0, -3.5, -7.0, -3.5, -7.0, -8.0, -9.0, -8.0, -9.0, -3.5, -7.0, -3.5,
        -7.0, -8.0, -9.0, -8.0, -9.0,
    ];
    let y_2: Vec<i64> = vec![
        0, 1, 0, 1, 2, 3, 2, 3, 0, 1, 0, 1, 2, 3, 2, 3, 4, 5, 4, 5, 6, 7, 6, 7, 4, 5, 4, 5, 6, 7,
        6, 7, 8, 9, 8, 9, 10, 11, 10, 11, 8, 9, 8, 9, 10, 11, 10, 11, 12, 13, 12, 13, 14, 15, 14,
        15, 12, 13, 12, 13, 14, 15, 14, 15,
    ];
    let y_3: Vec<i64> = vec![
        0, 1, 0, 1, 6, 3, 2, 3, 0, 1, 0, 1, 6, 3, 2, 3, 4, 5, 4, 5, 0, 7, 6, 7, 4, 5, 4, 5, 0, 7,
        6, 7, 8, 9, 8, 9, 23, 11, 10, 11, 8, 9, 8, 9, 23, 11, 10, 11, 12, 13, 12, 13, 13, 15, 14,
        15, 12, 13, 12, 13, 13, 15, 14, 15,
    ];
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u8, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 8],
        2,
        4,
        &x,
        &y_scale,
        &zero_point,
        &y_2,
    );
    quantize_linear_op21_blocked_test_int_succeed::<u16, f32>(
        &[2, 4, 8],
        2,
        5,
        &x,
        &y_scale,
        &zero_point,
        &y_3,
    );
}
