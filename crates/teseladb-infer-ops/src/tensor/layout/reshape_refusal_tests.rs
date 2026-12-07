//! The refusals of Reshape, Squeeze and Unsqueeze (026 T249, T374): requested shapes that do not hold the input
//! (a -1 next to a zero kept by `allowzero`, a -1 that does not divide, a product that overflows with a zero in it),
//! shape and axes tensors of the wrong rank, a squeezed dimension above 1, an axis out of range, and an Unsqueeze of
//! opset 11 without its axes.

use crate::tests::support::OpTester;

fn reshape(input: &[usize], shape: &[i64], allow_zero: bool) -> OpTester {
    let mut t = OpTester::with_opset("Reshape", 14);
    if allow_zero {
        t.add_attribute_int("allowzero", 1);
    }
    let len: usize = input.iter().product();
    t.add_input::<f32>(input, &vec![1.0; len]);
    t.add_input::<i64>(&[shape.len()], shape);
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

#[test]
fn reshape_refuses_shapes_that_do_not_hold_the_input() {
    let cannot = "The input tensor cannot be reshaped to the requested shape.";
    // A zero kept by allowzero beside a -1 only fits an empty input.
    reshape(&[2, 3], &[0, -1], true).run_expect_failure(cannot);
    // An empty input whose other dimensions the known ones do not divide.
    reshape(&[0, 3], &[0, 2, -1], true).run_expect_failure(cannot);
    // A zero copied from an empty input leaves nothing to infer from.
    reshape(&[0, 3], &[0, -1], false).run_expect_failure(cannot);
    reshape(&[2, 3], &[4, -1], false).run_expect_failure(cannot);
    // The known dimensions overflow after a zero.
    reshape(&[0, 3], &[0, 1 << 40, 1 << 40, -1], true)
        .run_expect_failure("The requested shape has too many elements.");

    let mut t = OpTester::with_opset("Reshape", 14);
    t.add_input::<f32>(&[2, 3], &[1.0; 6]);
    t.add_input::<i64>(&[1, 2], &[3, 2]);
    t.add_output::<f32>(&[3, 2], &[1.0; 6]);
    t.run_expect_failure("A shape tensor must be a vector tensor.");
}

fn with_axes(op: &'static str, input: &[usize], axes: (&[usize], &[i64])) -> OpTester {
    let mut t = OpTester::with_opset(op, 13);
    let len: usize = input.iter().product();
    t.add_input::<f32>(input, &vec![1.0; len]);
    t.add_input::<i64>(axes.0, axes.1);
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

#[test]
fn squeeze_and_unsqueeze_refuse_axes_they_cannot_take() {
    with_axes("Squeeze", &[1, 3], (&[1, 1], &[0]))
        .run_expect_failure("An axes tensor must be a vector tensor.");
    with_axes("Squeeze", &[1, 3], (&[1], &[1]))
        .run_expect_failure("Dimension of input 1 must be 1 instead of 3. shape={1,3}");
    with_axes("Squeeze", &[1, 3], (&[1], &[2]))
        .run_expect_failure("axis 2 is not in valid range [-2,1]");
    with_axes("Unsqueeze", &[3], (&[1, 1], &[0]))
        .run_expect_failure("An axes tensor must be a scalar or a 1-D tensor.");
    with_axes("Unsqueeze", &[3], (&[2], &[0, 0])).run_expect_failure("'axes' has a duplicate axis");

    let mut t = OpTester::with_opset("Unsqueeze", 11);
    t.add_input::<f32>(&[3], &[1.0; 3]);
    t.add_output::<f32>(&[1, 3], &[1.0; 3]);
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains("Missing/Invalid 'axes' attribute value"), "{refusal}");
}

#[test]
fn unsqueeze_places_each_input_dimension_between_the_new_axes() {
    let mut t = with_axes("Unsqueeze", &[2, 3], (&[2], &[0, -2]));
    let out = t.outputs().unwrap();
    assert_eq!(out[0].shape().dims(), [1, 2, 1, 3]);
}
