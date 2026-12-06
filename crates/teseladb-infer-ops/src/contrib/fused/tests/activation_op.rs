// Origin: 88f3c6a3ce18594088bba3f3071ebdeb6dc7e1b13a089be77d890515b20725e9
//! The original's `activation_op_test.cc` of its own operators: each runs its `TestActivationOp` on the inputs of its
//! `ActivationOpTest` against the original's expected function.

use teseladb_infer::onnx::MIN_STANDARD_OPSET;
use teseladb_names::{ONNX_DOMAIN_CONTRIB, ONNX_DOMAIN_DEFAULT};

use crate::tests::support::{
    ORIGINAL_DEFAULT_OPSET, activation_inputs_f32, gelu_erf, test_activation_op,
};

const NONE: &[(&str, &str)] = &[];

// ActivationOpTest.ThresholdedRelu_version_1_to_9: the original runs it at opset 1, below the executor's range of the
// standard domain; it runs at the range's lowest opset, inside the versions 1 to 9 of the kernel.
#[test]
fn thresholded_relu_version_1_to_9() {
    let alpha = 0.1f32;
    test_activation_op::<f32>(
        "ThresholdedRelu",
        MIN_STANDARD_OPSET,
        ONNX_DOMAIN_DEFAULT,
        &activation_inputs_f32(),
        move |x| if x >= alpha { x } else { 0.0 },
        &[("alpha", alpha)],
        NONE,
    );
}

// ActivationOpTest.ScaledTanh
#[test]
fn scaled_tanh() {
    const ALPHA: f32 = 2.0;
    const BETA: f32 = 1.5;
    test_activation_op::<f32>(
        "ScaledTanh",
        ORIGINAL_DEFAULT_OPSET,
        ONNX_DOMAIN_DEFAULT,
        &activation_inputs_f32(),
        |x| ALPHA * (BETA * x).tanh(),
        &[("alpha", ALPHA), ("beta", BETA)],
        NONE,
    );
}

// ActivationOpTest.ParametricSoftplus
#[test]
fn parametric_softplus() {
    const ALPHA: f32 = 2.0;
    const BETA: f32 = 1.5;
    test_activation_op::<f32>(
        "ParametricSoftplus",
        ORIGINAL_DEFAULT_OPSET,
        ONNX_DOMAIN_DEFAULT,
        &activation_inputs_f32(),
        |x| {
            let bx = BETA * x;
            if bx > 0.0 {
                ALPHA * (bx + ((-bx).exp() + 1.0).ln())
            } else {
                ALPHA * (bx.exp() + 1.0).ln()
            }
        },
        &[("alpha", ALPHA), ("beta", BETA)],
        NONE,
    );
}

// ActivationOpTest.Gelu
#[test]
fn gelu() {
    test_activation_op::<f32>(
        "Gelu",
        1,
        ONNX_DOMAIN_CONTRIB,
        &activation_inputs_f32(),
        gelu_erf,
        &[],
        NONE,
    );
}

/// The original's expected QuickGelu: `x` times the logistic function of `alpha * x`, the latter in its safe form.
fn quick_gelu(alpha: f32) -> impl Fn(f32) -> f32 {
    move |x| {
        let tmp = x * alpha;
        let y = 1.0 / (1.0 + (-tmp.abs()).exp());
        let y = if tmp >= 0.0 { y } else { 1.0 - y };
        x * y
    }
}

// ActivationOpTest.QuickGelu
#[test]
fn quick_gelu_test() {
    // QuickGelu is not a single activation, some corner values of the usual inputs do not work.
    let quick_gelu_input_values = vec![vec![-1.0f32, 0.0, 1.0, 100.0, -100.0, 1000.0, -1000.0]];
    // Positive alpha, then Silu (alpha 1), then negative alpha.
    for alpha in [1.702f32, 1.0, -1.702] {
        test_activation_op::<f32>(
            "QuickGelu",
            1,
            ONNX_DOMAIN_CONTRIB,
            &quick_gelu_input_values,
            quick_gelu(alpha),
            &[("alpha", alpha)],
            NONE,
        );
    }
}
