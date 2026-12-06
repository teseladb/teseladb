// Origin: abe9e7f5c7f23b467540db1e4f4d2cad6c5f58b67adad5716b928025f7446e3c
//! The original's tests of `test/contrib_ops/qlinear_lookup_table_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// One run of a lookup-table operator: X, its scale and zero point (`None` leaves the optional input out), then the
/// scale and zero point of Y, each scale and zero point a weight when `initializers` holds. The original sets the
/// rounding of the floating point unit to nearest around the run, which is the only rounding Rust uses.
#[allow(clippy::too_many_arguments)]
fn run_lookup<T: Element>(
    test: &mut OpTester,
    dims: &[usize],
    x: &[T],
    x_scale: f32,
    x_zero_point: Option<T>,
    y_scale: f32,
    y_zero_point: T,
    y: &[T],
    initializers: bool,
) {
    test.add_input::<T>(dims, x);
    test.add_input_initializer::<f32>(&[], &[x_scale], initializers);
    match x_zero_point {
        Some(zp) => test.add_input_initializer::<T>(&[], &[zp], initializers),
        None => test.add_optional_input_edge::<T>(),
    };
    test.add_input_initializer::<f32>(&[], &[y_scale], initializers);
    test.add_input_initializer::<T>(&[], &[y_zero_point], initializers);
    test.add_output::<T>(dims, y);
    test.run();
}

const X_I8: [i8; 16] = [0, 16, 17, 18, 19, 90, 91, 127, -128, -110, -108, -100, -16, -17, -18, -1];
const X_U8: [u8; 16] = [0, 16, 17, 18, 19, 90, 91, 127, 128, 136, 137, 138, 216, 217, 218, 255];

