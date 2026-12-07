// Origin: 1554aa0b046c3c02734613ef8ab1105bd55449f7d76116d342d17e1c630cb523
// Origin: aa95926873218bc2b0fbd73190a3debf861a57e297bb7536a1b2f98207306c20
// Origin: b642ff2fea9edc0bc612649490e37f575226ae2454cc8eb365c3bec9562edf18
//! Floating-point matrix multiplication (026 FR-081), from the original's `sgemm` and `dgemm`:
//! `C = alpha · op(A) · op(B) + beta · C`, with `op` the transposition each operand asks for.
//!
//! A product checks its operands against its shape before any kernel runs: each leading dimension at least the row
//! it steps over, and each slice long enough for the last row it reads or writes ([`GemmError`]).
//!
//! As the original, a product steps through `B` in slices of columns and of rows, copies each slice into panels
//! ([`pack`]), multiplies `C` by `beta` first when `beta` is neither 0 nor 1, and calls the kernel of
//! [`FloatKernel`] on the rows of `A` until all are done ([`kernels`]); a transposed `A` goes first through a buffer of
//! 12 rows. When `B` is small in one direction the slices grow in the other, so that the panels keep their size. A
//! product without `K` only multiplies `C` by `beta`. An `f32` `B` can be packed once ([`PackedB`]) and used by many
//! products. [`Gemm::run`] and [`PackedGemm::run`] run on the thread that calls them; [`gemm_batch`] and
//! [`packed_gemm_batch`] split a batch over the threads of the caller's [`Parallel`](crate::parallel::Parallel) as the
//! original's `MlasGemmBatch` does ([`batch_split`]). A product of one row takes the original's kernels
//! of one row where it has them, without packing `B` ([`single_row`]); a transposed `B` is packed with the block
//! copies of the instruction set where the original has them. [`PackedB`] packs with the portable copy, which gives
//! the same panels.

use std::fmt;
use std::ops::{Add, Mul, Range, Sub};

use crate::inplace::StridedMut;
use crate::platform::FloatKernel;

mod batch;
mod kernels;
mod pack;
mod single_row;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

pub use batch::{BatchSplit, batch_split, gemm_batch, packed_gemm_batch};

/// The rows of a transposed `A` copied at once (`MLAS_SGEMM_TRANSA_ROWS`).
const TRANSA_ROWS: usize = 12;
/// The smallest slice of columns when the slices of rows grow.
const MIN_STRIDE_N: usize = 16;

/// Whether an operand is used as stored or transposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transpose {
    /// As stored, row after row.
    No,
    /// Transposed: the stored rows are its columns.
    Yes,
}

/// Why a product was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GemmError {
    /// A leading dimension is shorter than the row it steps over.
    LeadingDimension,
    /// `A` ends before its last row.
    ShortA,
    /// `B` ends before its last row.
    ShortB,
    /// `C` ends before its last row.
    ShortC,
    /// The shape does not fit in the address space.
    TooLarge,
    /// A product of a batch has another shape than the first, or the batch has another number of outputs.
    BatchShape,
}

impl fmt::Display for GemmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            GemmError::LeadingDimension => "a leading dimension is shorter than its row",
            GemmError::ShortA => "matrix A ends before its last row",
            GemmError::ShortB => "matrix B ends before its last row",
            GemmError::ShortC => "matrix C ends before its last row",
            GemmError::TooLarge => "the shape of the product does not fit in memory",
            GemmError::BatchShape => {
                "the products of a batch differ in shape or in number from their outputs"
            }
        })
    }
}

impl std::error::Error for GemmError {}

mod sealed {
    /// The slices of each type (`MLAS_SGEMM_STRIDEN` and the rest) and its kernels; outside the crate it cannot be
    /// named, so only `f32` and `f64` are elements.
    pub trait Sealed: super::kernels::KernelElement {
        /// Columns of one slice of `B`.
        const STRIDE_N: usize;
        /// Rows of one slice of `B`.
        const STRIDE_K: usize;
        /// The columns a thread's share of a product is a multiple of (`MLAS_SGEMM_STRIDEN_THREAD_ALIGN`).
        const THREAD_ALIGN_N: usize;
        /// The threads of the platform that cap a large product before the pool's (`MaximumThreadCount` of the
        /// platform in `dgemm.cpp`), none for `sgemm.cpp`.
        const PLATFORM_THREADS: Option<usize>;
    }

