//! GRU and RNN run their products on the job's threads as the original's (026 T280, FR-124): `UniDirectionalGru`
//! passes its pool to every `ComputeGemm` (`deep_cpu_gru.cc:713-930`, `rnn_helpers.cc:216-250`) and `RNN<float>` to
//! every `math::Gemm` (`rnn.cc:225-272`), against one thread with the same bits.

use super::lstm_split::{gemm_tasks, tasks};
use crate::tests::support::{OpTester, uniform};

/// The opset of the nodes.
const OPSET: i64 = 14;

/// A node of `op` with `gates` gates over `seq` steps of `batch` rows of `input` features and `hidden` cells, in
/// `direction`, writing `Y` and `Y_h`.
fn recurrent(
    op: &'static str,
    gates: usize,
    (seq, batch, input, hidden): (usize, usize, usize, usize),
    direction: &str,
) -> OpTester {
    let nd = if direction == "bidirectional" { 2 } else { 1 };
    let mut t = OpTester::with_opset(op, OPSET);
    t.add_attribute_int("hidden_size", hidden as i64);
    t.add_attribute_string("direction", direction);
    t.add_input::<f32>(&[seq, batch, input], &uniform(1, seq * batch * input, -1.0, 1.0));
    let w = nd * gates * hidden * input;
    t.add_input::<f32>(&[nd, gates * hidden, input], &uniform(2, w, -0.3, 0.3));
    let r = nd * gates * hidden * hidden;
    t.add_input::<f32>(&[nd, gates * hidden, hidden], &uniform(3, r, -0.3, 0.3));
    t.add_input::<f32>(&[nd, 2 * gates * hidden], &uniform(4, nd * 2 * gates * hidden, -0.1, 0.1));
    t.add_output::<f32>(&[seq, nd, batch, hidden], &vec![0.0; seq * nd * batch * hidden]);
    t.add_output::<f32>(&[nd, batch, hidden], &vec![0.0; nd * batch * hidden]);
    t
}

/// A GRU of 3 steps over 16 rows of 32 features and 64 cells: per direction the product by `W` of the 48 rows, then
/// at each step the products by `R[zr]` and by `Rh`, all on the pool.
#[test]
fn gru_runs_every_product_on_the_pool() {
    let (seq, batch, input, hidden) = (3, 16, 32, 64);
    let step = gemm_tasks(batch, 2 * hidden, hidden) + gemm_tasks(batch, hidden, hidden);
    assert!(gemm_tasks(batch, hidden, hidden) > 0);
    let direction = gemm_tasks(seq * batch, 3 * hidden, input) + seq * step;
    for (name, nd) in [("forward", 1), ("reverse", 1), ("bidirectional", 2)] {
        for linear_before_reset in [0, 1] {
            let build = || {
                let mut t = recurrent("GRU", 3, (seq, batch, input, hidden), name);
                t.add_attribute_int("linear_before_reset", linear_before_reset);
                t
            };
            assert_eq!(
                tasks(&build),
                nd * direction,
                "{name}, linear_before_reset {linear_before_reset}"
            );
        }
    }
}

/// An RNN of 4 steps over 16 rows of 32 features and 128 cells, with no initial state: per direction the product by
/// `W` of the 64 rows, then the product by `R` of every step after the first, all on the pool.
#[test]
fn rnn_runs_every_product_on_the_pool() {
    let (seq, batch, input, hidden) = (4, 16, 32, 128);
    let recurrent_tasks = gemm_tasks(batch, hidden, hidden);
    assert!(recurrent_tasks > 0);
    let direction = gemm_tasks(seq * batch, hidden, input) + (seq - 1) * recurrent_tasks;
    for (name, nd) in [("forward", 1), ("reverse", 1), ("bidirectional", 2)] {
        let build = || recurrent("RNN", 1, (seq, batch, input, hidden), name);
        assert_eq!(tasks(&build), nd * direction, "{name}");
    }
}
