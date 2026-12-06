//! The reductions split their outputs over the job's threads as the original's (026 T280, FR-124): the fast paths of
//! ReduceSum, ReduceMean, ReduceMax and ReduceMin (`reduction_ops.h:206-1081`) under the conditions of
//! `CommonFastReduceSwitch` (`reduction_ops.cc:774-846`), and `NoTransposeReduce1Loop` / `NoTransposeReduce2Loops`
//! (`reduction_ops.cc:495-630`) for the others, each with the original's cost, against one thread with the same bits.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks};
use teseladb_infer::tensor::DataType;

use crate::tests::support::{OpTester, uniform};

/// The opset whose reductions take their axes as the second input.
const AXES_INPUT_OPSET: i64 = 18;
/// The threads of the split runs.
const THREADS: usize = 4;
/// Bytes of a float.
const FLOAT_BYTES: usize = 4;
/// Operations a unit of `NoTransposeReduce1Loop` and of the fast paths counts per byte.
const ONE_LOOP_OPS: usize = 6;
/// Operations a unit of `NoTransposeReduce2Loops` counts per byte.
const TWO_LOOPS_OPS: usize = 8;

/// The original's `ParallelReduceFastCost` (`reduction_ops.h:47-51`).
fn fast_cost(rows: usize, cols: usize, element: usize, ops: usize) -> TensorOpCost {
    TensorOpCost {
        bytes_loaded: (rows * cols * element) as f64,
        bytes_stored: (rows * element) as f64,
        compute_cycles: (rows * cols * element * ops) as f64,
    }
}

/// The blocks of `units` units of `cost` over [`THREADS`] threads, after checking that they are more than one.
fn split_blocks(units: usize, cost: &TensorOpCost) -> usize {
    let count = blocks(units, cost, THREADS).len();
    assert!(count > 1, "a case that splits");
    count
}

/// A reduction `op` of a float input of `dims` over `axes`.
fn reduce(op: &'static str, dims: &[usize], axes: &[i64]) -> OpTester {
    let mut t = OpTester::with_opset(op, AXES_INPUT_OPSET);
    let count = dims.iter().product();
    t.add_input::<f32>(dims, &uniform(7, count, -1.0, 1.0));
    t.add_input::<i64>(&[axes.len()], axes);
    let out: Vec<usize> = dims
        .iter()
        .enumerate()
        .map(|(i, &d)| if axes.contains(&(i as i64)) { 1 } else { d })
        .collect();
    t.add_output::<f32>(&out, &vec![0.0; out.iter().product()]);
    t
}

/// The bits of the outputs and the tasks of a run at `threads` threads.
fn run(threads: usize, build: &dyn Fn() -> OpTester) -> (Vec<Vec<u64>>, usize) {
    let mut tester = build();
    tester.set_threads(threads);
    let outputs = tester.outputs().expect("the node runs");
    let bits = outputs
        .iter()
        .map(|t| match t.dtype() {
            DataType::F32 => t
                .as_slice::<f32>()
                .expect("floats")
                .iter()
                .map(|x| u64::from(x.to_bits()))
                .collect(),
            _ => t.as_slice::<i64>().expect("indices").iter().map(|&x| x as u64).collect(),
        })
        .collect();
    (bits, tester.tasks_run())
}

/// The tasks at [`THREADS`] threads, after checking the outputs against one thread's, which runs no task.
fn tasks(build: &dyn Fn() -> OpTester) -> usize {
    let (alone, none) = run(1, build);
    assert_eq!(none, 0, "one thread runs on the calling thread");
    let (shared, tasks) = run(THREADS, build);
    assert_eq!(shared, alone, "{THREADS} threads");
    tasks
}

/// `FastReduceKR` of ReduceSum (`reduction_ops.h:304-316`): the 64 rows at `(1, 4096)`.
#[test]
fn sum_of_the_last_axis_splits_its_rows() {
    let expected = split_blocks(64, &fast_cost(1, 4096, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&|| reduce("ReduceSum", &[64, 4096], &[1])), expected);
}

/// `FastReduceRK` of ReduceMax (`reduction_ops.h:797-821`), taken because 4096 rows pass 16 per thread and 256 per
/// thread: the 64 columns at `(1, 4096)`.
#[test]
fn max_of_the_first_axis_splits_its_columns() {
    let expected = split_blocks(64, &fast_cost(1, 4096, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&|| reduce("ReduceMax", &[4096, 64], &[0])), expected);
}

/// `FastReduceKRK` of ReduceMean (`reduction_ops.h:646-693`) with 8 outer rows, at least one per thread: the outer
/// rows at `(512, 64)`; with 3 the original falls back to `NoTransposeReduce1Loop` over the 192 outputs at
/// `(1, 512)`.
#[test]
fn mean_of_a_middle_axis_splits_its_outer_rows_when_each_thread_gets_one() {
    let fast = split_blocks(8, &fast_cost(512, 64, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&|| reduce("ReduceMean", &[8, 512, 64], &[1])), fast);
    let loop1 = split_blocks(192, &fast_cost(1, 512, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&|| reduce("ReduceMean", &[3, 512, 64], &[1])), loop1);
}

/// `FastReduceRKR` of ReduceMin through `CommonFastReduceRKR` (`reduction_ops.h:196-218`): the 64 middle positions at
/// `(64, 16 · 256)` each.
#[test]
fn min_of_the_outer_axes_splits_its_middle_positions() {
    let expected = split_blocks(64, &fast_cost(64, 16 * 256, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&|| reduce("ReduceMin", &[16, 64, 256], &[0, 2])), expected);
}

/// ReduceL2 has no fast path: `NoTransposeReduce1Loop` over the 64 outputs at `(1, 4096)`; ReduceLogSumExp takes
/// `NoTransposeReduce2Loops` at 8 operations a byte.
#[test]
fn reductions_without_a_fast_path_split_their_outputs() {
    let one = split_blocks(64, &fast_cost(1, 4096, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&|| reduce("ReduceL2", &[64, 4096], &[1])), one);
    let two = split_blocks(64, &fast_cost(1, 4096, FLOAT_BYTES, TWO_LOOPS_OPS));
    assert_eq!(tasks(&|| reduce("ReduceLogSumExp", &[64, 4096], &[1])), two);
}

/// Axes that do not fold into a fast shape go to `NoTransposeReduce1Loop`: 256 outputs of 64 elements each.
#[test]
fn scattered_axes_split_their_outputs() {
    let expected = split_blocks(256, &fast_cost(1, 64, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&|| reduce("ReduceSum", &[8, 16, 8, 16], &[0, 2])), expected);
}

/// ArgMax runs `NoTransposeReduce1Loop` (`reduction_ops.cc:1190-1196`): its 64 outputs at `(1, 4096)` of floats.
#[test]
fn arg_max_splits_its_outputs() {
    let build = || {
        let mut t = OpTester::with_opset("ArgMax", 13);
        t.add_attribute_int("axis", 1);
        t.add_input::<f32>(&[64, 4096], &uniform(9, 64 * 4096, -1.0, 1.0));
        t.add_output::<i64>(&[64, 1], &[0; 64]);
        t
    };
    let expected = split_blocks(64, &fast_cost(1, 4096, FLOAT_BYTES, ONE_LOOP_OPS));
    assert_eq!(tasks(&build), expected);
}

/// A reduction of every element is the original's `aggall`, on the calling thread.
#[test]
fn a_reduction_of_every_element_stays_on_the_calling_thread() {
    assert_eq!(tasks(&|| reduce("ReduceSum", &[64, 4096], &[0, 1])), 0);
}
