// Origin: e52e93e94c9845f97b5cdff7dcac03ceda4882937e4614210f160d155e70b386
//! The original's tests of `test/contrib_ops/matmul_integer16_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

// MatmulInteger16OpTest.MatMulInteger16_1
#[test]
fn mat_mul_integer16_1() {
    let mut test = OpTester::with_domain("MatMulInteger16", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i16>(&[1, 1], &[15]);
    test.add_input::<i16>(&[1, 1], &[16]);
    test.add_output::<i32>(&[1, 1], &[240]);
    test.run();
}

// MatmulInteger16OpTest.MatMulInteger16_2
#[test]
fn mat_mul_integer16_2() {
    let mut test = OpTester::with_domain("MatMulInteger16", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i16>(&[1, 2], &[-7, 10]);
    test.add_input::<i16>(&[2, 1], &[-8, -11]);
    test.add_output::<i32>(&[1, 1], &[-54]);
    test.run();
}

// MatmulInteger16OpTest.MatMulInteger16_Empty_input
#[test]
fn mat_mul_integer16_empty_input() {
    let mut test = OpTester::with_domain("MatMulInteger16", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i16>(&[0, 2], &[]);
    test.add_input::<i16>(&[2, 1], &[-8, -11]);
    test.add_output::<i32>(&[0, 1], &[]);
    test.run();
}

// MatmulInteger16OpTest.MatMulInteger16_3
#[test]
fn mat_mul_integer16_3() {
    let mut test = OpTester::with_domain("MatMulInteger16", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<i16>(&[3, 2], &[-7, 10, 10, -1113, 22, -356]);
    test.add_input::<i16>(&[2, 4], &[-8, -11, 13, 14, -99, 1234, 321, -6]);
    test.add_output::<i32>(
        &[3, 4],
        &[-934, 12417, 3119, -158, 110107, -1373552, -357143, 6818, 35068, -439546, -113990, 2444],
    );
    test.run();
}