    impl Sealed for f32 {
        const STRIDE_N: usize = 128;
        const STRIDE_K: usize = 128;
        const THREAD_ALIGN_N: usize = 16;
        const PLATFORM_THREADS: Option<usize> = None;
    }

    impl Sealed for f64 {
        const STRIDE_N: usize = 64;
        const STRIDE_K: usize = 128;
        const THREAD_ALIGN_N: usize = 8;
        const PLATFORM_THREADS: Option<usize> = Some(16);
    }
}

/// The element types of the products: `f32` (`sgemm`) and `f64` (`dgemm`).
pub trait Element:
    sealed::Sealed
    + Copy
    + Default
    + fmt::Debug
    + PartialEq
    + PartialOrd
    + Add<Output = Self>
    + Sub<Output = Self>
    + Mul<Output = Self>
    + From<f32>
    + 'static
{
    /// The unit roundoff of the type, half the distance from 1 to the next value: 2⁻²⁴ and 2⁻⁵³.
    const UNIT_ROUNDOFF: f64;

    /// The nearest value of the type.
    fn from_f64(x: f64) -> Self;

    /// The value as an `f64`, exact for both types.
    fn to_f64(self) -> f64;
}

impl Element for f32 {
    const UNIT_ROUNDOFF: f64 = 1.0 / (1u64 << 24) as f64;

    fn from_f64(x: f64) -> f32 {
        x as f32
    }

    fn to_f64(self) -> f64 {
        f64::from(self)
    }
}

impl Element for f64 {
    const UNIT_ROUNDOFF: f64 = 1.0 / (1u64 << 53) as f64;

    fn from_f64(x: f64) -> f64 {
        x
    }

    fn to_f64(self) -> f64 {
        self
    }
}

/// One product `C = alpha · op(A) · op(B) + beta · C`, with `op(A)` of `m × k` and `op(B)` of `k × n`.
#[derive(Clone, Copy, Debug)]
pub struct Gemm<'a, T> {
    /// The transposition of `A`.
    pub trans_a: Transpose,
    /// The transposition of `B`.
    pub trans_b: Transpose,
    /// Rows of `op(A)` and of `C`.
    pub m: usize,
    /// Columns of `op(B)` and of `C`.
    pub n: usize,
    /// Columns of `op(A)` and rows of `op(B)`.
    pub k: usize,
    /// The multiplier of the product.
    pub alpha: T,
    /// Matrix `A` as stored.
    pub a: &'a [T],
    /// The distance between two stored rows of `A`.
    pub lda: usize,
    /// Matrix `B` as stored.
    pub b: &'a [T],
    /// The distance between two stored rows of `B`.
    pub ldb: usize,
    /// The multiplier of `C` before the product is added.
    pub beta: T,
}

/// The elements a matrix of `rows × cols` stored with leading dimension `ld` spans, or the error of the operand.
fn span(rows: usize, cols: usize, ld: usize) -> Result<usize, GemmError> {
    if ld < cols {
        return Err(GemmError::LeadingDimension);
    }
    if rows == 0 || cols == 0 {
        return Ok(0);
    }
    (rows - 1).checked_mul(ld).and_then(|x| x.checked_add(cols)).ok_or(GemmError::TooLarge)
}

/// Checks that `x` holds the stored `op(X)` of `rows × cols`.
fn check<T>(
    x: &[T],
    trans: Transpose,
    (rows, cols): (usize, usize),
    ld: usize,
    short: GemmError,
) -> Result<(), GemmError> {
    let (stored_rows, stored_cols) = match trans {
        Transpose::No => (rows, cols),
        Transpose::Yes => (cols, rows),
    };
    if span(stored_rows, stored_cols, ld)? > x.len() {
        return Err(short);
    }
    Ok(())
}

/// The view of `C` of `rows × cols` with leading dimension `ldc`, checked before against the shape.
fn view<T>(
    c: &mut [T],
    rows: usize,
    cols: usize,
    ldc: usize,
) -> Result<StridedMut<'_, T>, GemmError> {
    StridedMut::new(c, rows, cols, ldc).map_err(|_| GemmError::ShortC)
}

