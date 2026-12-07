//! The refusals of the Scan kernel on inputs that do not fit it, version 8 and from version 9 (026 T374): lengths
//! and batches that differ, sequence lengths out of range, state values of too few dimensions, axes that do not fit
//! and a body whose outputs are not the node's.

use super::{
    Run, SCAN_OUTPUTS, ScanOptions, input_f32, input_i64, int, ints, run_with, scan_model,
    scan_subgraph, scan_weights,
};
use crate::model::Attribute;
use crate::tensor::Tensor;

fn fails(model: crate::model::Model, inputs: &[Tensor<'_>], message: &str) {
    let failure =
        run_with(model, &scan_weights(false), inputs, &Run::default()).expect_err("it fails");
    assert!(failure.message().contains(message), "{} does not say {message}", failure.message());
}

/// An opset 8 Scan of two scan inputs, with `sequence_lens` when `lens` is given, and `outputs`.
fn v8(lens: bool, outputs: &[&str]) -> crate::model::Model {
    let first = if lens { "sequence_lens" } else { "" };
    scan_model(
        scan_subgraph(ScanOptions { is_v8: true, ..ScanOptions::default() }),
        8,
        &[first, "scan_loop_state_in_0", "scan_input_0", "scan_input_1"],
        outputs,
        vec![int("num_scan_inputs", 2)],
    )
}

fn data(dims: &[usize]) -> Tensor<'static> {
    let n: usize = dims.iter().product();
    input_f32(dims, &vec![1.0; n])
}

#[test]
fn scan8_refuses_inputs_that_do_not_fit() {
    let state = data(&[1, 1]);
    let pair = data(&[1, 2, 2]);
    fails(
        v8(true, &SCAN_OUTPUTS),
        &[input_i64(&[2], &[1, 1]), state.clone(), pair.clone(), pair.clone()],
        "sequence_lens length of 2 did not match batch size of 1",
    );
    for lens in [0, 3] {
        fails(
            v8(true, &SCAN_OUTPUTS),
            &[input_i64(&[1], &[lens]), state.clone(), pair.clone(), pair.clone()],
            "Invalid entries in sequence_lens. Max sequence length was 2",
        );
    }
    fails(
        v8(false, &SCAN_OUTPUTS),
        &[data(&[]), pair.clone(), pair.clone()],
        "Invalid scan input:loop_state_in_1 Expected 1 dimensions or more",
    );
    fails(
        v8(false, &SCAN_OUTPUTS),
        &[state.clone(), data(&[2, 2, 2]), pair.clone()],
        "Scan inputs have inconsistent batch size. Previous value was 1 but concat_in_0 has batch size of 2",
    );
    fails(
        v8(false, &SCAN_OUTPUTS),
        &[state.clone(), pair.clone(), data(&[1, 3, 2])],
        "Scan inputs have inconsistent sequence lengths. Previous value was 2 but concat_in_1 has length of 3",
    );
    fails(
        v8(false, &SCAN_OUTPUTS[..4]),
        &[state, pair.clone(), pair],
        "Subgraph in 'body' produces 5 outputs but Scan expects 4",
    );
}

#[test]
fn scan8_refuses_a_negative_number_of_scan_inputs() {
    let model = scan_model(
        scan_subgraph(ScanOptions { is_v8: true, ..ScanOptions::default() }),
        8,
        &["", "scan_loop_state_in_0", "scan_input_0", "scan_input_1"],
        &SCAN_OUTPUTS,
        vec![int("num_scan_inputs", -1)],
    );
    fails(
        model,
        &[data(&[1, 1]), data(&[1, 2, 2]), data(&[1, 2, 2])],
        "a negative num_scan_inputs",
    );
}

/// An opset 11 Scan of two scan inputs with `attributes` besides `num_scan_inputs`, and `outputs`.
fn v9(attributes: Vec<Attribute>, outputs: &[&str]) -> crate::model::Model {
    let mut all = vec![int("num_scan_inputs", 2)];
    all.extend(attributes);
    scan_model(
        scan_subgraph(ScanOptions { is_v8: false, ..ScanOptions::default() }),
        11,
        &["scan_loop_state_in_0", "scan_input_0", "scan_input_1"],
        outputs,
        all,
    )
}

#[test]
fn scan9_refuses_inputs_and_axes_that_do_not_fit() {
    let state = data(&[1]);
    let pair = data(&[2, 2]);
    fails(
        v9(vec![ints("scan_input_axes", &[0])], &SCAN_OUTPUTS),
        &[state.clone(), pair.clone(), pair.clone()],
        "Number of entries in 'scan_input_axes' was 1 but expected 2",
    );
    fails(
        v9(Vec::new(), &SCAN_OUTPUTS),
        &[state.clone(), pair.clone(), data(&[3, 2])],
        "Scan inputs have inconsistent sequence lengths. Previous value was 2 but input 'concat_in_1' dimension 0 \
         has length of 3",
    );
    fails(
        v9(vec![ints("scan_output_axes", &[5, 0, 0, 0])], &SCAN_OUTPUTS),
        &[state.clone(), pair.clone(), pair.clone()],
        "Invalid value in scan_output_axes for output 0 of 5. Output tensor rank was 2",
    );
    fails(
        v9(Vec::new(), &SCAN_OUTPUTS[..4]),
        &[state, pair.clone(), pair],
        "Subgraph in 'body' produces 5 outputs but Scan expects 4",
    );
}
