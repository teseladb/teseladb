//! The strided copy split over the job's threads as the original's `StridedCopy` splits it (026 T280, FR-124).

use std::cell::Cell;

use teseladb_infer::exec::Parallel;

use super::{coalesce, strided_copy};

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

/// `(B, S, N, H)` moved to `(B, N, S, H)` element by element.
fn reference(input: &[f32], (_, s, n, h): (usize, usize, usize, usize)) -> Vec<f32> {
    let mut out = vec![0.0; input.len()];
    for (i, &x) in input.iter().enumerate() {
        let (bi, si, ni, hi) = (i / (s * n * h), i / (n * h) % s, i / h % n, i % h);
        out[((bi * n + ni) * s + si) * h + hi] = x;
    }
    out
}

fn bsnh_to_bnsh(
    parallel: &dyn Parallel,
    input: &[f32],
    (b, s, n, h): (usize, usize, usize, usize),
) -> Vec<f32> {
    let mut out = vec![f32::NAN; input.len()];
    strided_copy(
        parallel,
        &mut out,
        &[n * s * h, h, s * h, 1],
        &[b, s, n, h],
        input,
        &[s * n * h, n * h, h, 1],
    );
    out
}

/// `CoalesceDimensions` (`framework/copy.cc:65-95`) merges what both strides walk alike and dimensions of one.
#[test]
fn dimensions_that_both_strides_walk_alike_are_coalesced() {
    let (shape, dst, src) = coalesce(&[2, 3, 4, 5], &[60, 5, 15, 1], &[60, 20, 5, 1]);
    assert_eq!((shape, dst, src), (vec![2, 3, 4, 5], vec![60, 5, 15, 1], vec![60, 20, 5, 1]));
    let (shape, dst, src) = coalesce(&[2, 1, 4, 5], &[20, 5, 5, 1], &[20, 20, 5, 1]);
    assert_eq!((shape, dst, src), (vec![40], vec![1], vec![1]));
    let (shape, dst, src) = coalesce(&[2, 3, 1, 5], &[15, 5, 15, 1], &[15, 5, 5, 1]);
    assert_eq!((shape, dst, src), (vec![30], vec![1], vec![1]));
}

/// The elements go to `TryParallelFor` at `{4, 4, 1}` each: the 98,304 floats of 2·64·12·64 at 2.375 cycles take
/// blocks of 24,576 at 4 threads, 4 tasks; the 120 of 2·3·4·5 do not pay a second thread. The bits are those of one
/// thread.
#[test]
fn the_copy_splits_its_elements_by_their_cost_and_writes_the_same_bits() {
    let dims = (2, 64, 12, 64);
    let input: Vec<f32> = (0..2 * 64 * 12 * 64).map(|i| i as f32 * 0.5 - 7.0).collect();
    let expected = reference(&input, dims);
    let one = job(1);
    assert_eq!(bsnh_to_bnsh(&one, &input, dims), expected);
    assert_eq!(one.tasks.get(), 0);
    let four = job(4);
    assert_eq!(bsnh_to_bnsh(&four, &input, dims), expected);
    assert_eq!(four.tasks.get(), 4);
    let small: Vec<f32> = (0..120).map(|i| i as f32).collect();
    let few = job(4);
    assert_eq!(bsnh_to_bnsh(&few, &small, (2, 3, 4, 5)), reference(&small, (2, 3, 4, 5)));
    assert_eq!(few.tasks.get(), 0);
}

/// A destination whose last stride is not 1 is written element by element, still in place.
#[test]
fn a_destination_with_a_stride_in_its_last_dimension_is_copied_element_by_element() {
    let (m, n) = (600, 400);
    let input: Vec<f32> = (0..m * n).map(|i| i as f32).collect();
    let mut out = vec![f32::NAN; m * n];
    let four = job(4);
    strided_copy(&four, &mut out, &[1, m], &[m, n], &input, &[n, 1]);
    assert!(four.tasks.get() > 1);
    for r in 0..m {
        for c in 0..n {
            assert_eq!(out[c * m + r], input[r * n + c]);
        }
    }
}
