// Origin: ab44160ba88aad3a12e027986f6fecb97792b4a6ed55140079f532d61655c00f
// Origin: 3a8a229d7e214b4727390b193a6158298bb361c4ab591ac3789760c05aa3bce8
//! The split of an operator's work over the threads of its job (026 FR-124, T279), with the interface of the
//! original's `threadpool.h`: `PartitionWork`, `TryParallelFor` with the cost of one unit of work, and
//! `TryBatchParallelFor`. Its thread pool is not translated (D-237), and the crate shares nothing between threads
//! (FR-130): here a job of several threads is a test implementation of [`Parallel`] that runs its tasks one after
//! the other in reverse order, so a result that depended on the order of the tasks or on two tasks sharing a
//! stretch would differ; the server's runs them at once on the node's inference threads.
//!
//! The same result with 1 and with several threads, exactly in an integer kernel and within the tolerance in a
//! floating-point one; blocks that cover the work whole without overlapping; no split under the cost that pays a
//! thread, and none with one thread.

use std::cell::Cell;
use std::ops::Range;

use super::kernel::{Parallel, Sequential};
use super::parallel::{
    TensorOpCost, blocks, degree_of_parallelism, num_threads, partition_work, should_parallelize,
    try_batch_parallel_for, try_batch_parallel_for_stretches, try_parallel_for,
    try_simple_parallel_for,
};

/// A job with `threads` threads: its tasks run in reverse order, and each task it ran is counted.
struct Threads {
    threads: usize,
    tasks: Cell<usize>,
}

impl Threads {
    fn new(threads: usize) -> Threads {
        Threads { threads, tasks: Cell::new(0) }
    }

    fn tasks(&self) -> usize {
        self.tasks.get()
    }
}

impl Parallel for Threads {
    fn degree_of_parallelism(&self) -> usize {
        self.threads
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        self.tasks.set(self.tasks.get() + tasks.len());
        for task in tasks.iter_mut().rev() {
            task();
        }
    }
}

/// The cost of one element of an elementwise kernel: a few cycles and its bytes.
fn cheap() -> TensorOpCost {
    TensorOpCost { bytes_loaded: 4.0, bytes_stored: 4.0, compute_cycles: 1.0 }
}

/// The cost of a unit of work that pays a thread on its own.
fn expensive() -> TensorOpCost {
    TensorOpCost { bytes_loaded: 0.0, bytes_stored: 0.0, compute_cycles: 1.0e6 }
}

fn concatenated(ranges: &[Range<usize>]) -> Vec<usize> {
    ranges.iter().flat_map(Clone::clone).collect()
}

// -------------------------------------------------------------------------------------------------------------------
// The partition of the original's `PartitionWork` and of its cost model.

/// `PartitionWork`: the first `total % batches` batches take one unit more, and the batches cover the work in order.
#[test]
fn partition_work_gives_the_first_batches_one_more_unit() {
    let ranges: Vec<Range<usize>> = (0..4).map(|b| partition_work(b, 4, 10)).collect();
    assert_eq!(ranges, vec![0..3, 3..6, 6..8, 8..10]);
    let even: Vec<Range<usize>> = (0..3).map(|b| partition_work(b, 3, 9)).collect();
    assert_eq!(even, vec![0..3, 3..6, 6..9]);
    let more_batches_than_work: Vec<Range<usize>> =
        (0..4).map(|b| partition_work(b, 4, 2)).collect();
    assert_eq!(more_batches_than_work, vec![0..1, 1..2, 2..2, 2..2]);
}

