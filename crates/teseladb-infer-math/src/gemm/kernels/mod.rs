// Origin: a8d82283c2f89e18d08bd3fb66ed87e3e3a4fb200cc3a8397fb3fbe3755f17d0
// Origin: 376b2b339b4951b82aa1b91090e1b83531a0ef4af430c4b029bd4a55f5afa4c7
// Origin: aec67ca66f620967f3961a4de72ada4562aab5e6a0e7c34f164c9dc87df6be0e
//! The kernels of the floating-point products (D-151), each with the scalar one beside it, under Miri in the gates
//! (`scripts/miri-infer.sh`).
//!
//! A kernel multiplies a few rows of `A` by a slice of `B` packed in panels ([`super::pack`]) and writes or adds the
//! result times `alpha` into the same rows of `C`; it returns how many rows it took, and the product calls it again
//! for the rest. Each instruction set takes the rows and columns of the original's kernel at a time: SSE2 2 rows of
//! one panel, AVX 4, FMA3 6, AVX-512F 12 rows of two panels, NEON 4 rows of one panel. Every kernel keeps its sums in
//! registers along the whole slice of `K` and rounds each product into its sum (fused with FMA3, AVX-512F and NEON,
//! as the original), so on whole numbers all give the same bits; on fractions they stay within the bound of R4 from
//! the scalar one (`super::tests`).
//!
//! `unsafe` here (D-151 of the architecture decisions): the calls of the kernels, which are functions of their target
//! feature reading and writing through raw pointers. [`run`] checks before any call that the slices hold every row,
//! panel and column the kernel can touch, and only a [`FloatKernel`](crate::platform::FloatKernel) the CPU has reaches
//! it. The loads and stores of each kernel are in its file, with their reasons.
#![allow(unsafe_code)]

use super::pack::{packed_len, panel};
use crate::inplace::StridedMut;
use crate::platform::FloatChoice;

/// What one call of a kernel works on: the first rows of `a` (`k` elements each, `lda` apart), the panels of `b` (`k`
/// rows, covering `n` columns), and the first rows of `c` (`n` elements each, its leading dimension apart).
pub(crate) struct KernelArgs<'a, T> {
    pub a: &'a [T],
    pub lda: usize,
    pub b: &'a [T],
    pub c: StridedMut<'a, T>,
    pub m: usize,
    pub n: usize,
    pub k: usize,
    pub alpha: T,
    /// Whether `C` is overwritten (`true`) or added to.
    pub zero_mode: bool,
}

/// The same as [`KernelArgs`] in raw pointers, for the kernels of an instruction set.
#[derive(Clone, Copy)]
pub struct Raw<T> {
    a: *const T,
    lda: usize,
    b: *const T,
    c: *mut T,
    ldc: usize,
    m: usize,
    n: usize,
    k: usize,
    alpha: T,
    zero_mode: bool,
}

/// The kernel of a product of one row (`MlasSgemmOperation` of the original), or `None` for the kernels of many rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SingleRowKernel {
    /// The kernels of many rows.
    None,
    /// `MlasSgemmKernelM1Avx`: `B` not transposed.
    #[cfg(target_arch = "x86_64")]
    AvxM1,
    /// `MlasSgemmKernelM1TransposeBAvx`: `B` transposed.
    #[cfg(target_arch = "x86_64")]
    AvxM1TransposeB,
    /// `MlasGemvFloatKernel` in NEON: `B` not transposed.
    #[cfg(target_arch = "aarch64")]
    NeonGemv,
}

/// What a kernel of one row works on: `c[..n] = a[..k] · op(B)` (plus `c` unless `zero_mode`), `B` stored with
/// leading dimension `ldb` as `k × n` or, for [`SingleRowKernel::AvxM1TransposeB`], as `n × k`.
pub struct SingleRowArgs<'a, T> {
    pub a: &'a [T],
    pub b: &'a [T],
    pub ldb: usize,
    pub c: &'a mut [T],
    pub k: usize,
    pub n: usize,
    /// Whether `C` is overwritten (`true`) or added to.
    pub zero_mode: bool,
}

