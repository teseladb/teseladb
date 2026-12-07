//! The thread pool the callers pass to the entry points that split their work (026 FR-124, T280), as the original's
//! callers pass theirs to its math library (`MLAS_THREADPOOL`, with `MlasGetMaximumThreadCount`, `MlasPartitionWork`
//! and `MlasTrySimpleParallel` of `mlasi.h` and `threading.cpp`).
//!
//! The crate starts no thread: an entry point cuts its work into tasks, each owning its stretch of the output, and
//! hands them to [`Parallel::run`], which the caller implements over its own threads.

use std::ops::Range;

/// The threads a caller lends to an entry point of the crate. The executor implements it over the threads of the job
/// that runs the kernel.
pub trait Parallel {
    /// Number of threads the job has, 1 or more.
    fn degree_of_parallelism(&self) -> usize;

    /// Runs every task once, on the job's threads, and returns when all of them are done.
    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]);
}

/// A pool of one thread, the calling one (the original's null pool).
#[derive(Clone, Copy, Debug, Default)]
pub struct CallingThread;

impl Parallel for CallingThread {
    fn degree_of_parallelism(&self) -> usize {
        1
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        for task in tasks {
            task();
        }
    }
}

/// The threads of the pool, 1 or more (`MlasGetMaximumThreadCount`).
#[must_use]
pub fn maximum_thread_count(parallel: &dyn Parallel) -> usize {
    parallel.degree_of_parallelism().max(1)
}

/// The share of thread `index` of `count` threads in `total` units: the first `total % count` threads take one more
/// (`MlasPartitionWork`).
#[must_use]
pub fn partition_work(index: usize, count: usize, total: usize) -> Range<usize> {
    let count = count.max(1);
    let (per_thread, extra) = (total / count, total % count);
    if index < extra {
        let start = (per_thread + 1) * index;
        start..start + per_thread + 1
    } else {
        let start = per_thread * index + extra;
        start..start + per_thread
    }
}

/// Runs every task, each one an iteration of `MlasTrySimpleParallel`: on the calling thread when there is one task or
/// the pool has one thread, else all of them at once on the pool. The first failure, in the order of the tasks, once
/// every task ran.
///
/// # Errors
///
/// The first error a task gives.
pub fn try_simple_parallel<E: Send, F: FnMut() -> Result<(), E> + Send>(
    parallel: &dyn Parallel,
    mut tasks: Vec<F>,
) -> Result<(), E> {
    if tasks.len() <= 1 || maximum_thread_count(parallel) <= 1 {
        return tasks.iter_mut().try_for_each(|task| task());
    }
    let mut results: Vec<Result<(), E>> = tasks.iter().map(|_| Ok(())).collect();
    {
        let mut runs: Vec<_> = tasks
            .iter_mut()
            .zip(results.iter_mut())
            .map(|(task, result)| move || *result = task())
            .collect();
        let mut refs: Vec<&mut (dyn FnMut() + Send)> =
            runs.iter_mut().map(|run| run as &mut (dyn FnMut() + Send)).collect();
        parallel.run(&mut refs);
    }
    results.into_iter().collect()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod testing {
    use std::cell::Cell;

    use super::Parallel;

    /// A pool of `threads` threads that runs the tasks in turn and counts them.
    pub(crate) struct Counting {
        pub(crate) threads: usize,
        pub(crate) tasks: Cell<usize>,
    }

    impl Counting {
        pub(crate) fn new(threads: usize) -> Counting {
            Counting { threads, tasks: Cell::new(0) }
        }
    }

    impl Parallel for Counting {
        fn degree_of_parallelism(&self) -> usize {
            self.threads
        }

        fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
            self.tasks.set(self.tasks.get() + tasks.len());
            for task in tasks {
                task();
            }
        }
    }
}
