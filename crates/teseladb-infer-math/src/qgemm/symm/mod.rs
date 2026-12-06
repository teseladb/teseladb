// Origin: db59b5283754d7e323a96d8f4014c4e2c3ba78e892062185091fe66e378c821c
// Origin: de474fd9cb3ba38ab02c9f6d97400038d719f63e80d7d2dd583bca03f7ed81da
// Origin: b642ff2fea9edc0bc612649490e37f575226ae2454cc8eb365c3bec9562edf18
// Origin: 93f4874452958eedbc6a532031b93c8fb572d39afe101436f04dbd79a0fb0d73
// Origin: 8ae8a0a069f74348727c5f4bed8818a068e00553c1f56bf3d7cef0643194a4ac
//! The symmetric quantized product (026 FR-081), from the original's `MlasSymmQgemmBatch`, `MlasSymmQgemmPackB` and
//! `MlasSymmQgemmPackBSize` (`qgemm.cpp`, `qgemm.h`): a signed 8-bit `A` with its zero point by a signed 8-bit `B`
//! whose zero point is 0, packed beforehand, into 32-bit sums `C[m][n] = Σₖ (A[m][k] - zero point of A) · B[k][n]`.
//! The packing keeps the sum of each column of `B` multiplied by `-zero point of A`, and each kernel starts from it.
//!
//! As the original, only aarch64 has kernels ([`SymmQgemm::new`] gives `None` elsewhere and
//! [`symm_pack_b_size`] 0), only for a signed `A`, and the platform picks them as it fills `SymmQgemmDispatch`: NEON,
//! or `SDOT` when the CPU has the dot instructions, with the kernel that loads `B` 64 bits at a time on the cores with
//! narrow loads ([`kernels`]). The NEON kernel adds pairs of products in 16 bits that wrap; `SDOT` is exact. Under
//! Miri there are none: Miri does not run those instructions.
//!
//! [`SymmQgemm::batch`] runs every product of a batch whole on the calling thread (the original's call without a
//! thread pool). [`SymmQgemm::batch_parallel`] splits the batch as the original does with a pool ([`SymmSplit`]) and
//! hands the tasks to the caller's runner, the executor's parallel trait (T280). The original's kernels read up to 15
//! bytes past the last row of `A`; here the rows whose packed depth passes the end of `A` are copied with zeros first,
//! which the packed `B` multiplies by its zeros.
//!
//! `unsafe`: the kernels take raw addresses, as the original's, and the tasks of a split write their own ranges of
//! `C` through one; the operation checks every slice against the shape before the first call.
#![allow(unsafe_code)]

use super::kernel::QuantChoice;
use super::{QGemmError, QuantKernel, check};

#[cfg(target_arch = "aarch64")]
mod kernels;
#[cfg(test)]
mod tests;

/// The columns of a task are a multiple of this (`MLAS_QGEMM_STRIDEN_THREAD_ALIGN`), and so are the packed columns.
const STRIDEN_THREAD_ALIGN: usize = 16;
/// The alignment the size of a packed buffer is rounded to (`MlasGetPreferredBufferAlignment` on aarch64).
const PREFERRED_BUFFER_ALIGNMENT: usize = 64;
/// The work of one thread (`MLAS_QGEMM_THREAD_COMPLEXITY`).
const THREAD_COMPLEXITY: f64 = 65_536.0;

/// The original's bench cases of the symmetric product (`bench_symm_qgemm.cpp`, aarch64 only): `M`, `N`, `K`, batch
/// and threads, each run with `A` signed and a zero point of 29.
pub const BENCH_CASES: [[usize; 5]; 21] = [
    [512, 32128, 768, 1, 1],
    [512, 32128, 768, 1, 4],
    [512, 32128, 768, 1, 6],
    [512, 3072, 768, 1, 1],
    [512, 3072, 768, 1, 4],
    [512, 3072, 768, 1, 6],
    [512, 768, 3072, 1, 1],
    [512, 768, 3072, 1, 4],
    [512, 768, 3072, 1, 6],
    [512, 768, 768, 1, 1],
    [512, 768, 768, 1, 4],
    [512, 768, 768, 1, 6],
    [512, 64, 512, 1, 1],
    [512, 64, 512, 1, 4],
    [512, 64, 512, 1, 6],
    [512, 512, 64, 12, 1],
    [512, 512, 64, 12, 4],
    [512, 512, 64, 12, 6],
    [512, 64, 512, 12, 1],
    [512, 64, 512, 12, 4],
    [512, 64, 512, 12, 6],
];

