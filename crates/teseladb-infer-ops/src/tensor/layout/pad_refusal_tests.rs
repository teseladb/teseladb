//! The refusals of Pad (026 T374), each with the original's message: the pads and axes inputs of the opsets from 11,
//! the value input, the pads attribute of the earlier opsets, a scalar input and an output dimension below zero;
//! and negative pads that remove every element give an empty output.

use crate::tests::support::OpTester;

/// Pad of opset 18 over `[2, 3]` of floats, with `pads` of `pads_dims`, a value of `value_len` elements when given,
/// and `axes`.
fn dynamic(
    pads_dims: &[usize],
    pads: &[i64],
    value_len: Option<usize>,
    axes: Option<(&[usize], &[i64])>,
) -> OpTester {
    let mut t = OpTester::with_opset("Pad", 18);
    t.add_input::<f32>(&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    t.add_input::<i64>(pads_dims, pads);
    match value_len {
        Some(n) => t.add_input::<f32>(&[n], &vec![0.5; n]),
        None => t.add_optional_input_edge::<f32>(),
    };
    if let Some((dims, axes)) = axes {
        t.add_input::<i64>(dims, axes);
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

fn refused(mut t: OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "expected {message:?}, got {e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

#[test]
fn the_pads_and_axes_inputs_are_checked() {
    let pads_shape = "Pads tensor should be a 1D tensor of shape [2 * num_axes] or a 2D tensor of shape [1, 2 * num_axes]";
    refused(dynamic(&[2, 2], &[0, 0, 0, 0], None, None), pads_shape);
    refused(dynamic(&[1, 1, 4], &[0, 0, 0, 0], None, None), pads_shape);
    // A pads of [1, 4] is the 2D form.
    let out = dynamic(&[1, 4], &[0, 1, 0, 0], None, None).outputs().unwrap();
    assert_eq!(out[0].shape().dims(), [2, 4]);
    refused(
        dynamic(&[6], &[0; 6], None, None),
        "Pads tensor size should be equal to twice the input dimension count ",
    );
    refused(
        dynamic(&[2], &[1, 1], None, Some((&[1, 1], &[0]))),
        "Axes tensor should be a 1D tensor ",
    );
    refused(
        dynamic(&[4], &[1, 1, 1, 1], None, Some((&[1], &[0]))),
        "Pads tensor size should be equal to twice the number of explicitly provided axes.",
    );
    for axis in [2, -3] {
        refused(
            dynamic(&[2], &[1, 1], None, Some((&[1], &[axis]))),
            &format!("axis {axis} is not in valid range [-2,1]"),
        );
    }
}

#[test]
fn a_value_of_more_than_one_element_is_refused() {
    refused(
        dynamic(&[4], &[0, 1, 0, 0], Some(2), None),
        "Value tensor should be a 1D tensor of size 1 with the same type as that of the input tensor",
    );
}

#[test]
fn the_pads_attribute_and_the_input_are_checked() {
    let mut t = OpTester::with_opset("Pad", 10);
    t.add_attribute_ints("pads", &[1, 1]);
    t.add_input::<f32>(&[2, 3], &[0.0; 6]);
    t.add_output::<f32>(&[1], &[0.0]);
    refused(t, "'pads' has wrong number of values");

    let mut t = OpTester::with_opset("Pad", 18);
    t.add_input::<f32>(&[], &[1.0]);
    t.add_input::<i64>(&[0], &[]);
    t.add_output::<f32>(&[1], &[0.0]);
    refused(t, "Input tensor has no dimensions");

    refused(
        dynamic(&[4], &[-2, 0, -1, 0], None, None),
        "Pad: the output dimension of axis 0 is negative for input shape {2,3}",
    );
}

#[test]
fn negative_pads_that_remove_every_element_give_an_empty_output() {
    let out = dynamic(&[4], &[0, -1, 0, -2], None, None).outputs().unwrap();
    assert_eq!(out[0].shape().dims(), [2, 0]);
}
