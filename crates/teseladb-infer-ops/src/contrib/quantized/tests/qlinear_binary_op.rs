// Origin: 7ea49950476f37fb0193c2baf024d74b9a390d073e2a92fef3e6531092a0e208
//! The original's tests of `test/contrib_ops/qlinear_binary_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QParams, QuantType, dequantize, quantize_test_vector};
use crate::tests::support::OpTester;

/// The original's `PrefixingDims`: `dims` with ones before it up to `number_dims` dimensions.
fn prefixing_dims(dims: &[usize], number_dims: usize) -> Vec<usize> {
    let mut prefixed = vec![1; number_dims.saturating_sub(dims.len())];
    prefixed.extend_from_slice(dims);
    prefixed
}

/// The original's `CalcStrides`: the strides of `dims` and its element count; with `clear1` a dimension of one has
/// stride zero.
fn calc_strides(dims: &[usize], clear1: bool) -> (Vec<usize>, usize) {
    let mut strides = vec![1; dims.len()];
    for i in (0..dims.len().saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    let len = strides[0] * dims[0];
    if clear1 {
        for (stride, &dim) in strides.iter_mut().zip(dims) {
            if dim == 1 {
                *stride = 0;
            }
        }
    }
    (strides, len)
}

/// The original's `RunQLinearMathTestFromFloat`: A and B quantized from floats, the expected C computed from their
/// dequantized values with `calc`, run three ways (scales and zero points as inputs, as weights, and B a weight too).
#[allow(clippy::too_many_arguments)]
fn run_qlinear_math_test_from_float<T: QuantType>(
    op_name: &'static str,
    calc: fn(f32, f32) -> f32,
    a: &[f32],
    a_shape_origin: &[usize],
    a_params: QParams<T>,
    b: &[f32],
    b_shape_origin: &[usize],
    b_params: QParams<T>,
    c_params: QParams<T>,
) {
    let run_test = |input_b_is_initializer: bool, all_initializer_scale_zero_point: bool| {
        let number_dims = a_shape_origin.len().max(b_shape_origin.len());
        let a_shape = prefixing_dims(a_shape_origin, number_dims);
        let b_shape = prefixing_dims(b_shape_origin, number_dims);
        let c_shape: Vec<usize> = a_shape
            .iter()
            .zip(&b_shape)
            .map(|(&x, &y)| {
                assert!(x == y || x == 1 || y == 1, "Shapes can not be broadcasted");
                x.max(y)
            })
            .collect();
        let (c_strides, c_size) = calc_strides(&c_shape, false);
        let (a_strides, a_size) = calc_strides(&a_shape, true);
        let (b_strides, b_size) = calc_strides(&b_shape, true);
        assert!(a_size == a.len() && b_size == b.len(), "Input size not match input shape!");
        let all = all_initializer_scale_zero_point;
        let mut test = OpTester::with_domain(op_name, 1, ONNX_DOMAIN_CONTRIB);
        let a_quantized = quantize_test_vector(a, a_params);
        test.add_input::<T>(a_shape_origin, &a_quantized);
        test.add_input_initializer::<f32>(&[], &[a_params.scale], all);
        test.add_input_initializer::<T>(&[], &[a_params.zero_point], all);
        let b_quantized = quantize_test_vector(b, b_params);
        test.add_input_initializer::<T>(b_shape_origin, &b_quantized, input_b_is_initializer);
        test.add_input_initializer::<f32>(&[], &[b_params.scale], all);
        test.add_input_initializer::<T>(&[], &[b_params.zero_point], all);
        test.add_input_initializer::<f32>(&[], &[c_params.scale], all);
        test.add_input_initializer::<T>(&[], &[c_params.zero_point], all);
        let c: Vec<T> = (0..c_size)
            .map(|offset| {
                let (mut remain, mut a_offset, mut b_offset) = (offset, 0, 0);
                for axis in 0..number_dims {
                    let index = remain / c_strides[axis];
                    remain %= c_strides[axis];
                    a_offset += index * a_strides[axis];
                    b_offset += index * b_strides[axis];
                }
                let a_dequantized = dequantize(a_quantized[a_offset], a_params);
                let b_dequantized = dequantize(b_quantized[b_offset], b_params);
                let rounded =
                    (calc(a_dequantized, b_dequantized) / c_params.scale).round_ties_even() as i32;
                T::clamp_from_i32(rounded + c_params.zero_point.to_i32())
            })
            .collect();
        test.add_output_with_tolerance::<T>(&c_shape, &c, 0.0, 0.0);
        test.run();
    };
    run_test(false, false);
    run_test(false, true);
    run_test(true, true);
}

/// Tensor A of the add tests: 32 + 31 elements to cover every path.
const A4_ADD: [f32; 63] = [
    0.00, 0.25, 0.50, 0.75, 1.00, 1.25, 1.50, 1.75, 2.00, 2.25, 2.50, 2.75, 3.00, 3.50, 3.75, 4.00,
    -0.00, -0.25, -0.50, -0.75, -1.00, -1.25, -1.50, -1.75, -2.00, -2.25, -2.50, -2.75, -3.00,
    -4.00, -3.75, -3.50, 0.00, 0.25, 0.50, 0.75, 1.00, 1.25, 1.50, 1.75, 2.00, 2.25, 2.50, 2.75,
    3.00, 3.75, 4.25, 4.50, -0.00, -0.25, -0.50, -0.75, -1.00, -1.25, -1.50, -1.75, -2.00, -2.25,
    -2.50, -2.75, -3.00, 3.75, 3.00,
];

/// Tensor B of the add tests.
const B4_ADD: [f32; 63] = [
    4.00, 0.25, 0.00, -0.25, 0.50, -0.25, -0.00, 0.25, -1.50, -2.25, 2.50, 3.75, -3.75, -4.00,
    5.00, 5.50, 4.00, 0.25, 0.00, -0.25, 0.50, -0.25, -0.00, 0.25, -1.50, -2.25, 2.50, 3.75, -3.75,
    -4.00, 5.00, 5.50, 4.00, 0.25, 0.00, -0.25, 0.50, -0.25, -0.00, 0.25, -1.50, -2.25, 2.50, 3.75,
    -3.75, -4.00, 5.00, 5.50, 4.00, 0.25, 0.00, -0.25, 0.50, -0.25, -0.00, 0.25, -1.50, -2.25,
    2.50, 3.75, -3.75, -3.75, -4.00,
];

/// The B of the vector-vector broadcast tests.
const B_BROADCAST: [f32; 21] = [
    4.00, 0.25, 0.00, -0.25, 0.50, -0.25, -0.00, 0.25, -1.50, -2.25, 2.50, 3.75, -3.75, -4.00,
    5.00, 5.50, -0.50, -1.25, 0.75, 1.25, 2.25,
];

/// The B of MulU8VectorVectorBroadcast, which has 0.00 where the others have 1.25.
const B_BROADCAST_MUL_U8: [f32; 21] = [
    4.00, 0.25, 0.00, -0.25, 0.50, -0.25, -0.00, 0.25, -1.50, -2.25, 2.50, 3.75, -3.75, -4.00,
    5.00, 5.50, -0.50, -1.25, 0.75, 0.00, 2.25,
];

const B_SCALAR: [f32; 1] = [0.25];
const B_SCALARS: [f32; 3] = [0.25, -0.25, -0.00];

fn add_function(a: f32, b: f32) -> f32 {
    a + b
}

fn mul_function(a: f32, b: f32) -> f32 {
    a * b
}

fn pu8(scale: f32, zero_point: u8) -> QParams<u8> {
    QParams { scale, zero_point }
}

fn pi8(scale: f32, zero_point: i8) -> QParams<i8> {
    QParams { scale, zero_point }
}

// QLinearBinaryOpTest.AddU8VectorVectorFull
#[test]
fn add_u8_vector_vector_full() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 128), pu8(16.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[63],
        a,
        &B4_ADD,
        &[63],
        b,
        c,
    );
}