impl<T: Element> Gemm<'_, T> {
    /// Checks `A` and `B` against the shape.
    fn check_operands(&self) -> Result<(), GemmError> {
        check(self.a, self.trans_a, (self.m, self.k), self.lda, GemmError::ShortA)?;
        check(self.b, self.trans_b, (self.k, self.n), self.ldb, GemmError::ShortB)
    }

    /// Checks the operands and `C` against the shape.
    ///
    /// # Errors
    ///
    /// [`GemmError`] if a leading dimension or a slice is too short.
    fn check(&self, c: &[T], ldc: usize) -> Result<(), GemmError> {
        self.check_operands()?;
        check(c, Transpose::No, (self.m, self.n), ldc, GemmError::ShortC)
    }

    /// Runs the product on `C` of `m × n` with leading dimension `ldc`, with `kernel`.
    ///
    /// # Errors
    ///
    /// [`GemmError`] if a leading dimension or a slice is too short for the shape; `C` is then untouched.
    pub fn run(&self, kernel: FloatKernel, c: &mut [T], ldc: usize) -> Result<(), GemmError> {
        self.check(c, ldc)?;
        self.run_strided(kernel, view(c, self.m, self.n, ldc)?)
    }

    /// Runs the product on the region `c` of an output, written in place: its rows and columns are those of `C`.
    ///
    /// # Errors
    ///
    /// [`GemmError`] if a leading dimension or a slice of `A` or `B` is too short, or `c` is smaller than `m × n`;
    /// `C` is then untouched.
    pub fn run_strided(
        &self,
        kernel: FloatKernel,
        mut c: StridedMut<'_, T>,
    ) -> Result<(), GemmError> {
        self.check_operands()?;
        let (m, n, k) = (self.m, self.n, self.k);
        if m == 0 || n == 0 {
            return Ok(());
        }
        if c.rows() < m || c.cols() < n {
            return Err(GemmError::ShortC);
        }
        if k == 0 {
            pack::multiply_beta(&mut c, m, n, self.beta);
            return Ok(());
        }
        if single_row::run(self, kernel, &mut c) {
            return Ok(());
        }
        // Grow the slice of columns when K is small, or the slice of rows when N is small, but not the rows when the
        // buffer of a transposed A holds them.
        let (mut stride_n, mut stride_k) = (T::STRIDE_N, T::STRIDE_K);
        if n >= k {
            while stride_k / 2 >= k {
                stride_n *= 2;
                stride_k /= 2;
            }
        } else if self.trans_a == Transpose::No {
            while stride_n > MIN_STRIDE_N && stride_n / 2 >= n {
                stride_k *= 2;
                stride_n /= 2;
            }
        }
        let mut panels = vec![T::default(); T::STRIDE_N * T::STRIDE_K];
        let mut panel_a = transposed_a_buffer::<T>(self.trans_a, stride_k);
        let rows =
            Rows { kernel, trans_a: self.trans_a, a: self.a, lda: self.lda, m, alpha: self.alpha };
        for n0 in (0..n).step_by(stride_n) {
            let count_n = (n - n0).min(stride_n);
            let mut c_cols = c.sub(0..m, n0..n0 + count_n);
            if self.beta != T::from(0.0) && self.beta != T::from(1.0) {
                pack::multiply_beta(&mut c_cols, m, count_n, self.beta);
            }
            let mut zero_mode = self.beta == T::from(0.0);
            for k0 in (0..k).step_by(stride_k) {
                let count_k = (k - k0).min(stride_k);
                match self.trans_b {
                    Transpose::No => {
                        pack::copy_pack_b(
                            &mut panels,
                            &self.b[n0 + k0 * self.ldb..],
                            self.ldb,
                            count_n,
                            count_k,
                        );
                    }
                    Transpose::Yes => {
                        <T as kernels::KernelElement>::transpose_pack_b(
                            kernel.choice(),
                            &mut panels,
                            &self.b[k0 + n0 * self.ldb..],
                            self.ldb,
                            count_n,
                            count_k,
                        );
                    }
                }
                let slice = Slice { panels: &panels, k0, count_k, count_n, zero_mode };
                rows.run(&slice, c_cols.reborrow(), &mut panel_a);
                zero_mode = false;
            }
        }
        Ok(())
    }
}

/// The buffer of the rows of a transposed `A`, empty when `A` is not transposed.
fn transposed_a_buffer<T: Element>(trans_a: Transpose, stride_k: usize) -> Vec<T> {
    match trans_a {
        Transpose::No => Vec::new(),
        Transpose::Yes => vec![T::default(); TRANSA_ROWS * stride_k],
    }
}

/// What stays the same along one product: the kernel, `A` and `alpha`.
struct Rows<'a, T> {
    kernel: FloatKernel,
    trans_a: Transpose,
    a: &'a [T],
    lda: usize,
    m: usize,
    alpha: T,
}