/// The element types and their kernels.
pub trait KernelElement:
    Copy + Default + std::ops::Add<Output = Self> + std::ops::Mul<Output = Self>
{
    /// Runs the kernel of `choice` on `args`, whose bounds [`run`] checked.
    ///
    /// # Safety
    ///
    /// The slices of `args` hold what [`run`] checks, and the CPU has the instructions of `choice`.
    unsafe fn simd(choice: FloatChoice, raw: Raw<Self>) -> usize;

    /// The kernel of one row of `choice` for a `B` with transposition `trans_b`; `swapped` when the product is one
    /// column whose operands were swapped. Only `f32` has such kernels in the original.
    fn single_row_kernel(
        _choice: FloatChoice,
        _trans_b: super::Transpose,
        _swapped: bool,
    ) -> SingleRowKernel {
        SingleRowKernel::None
    }

    /// Runs a kernel of one row that [`KernelElement::single_row_kernel`] returned for this type.
    ///
    /// # Panics
    ///
    /// Always for a type without such kernels: the products never call it so.
    fn run_single_row(_kernel: SingleRowKernel, _args: SingleRowArgs<'_, Self>) {
        unreachable!("a kernel of one row for a type without one")
    }

    /// Copies the transposition of `cols × rows` of `b` into panels at the start of `d`, as
    /// [`super::pack::transpose_pack_b`], with the block copies of `choice` where the original has them.
    fn transpose_pack_b(
        _choice: FloatChoice,
        d: &mut [Self],
        b: &[Self],
        ldb: usize,
        cols: usize,
        rows: usize,
    ) {
        super::pack::transpose_pack_b(d, b, ldb, cols, rows);
    }
}

/// Checks the bounds of a kernel of one row: `a` holds `k` elements, `c` holds `n`, `b` holds `k × n` (or `n × k`
/// when `transposed`) with leading dimension `ldb`.
///
/// # Panics
///
/// If `k` or `n` is 0 or a slice is too short: the products never call it so.
fn check_single_row<T>(args: &SingleRowArgs<'_, T>, transposed: bool) {
    let (k, n, ldb) = (args.k, args.n, args.ldb);
    assert!(k > 0 && n > 0, "a kernel call without work");
    assert!(args.a.len() >= k && args.c.len() >= n, "vector A or C shorter than its shape");
    let (rows, cols) = if transposed { (n, k) } else { (k, n) };
    assert!(
        ldb >= cols && args.b.len() >= (rows - 1) * ldb + cols,
        "matrix B shorter than its rows"
    );
}

/// Runs the kernel of `choice` on the rows of `args`, after checking that the slices hold everything it can touch,
/// and returns the rows it took (at least one).
///
/// # Panics
///
/// If `m`, `n` or `k` is 0, or a slice or leading dimension is shorter than the shape: the products never call it so.
pub(crate) fn run<T: KernelElement>(choice: FloatChoice, args: KernelArgs<'_, T>) -> usize {
    let (m, n, k) = (args.m, args.n, args.k);
    assert!(m > 0 && n > 0 && k > 0, "a kernel call without work");
    assert!(
        args.lda >= k && args.a.len() >= (m - 1) * args.lda + k,
        "matrix A shorter than its rows"
    );
    assert!(args.b.len() >= packed_len::<T>(n, k), "matrix B shorter than its panels");
    assert!(args.c.rows() >= m && args.c.cols() >= n, "matrix C shorter than its rows");
    if choice == FloatChoice::Scalar {
        return scalar(args);
    }
    let KernelArgs { a, lda, b, mut c, alpha, zero_mode, .. } = args;
    let raw = Raw {
        a: a.as_ptr(),
        lda,
        b: b.as_ptr(),
        c: c.as_mut_ptr(),
        ldc: c.ld(),
        m,
        n,
        k,
        alpha,
        zero_mode,
    };
    // SAFETY: the assertions above are the bounds every kernel relies on (each reads at most `m` rows of `k` elements of
    // `a`, the panels of `n` columns and `k` rows of `b`, and writes at most `m` rows of `n` elements of `c`, rows the
    // view lends to this call alone, `ld` apart, with `ld ≥ n` when `m > 1` as every view checks), and a
    // `FloatChoice` other than `Scalar` comes only from a `FloatKernel` built after detecting its instructions.
    unsafe { T::simd(choice, raw) }
}

