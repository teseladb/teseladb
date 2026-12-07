//! The split of the attention of the CPU kernels over the job's threads (026 T280, FR-124): the counts of threads
//! the original's math library chooses for a batch of products and for a softmax, and the blocks of a step split by
//! its cost.

use std::cell::Cell;

use teseladb_infer::exec::Parallel;
use teseladb_infer::exec::parallel::TensorOpCost;

use super::attention_cpu_base::{ChunkSplit, for_each_chunk_split, softmax_threaded_in_place};
use teseladb_infer_math::platform::FloatKernel;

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
/// 16,384 elements, plus one; the math library splits the rows.
#[test]
fn a_softmax_takes_the_threads_of_the_math_library() {
    // (threads, rows, width, tasks). Under Miri, where 400,000 elements ran for hours, the same three limits on fewer
    // elements: the elements (16,400: two), the rows (two) and the threads (two of three by the elements). The
    // native run checks both sets.
    let miri = [(4, 10, 100, 0), (4, 100, 164, 2), (4, 2, 16_384, 2), (2, 4, 8_192, 2)];
    let native = [(4, 10, 100, 0), (4, 400, 100, 3), (4, 3, 100_000, 3), (4, 4_000, 100, 4)];
    let cases: Vec<(usize, usize, usize, usize)> =
        if cfg!(miri) { miri.to_vec() } else { native.iter().chain(&miri).copied().collect() };
    for (threads, rows, width, tasks) in cases {
        let threads = job(threads);
        let mut data = vec![0.0f32; rows * width];
        softmax_threaded_in_place(&threads, FloatKernel::scalar(), &mut data, width)
            .expect("softmax");
        assert_eq!(threads.tasks.get(), tasks);
        assert!(data.iter().all(|&v| v == 1.0 / width as f32));
    }
}

/// The heads of GroupQueryAttention go to `TryParallelFor` with the original's cost of a head
/// (`bert/gqa_attention_base.h:1338-1356, 1589-1614`): 32 heads of one token over 128 positions of 64 take blocks of
/// two heads at 4 threads; 2 heads of one token over 8 positions do not pay a second thread.
#[test]
fn group_query_heads_split_by_the_cost_of_a_head() {
    use teseladb_infer::exec::parallel::blocks;

    use super::gqa_attention_base::{probs_cost, vx_cost};
    assert_eq!(blocks(32, &probs_cost(1, 64, 128), 4).len(), 16);
    assert_eq!(blocks(32, &vx_cost(1, 64, 128), 4).len(), 16);
    assert_eq!(blocks(2, &probs_cost(1, 8, 8), 4).len(), 1);
}

/// A step split by cost runs the blocks of its cost; with one thread it does not split.
#[test]
fn the_chunks_of_a_step_split_by_cost() {
    let mut data = vec![0.0f32; 10 * 4];
    let mark = |i: usize, chunk: &mut [f32], _: Option<&mut [f32]>| {
        chunk.fill(i as f32);
        Ok(())
    };
    let heavy = TensorOpCost { bytes_loaded: 0.0, bytes_stored: 0.0, compute_cycles: 1_000_000.0 };
    let three = job(3);
    for_each_chunk_split(&three, (&mut data, None), 4, &ChunkSplit::Cost(heavy), &mark)
        .expect("heavy");
    assert!(three.tasks.get() > 1);
    assert!(data.chunks(4).enumerate().all(|(i, c)| c.iter().all(|&v| v == i as f32)));
    let cheap = TensorOpCost { bytes_loaded: 16.0, bytes_stored: 16.0, compute_cycles: 4.0 };
    let cost = job(3);
    for_each_chunk_split(&cost, (&mut data, None), 4, &ChunkSplit::Cost(cheap), &mark)
        .expect("cost");
    assert_eq!(cost.tasks.get(), 0, "ten cheap chunks do not pay a second thread");
    let one = job(1);
    for_each_chunk_split(&one, (&mut data, None), 4, &ChunkSplit::Cost(heavy), &mark)
        .expect("one thread");
    assert_eq!(one.tasks.get(), 0);
}
