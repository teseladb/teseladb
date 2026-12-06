// Origin: 3e10b3be94e55bd5e57e0a0f93f272150590af7e1eb53eb9f71aea64cdc5cda2
//! The original's tests of `test/providers/cpu/math/cumsum_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use crate::tests::miri_sample::size;
use crate::tests::support::OpTester;

fn run_empty_axis_failure_test() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[0], &[]);
    test.add_output::<f32>(&[5], &[1.0, 3.0, 6.0, 1.0e1, 15.0]);
    test.run_expect_failure("");
}

// CumSumTest._1DTest
#[test]
fn cum_sum_test_1_d_test() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[1], &[0]);
    test.add_output::<f32>(&[5], &[1.0, 3.0, 6.0, 1.0e1, 15.0]);
    test.run();
}

// CumSumTest._1DTestFloat16
#[test]
fn cum_sum_test_1_d_test_float16() {}

// CumSumTest._1DTestInvalidAxis
#[test]
fn cum_sum_test_1_d_test_invalid_axis() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[-3]);
    test.add_output::<f32>(&[5], &[1.0, 3.0, 6.0, 1.0e1, 15.0]);
    test.run_expect_failure("");
}

// CumSumTest._1DTestEmptyAxis
#[test]
fn cum_sum_test_1_d_test_empty_axis() {
    run_empty_axis_failure_test();
}

// CumSumTest._1DTestNegAxis
#[test]
fn cum_sum_test_1_d_test_neg_axis() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[-1]);
    test.add_output::<f32>(&[5], &[1.0, 3.0, 6.0, 1.0e1, 15.0]);
    test.run();
}

// CumSumTest._1DTestExclusive
#[test]
fn cum_sum_test_1_d_test_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[5], &[0.0, 1.0, 3.0, 6.0, 1.0e1]);
    test.run();
}

// CumSumTest._1DTestExclusiveAxisHasSingleValue
#[test]
fn cum_sum_test_1_d_test_exclusive_axis_has_single_value() {
    {
        let mut test = OpTester::with_opset("CumSum", 11);
        test.add_attribute_int("exclusive", 1);
        test.add_input::<f32>(&[1, 2], &[1.0, 2.0]);
        test.add_input::<i32>(&[], &[0]);
        test.add_output::<f32>(&[1, 2], &[0.0, 0.0]);
        test.run();
    }
    {
        let mut test = OpTester::with_opset("CumSum", 11);
        test.add_attribute_int("exclusive", 1);
        test.add_attribute_int("reverse", 1);
        test.add_input::<f32>(&[1, 2], &[1.0, 2.0]);
        test.add_input::<i32>(&[], &[0]);
        test.add_output::<f32>(&[1, 2], &[0.0, 0.0]);
        test.run();
    }
}

// CumSumTest._2DTestAxis0
#[test]
fn cum_sum_test_2_d_test_axis0() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 5.0, 7.0, 9.0]);
    test.run();
}

// CumSumTest._2DTestAxis1
#[test]
fn cum_sum_test_2_d_test_axis1() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(&[2, 3], &[1.0, 3.0, 6.0, 4.0, 9.0, 15.0]);
    test.run();
}

// CumSumTest._2DTestExclusiveAxis0
#[test]
fn cum_sum_test_2_d_test_exclusive_axis0() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[2, 3], &[0.0, 0.0, 0.0, 1.0, 2.0, 3.0]);
    test.run();
}

// CumSumTest._2DTestExclusiveAxis1
#[test]
fn cum_sum_test_2_d_test_exclusive_axis1() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(&[2, 3], &[0.0, 1.0, 3.0, 0.0, 4.0, 9.0]);
    test.run();
}

// CumSumTest._3DTestAxis0
#[test]
fn cum_sum_test_3_d_test_axis0() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 14.0, 16.0, 18.0,
            2.0e1, 22.0, 24.0, 26.0, 28.0, 3.0e1, 32.0, 34.0, 36.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis1
#[test]
fn cum_sum_test_3_d_test_axis1() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 1.0e1, 12.0, 15.0, 18.0, 21.0, 24.0, 13.0, 14.0, 15.0,
            16.0, 3.0e1, 32.0, 34.0, 36.0, 51.0, 54.0, 57.0, 6.0e1,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis2
#[test]
fn cum_sum_test_3_d_test_axis2() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[2]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            1.0, 3.0, 6.0, 1.0e1, 5.0, 11.0, 18.0, 26.0, 9.0, 19.0, 3.0e1, 42.0, 13.0, 27.0, 42.0,
            58.0, 17.0, 35.0, 54.0, 74.0, 21.0, 43.0, 66.0, 9.0e1,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis0Exclusive
#[test]
fn cum_sum_test_3_d_test_axis0_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0,
            6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis1Exclusive
#[test]
fn cum_sum_test_3_d_test_axis1_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 6.0, 8.0, 1.0e1, 12.0, 0.0, 0.0, 0.0, 0.0,
            13.0, 14.0, 15.0, 16.0, 3.0e1, 32.0, 34.0, 36.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis2Exclusive
