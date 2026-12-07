//! The tests of the recurrent operators (026 T255, FR-117, FR-128): the original's tests, translated one file each
//! with its name (`rnn_op_test.cc`), and after them every kernel of `import/runtime-ops.tsv` at the first and last
//! opset of its range for each type, in each direction.

use teseladb_infer::tensor::Element;

use crate::tests::support::{LATEST_OPSET, OpTester};

/// The ranges of `import/runtime-ops.tsv` for the three operators: 7 to 13, 14 to 21 and 22 with no end.
const RANGES: [(i64, Option<i64>); 3] = [(7, Some(13)), (14, Some(21)), (22, None)];

/// The first and the last opset of a range.
fn opsets(since: i64, until: Option<i64>) -> [i64; 2] {
    [since, until.unwrap_or(LATEST_OPSET)]
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

/// The hidden state of one step of each operator with input size and hidden size 1, every weight `0.5`, no bias and
/// a zero initial state, with the default activations.
fn one_step(op: &str) -> f64 {
    let a = 0.5f64;
    match op {
        "RNN" => a.tanh(),
        // z = σ(a), r = σ(a), h' = tanh(a + r · 0), h = (1 - z) · h' + z · 0
        "GRU" => (1.0 - sigmoid(a)) * a.tanh(),
        // i = o = f = σ(a), c = i · tanh(a) + f · 0, h = o · tanh(c)
        _ => sigmoid(a) * (sigmoid(a) * a.tanh()).tanh(),
    }
}

/// One step of `op` in `direction` at `opset` for element type `T`: `Y` and `Y_h` (and `Y_c` for an LSTM). The
/// original registers GRU and LSTM for `f64` too, and their kernels then fail with its reason (`deep_cpu_gru.cc`,
/// `deep_cpu_lstm.cc`): `failure` holds it.
fn one_step_case<T: Element>(
    op: &'static str,
    opset: i64,
    direction: &str,
    of: fn(f64) -> T,
    failure: Option<&str>,
) {
    let gates: usize = match op {
        "RNN" => 1,
        "GRU" => 3,
        _ => 4,
    };
    let directions: usize = if direction == "bidirectional" { 2 } else { 1 };
    let mut test = OpTester::with_opset(op, opset);
    test.add_attribute_string("direction", direction);
    test.add_attribute_int("hidden_size", 1);
    test.add_input::<T>(&[1, 1, 1], &[of(1.0)]);
    test.add_input::<T>(&[directions, gates, 1], &vec![of(0.5); directions * gates]);
    test.add_input::<T>(&[directions, gates, 1], &vec![of(0.5); directions * gates]);
    let h = vec![of(one_step(op)); directions];
    test.add_output::<T>(&[1, directions, 1, 1], &h);
    test.add_output::<T>(&[directions, 1, 1], &h);
    if op == "LSTM" {
        let a = 0.5f64;
        test.add_output::<T>(&[directions, 1, 1], &vec![of(sigmoid(a) * a.tanh()); directions]);
    }
    match failure {
        Some(reason) => test.run_expect_failure(reason),
        None => test.run(),
    }
}

#[test]
fn every_recurrent_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type_and_direction()
 {
    for (since, until) in RANGES {
        for opset in opsets(since, until) {
            for direction in ["forward", "reverse", "bidirectional"] {
                let gru_double = Some("GRU operator does not support double yet");
                let lstm_double = Some("LSTM operator does not support double yet");
                one_step_case::<f32>("RNN", opset, direction, |v| v as f32, None);
                one_step_case::<f32>("GRU", opset, direction, |v| v as f32, None);
                one_step_case::<f64>("GRU", opset, direction, |v| v, gru_double);
                one_step_case::<f32>("LSTM", opset, direction, |v| v as f32, None);
                one_step_case::<f64>("LSTM", opset, direction, |v| v, lstm_double);
            }
        }
    }
}

mod activations;
mod common_inputs;
mod deep_cpu_gru_op;
mod deep_cpu_lstm_op;
mod gate_paths;
mod gemm_split;
mod lstm_edges;
mod lstm_split;
mod rnn_edges;
mod rnn_op;
