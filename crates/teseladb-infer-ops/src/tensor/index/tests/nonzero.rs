// Origin: 1233b7462450d8d4761f9ccc75d9ce9b7ae583c78679070bd2c3ebeb1fa1f4f3
//! The original's tests of `test/providers/cpu/tensor/nonzero_op_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use crate::tests::support::{OpTester, dims};

fn non_zero_basic_numeric_test_i32_i8() {
    let mut test = OpTester::with_opset("NonZero", 9);
    let x_dims: Vec<i64> = vec![1, 2, 3];
    let x: Vec<i8> = vec![0, 1, 2, 0, 3, 4];
    test.add_input::<i32>(&dims(&x_dims), &x.iter().map(|&v| v as i32).collect::<Vec<i32>>());
    test.add_output::<i64>(&[3, 4], &[0, 0, 0, 0, 0, 0, 1, 1, 1, 2, 1, 2]);
    test.run();
}

fn non_zero_basic_numeric_test_i64_i8() {
    let mut test = OpTester::with_opset("NonZero", 9);
    let x_dims: Vec<i64> = vec![1, 2, 3];
    let x: Vec<i8> = vec![0, 1, 2, 0, 3, 4];
    test.add_input::<i64>(&dims(&x_dims), &x.iter().map(|&v| v as i64).collect::<Vec<i64>>());
    test.add_output::<i64>(&[3, 4], &[0, 0, 0, 0, 0, 0, 1, 1, 1, 2, 1, 2]);
    test.run();
}

fn non_zero_basic_numeric_test_f32_i8() {
    let mut test = OpTester::with_opset("NonZero", 9);
    let x_dims: Vec<i64> = vec![1, 2, 3];
    let x: Vec<i8> = vec![0, 1, 2, 0, 3, 4];
    test.add_input::<f32>(&dims(&x_dims), &x.iter().map(|&v| v as f32).collect::<Vec<f32>>());
    test.add_output::<i64>(&[3, 4], &[0, 0, 0, 0, 0, 0, 1, 1, 1, 2, 1, 2]);
    test.run();
}

// NonZeroOpTest.BasicNumeric
#[test]
fn basic_numeric() {
    non_zero_basic_numeric_test_i32_i8();
    non_zero_basic_numeric_test_i64_i8();
    non_zero_basic_numeric_test_f32_i8();
}

// NonZeroOpTest.BasicBool
#[test]
fn basic_bool() {
    let mut test = OpTester::with_opset("NonZero", 9);
    test.add_input::<bool>(&[2, 3], &[true, false, false, false, false, true]);
    test.add_output::<i64>(&[2, 2], &[0, 1, 0, 2]);
    test.run();
}

// NonZeroOpTest.ThreeDims
#[test]
fn three_dims() {
    let mut test = OpTester::with_opset("NonZero", 9);
    let x_dims: Vec<i64> = vec![2, 2, 2];
    let x: Vec<i64> = vec![0, 1, 1, 0, 1, 0, 1, 0];
    test.add_input::<i64>(&dims(&x_dims), &x);
    test.add_output::<i64>(&[3, 4], &[0, 0, 1, 1, 0, 1, 0, 1, 1, 0, 0, 0]);
    test.run();
}

// NonZeroOpTest.Scalar
#[test]
fn scalar() {
    {
        let mut test = OpTester::with_opset("NonZero", 9);
        test.add_input::<i32>(&[], &[0]);
        test.add_output::<i64>(&[1, 0], &[]);
        test.run();
    }
    {
        let mut test = OpTester::with_opset("NonZero", 9);
        test.add_input::<i32>(&[], &[1]);
        test.add_output::<i64>(&[1, 1], &[0]);
        test.run();
    }
}

// NonZeroOpTest.EmptyInput
#[test]
fn empty_input() {
    let mut test = OpTester::with_opset("NonZero", 9);
    test.add_input::<i32>(&[1, 0, 2], &[]);
    test.add_output::<i64>(&[3, 0], &[]);
    test.run();
}
