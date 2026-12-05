// Origin: 93c65f3adee564a19a552bf506661db3241d0bacb40ef723cfc158e61c821e61
//! The original's tests of `test/providers/cpu/math/cumprod_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use crate::tests::support::OpTester;

// CumProdTest._1DTest
#[test]
fn cum_prod_test_1_d_test() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[5], &[1.0, 2.0, 6.0, 24.0, 1.2e2]);
    test.run();
}

// CumProdTest._1DTestInvalidAxis
#[test]
fn cum_prod_test_1_d_test_invalid_axis() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[-3]);
    test.add_output::<f32>(&[5], &[1.0, 2.0, 6.0, 24.0, 1.2e2]);
    test.run_expect_failure("");
}

// CumProdTest._1DTestNegAxis
#[test]
fn cum_prod_test_1_d_test_neg_axis() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[-1]);
    test.add_output::<f32>(&[5], &[1.0, 2.0, 6.0, 24.0, 1.2e2]);
    test.run();
}

// CumProdTest._1DTestExclusive
#[test]
fn cum_prod_test_1_d_test_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[5], &[1.0, 1.0, 2.0, 6.0, 24.0]);
    test.run();
}

// CumProdTest._1DTestExclusiveAxisHasSingleValue
#[test]
fn cum_prod_test_1_d_test_exclusive_axis_has_single_value() {
    {
        let mut test = OpTester::with_opset("CumProd", 26);
        test.add_attribute_int("exclusive", 1);
        test.add_input::<f32>(&[1, 2], &[3.0, 4.0]);
        test.add_input::<i32>(&[], &[0]);
        test.add_output::<f32>(&[1, 2], &[1.0, 1.0]);
        test.run();
    }
    {
        let mut test = OpTester::with_opset("CumProd", 26);
        test.add_attribute_int("exclusive", 1);
        test.add_attribute_int("reverse", 1);
        test.add_input::<f32>(&[1, 2], &[3.0, 4.0]);
        test.add_input::<i32>(&[], &[0]);
        test.add_output::<f32>(&[1, 2], &[1.0, 1.0]);
        test.run();
    }
}

// CumProdTest._2DTestAxis0
#[test]
fn cum_prod_test_2_d_test_axis0() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 1.0e1, 18.0]);
    test.run();
}

// CumProdTest._2DTestAxis1
#[test]
fn cum_prod_test_2_d_test_axis1() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(&[2, 3], &[1.0, 2.0, 6.0, 4.0, 2.0e1, 1.2e2]);
    test.run();
}

// CumProdTest._2DTestExclusiveAxis0
#[test]
fn cum_prod_test_2_d_test_exclusive_axis0() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[2, 3], &[1.0, 1.0, 1.0, 1.0, 2.0, 3.0]);
    test.run();
}

// CumProdTest._2DTestExclusiveAxis1
#[test]
fn cum_prod_test_2_d_test_exclusive_axis1() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    test.add_input::<i32>(&[], &[1]);
    test.add_output::<f32>(&[2, 3], &[1.0, 1.0, 2.0, 1.0, 4.0, 2.0e1]);
    test.run();
}

// CumProdTest._3DTestAxis0
#[test]
fn cum_prod_test_3_d_test_axis0() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 28.0, 45.0, 64.0,
            85.0, 108.0, 133.0, 1.6e2, 189.0, 2.2e2, 253.0, 288.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis1
#[test]
fn cum_prod_test_3_d_test_axis1() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            1.0, 2.0, 3.0, 4.0, 5.0, 12.0, 21.0, 32.0, 45.0, 1.2e2, 231.0, 384.0, 13.0, 14.0, 15.0,
            16.0, 221.0, 252.0, 285.0, 3.2e2, 4641.0, 5544.0, 6555.0, 7.68e3,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis2
#[test]
fn cum_prod_test_3_d_test_axis2() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            1.0, 2.0, 6.0, 24.0, 5.0, 3.0e1, 2.1e2, 1.68e3, 9.0, 9.0e1, 9.9e2, 1.188e4, 13.0,
            182.0, 2.73e3, 4.368e4, 17.0, 306.0, 5814.0, 1.1628e5, 21.0, 462.0, 10626.0, 255024.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis0Exclusive
#[test]
fn cum_prod_test_3_d_test_axis0_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 4.0, 5.0,
            6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis1Exclusive
#[test]
fn cum_prod_test_3_d_test_axis1_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0, 4.0, 5.0, 12.0, 21.0, 32.0, 1.0, 1.0, 1.0, 1.0,
            13.0, 14.0, 15.0, 16.0, 221.0, 252.0, 285.0, 3.2e2,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis2Exclusive
#[test]
fn cum_prod_test_3_d_test_axis2_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            1.0, 1.0, 2.0, 6.0, 1.0, 5.0, 3.0e1, 2.1e2, 1.0, 9.0, 9.0e1, 9.9e2, 1.0, 13.0, 182.0,
            2.73e3, 1.0, 17.0, 306.0, 5814.0, 1.0, 21.0, 462.0, 10626.0,
        ],
    );
    test.run();
}

// CumProdTest._1DTestReverse
#[test]
fn cum_prod_test_1_d_test_reverse() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[5], &[1.2e2, 1.2e2, 6.0e1, 2.0e1, 5.0]);
    test.run();
}