/// `TrySimpleParallelFor`: each item is a task of its own with its index, every item runs once even after a failure,
/// and the first failure in the order of the items is the run's; a single item runs on the calling thread.
#[test]
fn simple_parallel_for_runs_each_item_once_as_its_own_task() {
    let fill = |t: usize, chunk: &mut [usize]| -> Result<(), String> {
        for v in chunk.iter_mut() {
            assert_eq!(*v, usize::MAX, "written twice");
            *v = t;
        }
        Ok(())
    };
    // One thread has no pool in the original: the items run in order on the calling thread.
    for (threads, tasks) in [(1, 0), (3, 4)] {
        let job = Threads::new(threads);
        let mut data = vec![usize::MAX; 10];
        assert_eq!(try_simple_parallel_for(&job, data.chunks_mut(3).collect(), &fill), Ok(()));
        assert_eq!(data, [0, 0, 0, 1, 1, 1, 2, 2, 2, 3]);
        assert_eq!(job.tasks(), tasks);
    }
    let job = Threads::new(1);
    let mut data = vec![usize::MAX; 10];
    let failing_one = |t: usize, chunk: &mut [usize]| -> Result<(), String> {
        fill(t, chunk)?;
        if t >= 1 { Err(format!("task {t}")) } else { Ok(()) }
    };
    let failed = try_simple_parallel_for(&job, data.chunks_mut(3).collect(), &failing_one);
    assert_eq!(failed, Err("task 1".to_string()));
    assert_eq!(data, [0, 0, 0, 1, 1, 1, 2, 2, 2, 3], "every item ran on one thread too");
    let job = Threads::new(3);
    let mut data = vec![usize::MAX; 10];
    let failing = |t: usize, chunk: &mut [usize]| -> Result<(), String> {
        fill(t, chunk)?;
        if t >= 1 { Err(format!("task {t}")) } else { Ok(()) }
    };
    let failed = try_simple_parallel_for(&job, data.chunks_mut(3).collect(), &failing);
    assert_eq!(failed, Err("task 1".to_string()));
    assert_eq!(data, [0, 0, 0, 1, 1, 1, 2, 2, 2, 3], "every item ran");
    let mut single = vec![usize::MAX; 2];
    assert_eq!(try_simple_parallel_for(&job, vec![&mut single[..]], &fill), Ok(()));
    assert_eq!(single, [0, 0]);
    assert_eq!(job.tasks(), 4);
}

/// The blocks of every size of work, number of threads and cost cover the work whole, in order and without overlap.
#[test]
fn blocks_cover_the_work_without_overlapping() {
    for total in [0, 1, 2, 7, 64, 1_000, 4_097] {
        for threads in [1, 2, 3, 4, 8] {
            for cost in [cheap(), expensive()] {
                let b = blocks(total, &cost, threads);
                assert_eq!(concatenated(&b), (0..total).collect::<Vec<_>>(), "{total} {threads}");
                assert!(b.iter().all(|r| !r.is_empty()), "an empty block: {b:?}");
                assert!(b.len() <= total.max(1));
            }
        }
    }
}

/// Work that does not pay the start of a second thread is not split, as the original's cost model decides.
#[test]
fn work_under_the_cost_of_a_thread_is_not_split() {
    assert_eq!(num_threads(100, &cheap(), 8), 1);
    assert_eq!(blocks(100, &cheap(), 8), std::slice::from_ref(&(0..100)));
    let threads = Threads::new(8);
    let mut out = vec![0u32; 100];
    try_parallel_for(&threads, &mut out, 1, &cheap(), |range, chunk| {
        for (o, i) in chunk.iter_mut().zip(range) {
            *o = i as u32;
        }
    });
    assert_eq!(threads.tasks(), 0, "the work ran on the calling thread");
    assert_eq!(out, (0..100).collect::<Vec<u32>>());
}

/// Work that pays every thread is split over all of them.
#[test]
fn expensive_work_is_split_over_every_thread() {
    assert_eq!(num_threads(64, &expensive(), 4), 4);
    let b = blocks(64, &expensive(), 4);
    assert!(b.len() >= 4, "{b:?}");
    assert_eq!(b.len() % 4, 0, "the blocks divide evenly over the threads: {b:?}");
}

/// A job of one thread never splits, whatever the cost.
#[test]
fn one_thread_never_splits() {
    assert!(!should_parallelize(&Sequential));
    assert_eq!(degree_of_parallelism(&Sequential), 1);
    assert_eq!(blocks(1_000, &expensive(), 1), std::slice::from_ref(&(0..1_000)));
    // Each call writes where its block starts and how long it is: one call over the whole work leaves 0 and 1 000.
    let mut out = vec![(usize::MAX, 0usize); 1_000];
    try_parallel_for(&Sequential, &mut out, 1, &expensive(), |range, chunk| {
        chunk.fill((range.start, range.len()));
    });
    assert_eq!(out, vec![(0, 1_000); 1_000]);
}

