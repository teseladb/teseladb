// Origin: 7f2db8cc0fb2f83feb8bb83686cc3e47f6746806b3dcd78ecb983b44ede477dc
//! The original's tests of `test/providers/cpu/nn/conv_integer_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use crate::tests::support::{OpTester, dims};

// ConvIntegerTest.WithoutPadding_2D_u8u8
#[test]
fn without_padding_2_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&x_dims), &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[2, 2, 2, 2]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<u8>(&[], &[1]);
    let y_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_output::<i32>(&dims(&y_dims), &[12, 16, 24, 28]);
    test.run();
}

// ConvIntegerTest.WithPadding_2D_u8u8
#[test]
fn with_padding_2_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&x_dims), &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[2, 2, 2, 2]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<u8>(&[], &[1]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[1, 3, 5, 3, 5, 12, 16, 9, 11, 24, 28, 15, 7, 15, 17, 9],
    );
    test.run();
}

// ConvIntegerTest.WithGroup_2D_u8u8
#[test]
fn with_group_2_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 3, 3, 3];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![3, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[11, 12, 12, 11, 13, 14, 14, 13, 15, 16, 16, 15]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<u8>(&[], &[10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_int("group", 3);
    let y_dims: Vec<i64> = vec![1, 3, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            1, 4, 7, 6, 6, 18, 24, 15, 15, 36, 42, 24, 14, 23, 26, 9, 30, 73, 80, 48, 79, 168, 182,
            96, 100, 210, 224, 117, 64, 116, 123, 54, 95, 214, 225, 126, 224, 462, 484, 249, 257,
            528, 550, 282, 150, 281, 292, 135,
        ],
    );
    test.run();
}

// ConvIntegerTest.WithPadding_3D_u8u8
#[test]
fn with_padding_3_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3, 3];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 2, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[11, 11, 11, 11, 11, 11, 11, 11]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<u8>(&[], &[10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1, 1, 1]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            1, 3, 5, 3, 5, 12, 16, 9, 11, 24, 28, 15, 7, 15, 17, 9, 11, 24, 28, 15, 28, 60, 68, 36,
            40, 84, 92, 48, 23, 48, 52, 27, 29, 60, 64, 33, 64, 132, 140, 72, 76, 156, 164, 84, 41,
            84, 88, 45, 19, 39, 41, 21, 41, 84, 88, 45, 47, 96, 100, 51, 25, 51, 53, 27,
        ],
    );
    test.run();
}

// ConvIntegerTest.Pointwise_2D_u8u8
#[test]
fn pointwise_2_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&x_dims), &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let w_dims: Vec<i64> = vec![1, 1, 1, 1];
    test.add_input::<u8>(&dims(&w_dims), &[5]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<u8>(&[], &[1]);
    let y_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_output::<i32>(&dims(&y_dims), &[4, 8, 12, 16, 20, 24, 28, 32, 36]);
    test.run();
}

// ConvIntegerTest.Pointwise_3D_u8u8
#[test]
fn pointwise_3_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3, 3];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 1, 1, 1];
    test.add_input::<u8>(&dims(&w_dims), &[5]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<u8>(&[], &[1]);
    let y_dims: Vec<i64> = vec![1, 1, 3, 3, 3];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            4, 8, 12, 16, 20, 24, 28, 32, 36, 40, 44, 48, 52, 56, 60, 64, 68, 72, 76, 80, 84, 88,
            92, 96, 100, 104, 108,
        ],
    );
    test.run();
}

