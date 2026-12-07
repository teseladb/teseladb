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
use crate::inplace::{Region, StridedMut, split_regions};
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
    run_batch::<i32>(parallel, kernel, products, outputs, ldc, None)
}

/// What each share does with its sums once written, the original's output processor of `MlasGemmBatch`
/// (`MLAS_QGEMM_OUTPUT_PROCESSOR::Process`, called by the share's own thread): it gets the product's index, the
/// columns of the share in the product, the share's sums and the share's region of the processed output.
pub type ShareProcessor<'p, T> = dyn Fn(
        usize,
        Range<usize>,
        &mut StridedMut<'_, i32>,
        &mut StridedMut<'_, T>,
    ) -> Result<(), QGemmError>
    + Sync
    + 'p;

/// [`qgemm_batch`] with an output processor: product `i`'s sums go to `outputs[i]` as there, then each share hands its
/// sums and its rows and columns of `processed[i]` (leading dimension `ld_processed`) to `process` on its own thread,
/// as the original's requantization or scaling inside each share (`quantize_linear_matmul.cc:162-172`,
/// `dynamic_quantize_matmul.cc`).
///
/// # Errors
///
/// Those of [`qgemm_batch`], [`QGemmError::ShortC`] when `processed` does not match the products, and the first error
/// `process` gives, in the order of the shares.
pub fn qgemm_batch_with<T: Send>(
    parallel: &dyn Parallel,
    kernel: QuantKernel,
    (products, outputs, ldc): (&[QGemm<'_>], Vec<&mut [i32]>, usize),
    (processed, ld_processed): (Vec<&mut [T]>, usize),
    process: &ShareProcessor<'_, T>,
) -> Result<(), QGemmError> {
    run_batch(parallel, kernel, products, outputs, ldc, Some((processed, ld_processed, process)))
}

/// The processed outputs, their leading dimension and the processor of [`qgemm_batch_with`].
type Post<'a, 'p, T> = (Vec<&'a mut [T]>, usize, &'p ShareProcessor<'p, T>);

fn run_batch<T: Send>(
    parallel: &dyn Parallel,
    kernel: QuantKernel,
    products: &[QGemm<'_>],
    outputs: Vec<&mut [i32]>,
    ldc: usize,
    post: Option<Post<'_, '_, T>>,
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
    let (processed, ld_processed, process) = match post {
        Some((processed, ld, process)) => {
            if processed.len() != products.len() {
                return Err(QGemmError::ShortC);
            }
            for p in &processed {
                check(p.len(), (m, n), ld, QGemmError::ShortC)?;
            }
            (processed.into_iter().map(Some).collect(), ld, Some(process))
        }
        None => ((0..products.len()).map(|_| None).collect::<Vec<_>>(), 0, None),
    };
    if m == 0 || n == 0 {
        return Ok(());
    }
    let split = qgemm_batch_split((m, n, k), products.len(), maximum_thread_count(parallel));
    let shares = shares(split, m, n);
    let regions = |ld: usize| -> Vec<Region> {
        shares
            .iter()
            .map(|(rows, columns)| Region {
                offset: rows.start * ld + columns.start,
                rows: rows.len(),
                cols: columns.len(),
                ld,
            })
            .collect()
    };
    let (c_regions, p_regions) = (regions(ldc), regions(ld_processed));
    let mut tasks = Vec::with_capacity(split.tasks(products.len()));
    let items = products.iter().zip(outputs).zip(processed).zip(&signs).enumerate();
    for (index, (((product, c), processed), &b_signed)) in items {
        // The shares were checked against `C` above; a refusal here is a defect of this module.
        let views = split_regions(c, &c_regions).map_err(|_| QGemmError::ShortC)?;
        let mut targets: Vec<Option<StridedMut<'_, T>>> = match processed {
            Some(p) => split_regions(p, &p_regions)
                .map_err(|_| QGemmError::ShortC)?
                .into_iter()
                .map(Some)
                .collect(),
            None => shares.iter().map(|_| None).collect(),
        };
        for ((share, view), target) in shares.iter().cloned().zip(views).zip(targets.drain(..)) {
            let mut slot = Some((view, target));
            tasks.push(move || {
                let Some((mut view, target)) = slot.take() else { return Ok(()) };
                product.run_share(kernel, b_signed, share.clone(), view.reborrow());
                match (process, target) {
                    (Some(process), Some(mut target)) => {
                        process(index, share.1.clone(), &mut view, &mut target)
                    }
                    _ => Ok::<(), QGemmError>(()),
                }
            });
        }
    }
    try_simple_parallel(parallel, tasks)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "batch_tests.rs"]
mod tests;