/// One slice of `B` in panels: rows `k0..k0 + count_k` of `op(B)`, `count_n` columns.
struct Slice<'a, T> {
    panels: &'a [T],
    k0: usize,
    count_k: usize,
    count_n: usize,
    zero_mode: bool,
}

impl<T: Element> Rows<'_, T> {
    /// Every row of `A` against the slice, into `c` (which starts at the slice's first column).
    fn run(&self, slice: &Slice<'_, T>, mut c: StridedMut<'_, T>, panel_a: &mut [T]) {
        match self.trans_a {
            Transpose::No => {
                let a = (&self.a[slice.k0..], self.lda);
                kernel_loop(self.kernel, self.args(slice, a, c, self.m));
            }
            Transpose::Yes => {
                let mut r0 = 0;
                while r0 < self.m {
                    let rows = (self.m - r0).min(TRANSA_ROWS);
                    let a = &self.a[slice.k0 * self.lda + r0..];
                    pack::transpose_a(panel_a, a, self.lda, rows, slice.count_k);
                    let panel = (&panel_a[..rows * slice.count_k], slice.count_k);
                    let cols = c.cols();
                    let part = c.sub(r0..r0 + rows, 0..cols);
                    kernel_loop(self.kernel, self.args(slice, panel, part, rows));
                    r0 += rows;
                }
            }
        }
    }

    /// The kernel's operands for `m` rows of `a` against the slice, into `c`.
    fn args<'b>(
        &self,
        slice: &Slice<'b, T>,
        (a, lda): (&'b [T], usize),
        c: StridedMut<'b, T>,
        m: usize,
    ) -> kernels::KernelArgs<'b, T> {
        kernels::KernelArgs {
            a,
            lda,
            b: slice.panels,
            c,
            m,
            n: slice.count_n,
            k: slice.count_k,
            alpha: self.alpha,
            zero_mode: slice.zero_mode,
        }
    }
}

/// Calls the kernel on the rows of `args` until all are done (`MlasSgemmKernelLoop`).
fn kernel_loop<T: Element>(kernel: FloatKernel, args: kernels::KernelArgs<'_, T>) {
    let kernels::KernelArgs { a, lda, b, mut c, m, n, k, alpha, zero_mode } = args;
    let mut r = 0;
    while r < m {
        let cols = c.cols();
        let step = kernels::KernelArgs {
            a: &a[r * lda..],
            lda,
            b,
            c: c.sub(r..m, 0..cols),
            m: m - r,
            n,
            k,
            alpha,
            zero_mode,
        };
        r += kernels::run(kernel.choice(), step);
    }
}

/// Columns of one slice of a packed `B` (`MLAS_SGEMM_PACKED_STRIDEN`).
const PACKED_STRIDE_N: usize = 128;
/// Rows of one slice of a packed `B` (`MLAS_SGEMM_PACKED_STRIDEK`).
const PACKED_STRIDE_K: usize = 256;

/// Matrix `B` of an `f32` product packed beforehand in the kernels' panels, for a weight used by many products: each
/// slice of [`PACKED_STRIDE_K`] rows holds the panels of every column, the columns rounded up to whole panels.
#[derive(Clone, Debug)]
pub struct PackedB {
    data: Vec<f32>,
    aligned_n: usize,
    n: usize,
    k: usize,
}

impl PackedB {
    /// Packs `op(B)` of `k × n`, stored with leading dimension `ldb`.
    ///
    /// # Errors
    ///
    /// [`GemmError`] if `ldb` or `b` is too short for the shape.
    pub fn new(
        trans_b: Transpose,
        n: usize,
        k: usize,
        b: &[f32],
        ldb: usize,
    ) -> Result<PackedB, GemmError> {
        check(b, trans_b, (k, n), ldb, GemmError::ShortB)?;
        let aligned_n = n.div_ceil(pack::panel::<f32>()) * pack::panel::<f32>();
        let len = aligned_n.checked_mul(k).ok_or(GemmError::TooLarge)?;
        let mut data = vec![0.0; len];
        if n > 0 {
            for k0 in (0..k).step_by(PACKED_STRIDE_K) {
                let count_k = (k - k0).min(PACKED_STRIDE_K);
                let dst = &mut data[aligned_n * k0..];
                match trans_b {
                    Transpose::No => pack::copy_pack_b(dst, &b[k0 * ldb..], ldb, n, count_k),
                    Transpose::Yes => pack::transpose_pack_b(dst, &b[k0..], ldb, n, count_k),
                }
            }
        }
        Ok(PackedB { data, aligned_n, n, k })
    }

