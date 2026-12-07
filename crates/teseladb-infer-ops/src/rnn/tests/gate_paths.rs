//! The gate functions of LSTM and GRU on the paths the original's tests leave out (026 T374): `Relu` against
//! `ThresholdedRelu` of alpha 0 (the same function, by the composed path), and the clip with no bias against the clip
//! with a bias of zeros.

use crate::tests::support::{OpTester, uniform};

const SEQ: usize = 3;
const BATCH: usize = 2;
const INPUT: usize = 3;
const HIDDEN: usize = 4;

/// The outputs of `op` (`LSTM` of 4 gates or `GRU` of 3) with `activations`, their alphas, the clip and the bias.
fn run(
    op: &'static str,
    activations: &[&str],
    alphas: &[f32],
    clip: Option<f32>,
    bias: Option<f32>,
) -> Vec<Vec<f32>> {
    let gates = if op == "LSTM" { 4 } else { 3 };
    let mut t = OpTester::with_opset(op, 14);
    t.add_attribute_int("hidden_size", HIDDEN as i64);
    t.add_attribute_strings("activations", activations);
    if !alphas.is_empty() {
        t.add_attribute_floats("activation_alpha", alphas);
    }
    if let Some(clip) = clip {
        t.add_attribute_float("clip", clip);
    }
    t.add_input::<f32>(&[SEQ, BATCH, INPUT], &uniform(1, SEQ * BATCH * INPUT, -2.0, 2.0));
    t.add_input::<f32>(&[1, gates * HIDDEN, INPUT], &uniform(2, gates * HIDDEN * INPUT, -1.0, 1.0));
    t.add_input::<f32>(
        &[1, gates * HIDDEN, HIDDEN],
        &uniform(3, gates * HIDDEN * HIDDEN, -1.0, 1.0),
    );
    match bias {
        Some(b) => t.add_input::<f32>(&[1, 2 * gates * HIDDEN], &vec![b; 2 * gates * HIDDEN]),
        None => t.add_optional_input_edge::<f32>(),
    };
    t.add_output::<f32>(&[SEQ, 1, BATCH, HIDDEN], &[0.0; SEQ * BATCH * HIDDEN]);
    t.add_output::<f32>(&[1, BATCH, HIDDEN], &[0.0; BATCH * HIDDEN]);
    let out = t.outputs().expect("the node runs");
    out.iter().map(|t| t.as_slice::<f32>().expect("floats").to_vec()).collect()
}

fn assert_close(got: &[Vec<f32>], want: &[Vec<f32>], what: &str) {
    for (g, w) in got.iter().zip(want) {
        for (a, b) in g.iter().zip(w) {
            assert!((a - b).abs() <= 1e-5, "{what}: {g:?} against {w:?}");
        }
    }
}

#[test]
fn relu_gates_are_thresholded_relu_of_alpha_zero() {
    let relu = run("LSTM", &["Sigmoid", "Relu", "Relu"], &[], None, Some(0.1));
    let composed = run(
        "LSTM",
        &["Sigmoid", "ThresholdedRelu", "ThresholdedRelu"],
        &[0.0, 0.0],
        None,
        Some(0.1),
    );
    assert_close(&relu, &composed, "LSTM");
    let relu = run("GRU", &["Relu", "Relu"], &[], None, Some(0.1));
    let composed =
        run("GRU", &["ThresholdedRelu", "ThresholdedRelu"], &[0.0, 0.0], None, Some(0.1));
    assert_close(&relu, &composed, "GRU");
}

/// GRU's last state without `Y` is the one it gives with `Y`.
#[test]
fn gru_without_y_gives_the_last_state_of_the_run_with_y() {
    let with_y = run("GRU", &["Sigmoid", "Tanh"], &[], None, Some(0.1));
    let mut t = OpTester::with_opset("GRU", 14);
    t.add_attribute_int("hidden_size", HIDDEN as i64);
    t.add_input::<f32>(&[SEQ, BATCH, INPUT], &uniform(1, SEQ * BATCH * INPUT, -2.0, 2.0));
    t.add_input::<f32>(&[1, 3 * HIDDEN, INPUT], &uniform(2, 3 * HIDDEN * INPUT, -1.0, 1.0));
    t.add_input::<f32>(&[1, 3 * HIDDEN, HIDDEN], &uniform(3, 3 * HIDDEN * HIDDEN, -1.0, 1.0));
    t.add_input::<f32>(&[1, 6 * HIDDEN], &[0.1; 6 * HIDDEN]);
    t.add_optional_output_edge::<f32>();
    t.add_output::<f32>(&[1, BATCH, HIDDEN], &[0.0; BATCH * HIDDEN]);
    let out = t.outputs().expect("GRU without Y");
    assert_eq!(out.len(), 1);
    assert_close(&[out[0].as_slice::<f32>().unwrap().to_vec()], &with_y[1..], "Y_h");
}

/// A clip of zero and activations of another count than the gates' are refused when the node is built.
#[test]
fn a_clip_of_zero_and_a_wrong_number_of_activations_are_refused() {
    for (op, activations, clip, text) in [
        ("GRU", &["Sigmoid", "Tanh"][..], 0.0, "clip must be greater than 0"),
        ("LSTM", &["Sigmoid", "Tanh"], 1.0, "the number of activations must be 3 per direction"),
    ] {
        let gates = if op == "LSTM" { 4 } else { 3 };
        let mut t = OpTester::with_opset(op, 14);
        t.add_attribute_int("hidden_size", HIDDEN as i64);
        t.add_attribute_strings("activations", activations);
        t.add_attribute_float("clip", clip);
        t.add_input::<f32>(&[1, 1, INPUT], &[0.5; INPUT]);
        t.add_input::<f32>(&[1, gates * HIDDEN, INPUT], &vec![0.1; gates * HIDDEN * INPUT]);
        t.add_input::<f32>(&[1, gates * HIDDEN, HIDDEN], &vec![0.1; gates * HIDDEN * HIDDEN]);
        t.add_output::<f32>(&[1, 1, 1, HIDDEN], &[0.0; HIDDEN]);
        let err = t.outputs().expect_err(text);
        assert!(err.contains(text), "{op}: {err}");
    }
}

#[test]
fn the_clip_without_a_bias_is_the_clip_with_a_bias_of_zeros() {
    for op in ["LSTM", "GRU"] {
        let activations: &[&str] =
            if op == "LSTM" { &["Sigmoid", "Tanh", "Tanh"] } else { &["Sigmoid", "Tanh"] };
        let none = run(op, activations, &[], Some(0.2), None);
        let zeros = run(op, activations, &[], Some(0.2), Some(0.0));
        assert_close(&none, &zeros, op);
    }
}
