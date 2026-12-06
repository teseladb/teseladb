//! The split of the attention of the CPU kernels over the job's threads (026 T280, FR-124): the counts of threads
//! the original's math library chooses for a batch of products and for a softmax, and the blocks of a step split by
//! its cost.

use std::cell::Cell;

use teseladb_infer::exec::Parallel;
use teseladb_infer::exec::parallel::TensorOpCost;

use super::attention_cpu_base::{ChunkSplit, for_each_chunk_split, gemm_batches, softmax_batches};

/// A job of `threads` threads whose tasks run in turn on the calling thread, counted.
struct Threads {
    threads: usize,
    tasks: Cell<usize>,
}

impl Parallel for Threads {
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

fn job(threads: usize) -> Threads {
    Threads { threads, tasks: Cell::new(0) }
}

/// `MlasComputeSoftmax` (`mlas/lib/compute.cpp:1063-1079`): the threads of the job, at most one per row and one per
/// 16,384 elements, plus one.
#[test]
fn a_softmax_takes_the_threads_of_the_math_library() {
    assert_eq!(softmax_batches(&job(4), 10, 100), 1);
    assert_eq!(softmax_batches(&job(4), 400, 100), 3);
    assert_eq!(softmax_batches(&job(4), 3, 100_000), 3);
    assert_eq!(softmax_batches(&job(4), 4_000, 100), 4);
}

/// `MlasGemmBatch` (`mlas/lib/sgemm.cpp:1545-1595`): one product of fewer than 65,536 multiplications runs on the
/// calling thread; a batch of several runs one task per product.
#[test]
fn a_batch_of_products_takes_one_task_per_product() {
    assert_eq!(gemm_batches(&job(4), 1, (8, 8, 8)), 1);
    assert_eq!(gemm_batches(&job(4), 6, (8, 8, 8)), 6);
    assert_eq!(gemm_batches(&job(1), 6, (8, 8, 8)), 6);
}

/// A step split by batches runs that many tasks with the chunks of `PartitionWork`, and one by cost the blocks of its
/// cost; with one thread neither splits.
#[test]
fn the_chunks_of_a_step_split_by_batches_or_by_cost() {
    let mut data = vec![0.0f32; 10 * 4];
    let mark = |i: usize, chunk: &mut [f32], _: Option<&mut [f32]>| {
        chunk.fill(i as f32);
        Ok(())
    };
    let three = job(3);
    for_each_chunk_split(&three, (&mut data, None), 4, &ChunkSplit::Batches(3), &mark)
        .expect("batches");
    assert_eq!(three.tasks.get(), 3);
    assert!(data.chunks(4).enumerate().all(|(i, c)| c.iter().all(|&v| v == i as f32)));
    let cheap = TensorOpCost { bytes_loaded: 16.0, bytes_stored: 16.0, compute_cycles: 4.0 };
    let cost = job(3);
    for_each_chunk_split(&cost, (&mut data, None), 4, &ChunkSplit::Cost(cheap), &mark)
        .expect("cost");
    assert_eq!(cost.tasks.get(), 0, "ten cheap chunks do not pay a second thread");
    let one = job(1);
    for_each_chunk_split(&one, (&mut data, None), 4, &ChunkSplit::Batches(3), &mark)
        .expect("one thread");
    assert_eq!(one.tasks.get(), 0);
}