/// The arguments of one call of a kernel (`MlasSymmQGemmKernel`), the interface of the kernels as the original's
/// assembly takes it. Only the crate calls the kernels; machines without kernels never build one of these.
#[derive(Clone, Copy, Debug)]
pub struct KernelArgs {
    /// The first row of `A`.
    pub a: *const u8,
    /// The packed `B` from the first column of the call.
    pub b: *const i8,
    /// The first element of `C` of the call.
    pub c: *mut i32,
    /// The packed steps of `K`.
    pub packed_count_k: usize,
    /// The rows left; the kernel handles some of them.
    pub count_m: usize,
    /// The columns of the call.
    pub count_n: usize,
    /// The distance between two rows of `C`.
    pub ldc: usize,
    /// The distance between two rows of `A`.
    pub lda: usize,
    /// The column sums from the first column of the call.
    pub column_sums: *const i32,
}

/// A kernel: it writes `C` for the rows it handles, which it returns (1 or more). Safety: each of `count_m.min(4)` rows
/// of `A` holds `packed_count_k · 16` bytes from `a`, `lda` apart; `b` the packed blocks of every column from it up to
/// the next multiple of 16; `column_sums` as many sums; each of those rows of `C` `count_n` elements from `c`, `ldc`
/// apart; and the CPU has the kernel's instructions.
pub type SymmKernel = unsafe fn(&KernelArgs) -> usize;

/// A packing of `B` into its panels and the sum of each column: `(b, ldb, (n, k), panels, sums)`.
pub(crate) type SymmPack = fn(&[i8], usize, (usize, usize), &mut [i8], &mut [i32]);

/// The kernels and sizes of one instruction set (`MLAS_SYMM_QGEMM_DISPATCH`).
#[derive(Debug)]
pub(crate) struct Dispatch {
    pub(crate) name: &'static str,
    /// The kernel of the cores with narrow loads (`LitOperation`).
    pub(crate) little: SymmKernel,
    /// The kernel of the other cores (`BigOperation`).
    pub(crate) big: SymmKernel,
    pub(crate) pack: SymmPack,
    /// The rows of a full call of the kernel.
    pub(crate) stride_m: usize,
    /// The values of `K` of one packed step.
    pub(crate) packed_k: usize,
}

/// The dispatch of a level, as the original's platform fills `SymmQgemmDispatch`.
fn dispatch_of(level: QuantChoice) -> Option<&'static Dispatch> {
    match level {
        QuantChoice::Scalar => None,
        #[cfg(target_arch = "aarch64")]
        _ if cfg!(miri) => None,
        #[cfg(target_arch = "aarch64")]
        QuantChoice::Neon => Some(&kernels::NEON),
        #[cfg(target_arch = "aarch64")]
        QuantChoice::Dot | QuantChoice::I8mm => Some(&kernels::SDOT),
        #[cfg(target_arch = "x86_64")]
        _ => None,
    }
}

/// `B` packed for the symmetric product of one dispatch (`MlasSymmQgemmPackB`).
#[derive(Clone, Debug)]
pub struct SymmPackedB {
    dispatch: &'static str,
    n: usize,
    k: usize,
    /// The sum of each column times `-zero point of A`, up to the next multiple of 16 columns.
    sums: Vec<i32>,
    panels: Vec<i8>,
}

impl SymmPackedB {
    /// The columns of `B`.
    #[must_use]
    pub fn n(&self) -> usize {
        self.n
    }

