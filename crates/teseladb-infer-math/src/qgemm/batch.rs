// Origin: db59b5283754d7e323a96d8f4014c4e2c3ba78e892062185091fe66e378c821c
//! A batch of quantized products of one shape split over the threads of the caller's pool, as the original's
//! quantized `MlasGemmBatch` (`qgemm.cpp`) and `MlasGemmQuantThreaded` split it.
//!
//! The whole batch, `M · N · K · batch`, asks for one thread per 65,536 multiplications and one more, no more than the
//! pool has; each product gets that count divided by the batch, rounded down, and at least one. A product with more
//! columns than rows is cut along `N` in shares that are a multiple of 16 columns, never more shares than such
//! blocks; otherwise along `M`, never more shares than rows. Each share is a task of the pool and writes its rows and
//! columns of `C` in place.

use std::ops::Range;

use super::{QGemm, QGemmError, QuantKernel, check};
use crate::gemm::BatchSplit;
use crate::inplace::{Region, split_regions};
use crate::parallel::{Parallel, maximum_thread_count, partition_work, try_simple_parallel};

/// Multiplications of the batch per thread it asks for (`MLAS_QGEMM_THREAD_COMPLEXITY`).
const THREAD_COMPLEXITY: f64 = 65_536.0;
/// The columns a share is a multiple of (`MLAS_QGEMM_STRIDEN_THREAD_ALIGN`).
const THREAD_ALIGN_N: usize = 16;

/// The split of a batch of `batch` quantized products of `m × n × k` over a pool of `max_threads` threads.
#[must_use]
pub fn qgemm_batch_split(
    (m, n, k): (usize, usize, usize),
    batch: usize,
    max_threads: usize,
) -> BatchSplit {
    let complexity = m as f64 * n as f64 * k as f64 * batch as f64;
    // The cast saturates, as the original's conversion of a large work.
    let target = ((complexity / THREAD_COMPLEXITY) as usize).saturating_add(1);
    let target = target.min(max_threads.max(1));
    let per_gemm = (target / batch.max(1)).max(1);
    if n > m {
        let per_gemm = per_gemm.min(n.div_ceil(THREAD_ALIGN_N)).max(1);
        BatchSplit { threads_per_gemm: per_gemm, count_m: 1, count_n: per_gemm }
    } else {
        let per_gemm = per_gemm.min(m).max(1);
        BatchSplit { threads_per_gemm: per_gemm, count_m: per_gemm, count_n: 1 }
    }
}

/// The rows and columns of each share of one product of `m × n` (`MlasGemmQuantThreaded`).
fn shares(split: BatchSplit, m: usize, n: usize) -> Vec<(Range<usize>, Range<usize>)> {
    let blocked_n = n.div_ceil(THREAD_ALIGN_N);
    let mut out = Vec::with_capacity(split.threads_per_gemm);
    for share_m in 0..split.count_m {
        for share_n in 0..split.count_n {
            let rows = partition_work(share_m, split.count_m, m);
            let blocks = partition_work(share_n, split.count_n, blocked_n);
            let start = (blocks.start * THREAD_ALIGN_N).min(n);
            out.push((rows, start..(blocks.end * THREAD_ALIGN_N).min(n)));
        }
    }
    out
}

/// Runs a batch of quantized products of one shape, product `i` into `outputs[i]` with leading dimension `ldc`, split
/// over the threads of `parallel` as [`qgemm_batch_split`] gives (`MlasGemmBatch`).
///
/// # Errors
///
/// [`QGemmError::ShortC`] when the products differ in shape or in number from the outputs, and the errors of
/// [`QGemm::run`]; no output is then touched.
pub fn qgemm_batch(
    parallel: &dyn Parallel,
    kernel: QuantKernel,
    products: &[QGemm<'_>],
    outputs: Vec<&mut [i32]>,
    ldc: usize,
) -> Result<(), QGemmError> {
    let Some(first) = products.first() else {
        return if outputs.is_empty() { Ok(()) } else { Err(QGemmError::ShortC) };
    };
    let (m, n, k) = (first.m, first.n, first.k);
    if outputs.len() != products.len() || products.iter().any(|p| (p.m, p.n, p.k) != (m, n, k)) {
        return Err(QGemmError::ShortC);
    }
    let mut signs = Vec::with_capacity(products.len());
    for (product, c) in products.iter().zip(&outputs) {
        signs.push(product.check(kernel)?);
        check(c.len(), (m, n), ldc, QGemmError::ShortC)?;
    }
    if m == 0 || n == 0 {
        return Ok(());
    }
    let split = qgemm_batch_split((m, n, k), products.len(), maximum_thread_count(parallel));
    let shares = shares(split, m, n);
    let regions: Vec<Region> = shares
        .iter()
        .map(|(rows, columns)| Region {
            offset: rows.start * ldc + columns.start,
            rows: rows.len(),
            cols: columns.len(),
            ld: ldc,
        })
        .collect();
    let mut tasks = Vec::with_capacity(split.tasks(products.len()));
    for ((product, c), &b_signed) in products.iter().zip(outputs).zip(&signs) {
        // The shares were checked against `C` above; a refusal here is a defect of this module.
        let views = split_regions(c, &regions).map_err(|_| QGemmError::ShortC)?;
        for (share, view) in shares.iter().cloned().zip(views) {
            let mut view = Some(view);
            tasks.push(move || {
                if let Some(view) = view.take() {
                    product.run_share(kernel, b_signed, share.clone(), view);
                }
                Ok::<(), QGemmError>(())
            });
        }
    }
    try_simple_parallel(parallel, tasks)
}

#[cfg(test)]
#[path = "batch_tests.rs"]
mod tests;