// QLinearLookupTableBasedOperatorTests.QLinearLeakyRelu_Int8
#[test]
fn qlinear_leaky_relu_int8() {
    let mut test = OpTester::with_domain("QLinearLeakyRelu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_float("alpha", 0.1);
    let y =
        [-100, -60, -58, -55, -52, 125, 127, 127, -128, -128, -127, -125, -104, -104, -104, -100];
    run_lookup::<i8>(&mut test, &[16], &X_I8, 0.25, None, 0.1, -100, &y, false);
}

// QLinearLookupTableBasedOperatorTests.QLinearLeakyRelu_UInt8
#[test]
fn qlinear_leaky_relu_uint8() {
    let mut test = OpTester::with_domain("QLinearLeakyRelu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_float("alpha", 0.1);
    let y = [0, 2, 2, 2, 3, 20, 21, 30, 30, 50, 52, 55, 250, 252, 255, 255];
    run_lookup::<u8>(&mut test, &[16], &X_U8, 0.25, Some(128), 0.1, 30, &y, false);
}

// QLinearLookupTableBasedOperatorTests.QLinearSigmoid_Int8
#[test]
fn qlinear_sigmoid_int8() {
    let mut test = OpTester::with_domain("QLinearSigmoid", 1, ONNX_DOMAIN_CONTRIB);
    let y = [8, 33, 35, 36, 38, 112, 112, 126, -110, -105, -104, -101, -17, -19, -20, 6];
    run_lookup::<i8>(&mut test, &[16], &X_I8, 0.025, None, 1.0 / 256.0, -120, &y, false);
}

// QLinearLookupTableBasedOperatorTests.QLinearSigmoid_UInt8
#[test]
fn qlinear_sigmoid_uint8() {
    let mut test = OpTester::with_domain("QLinearSigmoid", 1, ONNX_DOMAIN_CONTRIB);
    let y = [18, 23, 23, 23, 24, 79, 81, 134, 136, 149, 150, 152, 238, 239, 240, 254];
    run_lookup::<u8>(&mut test, &[16], &X_U8, 0.025, Some(128), 1.0 / 256.0, 8, &y, false);
}

// QLinearLookupTableBasedOperatorTests.QLinearSigmoid_UInt8_0_Y_ZP
#[test]
fn qlinear_sigmoid_uint8_0_y_zp() {
    for scales_and_zp_are_initializers in [false, true] {
        let mut test = OpTester::with_domain("QLinearSigmoid", 1, ONNX_DOMAIN_CONTRIB);
        let y = [10, 15, 15, 15, 16, 71, 73, 126, 128, 141, 142, 144, 230, 231, 232, 246];
        run_lookup::<u8>(
            &mut test,
            &[16],
            &X_U8,
            0.025,
            Some(128),
            1.0 / 256.0,
            0,
            &y,
            scales_and_zp_are_initializers,
        );
    }
}

/// One QLinearSoftmax test of the original, run with and without the shapes of the inputs given to the graph.
#[allow(clippy::too_many_arguments)]
fn qlinear_softmax<T: Element>(
    axis: i64,
    opset: i64,
    dims: &[usize],
    x: &[T],
    scales: (f32, f32),
    zero_points: (T, T),
    y: &[T],
) {
    for add_shape_to_input in [true, false] {
        let mut test = OpTester::with_domain("QLinearSoftmax", 1, ONNX_DOMAIN_CONTRIB);
        test.add_attribute_int("axis", axis);
        test.add_attribute_int("opset", opset);
        test.add_shape_to_tensor_data(add_shape_to_input);
        run_lookup::<T>(
            &mut test,
            dims,
            x,
            scales.0,
            Some(zero_points.0),
            scales.1,
            zero_points.1,
            y,
            false,
        );
    }
}

/// The first block of a test's data repeated over the outer dimension, as the original's loops build it.
fn repeated<T: Copy>(block: &[T], times: usize) -> Vec<T> {
    (0..times).flat_map(|_| block.iter().copied()).collect()
}

// QLinearLookupTableBasedOperatorTests.QLinearSoftmax_UInt8_v12
#[test]
fn qlinear_softmax_uint8_v12() {
    let x: [u8; 20] =
        [50, 67, 58, 68, 46, 69, 77, 91, 62, 74, 67, 72, 71, 70, 83, 88, 75, 54, 74, 88];
    let y: [u8; 20] = [0, 2, 0, 2, 0, 2, 8, 86, 1, 5, 2, 4, 3, 3, 23, 52, 6, 0, 5, 52];
    let scales = (0.166_099_22, 1.0 / 256.0);
    qlinear_softmax::<u8>(-2, 12, &[2, 4, 5], &repeated(&x, 2), scales, (128, 0), &repeated(&y, 2));
}

// QLinearLookupTableBasedOperatorTests.QLinearSoftmax_UInt8_v13
#[test]
fn qlinear_softmax_uint8_v13() {
    let x: [u8; 64] = [
        62, 50, 71, 37, 68, 88, 64, 51, 59, 95, 41, 54, 55, 20, 77, 32, 92, 63, 43, 13, 76, 82, 53,
        43, 60, 18, 73, 74, 22, 89, 44, 106, 17, 95, 27, 35, 47, 57, 0, 78, 97, 66, 56, 28, 127,
        33, 106, 71, 119, 64, 16, 0, 16, 79, 27, 89, 110, 126, 88, 90, 67, 11, 4, 90,
    ];
    let y: [u8; 64] = [
        43, 20, 50, 33, 52, 63, 40, 51, 39, 78, 20, 56, 35, 8, 59, 29, 80, 32, 29, 6, 49, 57, 39,
        16, 30, 8, 72, 40, 10, 71, 30, 107, 4, 90, 11, 20, 10, 28, 5, 74, 45, 37, 27, 16, 111, 14,
        125, 59, 84, 18, 14, 4, 4, 28, 20, 54, 64, 119, 126, 56, 17, 4, 10, 56,
    ];
    qlinear_softmax::<u8>(-2, 13, &[4, 4, 4], &x, (0.0304, 0.0059), (128, 0), &y);
}

// QLinearLookupTableBasedOperatorTests.QLinearSoftmax_Int8_v13
#[test]
fn qlinear_softmax_int8_v13() {
    let x: [i8; 64] = [
        -4, -16, 5, -29, 2, 22, -2, -15, -7, 29, -25, -12, -11, -46, 11, -34, 26, -3, -23, -53, 10,
        16, -13, -23, -6, -48, 7, 8, -44, 23, -22, 40, -49, 29, -39, -31, -19, -9, -72, 12, 31, 0,
        -10, -38, 61, -33, 40, 5, 53, -2, -50, -66, -50, 13, -39, 23, 44, 60, 22, 24, 1, -55, -62,
        24,
    ];
    let y: [i8; 64] = [
        -85, -108, -78, -95, -76, -65, -88, -77, -89, -50, -108, -72, -93, -120, -69, -99, -48,
        -96, -99, -122, -79, -71, -89, -112, -98, -120, -56, -88, -118, -57, -98, -21, -124, -38,
        -117, -108, -118, -100, -124, -54, -83, -91, -100, -112, -17, -114, -2, -69, -44, -110,
        -114, -124, -124, -100, -108, -74, -64, -9, -2, -72, -111, -124, -118, -72,
    ];
    qlinear_softmax::<i8>(-2, 13, &[4, 4, 4], &x, (0.0304, 0.0059), (0, -128), &y);
}

// QLinearLookupTableBasedOperatorTests.QLinearSoftmax_Int8_v12
#[test]
fn qlinear_softmax_int8_v12() {
    let x: [i8; 20] =
        [-28, -4, -4, -7, 3, -26, 4, -16, 23, 14, -7, 26, -8, 19, -16, -13, 7, 17, 27, 5];
    let y: [i8; 20] = [0, 0, 0, 0, 1, 0, 1, 0, 22, 5, 0, 35, 0, 11, 0, 0, 2, 8, 42, 1];
    let scales = (0.166_099_22, 1.0 / 128.0);
    qlinear_softmax::<i8>(-2, 12, &[2, 4, 5], &repeated(&x, 2), scales, (0, 0), &repeated(&y, 2));
}

// QLinearLookupTableBasedOperatorTests.QLinearSoftmax_Int8_Saturate
#[test]
fn qlinear_softmax_int8_saturate() {
    let x: [i8; 4] = [127, -128, -128, -128];
    let y: [i8; 4] = [127, -128, -128, -128];
    qlinear_softmax::<i8>(-1, 13, &[1, 4], &x, (0.1, 1.0 / 256.0), (0, -128), &y);
}