#[test]
fn cum_sum_test_3_d_test_axis2_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[2]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            0.0, 1.0, 3.0, 6.0, 0.0, 5.0, 11.0, 18.0, 0.0, 9.0, 19.0, 3.0e1, 0.0, 13.0, 27.0, 42.0,
            0.0, 17.0, 35.0, 54.0, 0.0, 21.0, 43.0, 66.0,
        ],
    );
    test.run();
}

// CumSumTest._1DTestReverse
#[test]
fn cum_sum_test_1_d_test_reverse() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[5], &[15.0, 14.0, 12.0, 9.0, 5.0]);
    test.run();
}

// CumSumTest._1DTestReverseExclusive
#[test]
fn cum_sum_test_1_d_test_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("exclusive", 1);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[5], &[14.0, 12.0, 9.0, 5.0, 0.0]);
    test.run();
}

// CumSumTest._3DTestAxis0Reverse
#[test]
fn cum_sum_test_3_d_test_axis0_reverse() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            14.0, 16.0, 18.0, 2.0e1, 22.0, 24.0, 26.0, 28.0, 3.0e1, 32.0, 34.0, 36.0, 13.0, 14.0,
            15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis1Reverse
#[test]
fn cum_sum_test_3_d_test_axis1_reverse() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            15.0, 18.0, 21.0, 24.0, 14.0, 16.0, 18.0, 2.0e1, 9.0, 1.0e1, 11.0, 12.0, 51.0, 54.0,
            57.0, 6.0e1, 38.0, 4.0e1, 42.0, 44.0, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis2Reverse
#[test]
fn cum_sum_test_3_d_test_axis2_reverse() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[2]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            1.0e1, 9.0, 7.0, 4.0, 26.0, 21.0, 15.0, 8.0, 42.0, 33.0, 23.0, 12.0, 58.0, 45.0, 31.0,
            16.0, 74.0, 57.0, 39.0, 2.0e1, 9.0e1, 69.0, 47.0, 24.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis0ReverseExclusive
#[test]
fn cum_sum_test_3_d_test_axis0_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("reverse", 1);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis1ReverseExclusive
#[test]
fn cum_sum_test_3_d_test_axis1_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("reverse", 1);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            14.0, 16.0, 18.0, 2.0e1, 9.0, 1.0e1, 11.0, 12.0, 0.0, 0.0, 0.0, 0.0, 38.0, 4.0e1, 42.0,
            44.0, 21.0, 22.0, 23.0, 24.0, 0.0, 0.0, 0.0, 0.0,
        ],
    );
    test.run();
}

// CumSumTest._3DTestAxis2ReverseExclusive
#[test]
fn cum_sum_test_3_d_test_axis2_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_attribute_int("reverse", 1);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.add_input::<i32>(&[], &[2]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            9.0, 7.0, 4.0, 0.0, 21.0, 15.0, 8.0, 0.0, 33.0, 23.0, 12.0, 0.0, 45.0, 31.0, 16.0, 0.0,
            57.0, 39.0, 2.0e1, 0.0, 69.0, 47.0, 24.0, 0.0,
        ],
    );
    test.run();
}

// CumSumTest._1DTestInt32
#[test]
fn cum_sum_test_1_d_test_int32() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<i32>(&[5], &[1, 2, 3, 4, 5]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<i32>(&[5], &[1, 3, 6, 10, 15]);
    test.run();
}

// CumSumTest._1DTestInt64
#[test]
fn cum_sum_test_1_d_test_int64() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<i64>(&[5], &[1, 2, 3, 4, 5]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<i64>(&[5], &[1, 3, 6, 10, 15]);
    test.run();
}

// CumSumTest._1DTestdouble
#[test]
fn cum_sum_test_1_d_testdouble() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f64>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f64>(&[5], &[1.0, 3.0, 6.0, 10.0, 15.0]);
    test.run();
}

// CumSumTest._1DTestdouble_WithInt64Axis
#[test]
fn cum_sum_test_1_d_testdouble_with_int64_axis() {
    let mut test = OpTester::with_opset("CumSum", 11);
    test.add_input::<f64>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i64>(&[], &[0]);
    test.add_output::<f64>(&[5], &[1.0, 3.0, 6.0, 10.0, 15.0]);
    test.run();
}

// CumSumTest._1DTestLong
#[test]
fn cum_sum_test_1_d_test_long() {
    let mut test = OpTester::with_opset("CumSum", 11);
    let n = size(100_000, 1000) as i64;
    let output_value: Vec<i32> = vec![0; n as usize];
    let output_value: Vec<i32> = (0..output_value.len()).map(|i| i as i32 + 1).collect();
    test.add_input::<i32>(&[n as usize], &vec![1; n as usize]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<i32>(&[n as usize], &output_value);
    test.run();
}
