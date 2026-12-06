// Origin: ab44160ba88aad3a12e027986f6fecb97792b4a6ed55140079f532d61655c00f
// Origin: aa379e68d97ecf74d18e71d1b0d28a3763e7b582121a03a586da2da8b187e213
// Origin: 3a8a229d7e214b4727390b193a6158298bb361c4ab591ac3789760c05aa3bce8
//! The split of an operator's work over the threads of its job (026 FR-124, FR-129), with the interface of the
//! original's `threadpool.h` of its platform layer and the partition of its `threadpool.cc`.
//!
//! The original's pool comes from a file of Eigen and is not translated (D-237): the job's threads are those of
//! [`Parallel`], which the server implements over the node's inference threads, and the crate starts no thread
//! (FR-130). What is kept is how the original decides the split:
//!
//! - [`try_parallel_for`] (`TryParallelFor`): the work is `total` units of a [`TensorOpCost`]. It stays on the
//!   calling thread when the job has one thread, when there is one unit, or when the whole work does not pay a second
//!   thread; otherwise it is cut into blocks sized so that each pays its scheduling, not more than four per thread,
//!   and grown while the blocks still divide evenly over the threads (`CalculateParallelForBlock`).
//! - [`try_batch_parallel_for`] (`TryBatchParallelFor`): the work is cut into a given number of batches, by default
//!   one per thread, with [`partition_work`] (`PartitionWork`).
//! - [`try_simple_parallel_for`] (`TrySimpleParallelFor`): one task per item, the items cut by the kernel itself.
//!
//! The cost model that decides how many threads a work pays and how large a block is, which the original takes from
//! Eigen's `TensorCostModel`, is written here: a unit costs its cycles of computation plus 11/64 of a cycle per byte
//! it reads or writes; a thread pays once the work passes the cycles of starting it, and one more thread for every
//! further 100 000 cycles; a block holds about 40 000 cycles of work. These are the original's values, so a kernel
//! splits as the original splits it.
//!
//! Each block owns its stretch of the output (`split_at_mut`), and reads its inputs through shared references: the
//! blocks run at once on the job's threads and share nothing else.

use std::ops::Range;

use super::kernel::Parallel;

/// Cycles a byte read or written costs.
const CYCLES_PER_BYTE: f64 = 11.0 / 64.0;
/// Cycles a cycle of computation costs.
const CYCLES_PER_COMPUTE_CYCLE: f64 = 1.0;
/// Cycles of work under which a second thread does not pay its start.
const STARTUP_CYCLES: f64 = 100_000.0;
/// Cycles of work each further thread needs to pay.
const PER_THREAD_CYCLES: f64 = 100_000.0;
/// Cycles of work a block holds at the least.
const TASK_SIZE_CYCLES: f64 = 40_000.0;
/// Blocks per thread at the most.
const MAX_OVERSHARDING_FACTOR: usize = 4;
/// The gain of parallel efficiency under which a coarser block is still taken.
const EFFICIENCY_SLACK: f64 = 0.01;

/// The cost of one unit of work (the original's `TensorOpCost`): the bytes it reads and writes and its cycles of
/// computation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TensorOpCost {
    /// Bytes read.
    pub bytes_loaded: f64,
    /// Bytes written.
    pub bytes_stored: f64,
    /// Cycles of computation.
    pub compute_cycles: f64,
}

impl TensorOpCost {
    /// A unit of `cycles` cycles of computation and no memory traffic (the original's `TryParallelFor` with a
    /// `double` cost).
    #[must_use]
    pub fn cycles(cycles: f64) -> TensorOpCost {
        TensorOpCost { bytes_loaded: 0.0, bytes_stored: 0.0, compute_cycles: cycles }
    }

    /// Cycles of `units` units.
    fn total(&self, units: usize) -> f64 {
        let per_unit = (self.bytes_loaded + self.bytes_stored) * CYCLES_PER_BYTE
            + self.compute_cycles * CYCLES_PER_COMPUTE_CYCLE;
        units as f64 * per_unit
    }
}

/// The units of batch `batch` of `batches` over `total` units: the first `total % batches` batches take one more
/// (the original's `PartitionWork`).
#[must_use]
pub fn partition_work(batch: usize, batches: usize, total: usize) -> Range<usize> {
    let batches = batches.max(1);
    let per_batch = total / batches;
    let extra = total % batches;
    if batch < extra {
        let start = (per_batch + 1) * batch;
        start..start + per_batch + 1
    } else {
        let start = per_batch * batch + extra;
        start..start + per_batch
    }
}

/// The threads of the job, 1 or more (the original's `DegreeOfParallelism`).
#[must_use]
pub fn degree_of_parallelism(parallel: &dyn Parallel) -> usize {
    parallel.degree_of_parallelism().max(1)
}

