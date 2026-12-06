//! LSTM splits its work over the job's threads as the original's `UniDirectionalLstm` (026 T280, FR-124): the product
//! of the inputs by `W` with the pool, then either the rows in groups, one group per thread stepping through the
//! sequence with its own products on no pool (`uni_directional_lstm.cc:304-413, 604-622`), or every row at once with
//! the products of each step on the pool, against one thread with the same bits.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks};
use teseladb_infer_math::gemm::batch_split;

use crate::tests::support::{OpTester, uniform};

/// The threads of the split runs.
pub(super) const THREADS: usize = 4;
/// The opset of the node.
const OPSET: i64 = 14;

/// The tasks a product of `m × n × k` runs on [`THREADS`] threads: none when it stays on the calling thread.
pub(super) fn gemm_tasks(m: usize, n: usize, k: usize) -> usize {
    match batch_split::<f32>((m, n, k), 1, THREADS).tasks(1) {
        1 => 0,
        tasks => tasks,
    }
}

/// An LSTM of `seq` steps over `lens.len()` rows of `input` features and `hidden` cells, with the lengths `lens`,
/// writing `Y`, `Y_h` and `Y_c`.
fn lstm(seq: usize, input: usize, hidden: usize, lens: &[i32]) -> OpTester {
    let batch = lens.len();
    let mut t = OpTester::with_opset("LSTM", OPSET);
    t.add_attribute_int("hidden_size", hidden as i64);
    t.add_input::<f32>(&[seq, batch, input], &uniform(1, seq * batch * input, -1.0, 1.0));
    t.add_input::<f32>(&[1, 4 * hidden, input], &uniform(2, 4 * hidden * input, -0.3, 0.3));
    t.add_input::<f32>(&[1, 4 * hidden, hidden], &uniform(3, 4 * hidden * hidden, -0.3, 0.3));
    t.add_input::<f32>(&[1, 8 * hidden], &uniform(4, 8 * hidden, -0.1, 0.1));
    t.add_input::<i32>(&[batch], lens);
    t.add_output::<f32>(&[seq, 1, batch, hidden], &vec![0.0; seq * batch * hidden]);
    t.add_output::<f32>(&[1, batch, hidden], &vec![0.0; batch * hidden]);
    t.add_output::<f32>(&[1, batch, hidden], &vec![0.0; batch * hidden]);
    t
}

/// The bits of the outputs and the tasks of a run at `threads` threads.
pub(super) fn run(threads: usize, build: &dyn Fn() -> OpTester) -> (Vec<Vec<u32>>, usize) {
    let mut tester = build();
    tester.set_threads(threads);
    let outputs = tester.outputs().expect("the node runs");
    let bits = outputs
        .iter()
        .map(|t| t.as_slice::<f32>().expect("floats").iter().map(|x| x.to_bits()).collect())
        .collect();
    (bits, tester.tasks_run())
}

/// The tasks at [`THREADS`] threads, after checking the outputs against one thread's, which runs no task.
pub(super) fn tasks(build: &dyn Fn() -> OpTester) -> usize {
    let (alone, none) = run(1, build);
    assert_eq!(none, 0, "one thread runs on the calling thread");
    let (shared, tasks) = run(THREADS, build);
    assert_eq!(shared, alone, "{THREADS} threads");
    tasks
}

/// 8 rows of 64 cells: more than 4 rows, so the rows go in groups of `⌈8 / 4⌉ = 2`, 4 groups of
/// `6 · (2 · 256 · 64 + 2)` cycles each, after the product by `W` of the 48 rows of the steps with the pool.
#[test]
fn many_rows_step_through_the_sequence_in_groups() {
    let (seq, input, hidden) = (6, 16, 64);
    let lens = [6, 5, 6, 3, 6, 6, 2, 6];
    let per_group = 2;
    let cost = TensorOpCost::cycles((seq * (per_group * 4 * hidden * hidden + per_group)) as f64);
    let groups = blocks(lens.len() / per_group, &cost, THREADS).len();
    assert!(groups > 1);
    let expected = gemm_tasks(seq * lens.len(), 4 * hidden, input) + groups;
    assert_eq!(tasks(&|| lstm(seq, input, hidden, &lens)), expected);
}

/// 3 rows of 288 cells: neither more than 4 rows nor at most 256 cells, so every row steps at once, each step's
/// product by `R` on the pool.
#[test]
fn few_wide_rows_step_together_with_the_products_on_the_pool() {
    let (seq, input, hidden) = (2, 16, 288);
    let lens = [2, 2, 1];
    let recurrent = gemm_tasks(lens.len(), 4 * hidden, hidden);
    assert!(recurrent > 0);
    let expected = gemm_tasks(seq * lens.len(), 4 * hidden, input) + seq * recurrent;
    assert_eq!(tasks(&|| lstm(seq, input, hidden, &lens)), expected);
}
