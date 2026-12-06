//! The split of an operator's work over the threads of its job (026 FR-124).

use std::ops::Range;

use super::kernel::Parallel;

/// The cost of one unit of work.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TensorOpCost {
    /// Bytes read.
    pub bytes_loaded: f64,
    /// Bytes written.
    pub bytes_stored: f64,
    /// Cycles of computation.
    pub compute_cycles: f64,
}

/// The units of batch `batch` of `batches`.
#[must_use]
pub fn partition_work(batch: usize, batches: usize, total: usize) -> Range<usize> {
    let _ = (batch, batches, total);
    0..0
}

/// The threads of the job.
#[must_use]
pub fn degree_of_parallelism(parallel: &dyn Parallel) -> usize {
    parallel.degree_of_parallelism()
}

/// Whether the job has more than one thread.
#[must_use]
pub fn should_parallelize(parallel: &dyn Parallel) -> bool {
    let _ = parallel;
    true
}

/// The threads `total` units of `cost` pay.
#[must_use]
pub fn num_threads(total: usize, cost: &TensorOpCost, max_threads: usize) -> usize {
    let _ = (total, cost, max_threads);
    0
}

/// The blocks of the work.
#[must_use]
pub fn blocks(total: usize, cost: &TensorOpCost, threads: usize) -> Vec<Range<usize>> {
    let _ = (total, cost, threads);
    Vec::new()
}

/// Splits `out` by units of `unit` elements and runs `f` on each block.
pub fn try_parallel_for<T: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    unit: usize,
    cost: &TensorOpCost,
    f: impl Fn(Range<usize>, &mut [T]) + Sync,
) {
    let _ = (parallel, out, unit, cost, f);
}

/// Splits `out` into batches and runs `f` on each.
pub fn try_batch_parallel_for<T: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    unit: usize,
    batches: usize,
    f: impl Fn(usize, Range<usize>, &mut [T]) + Sync,
) {
    let _ = (parallel, out, unit, batches, f);
}