// ConvIntegerTest.WithStride2_2D_u8u8
#[test]
fn with_stride2_2_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&w_dims), &[11, 12, 11, 12, 13, 12, 11, 12, 11]);
    test.add_input::<u8>(&[], &[10]);
    test.add_input::<u8>(&[], &[10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("strides", &[2, 2]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[33, 62, 84, 75, 224, 330, 360, 282, 444, 630, 660, 502, 453, 642, 664, 495],
    );
    test.run();
}

// ConvIntegerTest.WithStride3_2D_u8u8
#[test]
fn with_stride3_2_d_u8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&w_dims), &[11, 12, 11, 12, 13, 12, 11, 12, 11]);
    test.add_input::<u8>(&[], &[10]);
    test.add_input::<u8>(&[], &[10]);
    test.add_attribute_ints("pads", &[2, 2, 1, 1]);
    test.add_attribute_ints("strides", &[3, 3]);
    let y_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_output::<i32>(&dims(&y_dims), &[0, 8, 20, 80, 330, 375, 200, 780, 825]);
    test.run();
}

// ConvIntegerTest.WithoutPadding_2D_u8s8
#[test]
fn without_padding_2_d_u8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&x_dims), &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -9, -9, -9]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<i8>(&[], &[-10]);
    let y_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_output::<i32>(&dims(&y_dims), &[12, 16, 24, 28]);
    test.run();
}

// ConvIntegerTest.WithPadding_2D_u8s8
#[test]
fn with_padding_2_d_u8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&x_dims), &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -9, -9, -9]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[1, 3, 5, 3, 5, 12, 16, 9, 11, 24, 28, 15, 7, 15, 17, 9],
    );
    test.run();
}

// ConvIntegerTest.WithGroup_2D_u8s8
#[test]
fn with_group_2_d_u8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 3, 3, 3];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![3, 1, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -8, -8, -9, -7, -6, -6, -7, -5, -4, -4, -5]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_int("group", 3);
    let y_dims: Vec<i64> = vec![1, 3, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            1, 4, 7, 6, 6, 18, 24, 15, 15, 36, 42, 24, 14, 23, 26, 9, 30, 73, 80, 48, 79, 168, 182,
            96, 100, 210, 224, 117, 64, 116, 123, 54, 95, 214, 225, 126, 224, 462, 484, 249, 257,
            528, 550, 282, 150, 281, 292, 135,
        ],
    );
    test.run();
}

// ConvIntegerTest.WithPadding_3D_u8s8
#[test]
fn with_padding_3_d_u8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3, 3];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 2, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -9, -9, -9, -9, -9, -9, -9]);
    test.add_input::<u8>(&[], &[1]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1, 1, 1]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            1, 3, 5, 3, 5, 12, 16, 9, 11, 24, 28, 15, 7, 15, 17, 9, 11, 24, 28, 15, 28, 60, 68, 36,
            40, 84, 92, 48, 23, 48, 52, 27, 29, 60, 64, 33, 64, 132, 140, 72, 76, 156, 164, 84, 41,
            84, 88, 45, 19, 39, 41, 21, 41, 84, 88, 45, 47, 96, 100, 51, 25, 51, 53, 27,
        ],
    );
    test.run();
}

// ConvIntegerTest.WithStride2_2D_u8s8
#[test]
fn with_stride2_2_d_u8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -8, -9, -8, -7, -8, -9, -8, -9]);
    test.add_input::<u8>(&[], &[10]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("strides", &[2, 2]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[33, 62, 84, 75, 224, 330, 360, 282, 444, 630, 660, 502, 453, 642, 664, 495],
    );
    test.run();
}

// ConvIntegerTest.WithStride3_2D_u8s8
#[test]
fn with_stride3_2_d_u8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<u8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -8, -9, -8, -7, -8, -9, -8, -9]);
    test.add_input::<u8>(&[], &[10]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[2, 2, 1, 1]);
    test.add_attribute_ints("strides", &[3, 3]);
    let y_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_output::<i32>(&dims(&y_dims), &[0, 8, 20, 80, 330, 375, 200, 780, 825]);
    test.run();
}

// ConvIntegerTest.WithoutPadding_2D_s8s8
#[test]
fn without_padding_2_d_s8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&x_dims), &[-1, 2, -3, 4, -5, 6, -7, 8, -9]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[1, -2, 3, -4]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<i8>(&[], &[0]);
    let y_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_output::<i32>(&dims(&y_dims), &[27, -31, -39, 43]);
    test.run();
}

