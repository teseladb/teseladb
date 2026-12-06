//! The shares of the attention by blocks among the threads of a pool, as the original's `MlasFlashAttentionThreaded`
//! and `MlasFlashAttentionGQAThreaded` take theirs (`flashattn.cpp:36-45`, `flashattn_gqa.cpp:136-150`): the tasks are
//! each head of each batch and each block of `Br` queries, the block fastest; thread `t` of `T` takes the tasks
//! `MlasPartitionWork(t, T, tasks)`. A task writes its query rows of one head of the output `(B, S, N, H)` and no
//! other task writes them, so each thread gets the rows of its tasks as regions written in place.

use std::ops::Range;

use super::FuncError;
use crate::inplace::{Region, StridedMut, split_regions};
use crate::parallel::partition_work;

/// The rows of one head of one batch that a thread writes, from query `q_first` on.
pub(super) struct HeadRows<'a> {
    /// The head of the batch, `batch · N + head`.
    pub(super) bh: usize,
    /// The first query of the rows.
    pub(super) q_first: usize,
    /// The rows, `H` elements each, `N · H` apart.
    pub(super) view: StridedMut<'a, f32>,
}

/// The tasks of one thread and the rows they write.
pub(super) struct Share<'a> {
    /// The tasks, `bh · q_chunks + chunk`.
    pub(super) tasks: Range<usize>,
    /// The rows, one entry per head the tasks reach, in the order of the tasks.
    pub(super) heads: Vec<HeadRows<'a>>,
}

impl<'a> Share<'a> {
    /// The rows of head `bh` for the task whose first query is `q_idx`, from that query on.
    pub(super) fn rows(
        &mut self,
        bh: usize,
        q_idx: usize,
    ) -> Option<(&mut StridedMut<'a, f32>, usize)> {
        self.heads.iter_mut().find(|h| h.bh == bh).map(|h| (&mut h.view, q_idx - h.q_first))
    }
}

/// The shape of the output `(B, S, N, H)` with `bn = B · N`, and `Br`.
#[derive(Clone, Copy)]
pub(super) struct Shape {
    pub(super) bn: usize,
    pub(super) s: usize,
    pub(super) n: usize,
    pub(super) h: usize,
    pub(super) q_block: usize,
}

impl Shape {
    /// The blocks of queries of a head.
    pub(super) fn q_chunks(&self) -> usize {
        self.s.div_ceil(self.q_block)
    }
}

/// The share of each of `threads` threads of the tasks of `shape`, with its rows of `output`.
///
/// # Errors
///
/// [`FuncError::Length`] when `output` does not hold the rows.
pub(super) fn shares(
    output: &mut [f32],
    shape: Shape,
    threads: usize,
) -> Result<Vec<Share<'_>>, FuncError> {
    let len = output.len();
    let q_chunks = shape.q_chunks();
    let total = shape.bn * q_chunks;
    let ranges: Vec<Range<usize>> =
        (0..threads).map(|t| partition_work(t, threads, total)).collect();
    let mut owners = Vec::new();
    let mut regions = Vec::new();
    for (thread, range) in ranges.iter().enumerate() {
        let mut task = range.start;
        while task < range.end {
            let bh = task / q_chunks;
            let last = range.end.min((bh + 1) * q_chunks);
            let q_first = (task % q_chunks) * shape.q_block;
            let q_end = ((last - 1) % q_chunks * shape.q_block + shape.q_block).min(shape.s);
            let (b, head) = (bh / shape.n, bh % shape.n);
            regions.push(Region {
                offset: ((b * shape.s + q_first) * shape.n + head) * shape.h,
                rows: q_end - q_first,
                cols: shape.h,
                ld: shape.n * shape.h,
            });
            owners.push((thread, bh, q_first));
            task = last;
        }
    }
    let views = split_regions(output, &regions)
        .map_err(|_| FuncError::Length { expected: len, found: len })?;
    let mut out: Vec<Share<'_>> =
        ranges.into_iter().map(|tasks| Share { tasks, heads: Vec::new() }).collect();
    for ((thread, bh, q_first), view) in owners.into_iter().zip(views) {
        out[thread].heads.push(HeadRows { bh, q_first, view });
    }
    Ok(out)
}
