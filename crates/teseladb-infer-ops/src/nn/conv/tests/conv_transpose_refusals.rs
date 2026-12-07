//! The checks of the attributes and shapes of ConvTranspose (026 T374): groups, the input against the filter, the
//! sizes of strides, dilations, pads and `output_shape`, the explicit output size, an empty kernel and a negative
//! output padding, each refused with the original's message; and the strides and dilations below 1, refused when
//! the kernel is created.

use crate::tests::support::OpTester;

/// A ConvTranspose of opset 11 over `x` with the filter `w` and the integer attributes `attrs`.
fn conv_transpose(x: &[usize], w: &[usize], attrs: &[(&str, &[i64])]) -> OpTester {
    let mut t = OpTester::with_opset("ConvTranspose", 11);
    for &(name, values) in attrs {
        if name == "group" {
            t.add_attribute_int(name, values[0]);
        } else {
            t.add_attribute_ints(name, values);
        }
    }
    t.add_input::<f32>(x, &vec![0.5; x.iter().product()]);
    t.add_input::<f32>(w, &vec![0.25; w.iter().product()]);
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

fn refused(mut t: OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "expected {message:?}, got {e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

const X: [usize; 4] = [1, 2, 3, 3];
const W: [usize; 4] = [2, 1, 3, 3];

#[test]
fn a_conv_transpose_that_fits_runs() {
    let out = conv_transpose(&X, &W, &[]).outputs().unwrap();
    assert_eq!(out[0].shape().dims(), [1, 1, 5, 5]);
}

#[test]
fn the_groups_and_the_input_are_checked_against_the_filter() {
    refused(conv_transpose(&X, &W, &[("group", &[0])]), "group count is <= 0 group: 0");
    refused(conv_transpose(&[1, 2, 3], &W, &[]), "X num_dims does not match W num_dims.");
    refused(
        conv_transpose(&X, &[3, 1, 3, 3], &[]),
        "filter number not equal to input channel number. filter_number: 3 num_input_channels: 2",
    );
    refused(
        conv_transpose(&[1, 3, 3, 3], &[3, 1, 3, 3], &[("group", &[2])]),
        "Input channels is not divisible by group. num_input_channels: 3 group: 2",
    );
}

#[test]
fn the_sizes_of_the_attributes_are_checked() {
    refused(
        conv_transpose(&X, &W, &[("strides", &[1])]),
        "strides size (1) does not match the number of spatial dimensions (2).",
    );
    refused(
        conv_transpose(&X, &W, &[("dilations", &[1])]),
        "dilations size (1) does not match the number of spatial dimensions (2).",
    );
    refused(
        conv_transpose(&X, &W, &[("pads", &[0, 0])]),
        "pads size (2) does not match expected size (2 * 2).",
    );
    refused(
        conv_transpose(&X, &W, &[("output_shape", &[5])]),
        "output_shape attribute has 1 elements, expected 2 or 4.",
    );
}

#[test]
fn the_sizes_of_each_axis_are_checked() {
    refused(
        conv_transpose(&[1, 2, 0, 3], &W, &[("output_shape", &[2, 5])]),
        "Input spatial dimension must be positive. Got: 0",
    );
    refused(conv_transpose(&X, &[2, 1, 0, 3], &[]), "Kernel size must be positive. Got: 0");
    refused(
        conv_transpose(&X, &W, &[("output_padding", &[-1, 0])]),
        "Output padding must be non-negative. Got: -1",
    );
    refused(
        conv_transpose(&[1, 2, 1, 1], &[2, 1, 1, 1], &[("pads", &[1, 1, 1, 1])]),
        "Computed output dimension is <= 0 for dim 0",
    );
}

#[test]
fn strides_and_dilations_below_one_are_refused_at_the_creation() {
    refused(
        conv_transpose(&X, &W, &[("strides", &[0, 1])]),
        "All stride values must be positive, got: 0",
    );
    refused(
        conv_transpose(&X, &W, &[("dilations", &[1, -1])]),
        "All dilation values must be positive, got: -1",
    );
}