    /// The rows of `B`.
    #[must_use]
    pub fn k(&self) -> usize {
        self.k
    }

    /// The bytes the packed `B` keeps: its column sums and its panels.
    #[must_use]
    pub fn size_in_bytes(&self) -> usize {
        self.sums.len() * size_of::<i32>() + self.panels.len()
    }

    /// Its column sums and its panels as bytes, [`SymmPackedB::size_in_bytes`] of them in all.
    #[must_use]
    pub fn buffers(&self) -> [&[u8]; 2] {
        [crate::plain::bytes_of(&self.sums), crate::plain::bytes_of(&self.panels)]
    }
}

/// The shape of every product of a batch (`MLAS_GEMM_QUANT_SHAPE_PARAMS`, with both signs set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SymmShape {
    /// Rows of `A` and of `C`.
    pub m: usize,
    /// Columns of `B` and of `C`.
    pub n: usize,
    /// Columns of `A` and rows of `B`.
    pub k: usize,
}

/// One product of a batch (`MLAS_SYMM_QGEMM_DATA_PARAMS`).
#[derive(Debug)]
pub struct SymmQgemmData<'a> {
    /// `A`, signed bytes, rows `lda` apart.
    pub a: &'a [u8],
    /// The distance between two rows of `A`.
    pub lda: usize,
    /// `B` packed by [`SymmQgemm::pack_b`].
    pub b: &'a SymmPackedB,
    /// `C`, rows `ldc` apart.
    pub c: &'a mut [i32],
    /// The distance between two rows of `C`.
    pub ldc: usize,
}

/// One task of a split batch: a range of rows and one of columns of one product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SymmTask {
    /// The product of the batch.
    pub gemm: usize,
    /// The first row.
    pub m0: usize,
    /// The rows.
    pub mc: usize,
    /// The first column.
    pub n0: usize,
    /// The columns.
    pub nc: usize,
}

/// The original's split of a batch among the threads of a pool (`MlasSymmQgemmBatch`): the rows of each product in
/// slices of the kernel's rows, the columns in slices that are a multiple of 16, one task per slice of each product.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SymmSplit {
    shape: SymmShape,
    /// The rows of a task.
    pub stride_m: usize,
    /// The columns of a task.
    pub stride_n: usize,
    /// The slices of rows of a product.
    pub count_m: usize,
    /// The slices of columns of a product.
    pub count_n: usize,
    /// The tasks of one product.
    pub threads_per_gemm: usize,
    /// The products.
    pub batch: usize,
}

impl SymmSplit {
    /// The split of a batch of `batch` products of `shape` among at most `max_threads` threads, with kernels of
    /// `stride_m` rows. `shape.m`, `shape.n`, `batch` and `max_threads` are 1 or more.
    #[must_use]
    pub fn new(shape: SymmShape, batch: usize, max_threads: usize, stride_m: usize) -> SymmSplit {
        let complexity = shape.m as f64 * shape.n as f64 * shape.k as f64 * batch as f64;
        let target = ((complexity / THREAD_COMPLEXITY) as usize + 1).min(max_threads);
        let threads_per_gemm = (target / batch).max(1);
        let mut nc = shape.n;
        if max_threads > batch {
            // More than one thread per product.
            let blocked_m = shape.m.div_ceil(stride_m);
            let max_nc = (shape.n * blocked_m).div_ceil(threads_per_gemm);
            if max_nc < nc {
                nc = nc.min(nc.div_ceil(max_nc * STRIDEN_THREAD_ALIGN) * STRIDEN_THREAD_ALIGN);
            }
        }
        let count_m = shape.m.div_ceil(stride_m);
        let count_n = shape.n.div_ceil(nc);
        SymmSplit {
            shape,
            stride_m,
            stride_n: nc,
            count_m,
            count_n,
            threads_per_gemm: count_m * count_n,
            batch,
        }
    }