// QLinearBinaryOpTest.AddU8VectorVectorBroadcast
#[test]
fn add_u8_vector_vector_broadcast() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 128), pu8(16.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[3, 3, 7],
        a,
        &B_BROADCAST,
        &[3, 1, 7],
        b,
        c,
    );
}

// QLinearBinaryOpTest.AddU8ScalarVectorFull
#[test]
fn add_u8_scalar_vector_full() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(8.0 / 256.0, 100));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &B_SCALAR,
        &[1],
        b,
        &A4_ADD,
        &[63],
        a,
        c,
    );
}

// QLinearBinaryOpTest.AddU8ScalarVectorBroadcast
#[test]
fn add_u8_scalar_vector_broadcast() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(8.0 / 256.0, 100));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &B_SCALARS,
        &[3, 1, 1],
        b,
        &A4_ADD,
        &[3, 7, 3],
        a,
        c,
    );
}

// QLinearBinaryOpTest.AddU8VectorScalarFull
#[test]
fn add_u8_vector_scalar_full() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(16.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[63],
        a,
        &B_SCALAR,
        &[1],
        b,
        c,
    );
}

// QLinearBinaryOpTest.AddU8VectorScalarBroadcast
#[test]
fn add_u8_vector_scalar_broadcast() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(16.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[3, 7, 3],
        a,
        &B_SCALARS,
        &[1, 1, 3],
        b,
        c,
    );
}

// QLinearBinaryOpTest.AddS8VectorVectorFull
#[test]
fn add_s8_vector_vector_full() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(8.0 / 256.0, 0), pi8(16.0 / 256.0, -16));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[63],
        a,
        &B4_ADD,
        &[63],
        b,
        c,
    );
}