// CumProdTest._1DTestReverseExclusive
#[test]
fn cum_prod_test_1_d_test_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("exclusive", 1);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[5], &[1.2e2, 6.0e1, 2.0e1, 5.0, 1.0]);
    test.run();
}

// CumProdTest._3DTestAxis0Reverse
#[test]
fn cum_prod_test_3_d_test_axis0_reverse() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            13.0, 28.0, 45.0, 64.0, 85.0, 108.0, 133.0, 1.6e2, 189.0, 2.2e2, 253.0, 288.0, 13.0,
            14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis1Reverse
#[test]
fn cum_prod_test_3_d_test_axis1_reverse() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            45.0, 1.2e2, 231.0, 384.0, 45.0, 6.0e1, 77.0, 96.0, 9.0, 1.0e1, 11.0, 12.0, 4641.0,
            5544.0, 6555.0, 7.68e3, 357.0, 396.0, 437.0, 4.8e2, 21.0, 22.0, 23.0, 24.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis2Reverse
#[test]
fn cum_prod_test_3_d_test_axis2_reverse() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            24.0, 24.0, 12.0, 4.0, 1.68e3, 336.0, 56.0, 8.0, 1.188e4, 1.32e3, 132.0, 12.0, 4.368e4,
            3.36e3, 2.4e2, 16.0, 1.1628e5, 6.84e3, 3.8e2, 2.0e1, 255024.0, 12144.0, 552.0, 24.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis0ReverseExclusive
#[test]
fn cum_prod_test_3_d_test_axis0_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 1.0, 1.0, 1.0,
            1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis1ReverseExclusive
#[test]
fn cum_prod_test_3_d_test_axis1_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            45.0, 6.0e1, 77.0, 96.0, 9.0, 1.0e1, 11.0, 12.0, 1.0, 1.0, 1.0, 1.0, 357.0, 396.0,
            437.0, 4.8e2, 21.0, 22.0, 23.0, 24.0, 1.0, 1.0, 1.0, 1.0,
        ],
    );
    test.run();
}

// CumProdTest._3DTestAxis2ReverseExclusive
#[test]
fn cum_prod_test_3_d_test_axis2_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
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
            24.0, 12.0, 4.0, 1.0, 336.0, 56.0, 8.0, 1.0, 1.32e3, 132.0, 12.0, 1.0, 3.36e3, 2.4e2,
            16.0, 1.0, 6.84e3, 3.8e2, 2.0e1, 1.0, 12144.0, 552.0, 24.0, 1.0,
        ],
    );
    test.run();
}

// CumProdTest._1DTestInt32
#[test]
fn cum_prod_test_1_d_test_int32() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<i32>(&[5], &[1, 2, 3, 4, 5]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<i32>(&[5], &[1, 2, 6, 24, 120]);
    test.run();
}

// CumProdTest._1DTestInt64
#[test]
fn cum_prod_test_1_d_test_int64() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<i64>(&[5], &[1, 2, 3, 4, 5]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<i64>(&[5], &[1, 2, 6, 24, 120]);
    test.run();
}

// CumProdTest._1DTestDouble
#[test]
fn cum_prod_test_1_d_test_double() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f64>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f64>(&[5], &[1.0, 2.0, 6.0, 24.0, 120.0]);
    test.run();
}

// CumProdTest._1DTestDouble_WithInt64Axis
#[test]
fn cum_prod_test_1_d_test_double_with_int64_axis() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f64>(&[5], &[1.0, 2.0, 3.0, 4.0, 5.0]);
    test.add_input::<i64>(&[], &[0]);
    test.add_output::<f64>(&[5], &[1.0, 2.0, 6.0, 24.0, 120.0]);
    test.run();
}

// CumProdTest._1DTestUint32
#[test]
fn cum_prod_test_1_d_test_uint32() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<u32>(&[5], &[1, 2, 3, 4, 5]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<u32>(&[5], &[1, 2, 6, 24, 120]);
    test.run();
}

// CumProdTest._1DTestUint64
#[test]
fn cum_prod_test_1_d_test_uint64() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<u64>(&[5], &[1, 2, 3, 4, 5]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<u64>(&[5], &[1, 2, 6, 24, 120]);
    test.run();
}

// CumProdTest._OnnxSpecExample
#[test]
fn onnx_spec_example() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[3], &[1.0, 2.0, 6.0]);
    test.run();
}

// CumProdTest._OnnxSpecExampleExclusive
#[test]
fn onnx_spec_example_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("exclusive", 1);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[3], &[1.0, 1.0, 2.0]);
    test.run();
}

// CumProdTest._OnnxSpecExampleReverse
#[test]
fn onnx_spec_example_reverse() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[3], &[6.0, 6.0, 3.0]);
    test.run();
}

// CumProdTest._OnnxSpecExampleReverseExclusive
#[test]
fn onnx_spec_example_reverse_exclusive() {
    let mut test = OpTester::with_opset("CumProd", 26);
    test.add_attribute_int("exclusive", 1);
    test.add_attribute_int("reverse", 1);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[3], &[6.0, 3.0, 1.0]);
    test.run();
}
