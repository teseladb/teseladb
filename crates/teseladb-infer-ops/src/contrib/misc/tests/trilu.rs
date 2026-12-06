// Origin: c610e4bb52a33593a3ff8509cf59564875c44b15d0060cafd853325ac8f7d5fd
//! The original's tests of `test/contrib_ops/trilu_test.cc`, translated (026 FR-117, FR-128): each test keeps its
//! name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

// TriluContribOpTest.two_by_two_float_upper
#[test]
fn two_by_two_float_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 1;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(&[2, 2], &[4.0, 7.0, 2.0, 6.0]);
    test.add_output::<f32>(&[2, 2], &[4.0, 7.0, 0.0, 6.0]);
    test.run();
}

// TriluContribOpTest.two_by_two_float_lower
#[test]
fn two_by_two_float_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(&[2, 2], &[4.0, 7.0, 2.0, 6.0]);
    test.add_output::<f32>(&[2, 2], &[4.0, 0.0, 2.0, 6.0]);
    test.run();
}

// TriluContribOpTest.two_by_two_double_upper
#[test]
fn two_by_two_double_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f64>(&[2, 2], &[4.0, 7.0, 2.0, 6.0]);
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<f64>(&[2, 2], &[0.0, 7.0, 0.0, 0.0]);
    test.run();
}

// TriluContribOpTest.two_by_two_double_lower
#[test]
fn two_by_two_double_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<f64>(&[2, 2], &[4.0, 7.0, 2.0, 6.0]);
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<f64>(&[2, 2], &[4.0, 7.0, 2.0, 6.0]);
    test.run();
}

// TriluContribOpTest.two_by_two_long_upper
#[test]
fn two_by_two_long_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 1;
    test.add_attribute_int("upper", up);
    test.add_input::<i64>(&[2, 2], &[4, 7, 2, 6]);
    test.add_output::<i64>(&[2, 2], &[4, 7, 0, 6]);
    test.run();
}

// TriluContribOpTest.two_by_two_long_lower
#[test]
fn two_by_two_long_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<i64>(&[2, 2], &[4, 7, 2, 6]);
    test.add_output::<i64>(&[2, 2], &[4, 0, 2, 6]);
    test.run();
}

// TriluContribOpTest.three_dim_float_upper
#[test]
fn three_dim_float_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            0.0, 1.0, 5.0, 8.0, 0.0, 0.0, 2.0, 4.0, 0.0, 0.0, 0.0, 3.0, 0.0, 6.0, 2.0, 1.0, 0.0,
            0.0, 5.0, 8.0, 0.0, 0.0, 0.0, 4.0,
        ],
    );
    test.run();
}

// TriluContribOpTest.three_dim_float_lower
#[test]
fn three_dim_float_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 0.0, 0.0, 4.0, 3.0, 2.0, 0.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 0.0, 0.0, 4.0,
            1.0, 5.0, 0.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.run();
}

// TriluContribOpTest.neg_k_float_upper
#[test]
fn neg_k_float_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 1;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.add_input::<i64>(&[1], &[-1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 0.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 0.0, 3.0, 2.0, 4.0,
        ],
    );
    test.run();
}

// TriluContribOpTest.neg_k_float_lower
#[test]
fn neg_k_float_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.add_input::<i64>(&[1], &[-1]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 6.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 4.0,
            0.0, 0.0, 0.0, 4.0, 3.0, 0.0, 0.0,
        ],
    );
    test.run();
}

// TriluContribOpTest.small_k_float_upper
#[test]
fn small_k_float_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.add_input::<i64>(&[1], &[-5]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.run();
}

// TriluContribOpTest.small_k_float_lower
#[test]
fn small_k_float_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(
        &[2, 3, 4],
        &[
            4.0, 1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0, 6.0, 1.0, 2.0, 3.0, 1.0, 6.0, 2.0, 1.0, 4.0,
            1.0, 5.0, 8.0, 4.0, 3.0, 2.0, 4.0,
        ],
    );
    test.add_input::<i64>(&[1], &[-5]);
    test.add_output::<f32>(
        &[2, 3, 4],
        &[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        ],
    );
    test.run();
}

// TriluContribOpTest.zero_dim_upper
#[test]
fn zero_dim_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[2, 3, 0], &[]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<f32>(&[2, 3, 0], &[]);
    test.run();
}

// TriluContribOpTest.zero_dim_lower
#[test]
fn zero_dim_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(&[2, 3, 0], &[]);
    test.add_input::<i64>(&[1], &[0]);
    test.add_output::<f32>(&[2, 3, 0], &[]);
    test.run();
}

// TriluContribOpTest.zero_dim_2_upper
#[test]
fn zero_dim_2_upper() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[2, 0, 0], &[]);
    test.add_input::<i64>(&[1], &[-5]);
    test.add_output::<f32>(&[2, 0, 0], &[]);
    test.run();
}

// TriluContribOpTest.zero_dim_2_lower
#[test]
fn zero_dim_2_lower() {
    let mut test = OpTester::with_domain("Trilu", 1, ONNX_DOMAIN_CONTRIB);
    let up: i64 = 0;
    test.add_attribute_int("upper", up);
    test.add_input::<f32>(&[2, 0, 0], &[]);
    test.add_input::<i64>(&[1], &[-5]);
    test.add_output::<f32>(&[2, 0, 0], &[]);
    test.run();
}