/// Whether the job has more than one thread (the original's `ShouldParallelize`).
#[must_use]
pub fn should_parallelize(parallel: &dyn Parallel) -> bool {
    degree_of_parallelism(parallel) != 1
}

/// The threads, at most `max_threads`, that `total` units of `cost` pay.
#[must_use]
pub fn num_threads(total: usize, cost: &TensorOpCost, max_threads: usize) -> usize {
    let threads = (cost.total(total) - STARTUP_CYCLES) / PER_THREAD_CYCLES + 0.9;
    let threads = if threads.is_finite() && threads >= 1.0 { threads as usize } else { 1 };
    threads.clamp(1, max_threads.max(1))
}

/// The units of a block of `total` units of `cost` over `threads` threads (the original's
/// `CalculateParallelForBlock`): enough units to pay the block, no fewer than a quarter of each thread's share, then
/// as large as it gets, up to twice that, while the blocks divide over the threads as evenly.
fn parallel_for_block(total: usize, cost: &TensorOpCost, threads: usize) -> usize {
    let per_unit = cost.total(1) / TASK_SIZE_CYCLES;
    // A unit of no cost needs every unit in one block to pay; the cast saturates.
    let paying = if per_unit > 0.0 { (1.0 / per_unit) as usize } else { usize::MAX };
    let spread = total.div_ceil(MAX_OVERSHARDING_FACTOR * threads);
    let mut block = total.min(spread.max(paying)).max(1);
    let max_block = total.min(2 * block);
    let efficiency = |count: usize| count as f64 / (count.div_ceil(threads) * threads) as f64;
    let mut best = efficiency(total.div_ceil(block));
    let mut count = total.div_ceil(block);
    while best < 1.0 && count > 1 {
        let coarser = total.div_ceil(count - 1);
        if coarser > max_block {
            break;
        }
        count = total.div_ceil(coarser);
        let coarser_efficiency = efficiency(count);
        if coarser_efficiency + EFFICIENCY_SLACK >= best {
            block = coarser;
            best = best.max(coarser_efficiency);
        }
    }
    block
}

/// The blocks [`try_parallel_for`] cuts `total` units of `cost` into over `threads` threads: one block when the work
/// does not pay a second thread, none for no work.
#[must_use]
pub fn blocks(total: usize, cost: &TensorOpCost, threads: usize) -> Vec<Range<usize>> {
    if total == 0 {
        return Vec::new();
    }
    if threads <= 1 || total <= 1 || num_threads(total, cost, threads) == 1 {
        return std::iter::once(0..total).collect();
    }
    let block = parallel_for_block(total, cost, threads);
    (0..total).step_by(block).map(|start| start..(start + block).min(total)).collect()
}

/// Runs `f` once per range of `ranges` over its stretch of `out`, `unit` elements per unit of work, on the job's
/// threads; the first failure, in the order of the ranges. Each block writes its result to a slot of its own.
fn run_ranges<T: Send, E: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    unit: usize,
    ranges: Vec<Range<usize>>,
    f: &(impl Fn(usize, Range<usize>, &mut [T]) -> Result<(), E> + Sync),
) -> Result<(), E> {
    let mut results: Vec<Result<(), E>> = ranges.iter().map(|_| Ok(())).collect();
    {
        let mut rest = out;
        let mut tasks = Vec::with_capacity(ranges.len());
        for ((index, range), result) in ranges.into_iter().enumerate().zip(results.iter_mut()) {
            let rest_len = rest.len();
            let (chunk, tail) =
                std::mem::take(&mut rest).split_at_mut((range.len() * unit).min(rest_len));
            rest = tail;
            tasks.push(move || *result = f(index, range.clone(), &mut *chunk));
        }
        let mut refs: Vec<&mut (dyn FnMut() + Send)> =
            tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
        parallel.run(&mut refs);
    }
    results.into_iter().collect()
}

/// [`try_parallel_for`] with an `f` that may fail: the first failure, in the order of the blocks, once every block
/// ran.
///
/// # Errors
///
/// The first error `f` gives.
pub fn try_parallel_for_result<T: Send, E: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    unit: usize,
    cost: &TensorOpCost,
    f: impl Fn(Range<usize>, &mut [T]) -> Result<(), E> + Sync,
) -> Result<(), E> {
    let unit = unit.max(1);
    let total = out.len() / unit;
    let ranges = blocks(total, cost, degree_of_parallelism(parallel));
    if ranges.len() <= 1 {
        return f(0..total, out);
    }
    run_ranges(parallel, out, unit, ranges, &|_, range, chunk| f(range, chunk))
}

