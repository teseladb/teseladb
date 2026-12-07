//! The split of the indexing kernels and their neighbours over the job's threads as the original's (026 T280,
//! FR-124): the tasks of Gather, GatherElements, GatherND, ScatterND, TopK, CumProd and Expand at 4 threads, with the
//! same outputs as on one thread.

use teseladb_infer::exec::parallel::{TensorOpCost, blocks};
use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::both;
use crate::tests::support::OpTester;

/// The tasks at 4 threads of the node `build` gives, after checking every output, read as `T`, against one thread's,
/// which runs on the calling thread.
fn tasks_at_four<T: Element + PartialEq + std::fmt::Debug>(build: &dyn Fn() -> OpTester) -> usize {
    let run = |threads: usize| {
        let mut tester = build();
        tester.set_threads(threads);
        let outputs = tester.outputs().expect("the node runs");
        let first = outputs[0].as_slice::<T>().expect("the output's type").to_vec();
        (first, tester.tasks_run())
    };
    let (alone, none) = run(1);
    assert_eq!(none, 0, "one thread runs on the calling thread");
    let (shared, tasks) = run(4);
    assert_eq!(shared, alone, "4 threads");
    tasks
}

/// The blocks `TryParallelFor` cuts `units` units of `cycles` cycles into at 4 threads, as tasks: 0 for one block.
fn split(units: usize, cycles: usize) -> usize {
    let count = blocks(units, &TensorOpCost::cycles(cycles as f64), 4).len();
    assert!(count > 1, "the case must split");
    count
}

fn floats(len: usize) -> Vec<f32> {
    (0..len).map(|i| ((i * 37) % 1001) as f32 * 0.25 - 100.0).collect()
}

/// A permutation of `0..len` as indices.
fn shuffled(len: usize) -> Vec<i64> {
    (0..len).map(|i| ((i * 7 + 3) % len) as i64).collect()
}

/// `gather.cc:97-103`: `TryParallelFor` over the 1,024 rows taken at their 1,024 bytes as cycles (under Miri, where
/// 1,024 rows of 256 floats ran for hours, 256 rows, the fewest of that cost that split).
#[test]
fn gather_splits_its_runs_by_their_bytes() {
    for (rows, width) in both((1024, 256), (256, 256)) {
        let build = || {
            let mut t = OpTester::new("Gather");
            t.add_input::<f32>(&[rows, width], &floats(rows * width));
            t.add_input::<i64>(&[rows], &shuffled(rows));
            t.add_output::<f32>(&[rows, width], &vec![0.0; rows * width]);
            t
        };
        assert_eq!(tasks_at_four::<f32>(&build), split(rows, 4 * width), "{rows} x {width}");
    }
}

/// `gather_elements.cc:131`: `TryBatchParallelFor` over the 64 rows of the indices, one batch per thread (under
/// Miri, 8 rows).
#[test]
fn gather_elements_splits_its_rows_into_one_batch_per_thread() {
    for rows in both(64, 8) {
        let build = || {
            let mut t = OpTester::new("GatherElements");
            t.add_attribute_int("axis", 1);
            t.add_input::<f32>(&[rows, 128], &floats(rows * 128));
            let indices: Vec<i64> = (0..rows * 128).map(|i| ((i * 5) % 128) as i64).collect();
            t.add_input::<i64>(&[rows, 128], &indices);
            t.add_output::<f32>(&[rows, 128], &vec![0.0; rows * 128]);
            t
        };
        assert_eq!(tasks_at_four::<f32>(&build), 4, "{rows} rows");
    }
}

/// `gather_nd.cc:121, 203`: the offsets of 1,024 slices at one coordinate each do not pay a second thread; their
/// copies at 1,024 bytes each split (under Miri, 256 slices, the fewest of that cost that split).
#[test]
fn gather_nd_splits_its_copies_by_their_bytes() {
    for (rows, width) in both((1024, 256), (256, 256)) {
        let build = || {
            let mut t = OpTester::new("GatherND");
            t.add_input::<f32>(&[rows, width], &floats(rows * width));
            t.add_input::<i64>(&[rows, 1], &shuffled(rows));
            t.add_output::<f32>(&[rows, width], &vec![0.0; rows * width]);
            t
        };
        assert_eq!(tasks_at_four::<f32>(&build), split(rows, 4 * width), "{rows} x {width}");
    }
}