/// `TryBatchParallelFor`: each batch gets the units of `PartitionWork`, one task per batch, none with one thread.
#[test]
fn batches_take_the_partition_of_the_work() {
    let threads = Threads::new(3);
    let mut out = vec![usize::MAX; 10];
    try_batch_parallel_for(&threads, &mut out, 1, 0, |batch, range, chunk| {
        assert_eq!(range.len(), chunk.len());
        chunk.fill(batch);
    });
    assert_eq!(threads.tasks(), 3);
    assert_eq!(out, vec![0, 0, 0, 0, 1, 1, 1, 2, 2, 2]);
    let mut one = vec![usize::MAX; 10];
    try_batch_parallel_for(&Sequential, &mut one, 1, 0, |batch, _, chunk| chunk.fill(batch));
    assert_eq!(one, vec![0; 10]);
}

/// Tasks of a fixed length handed to `TryBatchParallelFor` with 0 batches, as the original's Erf hands its stretches of
/// 4,096 elements: 10,000 elements are 3 stretches (4,096, 4,096 and 1,808), one batch per stretch with 3 threads and
/// 2 batches of 2 and 1 stretches with 2 threads; a single stretch, or one thread, runs on the calling thread.
#[test]
fn fixed_stretches_are_grouped_into_one_batch_per_thread() {
    let three = Threads::new(3);
    let mut out = vec![(usize::MAX, 0usize); 10_000];
    let done: Result<(), ()> =
        try_batch_parallel_for_stretches(&three, &mut out, 4_096, |first, chunk| {
            let len = chunk.len();
            chunk.fill((first, len));
            Ok(())
        });
    assert_eq!(done, Ok(()));
    assert_eq!(three.tasks(), 3);
    assert_eq!(
        (out[0], out[4_096], out[8_192], out[9_999]),
        ((0, 4_096), (4_096, 4_096), (8_192, 1_808), (8_192, 1_808))
    );
    let two = Threads::new(2);
    let mut halves = vec![0u8; 10_000];
    let ok: Result<(), ()> =
        try_batch_parallel_for_stretches(&two, &mut halves, 4_096, |_, _| Ok(()));
    assert_eq!((ok, two.tasks()), (Ok(()), 2));
    let short = Threads::new(3);
    let mut one = vec![0u8; 4_096];
    let ok: Result<(), ()> =
        try_batch_parallel_for_stretches(&short, &mut one, 4_096, |_, _| Ok(()));
    assert_eq!((ok, short.tasks()), (Ok(()), 0));
    let failed = try_batch_parallel_for_stretches(&three, &mut out, 4_096, |first, _| {
        if first >= 4_096 { Err(first) } else { Ok(()) }
    });
    assert_eq!(failed, Err(4_096), "the first failure in the order of the stretches");
}

// -------------------------------------------------------------------------------------------------------------------
// The same result with one and with several threads.

/// An integer kernel: each row of `x` of `cols` columns gives the sum of its squares, wrapping.
fn row_sums(parallel: &dyn Parallel, x: &[i32], cols: usize) -> Vec<i64> {
    let mut out = vec![0i64; x.len() / cols];
    let cost = TensorOpCost {
        bytes_loaded: 4.0 * cols as f64,
        bytes_stored: 8.0,
        compute_cycles: 2.0 * cols as f64,
    };
    try_parallel_for(parallel, &mut out, 1, &cost, |rows, chunk| {
        for (o, r) in chunk.iter_mut().zip(rows) {
            *o = x[r * cols..(r + 1) * cols].iter().map(|&v| i64::from(v) * i64::from(v)).sum();
        }
    });
    out
}

/// A floating-point kernel: each row of `x` divided by its norm, units of `cols` elements.
fn normalized(parallel: &dyn Parallel, x: &[f32], cols: usize) -> Vec<f32> {
    let mut out = x.to_vec();
    let cost = TensorOpCost {
        bytes_loaded: 4.0 * cols as f64,
        bytes_stored: 4.0 * cols as f64,
        compute_cycles: 3.0 * cols as f64,
    };
    try_parallel_for(parallel, &mut out, cols, &cost, |_, chunk| {
        for row in chunk.chunks_mut(cols) {
            let norm = row.iter().map(|v| v * v).sum::<f32>().sqrt().max(f32::MIN_POSITIVE);
            for v in row.iter_mut() {
                *v /= norm;
            }
        }
    });
    out
}