/// Runs `f` over the units of `out`, `unit` elements each, split into blocks by the cost of a unit (the original's
/// `TryParallelFor`): `f` gets the units of its block and their stretch of `out`. Work that does not pay a second
/// thread, and every work of a job of one thread, runs on the calling thread in one call.
pub fn try_parallel_for<T: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    unit: usize,
    cost: &TensorOpCost,
    f: impl Fn(Range<usize>, &mut [T]) + Sync,
) {
    let done: Result<(), std::convert::Infallible> =
        try_parallel_for_result(parallel, out, unit, cost, |range, chunk| {
            f(range, chunk);
            Ok(())
        });
    let Ok(()) = done;
}

/// Runs `f` once per item of `items`, item `i` as task `i` with its index (the original's `TrySimpleParallelFor`,
/// which schedules each index as a block of its own): the tasks go to the job's [`Parallel`], which runs them at once
/// on its threads. A single item, or a job of one thread (the original has no pool then: `CreateThreadPool` gives none
/// for one thread, `thread_utils.cc:126-128`), runs every item on the calling thread in order. Every item runs
/// whatever the others give.
///
/// # Errors
///
/// The first error `f` gives, in the order of the items.
pub fn try_simple_parallel_for<C: Send, E: Send>(
    parallel: &dyn Parallel,
    items: Vec<C>,
    f: &(dyn Fn(usize, C) -> Result<(), E> + Sync),
) -> Result<(), E> {
    if items.len() <= 1 || !should_parallelize(parallel) {
        let results: Vec<Result<(), E>> =
            items.into_iter().enumerate().map(|(i, item)| f(i, item)).collect();
        return results.into_iter().collect();
    }
    let mut slots: Vec<(Option<C>, Result<(), E>)> =
        items.into_iter().map(|item| (Some(item), Ok(()))).collect();
    {
        let mut tasks: Vec<_> = slots
            .iter_mut()
            .enumerate()
            .map(|(i, (item, result))| {
                move || {
                    if let Some(item) = item.take() {
                        *result = f(i, item);
                    }
                }
            })
            .collect();
        let mut refs: Vec<&mut (dyn FnMut() + Send)> =
            tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
        parallel.run(&mut refs);
    }
    slots.into_iter().try_for_each(|(_, result)| result)
}

/// Runs `f` once per stretch of `stretch` elements of `out`, the last one shorter, as the original's kernels that cut
/// their work into tasks of a fixed length and hand the count of tasks to `TryBatchParallelFor` with 0 batches (Erf
/// and Gelu with 4,096 elements, Clip with 16,384): the stretches are grouped into one batch per thread of the job, at
/// most one per stretch, with [`partition_work`], and the batches run at once. A job of one thread, or a single
/// stretch, runs every stretch on the calling thread in order. `f` gets the offset of the stretch's first element and
/// the stretch.
///
/// # Errors
///
/// The first error `f` gives, in the order of the stretches.
pub fn try_batch_parallel_for_stretches<T: Send, E: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    stretch: usize,
    f: impl Fn(usize, &mut [T]) -> Result<(), E> + Sync,
) -> Result<(), E> {
    let stretch = stretch.max(1);
    let total = out.len().div_ceil(stretch);
    let each = |first: usize, chunk: &mut [T]| -> Result<(), E> {
        chunk
            .chunks_mut(stretch)
            .enumerate()
            .try_for_each(|(i, part)| f((first + i) * stretch, part))
    };
    let batches = total.min(degree_of_parallelism(parallel));
    if total <= 1 || batches <= 1 {
        return each(0, out);
    }
    let ranges = (0..batches).map(|b| partition_work(b, batches, total)).collect();
    run_ranges(parallel, out, stretch, ranges, &|_, range, chunk| each(range.start, chunk))
}

/// Runs `f` over the units of `out`, `unit` elements each, cut into `batches` batches with [`partition_work`], one per
/// thread when `batches` is 0 (the original's `TryBatchParallelFor`): `f` gets the batch, its units and their
/// stretch of `out`. A job of one thread, or a single batch, runs on the calling thread as batch 0.
pub fn try_batch_parallel_for<T: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    unit: usize,
    batches: usize,
    f: impl Fn(usize, Range<usize>, &mut [T]) + Sync,
) {
    let unit = unit.max(1);
    let total = out.len() / unit;
    if total == 0 {
        return;
    }
    let threads = degree_of_parallelism(parallel);
    let batches = if batches == 0 { total.min(threads) } else { batches.min(total) };
    if threads <= 1 || batches <= 1 {
        f(0, 0..total, out);
        return;
    }
    let ranges = (0..batches).map(|b| partition_work(b, batches, total)).collect();
    let done: Result<(), std::convert::Infallible> =
        run_ranges(parallel, out, unit, ranges, &|batch, range, chunk| {
            f(batch, range, chunk);
            Ok(())
        });
    let Ok(()) = done;
}