/// The scalar kernel: every row at once, one sum per output in the order of `K`, as the original's portable one.
fn scalar<T: KernelElement>(args: KernelArgs<'_, T>) -> usize {
    let KernelArgs { a, lda, b, mut c, m, n, k, alpha, zero_mode } = args;
    let p = panel::<T>();
    for r in 0..m {
        let row = &a[r * lda..r * lda + k];
        for (col, cell) in c.row_mut(r)[..n].iter_mut().enumerate() {
            let panel_start = col / p * p * k + col % p;
            let mut sum = T::default();
            for (kk, x) in row.iter().enumerate() {
                sum = sum + *x * b[panel_start + kk * p];
            }
            *cell = if zero_mode { sum * alpha } else { sum * alpha + *cell };
        }
    }
    m
}

impl KernelElement for f32 {
    unsafe fn simd(choice: FloatChoice, raw: Raw<f32>) -> usize {
        // SAFETY: the caller's contract, passed on to the kernel of `choice`: bounds checked by `run`, instructions
        // detected.
        unsafe {
            match choice {
                FloatChoice::Scalar => unreachable!("the scalar kernel runs in safe code"),
                #[cfg(target_arch = "aarch64")]
                FloatChoice::Neon => neon::f32k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Sse2 => sse2::f32k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Avx => avx::f32k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Fma3 => fma3::f32k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Avx512F => avx512f::f32k::kernel(raw),
            }
        }
    }

    fn single_row_kernel(
        choice: FloatChoice,
        trans_b: super::Transpose,
        swapped: bool,
    ) -> SingleRowKernel {
        // The original swaps the operands of one column only on x86_64.
        if swapped && cfg!(target_arch = "aarch64") {
            return SingleRowKernel::None;
        }
        match (choice, trans_b) {
            #[cfg(target_arch = "x86_64")]
            (FloatChoice::Avx | FloatChoice::Fma3 | FloatChoice::Avx512F, super::Transpose::No) => {
                SingleRowKernel::AvxM1
            }
            #[cfg(target_arch = "x86_64")]
            (
                FloatChoice::Avx | FloatChoice::Fma3 | FloatChoice::Avx512F,
                super::Transpose::Yes,
            ) => SingleRowKernel::AvxM1TransposeB,
            #[cfg(target_arch = "aarch64")]
            (FloatChoice::Neon, super::Transpose::No) => SingleRowKernel::NeonGemv,
            _ => SingleRowKernel::None,
        }
    }

    fn run_single_row(kernel: SingleRowKernel, args: SingleRowArgs<'_, f32>) {
        match kernel {
            SingleRowKernel::None => unreachable!("the kernels of many rows run elsewhere"),
            #[cfg(target_arch = "x86_64")]
            SingleRowKernel::AvxM1 => {
                check_single_row(&args, false);
                // SAFETY: bounds checked just above; `AvxM1` comes only from a kernel choice of AVX or above, built
                // after detecting AVX.
                unsafe { single_row_avx::m1(args) };
            }
            #[cfg(target_arch = "x86_64")]
            SingleRowKernel::AvxM1TransposeB => {
                check_single_row(&args, true);
                // SAFETY: as for `AvxM1`, with `B` stored `n × k`.
                unsafe { single_row_avx::m1_transpose_b(args) };
            }
            #[cfg(target_arch = "aarch64")]
            SingleRowKernel::NeonGemv => {
                check_single_row(&args, false);
                // SAFETY: bounds checked just above; NEON is part of every aarch64 target.
                unsafe { gemv_neon::gemv(args) };
            }
        }
    }

