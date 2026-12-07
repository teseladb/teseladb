//! Hardmax and Softmax on the rows the original's tests leave out (026 T374): a row whose first element is NaN, an
//! axis outside the input, and Hardmax of doubles.

use crate::tests::support::OpTester;

/// The original's Hardmax takes the first element no later one is larger than (`std::max_element`): with a NaN first,
/// that NaN, as no comparison with it holds.
#[test]
fn hardmax_of_a_row_that_starts_with_nan_marks_the_nan() {
    let mut t = OpTester::with_opset("Hardmax", 13);
    t.add_input::<f32>(&[2, 3], &[f32::NAN, 1.0, 2.0, 1.0, f32::NAN, 2.0]);
    t.add_output::<f32>(&[2, 3], &[1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    t.run();
}

#[test]
fn an_axis_outside_the_input_is_refused() {
    let mut t = OpTester::with_opset("Softmax", 13);
    t.add_attribute_int("axis", 2);
    t.add_input::<f32>(&[2, 3], &[0.0; 6]);
    t.add_output::<f32>(&[2, 3], &[0.0; 6]);
    let err = t.outputs().expect_err("axis");
    assert!(err.contains("axis 2 is outside the rank 2 of the input"), "{err}");
}

#[test]
fn hardmax_of_doubles_is_refused() {
    let mut t = OpTester::with_opset("Hardmax", 13);
    t.add_input::<f64>(&[3], &[1.0, 2.0, 3.0]);
    t.add_output::<f64>(&[3], &[0.0; 3]);
    assert!(t.outputs().is_err());
}
