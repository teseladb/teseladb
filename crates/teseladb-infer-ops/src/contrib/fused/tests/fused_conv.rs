// Origin: a3e2605c1997e2ffd563447cc98b28d219f5989267b6c60a5d6772a88e2ebb60
//! The original's `fused_conv_test.cc` on the CPU: FusedConv of float, a convolution followed by its activation, with
//! its sum input `Z` added before the activation.

use teseladb_infer::model::AttrValue;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, dims};

/// The original's `ConvOpAndTestAttributes`.
struct ConvOpAndTestAttributes {
    auto_pad: &'static str,
    dilations: Vec<i64>,
    group: i64,
    kernel_shape: Vec<i64>,
    pads: Vec<i64>,
    strides: Vec<i64>,
    activation: &'static str,
    activation_parameters: Vec<f32>,
}

/// The original's `TestConvOp` on the CPU for float data, its weight not an initializer.
fn test_conv_op(
    attributes: &ConvOpAndTestAttributes,
    inputs: &[&[f32]],
    input_shapes: &[&[i64]],
    expected_output: &[f32],
    expected_output_shape: &[i64],
) {
    let mut test = OpTester::with_domain("FusedConv", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("group", attributes.group);
    test.add_attribute_ints("kernel_shape", &attributes.kernel_shape);
    if !attributes.dilations.is_empty() {
        test.add_attribute_ints("dilations", &attributes.dilations);
    }
    // Only one of pads and auto_pad can be present.
    if !attributes.pads.is_empty() {
        test.add_attribute_ints("pads", &attributes.pads);
    } else {
        test.add_attribute_string("auto_pad", attributes.auto_pad);
    }
    if !attributes.strides.is_empty() {
        test.add_attribute_ints("strides", &attributes.strides);
    }
    assert!(!attributes.activation.is_empty(), "activation must be set");
    test.add_attribute_string("activation", attributes.activation);
    if !attributes.activation_parameters.is_empty() {
        test.add_attribute(
            "activation_params",
            AttrValue::Floats(attributes.activation_parameters.clone()),
        );
    }
    for (values, shape) in inputs.iter().zip(input_shapes) {
        test.add_input::<f32>(&dims(shape), values);
    }
    test.add_output::<f32>(&dims(expected_output_shape), expected_output);
    test.run();
}

/// The original's `RunConvOp` with the CPU enabled: its run of float (that of 16-bit floats stays out with its type).
fn run_conv_op(
    attributes: &ConvOpAndTestAttributes,
    inputs: &[&[f32]],
    input_shapes: &[&[i64]],
    expected_output: &[f32],
    expected_output_shape: &[i64],
) {
    test_conv_op(attributes, inputs, input_shapes, expected_output, expected_output_shape);
}

/// The attributes the original's two-dimensional tests share, with `activation` and its parameters.
fn conv_2d_attributes(
    activation: &'static str,
    activation_parameters: Vec<f32>,
) -> ConvOpAndTestAttributes {
    ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![2, 2],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        activation,
        activation_parameters,
    }
}

const X: [f32; 9] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
const X_SHAPE: [i64; 4] = [1, 1, 3, 3];
const W_SHAPE: [i64; 4] = [2, 1, 2, 2];
const Y_SHAPE: [i64; 4] = [1, 2, 2, 2];
const B_SHAPE: [i64; 1] = [2];

// FusedConvTest.Conv2D_HardSigmoid
#[test]
fn conv_2d_hard_sigmoid() {
    let attrs = conv_2d_attributes("HardSigmoid", vec![0.2, 0.5]);
    let w = [0.125, 0.125, 0.125, 0.125, -0.125, -0.125, -0.125, -0.125];
    let expected_vals = [0.8, 0.9, 1.0, 1.0, 0.2, 0.1, 0.0, 0.0];
    run_conv_op(&attrs, &[&X, &w], &[&X_SHAPE, &W_SHAPE], &expected_vals, &Y_SHAPE);
}

// FusedConvTest.Conv2D_Relu
#[test]
fn conv_2d_relu() {
    let attrs = conv_2d_attributes("Relu", vec![]);
    let w = [1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0];
    let expected_vals = [12.0, 16.0, 24.0, 28.0, 0.0, 0.0, 0.0, 0.0];
    run_conv_op(&attrs, &[&X, &w], &[&X_SHAPE, &W_SHAPE], &expected_vals, &Y_SHAPE);
}