// QLinearBinaryOpTest.AddS8VectorVectorBroadcast
#[test]
fn add_s8_vector_vector_broadcast() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(8.0 / 256.0, 0), pi8(16.0 / 256.0, -16));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[3, 3, 7],
        a,
        &B_BROADCAST,
        &[3, 1, 7],
        b,
        c,
    );
}

// QLinearBinaryOpTest.AddS8ScalarVectorFull
#[test]
fn add_s8_scalar_vector_full() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &B_SCALAR,
        &[1],
        b,
        &A4_ADD,
        &[63],
        a,
        c,
    );
}

// QLinearBinaryOpTest.AddS8ScalarVectorBroadcast
#[test]
fn add_s8_scalar_vector_broadcast() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &B_SCALARS,
        &[3, 1, 1],
        b,
        &A4_ADD,
        &[3, 7, 3],
        a,
        c,
    );
}

// QLinearBinaryOpTest.AddS8VectorScalarFull
#[test]
fn add_s8_vector_scalar_full() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[63],
        a,
        &B_SCALAR,
        &[1],
        b,
        c,
    );
}

// QLinearBinaryOpTest.AddS8VectorScalarBroadcast
#[test]
fn add_s8_vector_scalar_broadcast() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearAdd",
        add_function,
        &A4_ADD,
        &[3, 7, 3],
        a,
        &B_SCALARS,
        &[1, 1, 3],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulU8VectorVectorFull
#[test]
fn mul_u8_vector_vector_full() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 128), pu8(64.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[63],
        a,
        &B4_ADD,
        &[63],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulU8VectorVectorBroadcast
#[test]
fn mul_u8_vector_vector_broadcast() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 128), pu8(64.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[3, 3, 7],
        a,
        &B_BROADCAST_MUL_U8,
        &[3, 1, 7],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulU8ScalarVectorFull
#[test]
fn mul_u8_scalar_vector_full() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(8.0 / 256.0, 100));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &B_SCALAR,
        &[1],
        b,
        &A4_ADD,
        &[63],
        a,
        c,
    );
}

// QLinearBinaryOpTest.MulU8ScalarVectorBroadcast
#[test]
fn mul_u8_scalar_vector_broadcast() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(8.0 / 256.0, 100));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &B_SCALARS,
        &[3, 1, 1],
        b,
        &A4_ADD,
        &[3, 7, 3],
        a,
        c,
    );
}

// QLinearBinaryOpTest.MulU8VectorScalarFull
#[test]
fn mul_u8_vector_scalar_full() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(16.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[63],
        a,
        &B_SCALAR,
        &[1],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulU8VectorScalarBroadcast
#[test]
fn mul_u8_vector_scalar_broadcast() {
    let (a, b, c) = (pu8(8.0 / 256.0, 128), pu8(8.0 / 256.0, 96), pu8(16.0 / 256.0, 128));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[3, 7, 3],
        a,
        &B_SCALARS,
        &[1, 1, 3],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulS8VectorVectorFull
#[test]
fn mul_s8_vector_vector_full() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(8.0 / 256.0, 0), pi8(64.0 / 256.0, -16));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[63],
        a,
        &B4_ADD,
        &[63],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulS8VectorVectorBroadcast
#[test]
fn mul_s8_vector_vector_broadcast() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(8.0 / 256.0, 0), pi8(16.0 / 256.0, -16));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[3, 3, 7],
        a,
        &B_BROADCAST,
        &[3, 1, 7],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulS8ScalarVectorFull
#[test]
fn mul_s8_scalar_vector_full() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &B_SCALAR,
        &[1],
        b,
        &A4_ADD,
        &[63],
        a,
        c,
    );
}

// QLinearBinaryOpTest.MulS8ScalarVectorBroadcast
#[test]
fn mul_s8_scalar_vector_broadcast() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &B_SCALARS,
        &[3, 1, 1],
        b,
        &A4_ADD,
        &[3, 7, 3],
        a,
        c,
    );
}

// QLinearBinaryOpTest.MulS8VectorScalarFull
#[test]
fn mul_s8_vector_scalar_full() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[63],
        a,
        &B_SCALAR,
        &[1],
        b,
        c,
    );
}

// QLinearBinaryOpTest.MulS8VectorScalarBroadcast
#[test]
fn mul_s8_vector_scalar_broadcast() {
    let (a, b, c) = (pi8(8.0 / 256.0, 0), pi8(2.0 / 256.0, 16), pi8(8.0 / 256.0, 10));
    run_qlinear_math_test_from_float(
        "QLinearMul",
        mul_function,
        &A4_ADD,
        &[3, 7, 3],
        a,
        &B_SCALARS,
        &[1, 1, 3],
        b,
        c,
    );
}
