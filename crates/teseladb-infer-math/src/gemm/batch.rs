//! A batch of products of one shape split over the threads of the caller's pool, as the original's `MlasGemmBatch`
//! (`sgemm.cpp`, and `dgemm.cpp` for `f64`) splits it.
//!
//! The work of one product, `M · N · K`, asks for one thread per 65,536 multiplications and one more, no more than the
//! pool has (for `f64`, no more than the platform's 16 either). Those threads are shared among the products of the
//! batch, rounded up, so each product gets at least one. A product with more columns than rows is cut along `N` in
//! shares that are a multiple of 16 columns (8 for `f64`), never more shares than such blocks; otherwise along `M`,
//! never more shares than rows. Each share is a task of the pool.
//!
//! A share of rows writes its stretch of `C` directly. A share of columns is not contiguous in `C`: it computes into a
//! buffer of its own, filled first from `C` when `beta` reads it, and the buffer is copied into `C` once every task
//! is done.

use std::ops::Range;

use super::{Element, Gemm, GemmError, PackedGemm, Transpose, check};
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
    /// Rows `rows` and columns `columns` of the product into `C`, whose first element is that of the share.
    fn run_share(
        &self,
        kernel: FloatKernel,
        rows: Range<usize>,
        columns: Range<usize>,
        c: &mut [T],
        ldc: usize,
    ) -> Result<(), GemmError>;
    /// Whether the share reads `C` before it writes it.
    fn reads_c(&self) -> bool;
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
        c: &mut [T],
        ldc: usize,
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
        share.run(kernel, c, ldc)
    }

    fn reads_c(&self) -> bool {
        self.beta != T::from(0.0)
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
        c: &mut [f32],
        ldc: usize,
    ) -> Result<(), GemmError> {
        let share = PackedGemm {
            m: rows.len(),
            a: &self.a[row_offset(self.trans_a, rows.start, self.lda)..],
            ..*self
        };
        check(c, Transpose::No, (rows.len(), columns.len()), ldc, GemmError::ShortC)?;
        share.run_columns(kernel, c, ldc, columns);
        Ok(())
    }

    fn reads_c(&self) -> bool {
        self.beta != 0.0
    }
}

/// A share of columns of one product: its rows and columns, and the buffer it computes into.
struct ColumnShare<T> {
    product: usize,
    columns: Range<usize>,
    buffer: Vec<T>,
}

/// Runs the batch: product `i` into `outputs[i]`, with leading dimension `ldc`.
fn run_batch<T: Element + Send + Sync, P: Product<T>>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    products: &[P],
    mut outputs: Vec<&mut [T]>,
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
    if split.count_n == 1 {
        let mut tasks = Vec::with_capacity(split.tasks(products.len()));
        for (product, c) in products.iter().zip(outputs.iter_mut()) {
            let mut rest: &mut [T] = c;
            for share in 0..split.count_m {
                let rows = partition_work(share, split.count_m, m);
                let len = if share + 1 == split.count_m { rest.len() } else { rows.len() * ldc };
                let (stretch, tail) = std::mem::take(&mut rest).split_at_mut(len);
                rest = tail;
                tasks.push(move || product.run_share(kernel, rows.clone(), 0..n, stretch, ldc));
            }
        }
        return try_simple_parallel(parallel, tasks);
    }
    let blocked_n = n.div_ceil(T::THREAD_ALIGN_N);
    let mut shares: Vec<ColumnShare<T>> = Vec::with_capacity(split.tasks(products.len()));
    for (index, c) in outputs.iter().enumerate() {
        for share in 0..split.count_n {
            let blocks = partition_work(share, split.count_n, blocked_n);
            let start = (blocks.start * T::THREAD_ALIGN_N).min(n);
            let columns = start..(blocks.end * T::THREAD_ALIGN_N).min(n);
            let mut buffer = vec![T::default(); m * columns.len()];
            if products[index].reads_c() {
                for (row, out) in buffer.chunks_exact_mut(columns.len()).enumerate() {
                    out.copy_from_slice(&c[row * ldc + columns.start..row * ldc + columns.end]);
                }
            }
            shares.push(ColumnShare { product: index, columns, buffer });
        }
    }
    let tasks: Vec<_> = shares
        .iter_mut()
        .map(|share| {
            let product = &products[share.product];
            move || {
                let width = share.columns.len();
                product.run_share(kernel, 0..m, share.columns.clone(), &mut share.buffer, width)
            }
        })
        .collect();
    try_simple_parallel(parallel, tasks)?;
    for share in &shares {
        let c = &mut outputs[share.product];
        let width = share.columns.len();
        for (row, values) in share.buffer.chunks_exact(width).enumerate() {
            c[row * ldc + share.columns.start..row * ldc + share.columns.end]
                .copy_from_slice(values);
        }
    }
    Ok(())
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
#[path = "batch_tests.rs"]
mod tests;
