//! The checks of the attributes and shapes of Conv (026 T374): `auto_pad` with `pads`, a `kernel_shape` that does
//! not match the weight, an input that does not match it, too few strides, dilations or pads, an axis with no output
//! and a dilation with `SAME_UPPER`, each refused with the original's message.

use crate::tests::support::OpTester;

/// A Conv of opset 11 over `x` with the weight `w` and the integer attributes `attrs` (plus `auto_pad` when given).
fn conv(x: &[usize], w: &[usize], attrs: &[(&str, &[i64])], auto_pad: Option<&str>) -> OpTester {
    let mut t = OpTester::with_opset("Conv", 11);
    for &(name, values) in attrs {
        if name == "group" {
            t.add_attribute_int(name, values[0]);
        } else {
            t.add_attribute_ints(name, values);
        }
    }
    if let Some(auto_pad) = auto_pad {
        t.add_attribute_string("auto_pad", auto_pad);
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

const X: [usize; 4] = [1, 2, 4, 4];
const W: [usize; 4] = [2, 2, 3, 3];

#[test]
fn a_conv_that_fits_runs() {
    let out = conv(&X, &W, &[], None).outputs().unwrap();
    assert_eq!(out[0].shape().dims(), [1, 2, 2, 2]);
}

#[test]
fn the_attributes_are_checked_against_each_other_and_the_weight() {
    refused(
        conv(&X, &W, &[("pads", &[0, 0, 0, 0])], Some("SAME_UPPER")),
        "A Conv/ConvTranspose node has both 'auto_pad' and 'pads' attributes",
    );
    refused(
        conv(&X, &W, &[("kernel_shape", &[3])], None),
        "kernel_shape num_dims is not compatible with W num_dims.",
    );
    refused(
        conv(&X, &W, &[("kernel_shape", &[3, 2])], None),
        "kernel_shape is not compatible with W shape.",
    );
    refused(
        conv(&X, &W, &[("dilations", &[2, 2])], Some("SAME_UPPER")),
        "Dilation not supported for AutoPadType::SAME_UPPER or AutoPadType::SAME_LOWER.",
    );
}

#[test]
fn the_input_is_checked_against_the_weight() {
    refused(conv(&[1, 2, 4], &W, &[], None), "X num_dims does not match W num_dims.");
    refused(
        conv(&[1, 3, 4, 4], &W, &[], None),
        "Input channels C is not equal to kernel channels * group. C: 3 kernel channels: 2 group: 1",
    );
    refused(
        conv(&X, &[3, 1, 3, 3], &[("group", &[2])], None),
        "Output channels M is not divisible by group. M: 3 group: 2",
    );
    refused(
        conv(&[1, 0, 4, 4], &W, &[("group", &[0])], None),
        "Output channels M is not divisible by group. M: 2 group: 0",
    );
}

#[test]
fn too_few_strides_dilations_or_pads_and_an_axis_without_output_are_refused() {
    refused(
        conv(&X, &W, &[("strides", &[1])], None),
        "Not enough elements in strides. Expected: 2 Got: 1",
    );
    refused(
        conv(&X, &W, &[("dilations", &[1])], None),
        "Not enough elements in dilations. Expected: 2 Got: 1",
    );
    refused(
        conv(&X, &W, &[("pads", &[0, 0])], None),
        "Not enough elements in pads. Expected: 4 Got: 2",
    );
    refused(conv(&[1, 2, 2, 2], &W, &[], None), "Invalid input shape: {2,2}");
}