// ConvIntegerTest.WithPadding_2D_s8s8
#[test]
fn with_padding_2_d_s8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&x_dims), &[-1, 2, -3, 4, -5, 6, -7, 8, -9]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[1, -2, 3, -4]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<i8>(&[], &[0]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[4, -11, 18, -9, -14, 27, -31, 15, 20, -39, 43, -21, 14, -23, 26, -9],
    );
    test.run();
}

// ConvIntegerTest.WithGroup_2D_s8s8
#[test]
fn with_group_2_d_s8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 3, 3, 3];
    test.add_input::<i8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![3, 1, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -8, -8, -9, -7, -6, -6, -7, -5, -4, -4, -5]);
    test.add_input::<i8>(&[], &[1]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_int("group", 3);
    let y_dims: Vec<i64> = vec![1, 3, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            1, 4, 7, 6, 6, 18, 24, 15, 15, 36, 42, 24, 14, 23, 26, 9, 30, 73, 80, 48, 79, 168, 182,
            96, 100, 210, 224, 117, 64, 116, 123, 54, 95, 214, 225, 126, 224, 462, 484, 249, 257,
            528, 550, 282, 150, 281, 292, 135,
        ],
    );
    test.run();
}

// ConvIntegerTest.WithPadding_3D_s8s8
#[test]
fn with_padding_3_d_s8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3, 3];
    test.add_input::<i8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 2, 2, 2];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -9, -9, -9, -9, -9, -9, -9]);
    test.add_input::<i8>(&[], &[1]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1, 1, 1]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            1, 3, 5, 3, 5, 12, 16, 9, 11, 24, 28, 15, 7, 15, 17, 9, 11, 24, 28, 15, 28, 60, 68, 36,
            40, 84, 92, 48, 23, 48, 52, 27, 29, 60, 64, 33, 64, 132, 140, 72, 76, 156, 164, 84, 41,
            84, 88, 45, 19, 39, 41, 21, 41, 84, 88, 45, 47, 96, 100, 51, 25, 51, 53, 27,
        ],
    );
    test.run();
}

// ConvIntegerTest.WithStride2_2D_s8s8
#[test]
fn with_stride2_2_d_s8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<i8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -8, -9, -8, -7, -8, -9, -8, -9]);
    test.add_input::<i8>(&[], &[10]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("strides", &[2, 2]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[33, 62, 84, 75, 224, 330, 360, 282, 444, 630, 660, 502, 453, 642, 664, 495],
    );
    test.run();
}

// ConvIntegerTest.WithStride3_2D_s8s8
#[test]
fn with_stride3_2_d_s8s8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<i8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&w_dims), &[-9, -8, -9, -8, -7, -8, -9, -8, -9]);
    test.add_input::<i8>(&[], &[10]);
    test.add_input::<i8>(&[], &[-10]);
    test.add_attribute_ints("pads", &[2, 2, 1, 1]);
    test.add_attribute_ints("strides", &[3, 3]);
    let y_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_output::<i32>(&dims(&y_dims), &[0, 8, 20, 80, 330, 375, 200, 780, 825]);
    test.run();
}

// ConvIntegerTest.WithoutPadding_2D_s8u8
#[test]
fn without_padding_2_d_s8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&x_dims), &[-1, 2, -3, 4, -5, 6, -7, 8, -9]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[1, 2, 3, 4]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    let y_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_output::<i32>(&dims(&y_dims), &[-5, 5, 5, -5]);
    test.run();
}

// ConvIntegerTest.WithPadding_2D_s8u8
#[test]
fn with_padding_2_d_s8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<i8>(&dims(&x_dims), &[-1, 2, -3, 4, -5, 6, -7, 8, -9]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[1, 2, 3, 4]);
    test.add_input::<i8>(&[], &[0]);
    test.add_input::<u8>(&[], &[0]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[-4, 5, -6, -9, 14, -5, 5, 15, -20, 5, -5, -21, -14, 9, -10, -9],
    );
    test.run();
}