    /// The tasks of the whole batch.
    #[must_use]
    pub fn tasks(&self) -> usize {
        self.threads_per_gemm * self.batch
    }

    /// Task `tid`, below [`SymmSplit::tasks`].
    #[must_use]
    pub fn task(&self, tid: usize) -> SymmTask {
        let gemm = tid / self.threads_per_gemm;
        let block = tid % self.threads_per_gemm;
        let (id_n, id_m) = (block / self.count_m, block % self.count_m);
        let (m0, n0) = (id_m * self.stride_m, id_n * self.stride_n);
        SymmTask {
            gemm,
            m0,
            mc: (self.shape.m - m0).min(self.stride_m),
            n0,
            nc: (self.shape.n - n0).min(self.stride_n),
        }
    }
}

/// The bytes of `B` packed for the symmetric product of `kernel`, 0 if there is none for it (`MlasSymmQgemmPackBSize`).
#[must_use]
pub fn symm_pack_b_size(kernel: QuantKernel, n: usize, k: usize, a_signed: bool) -> usize {
    SymmQgemm::new(kernel).map_or(0, |s| s.pack_b_size(n, k, a_signed))
}

/// The symmetric product of one level of the CPU.
#[derive(Clone, Copy, Debug)]
pub struct SymmQgemm {
    dispatch: &'static Dispatch,
    /// Whether the core has narrow loads, when a test forces the answer; otherwise each call asks the current core.
    narrow_load_core: Option<bool>,
}

/// The pointers of one product a task writes through.
#[derive(Clone, Copy)]
struct RawData<'a> {
    a: &'a [u8],
    lda: usize,
    b: &'a SymmPackedB,
    c: *mut i32,
    ldc: usize,
}

/// A task of [`SymmQgemm::batch_parallel`]: its range of one product.
struct Task<'a> {
    data: RawData<'a>,
    task: SymmTask,
}

// SAFETY: a task writes only its own rows and columns of `C` (the split gives each task a range apart from the
// others'), and reads `A` and the packed `B` through shared references.
unsafe impl Send for Task<'_> {}

impl SymmQgemm {
    /// The symmetric product of this level, if the original has one (`GetMlasPlatform().SymmQgemmDispatch`).
    #[must_use]
    pub fn new(kernel: QuantKernel) -> Option<SymmQgemm> {
        dispatch_of(kernel.level()).map(|dispatch| SymmQgemm { dispatch, narrow_load_core: None })
    }

    /// The same kernels with the answer to whether the core has narrow loads forced, for the tests.
    #[must_use]
    pub fn on_narrow_load_core(self, narrow: bool) -> SymmQgemm {
        SymmQgemm { narrow_load_core: Some(narrow), ..self }
    }

    /// Whether a call takes the kernel of the cores with narrow loads (`IsCurrentCoreArmv8NarrowLd`).
    #[must_use]
    pub fn takes_narrow_load_kernel(&self) -> bool {
        self.narrow_load_core.unwrap_or_else(crate::platform::cores::is_current_core_narrow_load)
    }