    fn transpose_pack_b(
        choice: FloatChoice,
        d: &mut [f32],
        b: &[f32],
        ldb: usize,
        cols: usize,
        rows: usize,
    ) {
        #[cfg(target_arch = "x86_64")]
        if choice != FloatChoice::Scalar {
            pack_x86::transpose_pack_b(choice, d, b, ldb, cols, rows);
            return;
        }
        let _ = choice;
        super::pack::transpose_pack_b(d, b, ldb, cols, rows);
    }
}

impl KernelElement for f64 {
    unsafe fn simd(choice: FloatChoice, raw: Raw<f64>) -> usize {
        // SAFETY: the caller's contract, passed on to the kernel of `choice`: bounds checked by `run`, instructions
        // detected.
        unsafe {
            match choice {
                FloatChoice::Scalar => unreachable!("the scalar kernel runs in safe code"),
                #[cfg(target_arch = "aarch64")]
                FloatChoice::Neon => neon::f64k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Sse2 => sse2::f64k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Avx => avx::f64k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Fma3 => fma3::f64k::kernel(raw),
                #[cfg(target_arch = "x86_64")]
                FloatChoice::Avx512F => avx512f::f64k::kernel(raw),
            }
        }
    }
}

/// Writes the kernel of one instruction set from its vector operations, which the invoking module defines with its
/// target feature: `zero()`, `splat(x)`, `load(p)`, `store(p, v)`, `madd(acc, a, b)` (`acc + a·b`), `scale(v, alpha)`
/// and `scale_add(v, alpha, c)` (`v·alpha + c`).
///
/// `lanes` elements fit in a vector, `vectors` vectors make the columns of one call and `rows` lists the row counts
/// the kernel takes, the largest first. The columns of one call span one panel or two (`vectors · lanes` is the
/// panel or twice it); the last call of a row block takes only the panels that exist.
macro_rules! float_kernel {
    (
        feature = $feature:literal,
        elem = $t:ty,
        vector = $v:ty,
        lanes = $w:literal,
        vectors = $nv:literal,
        rows = [$($r:literal),+ $(,)?]
    ) => {
        use super::super::Raw;

        const PANEL: usize = $crate::gemm::pack::panel::<$t>();

        /// Runs as many rows as the kernel takes at once on the panels, and returns how many it took.
        ///
        /// # Safety
        ///
        /// `raw` holds `m ≥ 1` rows of `k ≥ 1` elements of `A` (`lda` apart), the panels of `n ≥ 1` columns and `k`
        /// rows of `B`, and `m` rows of `n` elements of `C` (`ldc` apart); the CPU has the instructions of
        /// the feature.
        #[target_feature(enable = $feature)]
        pub(in super::super) unsafe fn kernel(raw: Raw<$t>) -> usize {
            let rows = [$($r),+].into_iter().find(|&r| r <= raw.m).unwrap_or(1);
            match rows {
                // SAFETY: the caller's contract; `r ≤ m` rows.
                $($r => unsafe { rows_block::<$r>(raw) },)+
                _ => unreachable!("a row count of the list"),
            }
        }

        /// The columns of `R` rows, one block of panels after another.
        ///
        /// # Safety
        ///
        /// As [`kernel`], with `R ≤ m`.
        #[target_feature(enable = $feature)]
        unsafe fn rows_block<const R: usize>(raw: Raw<$t>) -> usize {
            let panel_stride = raw.k * PANEL;
            let mut col = 0;
            while col < raw.n {
                let left = raw.n - col;
                let at = Raw {
                    // SAFETY: `col` is a whole number of panels before the last panel of `b`, and before `n` in each
                    // row of `c`.
                    b: unsafe { raw.b.add(col / PANEL * panel_stride) },
                    // SAFETY: as above.
                    c: unsafe { raw.c.add(col) },
                    n: left,
                    ..raw
                };
                if left > $nv * $w - PANEL {
                    // SAFETY: every panel of the block exists, since its last one starts before `n`.
                    unsafe { block::<R, $nv>(at) };
                    col += $nv * $w;
                } else {
                    // SAFETY: the block's first panel exists.
                    unsafe { block::<R, { PANEL / $w }>(at) };
                    col += PANEL;
                }
            }
            R
        }

        /// `R` rows by the `NV` vectors of columns at the start of `raw.b` and `raw.c`, of which `min(n, NV · lanes)`
        /// are written.
        ///
        /// # Safety
        ///
        /// `raw.b` starts the panels of the block and they all exist (`k` rows each); the rest as [`kernel`].
        #[target_feature(enable = $feature)]
        unsafe fn block<const R: usize, const NV: usize>(raw: Raw<$t>) {
            let panel_stride = raw.k * PANEL;
            let mut acc: [[$v; NV]; R] = [[zero(); NV]; R];
            for kk in 0..raw.k {
                let mut bv: [$v; NV] = [zero(); NV];
                for (j, v) in bv.iter_mut().enumerate() {
                    let offset = (j * $w / PANEL) * panel_stride + kk * PANEL + (j * $w) % PANEL;
                    // SAFETY: row `kk < k` of a panel of the block, `lanes` elements inside its `PANEL`.
                    *v = unsafe { load(raw.b.add(offset)) };
                }
                for (r, row) in acc.iter_mut().enumerate() {
                    // SAFETY: element `kk < k` of row `r < R ≤ m` of `A`.
                    let s = splat(unsafe { *raw.a.add(r * raw.lda + kk) });
                    for (x, b) in row.iter_mut().zip(&bv) {
                        *x = madd(*x, s, *b);
                    }
                }
            }
            let cols = raw.n.min(NV * $w);
            let alpha = raw.alpha;
            for (r, row) in acc.iter().enumerate() {
                for (j, x) in row.iter().enumerate() {
                    let first = j * $w;
                    if first >= cols {
                        break;
                    }
                    let count = (cols - first).min($w);
                    // SAFETY: column `first < n` of row `r < m` of `C`.
                    let cp = unsafe { raw.c.add(r * raw.ldc + first) };
                    if count == $w {
                        // SAFETY: the `lanes` columns from `first` are before `n`.
                        let out = if raw.zero_mode { scale(*x, alpha) } else { scale_add(*x, alpha, unsafe { load(cp) }) };
                        // SAFETY: as the load.
                        unsafe { store(cp, out) };
                    } else {
                        let mut tmp = [<$t>::default(); $w];
                        if !raw.zero_mode {
                            // SAFETY: the `count` columns from `first` are before `n`; `tmp` holds `lanes ≥ count`.
                            unsafe { std::ptr::copy_nonoverlapping(cp, tmp.as_mut_ptr(), count) };
                        }
                        // SAFETY: `tmp` holds one vector.
                        let out = if raw.zero_mode { scale(*x, alpha) } else { scale_add(*x, alpha, unsafe { load(tmp.as_ptr()) }) };
                        // SAFETY: as above.
                        unsafe { store(tmp.as_mut_ptr(), out) };
                        // SAFETY: as the first copy, the other way.
                        unsafe { std::ptr::copy_nonoverlapping(tmp.as_ptr(), cp, count) };
                    }
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
mod avx;
#[cfg(target_arch = "x86_64")]
mod avx512f;
#[cfg(target_arch = "x86_64")]
mod fma3;
#[cfg(target_arch = "aarch64")]
mod gemv_neon;
#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "x86_64")]
mod pack_x86;
#[cfg(target_arch = "x86_64")]
mod single_row_avx;
#[cfg(target_arch = "x86_64")]
mod sse2;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