fn data(len: usize) -> (Vec<i32>, Vec<f32>) {
    let ints: Vec<i32> = (0..len).map(|i| ((i * 7919) % 2001) as i32 - 1000).collect();
    let floats = ints.iter().map(|&v| v as f32 / 37.0).collect();
    (ints, floats)
}

#[test]
fn an_integer_kernel_gives_the_same_result_with_one_and_several_threads() {
    let (x, _) = data(512 * 256);
    let one = row_sums(&Sequential, &x, 256);
    for threads in [2, 3, 4] {
        let job = Threads::new(threads);
        assert_eq!(row_sums(&job, &x, 256), one, "{threads} threads");
        assert!(job.tasks() > 1, "the work was split over {threads} threads");
    }
}

#[test]
fn a_float_kernel_gives_the_same_result_within_tolerance_with_one_and_several_threads() {
    let (_, x) = data(512 * 256);
    let one = normalized(&Sequential, &x, 256);
    for threads in [2, 3, 4] {
        let job = Threads::new(threads);
        let many = normalized(&job, &x, 256);
        assert!(job.tasks() > 1, "the work was split over {threads} threads");
        for (a, b) in one.iter().zip(&many) {
            assert!((a - b).abs() <= 1e-6 * a.abs().max(1.0), "{a} and {b}");
        }
    }
}

/// Work of no cost, or of a cost that is no number, pays one thread.
#[test]
fn work_of_no_cost_pays_one_thread() {
    assert_eq!(num_threads(1_000, &TensorOpCost::cycles(0.0), 8), 1);
    assert_eq!(num_threads(1_000, &TensorOpCost::cycles(f64::NAN), 8), 1);
    assert_eq!(concatenated(&blocks(1_000, &TensorOpCost::cycles(0.0), 8)).len(), 1_000);
    assert_eq!(blocks(1_000, &TensorOpCost::cycles(0.0), 8).len(), 1);
    assert_eq!(num_threads(1_000, &TensorOpCost::cycles(1.0e6), 8), 8);
}

/// Batches: no work runs nothing; a count of batches is kept up to the units; a job of one thread, or one batch, runs
/// on the calling thread as batch 0.
#[test]
fn batch_parallel_for_edges() {
    let job = Threads::new(4);
    try_batch_parallel_for(&job, &mut [0u32; 0], 1, 0, |_, _, _| panic!("no work"));
    assert_eq!(job.tasks(), 0);
    let mut out = [0usize; 10];
    try_batch_parallel_for(&job, &mut out, 1, 3, |batch, range, chunk| {
        for (o, unit) in chunk.iter_mut().zip(range) {
            *o = batch * 100 + unit;
        }
    });
    assert_eq!(job.tasks(), 3);
    assert_eq!(out, [0, 1, 2, 3, 104, 105, 106, 207, 208, 209]);
    for (threads, batches) in [(1, 0), (4, 1)] {
        let job = Threads::new(threads);
        let mut out = [0usize; 6];
        try_batch_parallel_for(&job, &mut out, 2, batches, |batch, range, chunk| {
            assert_eq!((batch, range), (0, 0..3));
            chunk.fill(7);
        });
        assert_eq!((job.tasks(), out), (0, [7; 6]), "{threads} threads, {batches} batches");
    }
}

/// Stretches with a job of one thread run in order on the calling thread.
#[test]
fn stretches_of_a_job_of_one_thread_run_in_order() {
    let job = Threads::new(1);
    let mut out = [0usize; 10];
    let done: Result<(), usize> =
        try_batch_parallel_for_stretches(&job, &mut out, 4, |first, part| {
            part.fill(first);
            if first == 8 { Err(first) } else { Ok(()) }
        });
    // The last stretch failed after the two before it ran, on the calling thread.
    assert_eq!(done, Err(8));
    assert_eq!(job.tasks(), 0);
    assert_eq!(out, [0, 0, 0, 0, 4, 4, 4, 4, 8, 8]);
}