    /// Columns of `op(B)`.
    #[must_use]
    pub fn n(&self) -> usize {
        self.n
    }

    /// Rows of `op(B)`.
    #[must_use]
    pub fn k(&self) -> usize {
        self.k
    }

    /// The bytes of its panels.
    #[must_use]
    pub fn size_in_bytes(&self) -> usize {
        self.data.len() * size_of::<f32>()
    }

    /// Its panels as bytes, [`PackedB::size_in_bytes`] of them.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        crate::plain::bytes_of(&self.data)
    }

    /// The bytes an `op(B)` of `k × n` takes once packed, the same with every kernel: a panel is as wide as the widest
    /// register. `None` past the address space.
    #[must_use]
    pub fn bytes_for(n: usize, k: usize) -> Option<usize> {
        let aligned_n = n.div_ceil(pack::panel::<f32>()).checked_mul(pack::panel::<f32>())?;
        aligned_n.checked_mul(k)?.checked_mul(size_of::<f32>())
    }
}

/// One `f32` product with `B` packed beforehand: `C = alpha · op(A) · B + beta · C`.
#[derive(Clone, Copy, Debug)]
pub struct PackedGemm<'a> {
    /// The transposition of `A`.
    pub trans_a: Transpose,
    /// Rows of `op(A)` and of `C`.
    pub m: usize,
    /// The multiplier of the product.
    pub alpha: f32,
    /// Matrix `A` as stored, `op(A)` of `m × k` with the `k` of `b`.
    pub a: &'a [f32],
    /// The distance between two stored rows of `A`.
    pub lda: usize,
    /// Matrix `B`, packed.
    pub b: &'a PackedB,
    /// The multiplier of `C` before the product is added.
    pub beta: f32,
}

impl PackedGemm<'_> {
    /// Runs the product on `C` of `m × n` with leading dimension `ldc`, with `kernel`.
    ///
    /// # Errors
    ///
    /// [`GemmError`] if a leading dimension or a slice is too short for the shape; `C` is then untouched.
    pub fn run(&self, kernel: FloatKernel, c: &mut [f32], ldc: usize) -> Result<(), GemmError> {
        self.check(c, ldc)?;
        self.run_columns(kernel, view(c, self.m, self.b.n, ldc)?, 0..self.b.n);
        Ok(())
    }

    /// Checks `A` against the shape.
    fn check_operands(&self) -> Result<(), GemmError> {
        check(self.a, self.trans_a, (self.m, self.b.k), self.lda, GemmError::ShortA)
    }

    /// Checks `A` and `C` against the shape.
    fn check(&self, c: &[f32], ldc: usize) -> Result<(), GemmError> {
        self.check_operands()?;
        check(c, Transpose::No, (self.m, self.b.n), ldc, GemmError::ShortC)
    }

    /// The columns `columns` of the product into the region `c`, whose first column is the first of `columns`, as
    /// the original's `MlasSgemmPackedOperation` with its start and count of columns; `A` was checked against the
    /// shape and `c` holds `m` rows of the columns.
    fn run_columns(&self, kernel: FloatKernel, mut c: StridedMut<'_, f32>, columns: Range<usize>) {
        let (m, k) = (self.m, self.b.k);
        if m == 0 || columns.is_empty() {
            return;
        }
        if k == 0 {
            pack::multiply_beta(&mut c, m, columns.len(), self.beta);
            return;
        }
        let mut panel_a = transposed_a_buffer::<f32>(self.trans_a, PACKED_STRIDE_K);
        let rows =
            Rows { kernel, trans_a: self.trans_a, a: self.a, lda: self.lda, m, alpha: self.alpha };
        for n0 in columns.clone().step_by(PACKED_STRIDE_N) {
            let count_n = (columns.end - n0).min(PACKED_STRIDE_N);
            let first = n0 - columns.start;
            let mut c_cols = c.sub(0..m, first..first + count_n);
            if self.beta != 0.0 && self.beta != 1.0 {
                pack::multiply_beta(&mut c_cols, m, count_n, self.beta);
            }
            let mut zero_mode = self.beta == 0.0;
            for k0 in (0..k).step_by(PACKED_STRIDE_K) {
                let count_k = (k - k0).min(PACKED_STRIDE_K);
                let panels = &self.b.data[self.b.aligned_n * k0 + count_k * n0..];
                let slice = Slice { panels, k0, count_k, count_n, zero_mode };
                rows.run(&slice, c_cols.reborrow(), &mut panel_a);
                zero_mode = false;
            }
        }
    }
}
