// Origin: 7826a178e68aeddd4828eb51752a4eb00b683a45d7f5e60c8863dfb2ad3ba828
// Origin: 3c8cf8c1d50418c5211f055ab0f3ff67498f571fef26e3641bb02d5c03ab2fdc
//! The original's strided copy (`framework/copy.h:107-230`, `DispatchStridedCopy`): every element of a shape read
//! from `src` with its strides and written to `dst` with its own, the dimensions both walk alike coalesced first. The
//! elements, in the order of the shape, go over the job's threads with `TryParallelFor` at a cost of
//! `{sizeof T, sizeof T, 1}` each; a block copies its elements a span of the last dimension at a time, and writes them
//! in place: the spans of every block are cut out of `dst` in the order of their addresses, so each block owns the
//! stretches it writes.

use std::ops::Range;

use teseladb_infer::exec::Parallel;
use teseladb_infer::exec::parallel::{TensorOpCost, blocks, degree_of_parallelism};

/// Coalesces the dimensions that both strides walk as one (`CoalesceDimensions`): a dimension of 1, or one whose
/// stride in both tensors is its inner neighbour's stride times that neighbour's extent.
fn coalesce(shape: &[usize], dst: &[usize], src: &[usize]) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let (mut shape, mut dst, mut src) = (shape.to_vec(), dst.to_vec(), src.to_vec());
    let mut current = 0;
    for dim in 1..shape.len() {
        let can = shape[current] == 1
            || shape[dim] == 1
            || (shape[dim] * dst[dim] == dst[current] && shape[dim] * src[dim] == src[current]);
        if can {
            if shape[dim] != 1 {
                dst[current] = dst[dim];
                src[current] = src[dim];
            }
            shape[current] *= shape[dim];
        } else {
            current += 1;
            if current != dim {
                dst[current] = dst[dim];
                src[current] = src[dim];
                shape[current] = shape[dim];
            }
        }
    }
    shape.truncate(current + 1);
    dst.truncate(current + 1);
    src.truncate(current + 1);
    (shape, dst, src)
}

/// One span a block copies: `len` elements of `dst` from `dst_start` on, contiguous, read from `src_start` on
/// `src_step` apart.
#[derive(Clone, Copy)]
struct Span {
    block: usize,
    dst_start: usize,
    len: usize,
    src_start: usize,
    src_step: usize,
}

/// The spans of the elements `first..last` in the order of the shape (the original's `NdCounter` walk): along the last
/// dimension up to its end or the block's; a span whose writes are not contiguous goes element by element.
fn spans(
    block: usize,
    range: Range<usize>,
    shape: &[usize],
    dst: &[usize],
    src: &[usize],
    out: &mut Vec<Span>,
) {
    let dims = shape.len();
    let (last_dst, last_src) = (dst[dims - 1], src[dims - 1]);
    let mut index = vec![0usize; dims];
    let mut remaining = range.start;
    for dim in (0..dims).rev() {
        index[dim] = remaining % shape[dim];
        remaining /= shape[dim];
    }
    let mut offset = range.start;
    while offset < range.end {
        let step = (shape[dims - 1] - index[dims - 1]).min(range.end - offset);
        let dst_at: usize = index.iter().zip(dst).map(|(i, s)| i * s).sum();
        let src_at: usize = index.iter().zip(src).map(|(i, s)| i * s).sum();
        if last_dst == 1 {
            out.push(Span {
                block,
                dst_start: dst_at,
                len: step,
                src_start: src_at,
                src_step: last_src,
            });
        } else {
            out.extend((0..step).map(|k| Span {
                block,
                dst_start: dst_at + k * last_dst,
                len: 1,
                src_start: src_at + k * last_src,
                src_step: last_src,
            }));
        }
        offset += step;
        index[dims - 1] += step;
        let mut dim = dims - 1;
        while dim > 0 && index[dim] >= shape[dim] {
            index[dim] = 0;
            dim -= 1;
            index[dim] += 1;
        }
    }
}

/// Copies one span.
fn copy_span<T: Copy>(src: &[T], span: &Span, out: &mut [T]) {
    if span.src_step == 1 {
        out.copy_from_slice(&src[span.src_start..span.src_start + span.len]);
    } else {
        for (k, o) in out.iter_mut().enumerate() {
            *o = src[span.src_start + k * span.src_step];
        }
    }
}

/// The original's `StridedCopy`: element `i` of `shape` (its index in each dimension) read from `src` at the sum of
/// index times `src_strides` and written to `dst` at the sum with `dst_strides`, the elements split over the threads
/// of `parallel` with `TryParallelFor` and each block writing its elements in place.
///
/// # Panics
///
/// If the strides and the shape have different ranks, or an element lies past `dst` or `src`.
pub(crate) fn strided_copy<T: Copy + Send + Sync>(
    parallel: &dyn Parallel,
    dst: &mut [T],
    dst_strides: &[usize],
    shape: &[usize],
    src: &[T],
    src_strides: &[usize],
) {
    assert!(
        dst_strides.len() == shape.len() && src_strides.len() == shape.len() && !shape.is_empty(),
        "src and dst must have the same shape and not be of rank 0"
    );
    let total: usize = shape.iter().product();
    if total == 0 {
        return;
    }
    let (shape, dst_strides, src_strides) = coalesce(shape, dst_strides, src_strides);
    let size = std::mem::size_of::<T>() as f64;
    let cost = TensorOpCost { bytes_loaded: size, bytes_stored: size, compute_cycles: 1.0 };
    let ranges = blocks(total, &cost, degree_of_parallelism(parallel));
    let mut all = Vec::new();
    for (block, range) in ranges.iter().enumerate() {
        spans(block, range.clone(), &shape, &dst_strides, &src_strides, &mut all);
    }
    if ranges.len() <= 1 {
        for span in &all {
            copy_span(src, span, &mut dst[span.dst_start..span.dst_start + span.len]);
        }
        return;
    }
    let mut by_address = all;
    by_address.sort_unstable_by_key(|span| span.dst_start);
    let mut owned: Vec<Vec<(Span, &mut [T])>> = ranges.iter().map(|_| Vec::new()).collect();
    let (mut rest, mut at) = (dst, 0usize);
    for span in by_address {
        let (_, tail) = std::mem::take(&mut rest).split_at_mut(span.dst_start - at);
        let (mine, tail) = tail.split_at_mut(span.len);
        rest = tail;
        at = span.dst_start + span.len;
        owned[span.block].push((span, mine));
    }
    let mut tasks: Vec<_> = owned
        .into_iter()
        .map(|mut list| {
            move || {
                for (span, out) in &mut list {
                    copy_span(src, span, out);
                }
            }
        })
        .collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "strided_copy_tests.rs"]
mod tests;