// ConvIntegerTest.WithGroup_2D_s8u8
#[test]
fn with_group_2_d_s8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 3, 3, 3];
    test.add_input::<i8>(
        &dims(&x_dims),
        &[
            2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
            26, 27, 28,
        ],
    );
    let w_dims: Vec<i64> = vec![3, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[11, 12, 12, 11, 13, 14, 14, 13, 15, 16, 16, 15]);
    test.add_input::<i8>(&[], &[1]);
    test.add_input::<u8>(&[], &[10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_int("group", 3);
    let y_dims: Vec<i64> = vec![1, 3, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[
            1, 4, 7, 6, 6, 18, 24, 15, 15, 36, 42, 24, 14, 23, 26, 9, 30, 73, 80, 48, 79, 168, 182,
            96, 100, 210, 224, 117, 64, 116, 123, 54, 95, 214, 225, 126, 224, 462, 484, 249, 257,
            528, 550, 282, 150, 281, 292, 135,
        ],
    );
    test.run();
}

// ConvIntegerTest.WithStride2_2D_s8u8
#[test]
fn with_stride2_2_d_s8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<i8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&w_dims), &[11, 12, 11, 12, 13, 12, 11, 12, 11]);
    test.add_input::<i8>(&[], &[10]);
    test.add_input::<u8>(&[], &[10]);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_attribute_ints("strides", &[2, 2]);
    let y_dims: Vec<i64> = vec![1, 1, 4, 4];
    test.add_output::<i32>(
        &dims(&y_dims),
        &[33, 62, 84, 75, 224, 330, 360, 282, 444, 630, 660, 502, 453, 642, 664, 495],
    );
    test.run();
}

// ConvIntegerTest.WithStride3_2D_s8u8
#[test]
fn with_stride3_2_d_s8u8() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 7, 7];
    test.add_input::<i8>(
        &dims(&x_dims),
        &[
            10, 11, 12, 13, 14, 15, 16, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32, 33, 34, 35, 36, 40,
            41, 42, 43, 44, 45, 46, 50, 51, 52, 53, 54, 55, 56, 60, 61, 62, 63, 64, 65, 66, 70, 71,
            72, 73, 74, 75, 76,
        ],
    );
    let w_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&w_dims), &[11, 12, 11, 12, 13, 12, 11, 12, 11]);
    test.add_input::<i8>(&[], &[10]);
    test.add_input::<u8>(&[], &[10]);
    test.add_attribute_ints("pads", &[2, 2, 1, 1]);
    test.add_attribute_ints("strides", &[3, 3]);
    let y_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_output::<i32>(&dims(&y_dims), &[0, 8, 20, 80, 330, 375, 200, 780, 825]);
    test.run();
}

// ConvIntegerTest.NoXZeroPoint
#[test]
fn no_x_zero_point() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&x_dims), &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[2, 2, 2, 2]);
    test.add_optional_input_edge::<u8>();
    test.add_input::<u8>(&[], &[1]);
    let y_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_output::<i32>(&dims(&y_dims), &[16, 20, 28, 32]);
    test.run();
}

// ConvIntegerTest.NoWZeroPoint
#[test]
fn no_w_zero_point() {
    let mut test = OpTester::with_opset("ConvInteger", 10);
    let x_dims: Vec<i64> = vec![1, 1, 3, 3];
    test.add_input::<u8>(&dims(&x_dims), &[2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let w_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_input::<u8>(&dims(&w_dims), &[2, 2, 2, 2]);
    test.add_input::<u8>(&[], &[1]);
    test.add_optional_input_edge::<u8>();
    let y_dims: Vec<i64> = vec![1, 1, 2, 2];
    test.add_output::<i32>(&dims(&y_dims), &[24, 32, 48, 56]);
    test.run();
}
