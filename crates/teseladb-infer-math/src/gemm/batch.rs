//! A batch of products of one shape split over the threads of the caller's pool, as the original's `MlasGemmBatch`
//! (`sgemm.cpp`, and `dgemm.cpp` for `f64`) splits it.
//!
//! The work of one product, `M · N · K`, asks for one thread per 65,536 multiplications and one more, no more than the
//! pool has (for `f64`, no more than the platform's 16 either). Those threads are shared among the products of the
//! batch, rounded up, so each product gets at least one. A product with more columns than rows is cut along `N` in
//! shares that are a multiple of 16 columns (8 for `f64`), never more shares than such blocks; otherwise along `M`,
//! never more shares than rows. Each share is a task of the pool.
//!
//! Every share writes its rows and columns of `C` in place, as the original's threads do through `C` and its leading
//! dimension: a share of columns is not contiguous in `C`, so each task gets its region of `C`
//! ([`crate::inplace::split_regions`]).

use std::ops::Range;

use super::{Element, Gemm, GemmError, PackedGemm, Transpose};
use crate::inplace::{Region, StridedMut, split_regions};
use crate::parallel::{Parallel, maximum_thread_count, partition_work, try_simple_parallel};
use crate::platform::FloatKernel;

/// Multiplications of a product per thread it asks for (`MLAS_SGEMM_THREAD_COMPLEXITY`, the same for `f64`).
const THREAD_COMPLEXITY: f64 = 65_536.0;

/// How a batch of products is split over the threads (`MlasGemmBatch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchSplit {
    /// Tasks of each product.
    pub threads_per_gemm: usize,
    /// Shares of rows of each product.
    pub count_m: usize,
    /// Shares of columns of each product.
    pub count_n: usize,
}

impl BatchSplit {
    /// The tasks of a batch of `batch` products.
    #[must_use]
    pub fn tasks(&self, batch: usize) -> usize {
        self.threads_per_gemm * batch
    }
}

/// The split of a batch of `batch` products of `m × n × k` over a pool of `max_threads` threads.
#[must_use]
pub fn batch_split<T: Element>(
    (m, n, k): (usize, usize, usize),
    batch: usize,
    max_threads: usize,
) -> BatchSplit {
    let complexity = m as f64 * n as f64 * k as f64;
    // The cast saturates, as the original's conversion of a large work.
    let mut target = (complexity / THREAD_COMPLEXITY) as usize + 1;
    if let Some(platform) = T::PLATFORM_THREADS
        && complexity >= THREAD_COMPLEXITY * platform as f64
    {
        target = platform;
    }
    let target = target.min(max_threads.max(1));
    let per_gemm = target.div_ceil(batch.max(1));
    if n > m {
        let per_gemm = per_gemm.min(n.div_ceil(T::THREAD_ALIGN_N)).max(1);
        BatchSplit { threads_per_gemm: per_gemm, count_m: 1, count_n: per_gemm }
    } else {
        let per_gemm = per_gemm.min(m).max(1);
        BatchSplit { threads_per_gemm: per_gemm, count_m: per_gemm, count_n: 1 }
    }
}

/// A product of a batch: its shape, the check of its operands and the run of one share.
trait Product<T>: Sync {
    fn shape(&self) -> (usize, usize, usize);
    fn check(&self, c: &[T], ldc: usize) -> Result<(), GemmError>;
    /// Rows `rows` and columns `columns` of the product into the region `c` of `C`, which holds them.
    fn run_share(
        &self,
        kernel: FloatKernel,
        rows: Range<usize>,
        columns: Range<usize>,
        c: StridedMut<'_, T>,
    ) -> Result<(), GemmError>;
}

/// The first element of row `row` of a stored `op(X)` with leading dimension `ld`.
fn row_offset(trans: Transpose, row: usize, ld: usize) -> usize {
    match trans {
        Transpose::No => row * ld,
        Transpose::Yes => row,
    }
}

impl<T: Element + Sync> Product<T> for Gemm<'_, T> {
    fn shape(&self) -> (usize, usize, usize) {
        (self.m, self.n, self.k)
    }

    fn check(&self, c: &[T], ldc: usize) -> Result<(), GemmError> {
        Gemm::check(self, c, ldc)
    }

    fn run_share(
        &self,
        kernel: FloatKernel,
        rows: Range<usize>,
        columns: Range<usize>,
        c: StridedMut<'_, T>,
    ) -> Result<(), GemmError> {
        let b_first = match self.trans_b {
            Transpose::No => columns.start,
            Transpose::Yes => columns.start * self.ldb,
        };
        let share = Gemm {
            m: rows.len(),
            n: columns.len(),
            a: &self.a[row_offset(self.trans_a, rows.start, self.lda)..],
            b: &self.b[b_first..],
            ..*self
        };
        share.run_strided(kernel, c)
    }
}

