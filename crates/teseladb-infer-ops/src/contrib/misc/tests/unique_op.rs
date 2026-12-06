// Origin: 272da89d51342fc2d93adee3fefdc492cca0fe642e63bbb260115b3200ed2cbc
//! The original's tests of `test/contrib_ops/unique_op_test.cc`, translated (026 FR-117, FR-128): each test keeps its
//! name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

// UniqueOpTest.Unique_Spec_Example
#[test]
fn unique_spec_example() {
    let mut test = OpTester::with_domain("Unique", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[6], &[2.0, 1.0, 1.0, 3.0, 4.0, 3.0]);
    test.add_output::<f32>(&[4], &[2.0, 1.0, 3.0, 4.0]);
    test.add_output::<i64>(&[6], &[0, 1, 1, 2, 3, 2]);
    test.add_output::<i64>(&[4], &[1, 2, 2, 1]);
    test.run();
}

// UniqueOpTest.Unique_Complicated_Example
#[test]
fn unique_complicated_example() {
    let mut test = OpTester::with_domain("Unique", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[12], &[2.0, 1.0, 1.0, 3.0, 4.0, 3.0, 2.0, 1.0, 1.0, 3.0, 4.0, 3.0]);
    test.add_output::<f32>(&[4], &[2.0, 1.0, 3.0, 4.0]);
    test.add_output::<i64>(&[12], &[0, 1, 1, 2, 3, 2, 0, 1, 1, 2, 3, 2]);
    test.add_output::<i64>(&[4], &[2, 4, 4, 2]);
    test.run();
}

// UniqueOpTest.Unique_Example_SingleElement
#[test]
fn unique_example_single_element() {
    let mut test = OpTester::with_domain("Unique", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[1], &[2.0]);
    test.add_output::<f32>(&[1], &[2.0]);
    test.add_output::<i64>(&[1], &[0]);
    test.add_output::<i64>(&[1], &[1]);
    test.run();
}

// UniqueOpTest.Unique_AllUniqueElements
#[test]
fn unique_all_unique_elements() {
    let mut test = OpTester::with_domain("Unique", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f32>(&[2], &[2.0, 3.0]);
    test.add_output::<f32>(&[2], &[2.0, 3.0]);
    test.add_output::<i64>(&[2], &[0, 1]);
    test.add_output::<i64>(&[2], &[1, 1]);
    test.run();
}