    /// The name of the kernels.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.dispatch.name
    }

    /// The rows of one call of the kernel (`MlasSymmQgemmGetKernelOutputCnt`).
    #[must_use]
    pub fn kernel_output_count(&self) -> usize {
        self.dispatch.stride_m
    }

    /// The bytes of `B` packed for these kernels, 0 for an unsigned `A` (`MlasSymmQgemmPackBSize`): the sums of the
    /// columns rounded up to 16 and the panels of `K` rounded up to the packed step, rounded up to 64.
    #[must_use]
    pub fn pack_b_size(&self, n: usize, k: usize, a_signed: bool) -> usize {
        if !a_signed {
            return 0;
        }
        let aligned_n = n.div_ceil(STRIDEN_THREAD_ALIGN) * STRIDEN_THREAD_ALIGN;
        let aligned_k = k.div_ceil(self.dispatch.packed_k) * self.dispatch.packed_k;
        let bytes = aligned_n * 4 + aligned_n * aligned_k;
        bytes.div_ceil(PREFERRED_BUFFER_ALIGNMENT) * PREFERRED_BUFFER_ALIGNMENT
    }

    /// Packs `B` of `k × n`, rows `ldb` apart, for an `A` of zero point `zero_point_a` (`MlasSymmQgemmPackB`).
    ///
    /// # Errors
    ///
    /// [`QGemmError::Unsupported`] for an unsigned `A`, a short error when `b` is too short for the shape.
    pub fn pack_b(
        &self,
        (n, k): (usize, usize),
        b: &[i8],
        ldb: usize,
        a_signed: bool,
        zero_point_a: i32,
    ) -> Result<SymmPackedB, QGemmError> {
        if self.pack_b_size(n, k, a_signed) == 0 {
            return Err(QGemmError::Unsupported);
        }
        check(b.len(), (k, n), ldb, QGemmError::ShortB)?;
        let aligned_n = n.div_ceil(STRIDEN_THREAD_ALIGN) * STRIDEN_THREAD_ALIGN;
        let kp = k.div_ceil(self.dispatch.packed_k) * self.dispatch.packed_k;
        let mut panels = vec![0i8; aligned_n.checked_mul(kp).ok_or(QGemmError::TooLarge)?];
        let mut sums = vec![0i32; aligned_n];
        (self.dispatch.pack)(b, ldb, (n, k), &mut panels, &mut sums);
        let sums = sums.into_iter().map(|s| s.wrapping_mul(zero_point_a.wrapping_neg())).collect();
        Ok(SymmPackedB { dispatch: self.dispatch.name, n, k, sums, panels })
    }

    /// Checks one product of the batch against the shape.
    fn check_data(&self, s: SymmShape, d: &SymmQgemmData<'_>) -> Result<(), QGemmError> {
        if d.b.dispatch != self.dispatch.name || d.b.n != s.n || d.b.k != s.k {
            return Err(QGemmError::PackedMismatch);
        }
        check(d.a.len(), (s.m, s.k), d.lda, QGemmError::ShortA)?;
        check(d.c.len(), (s.m, s.n), d.ldc, QGemmError::ShortC)
    }

    /// Runs every product of the batch whole on the calling thread (`MlasSymmQgemmBatch` without a thread pool).
    ///
    /// # Errors
    ///
    /// [`QGemmError`] if a slice or a leading dimension is too short for the shape or a packed `B` is for another
    /// dispatch or shape; no `C` is written then.
    pub fn batch(&self, s: SymmShape, data: &mut [SymmQgemmData<'_>]) -> Result<(), QGemmError> {
        for d in data.iter() {
            self.check_data(s, d)?;
        }
        let little = self.takes_narrow_load_kernel();
        for d in data.iter_mut() {
            let raw = RawData { a: d.a, lda: d.lda, b: d.b, c: d.c.as_mut_ptr(), ldc: d.ldc };
            // SAFETY: the data was checked against the shape; `c` is borrowed for the whole call.
            unsafe { self.operation(little, s, raw, (0, s.m), (0, s.n)) };
        }
        Ok(())
    }

    /// Runs the batch split as the original does with a pool of `max_threads` threads ([`SymmSplit`]): `run` gets
    /// every task and returns when all of them are done.
    ///
    /// # Errors
    ///
    /// As [`SymmQgemm::batch`].
    pub fn batch_parallel(
        &self,
        s: SymmShape,
        data: &mut [SymmQgemmData<'_>],
        max_threads: usize,
        run: &dyn Fn(&mut [&mut (dyn FnMut() + Send)]),
    ) -> Result<(), QGemmError> {
        for d in data.iter() {
            self.check_data(s, d)?;
        }
        if s.m == 0 || s.n == 0 || data.is_empty() {
            return Ok(());
        }
        let split = SymmSplit::new(s, data.len(), max_threads.max(1), self.dispatch.stride_m);
        let raws: Vec<RawData<'_>> = data
            .iter_mut()
            .map(|d| RawData { a: d.a, lda: d.lda, b: d.b, c: d.c.as_mut_ptr(), ldc: d.ldc })
            .collect();
        let mut tasks: Vec<Task<'_>> = (0..split.tasks())
            .map(|tid| {
                let task = split.task(tid);
                Task { data: raws[task.gemm], task }
            })
            .collect();
        let mut closures: Vec<_> = tasks
            .iter_mut()
            .map(|t| {
                let this = *self;
                move || {
                    let little = this.takes_narrow_load_kernel();
                    let SymmTask { m0, mc, n0, nc, .. } = t.task;
                    // SAFETY: the data was checked against the shape; the task's rows and columns are its own.
                    unsafe { this.operation(little, s, t.data, (m0, mc), (n0, nc)) };
                }
            })
            .collect();
        let mut refs: Vec<&mut (dyn FnMut() + Send)> =
            closures.iter_mut().map(|c| c as &mut (dyn FnMut() + Send)).collect();
        run(&mut refs);
        Ok(())
    }

    /// One range of rows and columns of one product (`MlasSymmQGemmPackedOperation`).
    ///
    /// # Safety
    ///
    /// `d` was checked against `s`, `c` is valid for its rows, the ranges lie inside the shape, the first column is a
    /// multiple of 16 and no other thread writes them meanwhile.
    unsafe fn operation(
        &self,
        little: bool,
        s: SymmShape,
        d: RawData<'_>,
        (m0, mc): (usize, usize),
        (n0, nc): (usize, usize),
    ) {
        if mc == 0 || nc == 0 {
            return;
        }
        let c0 = d.c.wrapping_add(m0 * d.ldc + n0);
        if s.k == 0 {
            for r in 0..mc {
                for j in 0..nc {
                    // SAFETY: the caller's contract, inside the range.
                    unsafe { c0.add(r * d.ldc + j).write(0) };
                }
            }
            return;
        }
        let kernel = if little { self.dispatch.little } else { self.dispatch.big };
        let packed_count_k = s.k.div_ceil(self.dispatch.packed_k);
        let row_bytes = packed_count_k * self.dispatch.packed_k;
        let b = d.b.panels.as_ptr().wrapping_add(n0 * row_bytes);
        let sums = d.b.sums.as_ptr().wrapping_add(n0);
        let call = |a: *const u8, lda: usize, rows: usize, c: *mut i32| {
            let mut done = 0;
            while done < rows {
                let args = KernelArgs {
                    a: a.wrapping_add(done * lda),
                    b,
                    c: c.wrapping_add(done * d.ldc),
                    packed_count_k,
                    count_m: rows - done,
                    count_n: nc,
                    ldc: d.ldc,
                    lda,
                    column_sums: sums,
                };
                // SAFETY: the rows from `done` hold `row_bytes` bytes each (whole rows of `A`, or the padded copy),
                // the packed `B` and its sums cover the columns from `n0` up to the next multiple of 16, and the rows
                // of `C` the `nc` columns of the range; the dispatch was handed out for this CPU.
                done += unsafe { kernel(&args) };
            }
        };
        // The rows of `A` that hold their packed depth; the rest are copied with zeros after their `K` values.
        let fit = if d.a.len() < row_bytes { 0 } else { (d.a.len() - row_bytes) / d.lda + 1 };
        let split = fit.clamp(m0, m0 + mc);
        call(d.a.as_ptr().wrapping_add(m0 * d.lda), d.lda, split - m0, c0);
        let tail = m0 + mc - split;
        if tail > 0 {
            let mut padded = vec![0u8; tail * row_bytes];
            for (i, row) in padded.chunks_exact_mut(row_bytes).enumerate() {
                let at = (split + i) * d.lda;
                row[..s.k].copy_from_slice(&d.a[at..at + s.k]);
            }
            call(padded.as_ptr(), row_bytes, tail, c0.wrapping_add((split - m0) * d.ldc));
        }
    }
}