impl Product<f32> for PackedGemm<'_> {
    fn shape(&self) -> (usize, usize, usize) {
        (self.m, self.b.n, self.b.k)
    }

    fn check(&self, c: &[f32], ldc: usize) -> Result<(), GemmError> {
        PackedGemm::check(self, c, ldc)
    }

    fn run_share(
        &self,
        kernel: FloatKernel,
        rows: Range<usize>,
        columns: Range<usize>,
        c: StridedMut<'_, f32>,
    ) -> Result<(), GemmError> {
        let share = PackedGemm {
            m: rows.len(),
            a: &self.a[row_offset(self.trans_a, rows.start, self.lda)..],
            ..*self
        };
        share.check_operands()?;
        // `c` is the region of this share, `rows × columns`, cut from the checked `C` by `run_batch`.
        share.run_columns(kernel, c, columns);
        Ok(())
    }
}

/// Runs the batch: product `i` into `outputs[i]`, with leading dimension `ldc`.
fn run_batch<T: Element + Send + Sync, P: Product<T>>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    products: &[P],
    outputs: Vec<&mut [T]>,
    ldc: usize,
) -> Result<(), GemmError> {
    let Some(first) = products.first() else {
        return if outputs.is_empty() { Ok(()) } else { Err(GemmError::BatchShape) };
    };
    let (m, n, k) = first.shape();
    if outputs.len() != products.len() || products.iter().any(|p| p.shape() != (m, n, k)) {
        return Err(GemmError::BatchShape);
    }
    for (product, c) in products.iter().zip(&outputs) {
        product.check(c, ldc)?;
    }
    if m == 0 || n == 0 {
        return Ok(());
    }
    let split = batch_split::<T>((m, n, k), products.len(), maximum_thread_count(parallel));
    let shares = shares::<T>(split, m, n);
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
    for (product, c) in products.iter().zip(outputs) {
        // The shares were checked against `C` with the product; a refusal here is a defect of this module.
        let views = split_regions(c, &regions).map_err(|_| GemmError::ShortC)?;
        for ((rows, columns), view) in shares.iter().zip(views) {
            let (rows, columns) = (rows.clone(), columns.clone());
            let mut view = Some(view);
            tasks.push(move || match view.take() {
                Some(view) => product.run_share(kernel, rows.clone(), columns.clone(), view),
                None => Ok(()),
            });
        }
    }
    try_simple_parallel(parallel, tasks)
}

/// The rows and columns of each share of one product of `m × n`: shares of rows, or of columns a multiple of
/// `THREAD_ALIGN_N` (`MlasGemmBatch`).
fn shares<T: Element>(split: BatchSplit, m: usize, n: usize) -> Vec<(Range<usize>, Range<usize>)> {
    if split.count_n == 1 {
        return (0..split.count_m)
            .map(|share| (partition_work(share, split.count_m, m), 0..n))
            .collect();
    }
    let blocked_n = n.div_ceil(T::THREAD_ALIGN_N);
    (0..split.count_n)
        .map(|share| {
            let blocks = partition_work(share, split.count_n, blocked_n);
            let start = (blocks.start * T::THREAD_ALIGN_N).min(n);
            (0..m, start..(blocks.end * T::THREAD_ALIGN_N).min(n))
        })
        .collect()
}

/// Runs a batch of products of one shape, product `i` into `outputs[i]` with leading dimension `ldc`, split over the
/// threads of `parallel` as [`batch_split`] gives (`MlasGemmBatch`).
///
/// # Errors
///
/// [`GemmError::BatchShape`] when the products differ in shape or in number from the outputs, and the errors of
/// [`Gemm::run`] for an operand too short; no output is then touched.
pub fn gemm_batch<T: Element + Send + Sync>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    products: &[Gemm<'_, T>],
    outputs: Vec<&mut [T]>,
    ldc: usize,
) -> Result<(), GemmError> {
    run_batch(parallel, kernel, products, outputs, ldc)
}

/// [`gemm_batch`] for products with `B` packed beforehand.
///
/// # Errors
///
/// Those of [`gemm_batch`].
pub fn packed_gemm_batch(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    products: &[PackedGemm<'_>],
    outputs: Vec<&mut [f32]>,
    ldc: usize,
) -> Result<(), GemmError> {
    run_batch(parallel, kernel, products, outputs, ldc)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "batch_tests.rs"]
mod tests;
