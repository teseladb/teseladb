// Origin: 948c0fc59facc58ca0ae7c31450ad30cd96d7535fb14870d95d2181f6b4cc27e
//! The split of QLinearConv over the job's threads, from the original's `ComputeOutputStride` and the
//! `TrySimpleParallelFor` of `Compute` (`qlinearconv.cc`): the outputs of an image in slices of `stride_m` pixels, one
//! task per slice, each writing its own pixels of the output. The executor's parallel trait (T280) runs the tasks.

use teseladb_infer::exec::{KernelError, Parallel};

/// The work a task should have at least (`MIN_COMPLEXITY`).
const MIN_COMPLEXITY: f64 = 64.0 * 1024.0;
/// The filters from which a small image is split by threads rather than by the kernel's stride (`BIG_WEIGHT`).
const BIG_WEIGHT: usize = 1024 * 1024;

/// The tasks a run aims at, at most: 64 per thread on aarch64, 5 elsewhere.
fn large_jobs(degree_of_parallelism: usize) -> usize {
    if cfg!(target_arch = "aarch64") {
        degree_of_parallelism << 6
    } else {
        degree_of_parallelism * 5
    }
}

/// The original's `ComputeOutputStride`: the output pixels of one task, a multiple of the kernel's stride
/// `comp_kernel_stride` with at least [`MIN_COMPLEXITY`] products, larger when that gives too many tasks, and the
/// image cut by threads when the filters are big and the tasks fewer than an eighth of the threads.
pub(crate) fn compute_output_stride(
    degree_of_parallelism: usize,
    output_image_size: usize,
    group_output_channels: usize,
    kernel_dim: usize,
    comp_kernel_stride: usize,
) -> usize {
    let weights = (group_output_channels * kernel_dim).max(1);
    let min_stride = (MIN_COMPLEXITY / weights as f64).ceil() as usize;
    let comp = comp_kernel_stride.max(1);
    let mut output_stride = comp;
    if output_stride < min_stride {
        output_stride = min_stride.div_ceil(output_stride) * output_stride;
    }
    let task_count = output_image_size.div_ceil(output_stride);
    let large_jobs = large_jobs(degree_of_parallelism);
    if task_count > large_jobs {
        // Too many tasks: a bigger stride.
        output_stride = output_image_size.div_ceil(large_jobs).div_ceil(comp) * comp;
    }
    if weights >= BIG_WEIGHT && task_count < degree_of_parallelism / 8 {
        output_stride = output_image_size.div_ceil(degree_of_parallelism).max(min_stride);
    }
    output_stride
}

/// How a run splits each image: the pixels of a task and the threads that run the tasks.
#[derive(Clone, Copy)]
pub(crate) struct Split<'a> {
    pub(crate) stride_m: usize,
    pub(crate) parallel: &'a dyn Parallel,
}

/// Runs `work` once per chunk, task `t` on chunk `t`, over the job's threads (`TrySimpleParallelFor`); the error of the
/// first task that failed is the run's.
pub(crate) fn run_tasks<C: Send>(
    parallel: &dyn Parallel,
    chunks: Vec<C>,
    work: &(dyn Fn(usize, C) -> Result<(), KernelError> + Sync),
) -> Result<(), KernelError> {
    let mut slots: Vec<(Option<C>, Result<(), KernelError>)> =
        chunks.into_iter().map(|c| (Some(c), Ok(()))).collect();
    {
        let mut tasks: Vec<_> = slots
            .iter_mut()
            .enumerate()
            .map(|(t, (chunk, result))| {
                move || {
                    if let Some(c) = chunk.take() {
                        *result = work(t, c);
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

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use teseladb_infer::exec::{KernelError, Parallel};

    use super::{compute_output_stride, run_tasks};
    use crate::quantization::common::invalid;

    /// A job of `threads` threads whose tasks run last first, counted.
    struct Reverse {
        threads: usize,
        tasks: Cell<usize>,
    }

    impl Parallel for Reverse {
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

    #[test]
    fn the_stride_is_the_kernel_stride_raised_to_the_least_work_of_a_task() {
        // 16 filters of 576 values: 9 216 products per pixel, so 8 pixels reach 64 Ki; 4 rounds up to 8.
        assert_eq!(compute_output_stride(1, 16, 16, 576, 4), 8);
        // A kernel stride already past the least work stays.
        assert_eq!(compute_output_stride(1, 16, 16, 576, 12), 12);
        // Small filters: the least work rounded up to a multiple of the kernel stride.
        assert_eq!(compute_output_stride(4, 2000, 3, 18, 6), 1218);
    }

    #[test]
    fn too_many_tasks_take_a_bigger_stride() {
        // 64 filters of 1 024 values: the kernel stride alone gives 25 000 tasks, past 64 per thread on aarch64 and 5
        // elsewhere.
        let want = if cfg!(target_arch = "aarch64") { 1564 } else { 20_000 };
        assert_eq!(compute_output_stride(1, 100_000, 64, 1024, 4), want);
    }

    #[test]
    fn big_filters_over_a_small_image_split_it_by_threads() {
        // 1 Mi values of filters and 3 tasks for 64 threads: one pixel per thread.
        assert_eq!(compute_output_stride(64, 10, 1024, 1024, 4), 1);
        // With 16 threads the 3 tasks are not fewer than 16 / 8 = 2: the kernel stride.
        assert_eq!(compute_output_stride(16, 10, 1024, 1024, 4), 4);
    }

    #[test]
    fn every_chunk_runs_once_and_the_first_error_is_the_runs() {
        let job = Reverse { threads: 3, tasks: Cell::new(0) };
        let mut data = vec![usize::MAX; 10];
        let work = |t: usize, chunk: &mut [usize]| -> Result<(), KernelError> {
            for v in chunk.iter_mut() {
                assert_eq!(*v, usize::MAX, "written twice");
                *v = t;
            }
            Ok(())
        };
        assert_eq!(run_tasks(&job, data.chunks_mut(3).collect(), &work), Ok(()));
        assert_eq!(data, [0, 0, 0, 1, 1, 1, 2, 2, 2, 3]);
        assert_eq!(job.tasks.get(), 4);
        let failing = |t: usize, _: &mut [usize]| {
            if t >= 1 { Err(invalid(format!("task {t}"))) } else { Ok(()) }
        };
        assert_eq!(run_tasks(&job, data.chunks_mut(3).collect(), &failing), Err(invalid("task 1")));
    }
}
