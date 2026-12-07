//! LSTM on the edges of its shapes (026 T374): empty sequences, empty batches, no cells, and the refusals of the
//! shapes of `initial_c` and `P`.

use crate::tests::support::{OpTester, uniform};

/// The opset of the node.
const OPSET: i64 = 14;

/// An LSTM of `seq` steps over `batch` rows of 2 features and `hidden` cells, without bias, lengths or states.
fn lstm(seq: usize, batch: usize, hidden: usize) -> OpTester {
    let mut t = OpTester::with_opset("LSTM", OPSET);
    t.add_attribute_int("hidden_size", hidden as i64);
    t.add_input::<f32>(&[seq, batch, 2], &uniform(1, seq * batch * 2, -1.0, 1.0));
    t.add_input::<f32>(&[1, 4 * hidden, 2], &uniform(2, 4 * hidden * 2, -0.3, 0.3));
    t.add_input::<f32>(&[1, 4 * hidden, hidden], &uniform(3, 4 * hidden * hidden, -0.3, 0.3));
    t
}

/// Adds `Y`, `Y_h` and `Y_c` of zeros.
fn zero_outputs(t: &mut OpTester, seq: usize, batch: usize, hidden: usize) {
    t.add_output::<f32>(&[seq, 1, batch, hidden], &vec![0.0; seq * batch * hidden]);
    t.add_output::<f32>(&[1, batch, hidden], &vec![0.0; batch * hidden]);
    t.add_output::<f32>(&[1, batch, hidden], &vec![0.0; batch * hidden]);
}

/// An empty sequence gives an empty `Y` and final states of zeros.
#[test]
fn an_empty_sequence_gives_zero_states() {
    let mut t = lstm(0, 2, 3);
    zero_outputs(&mut t, 0, 2, 3);
    t.run();
}

/// An empty batch gives empty outputs.
#[test]
fn an_empty_batch_gives_empty_outputs() {
    let mut t = lstm(3, 0, 3);
    zero_outputs(&mut t, 3, 0, 3);
    t.run();
}

/// A node of no cells is refused when it is built, so the kernel divides by a positive `hidden_size`.
#[test]
fn no_cells_are_refused() {
    let mut t = lstm(3, 2, 0);
    zero_outputs(&mut t, 3, 2, 0);
    let err = t.outputs().expect_err("no cells");
    assert!(err.contains("hidden_size must be greater than 0"), "{err}");
}

/// The node with `initial_c` of `c_dims` and `P` of `p_dims`, for one step over one row of 2 cells.
fn with_states(c_dims: &[usize], p_dims: &[usize]) -> OpTester {
    let mut t = lstm(1, 1, 2);
    t.add_optional_input_edge::<f32>();
    t.add_optional_input_edge::<i32>();
    t.add_optional_input_edge::<f32>();
    t.add_input::<f32>(c_dims, &vec![0.0; c_dims.iter().product()]);
    t.add_input::<f32>(p_dims, &vec![0.0; p_dims.iter().product()]);
    zero_outputs(&mut t, 1, 1, 2);
    t
}

/// `initial_c` of another rank or with another number of directions, rows or cells is refused.
#[test]
fn initial_c_of_another_shape_is_refused() {
    for c in [&[1, 2][..], &[2, 1, 2], &[1, 2, 2], &[1, 1, 3]] {
        let err = with_states(c, &[1, 6]).outputs().expect_err("initial_c");
        assert!(err.contains("Input initial_c must have shape {1,1,2}"), "{c:?}: {err}");
    }
}

/// `P` of another rank or with another number of directions or peepholes is refused.
#[test]
fn peepholes_of_another_shape_are_refused() {
    for p in [&[6][..], &[2, 6], &[1, 4]] {
        let err = with_states(&[1, 1, 2], p).outputs().expect_err("P");
        assert!(err.contains("Input P must have shape {1,6}"), "{p:?}: {err}");
    }
}

/// `initial_c` and `P` of the right shapes run.
#[test]
fn initial_c_and_peepholes_of_the_right_shapes_run() {
    assert!(with_states(&[1, 1, 2], &[1, 6]).outputs().is_ok());
}
