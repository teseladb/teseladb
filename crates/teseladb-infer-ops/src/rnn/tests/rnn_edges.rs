//! RNN on the edges of its attributes and shapes (026 T374): the clip, empty batches with lengths, no cells, and the
//! refusals of the direction and of the number of activations.

use crate::tests::support::OpTester;

const OPSET: i64 = 14;

/// One step over one row of one feature, `W` of `w`, `R` of zeros, no bias.
fn rnn(w: &[f32]) -> OpTester {
    let hidden = w.len();
    let mut t = OpTester::with_opset("RNN", OPSET);
    t.add_attribute_int("hidden_size", hidden as i64);
    t.add_input::<f32>(&[1, 1, 1], &[1.0]);
    t.add_input::<f32>(&[1, hidden, 1], w);
    t.add_input::<f32>(&[1, hidden, hidden], &vec![0.0; hidden * hidden]);
    t
}

/// The clip bounds the values before the activation, on both sides; a value inside it is kept.
#[test]
fn the_clip_bounds_the_values_on_both_sides() {
    let mut t = rnn(&[3.0, -3.0, 0.2]);
    t.add_attribute_float("clip", 0.5);
    let want = [0.5f32.tanh(), (-0.5f32).tanh(), 0.2f32.tanh()];
    t.add_output::<f32>(&[1, 1, 1, 3], &want);
    t.add_output::<f32>(&[1, 1, 3], &want);
    t.run();
}

/// An empty batch with its empty lengths gives empty outputs.
#[test]
fn an_empty_batch_with_lengths_gives_empty_outputs() {
    let mut t = OpTester::with_opset("RNN", OPSET);
    t.add_attribute_int("hidden_size", 2);
    t.add_input::<f32>(&[2, 0, 1], &[]);
    t.add_input::<f32>(&[1, 2, 1], &[0.5, -0.5]);
    t.add_input::<f32>(&[1, 2, 2], &[0.0; 4]);
    t.add_optional_input_edge::<f32>();
    t.add_input::<i32>(&[0], &[]);
    t.add_output::<f32>(&[2, 1, 0, 2], &[]);
    t.add_output::<f32>(&[1, 0, 2], &[]);
    t.run();
}

/// Only `Y_h`: the last state without the sequence.
#[test]
fn only_the_last_state() {
    let mut t = rnn(&[0.25, -0.75]);
    t.add_optional_output_edge::<f32>();
    t.add_output::<f32>(&[1, 1, 2], &[0.25f32.tanh(), (-0.75f32).tanh()]);
    t.run();
}

#[test]
fn an_unknown_direction_is_refused() {
    let mut t = rnn(&[0.5]);
    t.add_attribute_string("direction", "sideways");
    t.add_output::<f32>(&[1, 1, 1, 1], &[0.0]);
    let err = t.outputs().expect_err("direction");
    assert!(err.contains("invalid direction 'sideways'"), "{err}");
}

#[test]
fn activations_of_another_count_than_the_directions_are_refused() {
    let mut t = rnn(&[0.5]);
    t.add_attribute_strings("activations", &["Tanh", "Tanh", "Tanh"]);
    t.add_output::<f32>(&[1, 1, 1, 1], &[0.0]);
    let err = t.outputs().expect_err("activations");
    assert!(err.contains("the number of activations must be the number of directions"), "{err}");
}

/// A node of no cells is refused when it is built, as the original's constructor enforces a positive
/// `hidden_size`; it panicked on rows of no cells before.
#[test]
fn no_cells_are_refused() {
    let mut t = rnn(&[]);
    t.add_output::<f32>(&[1, 1, 1, 0], &[]);
    t.add_output::<f32>(&[1, 1, 0], &[]);
    let err = t.outputs().expect_err("no cells");
    assert!(err.contains("hidden_size must be greater than 0"), "{err}");
}