// FusedConvTest.Conv2D_Bias_Relu
#[test]
fn conv_2d_bias_relu() {
    let attrs = conv_2d_attributes("Relu", vec![]);
    let w = [1.0; 8];
    let b = [1.0, -1.0];
    let expected_vals = [13.0, 17.0, 25.0, 29.0, 11.0, 15.0, 23.0, 27.0];
    run_conv_op(&attrs, &[&X, &w, &b], &[&X_SHAPE, &W_SHAPE, &B_SHAPE], &expected_vals, &Y_SHAPE);
}

// FusedConvTest.Cpu_Conv2D_Bias_Z_Relu
#[test]
fn cpu_conv_2d_bias_z_relu() {
    let attrs = conv_2d_attributes("Relu", vec![]);
    let w = [1.0; 8];
    let b = [1.0, -1.0];
    let z = [-1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
    let z_shape = [1, 2, 2, 2];
    let expected_vals = [12.0, 17.0, 25.0, 29.0, 11.0, 15.0, 23.0, 28.0];
    run_conv_op(
        &attrs,
        &[&X, &w, &b, &z],
        &[&X_SHAPE, &W_SHAPE, &B_SHAPE, &z_shape],
        &expected_vals,
        &Y_SHAPE,
    );
}

/// The original's count of the kernel positions of an axis that fall inside the input at `pos`, for a kernel of size
/// `kernel` with stride 1 and padding `kernel / 2`.
fn valid_count(pos: i64, dim: i64, kernel: i64) -> i64 {
    let pad = kernel / 2;
    let lo = (pad - pos).max(0);
    let hi = (kernel - 1).min(dim - 1 - pos + pad);
    hi - lo + 1
}

// FusedConvTest.Cpu_Conv3D_Batched_Relu
#[test]
fn cpu_conv_3d_batched_relu() {
    const BATCH_COUNT: usize = 4;
    const INPUT_CHANNELS: usize = 1;
    const INPUT_DEPTH: usize = 8;
    const INPUT_HEIGHT: usize = 8;
    const INPUT_WIDTH: usize = 8;
    const FILTER_COUNT: usize = 6;
    const KERNEL_DEPTH: usize = 7;
    const KERNEL_HEIGHT: usize = 7;
    const KERNEL_WIDTH: usize = 7;

    let mut test = OpTester::with_domain("FusedConv", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("group", 1);
    test.add_attribute_ints("kernel_shape", &[7, 7, 7]);
    test.add_attribute_ints("pads", &[3, 3, 3, 3, 3, 3]);
    test.add_attribute_ints("strides", &[1, 1, 1]);
    test.add_attribute_ints("dilations", &[1, 1, 1]);
    test.add_attribute_string("activation", "Relu");

    let x_shape = [BATCH_COUNT, INPUT_CHANNELS, INPUT_DEPTH, INPUT_HEIGHT, INPUT_WIDTH];
    let w_shape = [FILTER_COUNT, INPUT_CHANNELS, KERNEL_DEPTH, KERNEL_HEIGHT, KERNEL_WIDTH];
    let y_shape = [BATCH_COUNT, FILTER_COUNT, INPUT_DEPTH, INPUT_HEIGHT, INPUT_WIDTH];
    let x = vec![1.0f32; x_shape.iter().product()];
    let w = vec![1.0f32; w_shape.iter().product()];

    // With X and W all ones, no bias and one input channel, the output before the activation at [b][f][d][h][w] is
    // the number of kernel positions inside the input at (d, h, w): the product of the counts of each axis.
    let mut y = vec![0.0f32; y_shape.iter().product()];
    for b in 0..BATCH_COUNT {
        for f in 0..FILTER_COUNT {
            for d in 0..INPUT_DEPTH {
                let cd = valid_count(d as i64, INPUT_DEPTH as i64, KERNEL_DEPTH as i64);
                for h in 0..INPUT_HEIGHT {
                    let ch = valid_count(h as i64, INPUT_HEIGHT as i64, KERNEL_HEIGHT as i64);
                    for w_pos in 0..INPUT_WIDTH {
                        let cw = valid_count(w_pos as i64, INPUT_WIDTH as i64, KERNEL_WIDTH as i64);
                        let idx =
                            ((b * FILTER_COUNT + f) * INPUT_DEPTH + d) * INPUT_HEIGHT * INPUT_WIDTH
                                + h * INPUT_WIDTH
                                + w_pos;
                        y[idx] = (cd * ch * cw) as f32;
                    }
                }
            }
        }
    }

    test.add_input::<f32>(&x_shape, &x);
    test.add_input_initializer::<f32>(&w_shape, &w, true);
    test.add_output::<f32>(&y_shape, &y);
    test.run();
}