/// `scatter_nd.cc:346-352`: `TryParallelFor` over the 1,024 updates at their 256 elements as cycles. Updates that
/// land on the same place race in the original; here they run in order on the calling thread. Its cost is one cycle
/// an element, so fewer elements do not split: Miri runs the same size.
#[test]
fn scatter_nd_splits_its_updates_and_keeps_the_order_of_updates_that_meet() {
    let build = |indices: Vec<i64>| {
        move || {
            let mut t = OpTester::new("ScatterND");
            t.add_attribute_string("reduction", "add");
            t.add_input::<f32>(&[1024, 256], &floats(1024 * 256));
            t.add_input::<i64>(&[1024, 1], &indices);
            t.add_input::<f32>(&[1024, 256], &floats(1024 * 256));
            t.add_output::<f32>(&[1024, 256], &[0.0; 1024 * 256]);
            t
        }
    };
    assert_eq!(tasks_at_four::<f32>(&build(shuffled(1024))), split(1024, 256));
    let meeting: Vec<i64> = (0..1024).map(|i| (i % 16) as i64).collect();
    assert_eq!(tasks_at_four::<f32>(&build(meeting)), 0);
}

/// `top_k.cc:167-174`: `min(threads, rows, ⌊size · k / 131072⌋)` threads, at least one: 64 rows of 4,096 give 4
/// threads for `k` 4 and 2 for `k` 1; under Miri 16 rows of 1,024 give the same for `k` 32 and 16.
#[test]
fn top_k_takes_threads_by_its_work() {
    for (rows, width, [four, two]) in both((64, 4096, [4, 1]), (16, 1024, [32, 16])) {
        let build = |k: i64| {
            move || {
                let mut t = OpTester::new("TopK");
                t.add_input::<f32>(&[rows, width], &floats(rows * width));
                t.add_input::<i64>(&[1], &[k]);
                let k = k as usize;
                t.add_output::<f32>(&[rows, k], &vec![0.0; rows * k]);
                t.add_output::<i64>(&[rows, k], &vec![0; rows * k]);
                t
            }
        };
        assert_eq!(tasks_at_four::<f32>(&build(four)), 4, "{rows} x {width}");
        assert_eq!(tasks_at_four::<f32>(&build(two)), 2, "{rows} x {width}");
    }
}

/// `cumprod.cc:153-240`: `TryBatchParallelFor` over the 8 slices before the axis, one batch per thread; CumSum does
/// not split.
#[test]
fn cum_prod_splits_its_slices_into_one_batch_per_thread() {
    let build = |op: &'static str| {
        move || {
            let mut t = OpTester::new(op);
            let x: Vec<f32> = (0..8 * 64).map(|i| 1.0 + (i % 5) as f32 * 0.01).collect();
            t.add_input::<f32>(&[8, 64], &x);
            t.add_input::<i64>(&[], &[1]);
            t.add_output::<f32>(&[8, 64], &[0.0; 8 * 64]);
            t
        }
    };
    assert_eq!(tasks_at_four::<f32>(&build("CumProd")), 4);
    assert_eq!(tasks_at_four::<f32>(&build("CumSum")), 0);
}

/// `expand.cc:133-184`: 256 runs of 256 floats, 64 a thread: the first copy (more than 4 a thread) and the doubling
/// of each of the two groups (more than 20) go to `TryParallelFor` at 1,024 bytes a run. Under Miri, where 524,288
/// floats ran for hours, the same runs expanded twice instead of eight times, which split the same.
#[test]
fn expand_splits_its_copies_as_the_original() {
    for factor in both(8, 2) {
        let build = || {
            let mut t = OpTester::new("Expand");
            t.add_input::<f32>(&[256, 1, 256], &floats(256 * 256));
            t.add_input::<i64>(&[3], &[256, factor as i64, 256]);
            t.add_output::<f32>(&[256, factor, 256], &vec![0.0; 256 * factor * 256]);
            t
        };
        assert_eq!(tasks_at_four::<f32>(&build), 3 * split(256, 1024), "expanded {factor} times");
    }
}
