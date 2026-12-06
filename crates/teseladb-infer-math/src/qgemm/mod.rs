// Origin: db59b5283754d7e323a96d8f4014c4e2c3ba78e892062185091fe66e378c821c
// Origin: de474fd9cb3ba38ab02c9f6d97400038d719f63e80d7d2dd583bca03f7ed81da
// Origin: dfc15fa6bcf789f3f7e4382cf22309dcf85c52da4bf82accc35cacacdedc1a6f
// Origin: bced0f4cc8a691de3856aa6b90fb50b4634e0c892e92b6f22ac223c7f7339d0e
//! Quantized matrix multiplication (026 FR-081), from the original's `qgemm`: 8-bit `A` and `B`, each unsigned or
//! signed with its zero point, and 32-bit sums, `C[m][n] = Σₖ (A[m][k] - zero point of A) · (B[k][n] - zero point
//! of B)`, with one zero point of `B` or one per column. [`scale_bias_output`] turns `C` into `f32` with a scale and a
//! bias, as the original's output processor.
//!
//! A product checks its operands against its shape before any kernel runs ([`QGemmError`]). As the original, it
//! copies `B` into panels and `A` into rows ([`pack`]), each with the sum of its rows or columns, runs the kernel of
//! [`QuantKernel`] on 4 rows by 16 columns at a time ([`kernels`], [`scalar`]), and takes the zero points out with
//! `Σ a·b - zb · Σa - za · Σb + K · za · zb`; the sums wrap in 32 bits as the original's. `B` can be packed once for
//! one kernel and one sign of `A` ([`PackedQuantB`]) and used by many products. The original splits a large product
//! among threads and its depth in slices; here a product runs on the thread that calls it with its whole depth, and the
//! executor's parallel trait (T280) splits the work above it.

use std::fmt;

pub(crate) mod kernel;
mod kernels;
mod pack;
mod scalar;
pub mod symm;
#[cfg(test)]
mod tests;

use kernel::Path;
pub use kernel::QuantKernel;
use pack::{GROUP_BYTES, PANEL, ROWS, padded_k, to_sign, value};

/// Why a product was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QGemmError {
    /// A leading dimension is shorter than the row it steps over.
    LeadingDimension,
    /// `A` ends before its last row.
    ShortA,
    /// `B` ends before its last row.
    ShortB,
    /// `C` (or the output) ends before its last row.
    ShortC,
    /// Fewer zero points of `B`, scales or biases than columns.
    ShortZeroPoints,
    /// A packed `B` of another kernel, sign of `A` or shape.
    PackedMismatch,
    /// The shape does not fit in the address space.
    TooLarge,
    /// The symmetric product has no kernels for these signs on this CPU.
    Unsupported,
}

impl fmt::Display for QGemmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            QGemmError::LeadingDimension => "a leading dimension is shorter than its row",
            QGemmError::ShortA => "matrix A ends before its last row",
            QGemmError::ShortB => "matrix B ends before its last row",
            QGemmError::ShortC => "matrix C ends before its last row",
            QGemmError::ShortZeroPoints => "fewer zero points, scales or biases than columns",
            QGemmError::PackedMismatch => "the packed B is for another kernel, sign of A or shape",
            QGemmError::TooLarge => "the shape of the product does not fit in memory",
            QGemmError::Unsupported => "the symmetric product has no kernels for these signs here",
        })
    }
}

impl std::error::Error for QGemmError {}

/// One 8-bit matrix as stored: rows `ld` bytes apart, each byte unsigned or signed.
#[derive(Clone, Copy, Debug)]
pub struct QuantOperand<'a> {
    /// The bytes.
    pub data: &'a [u8],
    /// The distance between two rows.
    pub ld: usize,
    /// Whether the bytes are `i8` (`true`) or `u8`.
    pub signed: bool,
}

/// The zero point of `B`: one for the whole matrix or one per column, as bytes of the sign of `B`.
#[derive(Clone, Copy, Debug)]
pub enum ZeroPointB<'a> {
    /// One for the whole matrix.
    Tensor(u8),
    /// One per column.
    Column(&'a [u8]),
}

/// Matrix `B` of a product, as stored or packed beforehand.
#[derive(Clone, Copy, Debug)]
pub enum QuantB<'a> {
    /// As stored, `k × n`.
    Plain(QuantOperand<'a>),
    /// Packed by [`PackedQuantB::new`].
    Packed(&'a PackedQuantB),
}

/// One product `C = (A - za) · (B - zb)` with `A` of `m × k` and `B` of `k × n`.
#[derive(Clone, Copy, Debug)]
pub struct QGemm<'a> {
    /// Rows of `A` and of `C`.
    pub m: usize,
    /// Columns of `B` and of `C`.
    pub n: usize,
    /// Columns of `A` and rows of `B`.
    pub k: usize,
    /// Matrix `A`.
    pub a: QuantOperand<'a>,
    /// The zero point of `A`, a byte of its sign.
    pub zero_point_a: u8,
    /// Matrix `B`.
    pub b: QuantB<'a>,
    /// The zero point of `B`.
    pub zero_point_b: ZeroPointB<'a>,
}

/// Checks that `x` holds `rows × cols` with leading dimension `ld`.
fn check(
    len: usize,
    (rows, cols): (usize, usize),
    ld: usize,
    short: QGemmError,
) -> Result<(), QGemmError> {
    if ld < cols {
        return Err(QGemmError::LeadingDimension);
    }
    if rows == 0 || cols == 0 {
        return Ok(());
    }
    let span =
        (rows - 1).checked_mul(ld).and_then(|x| x.checked_add(cols)).ok_or(QGemmError::TooLarge)?;
    if span > len {
        return Err(short);
    }
    Ok(())
}

/// Matrix `B` packed for one kernel and one sign of `A`: its panels in the signs of the kernel and the sum of each
/// column.
#[derive(Clone, Debug)]
pub struct PackedQuantB {
    kernel: QuantKernel,
    a_signed: bool,
    b_signed: bool,
    n: usize,
    k: usize,
    panels: Vec<u8>,
    sums: Vec<i32>,
}

impl PackedQuantB {
    /// Packs `B` of `k × n` for products with `kernel` and an `A` of sign `a_signed`.
    ///
    /// # Errors
    ///
    /// [`QGemmError`] if the leading dimension or the bytes of `b` are too short for the shape.
    pub fn new(
        kernel: QuantKernel,
        a_signed: bool,
        n: usize,
        k: usize,
        b: QuantOperand<'_>,
    ) -> Result<PackedQuantB, QGemmError> {
        check(b.data.len(), (k, n), b.ld, QGemmError::ShortB)?;
        padded_k(k).checked_mul(n.div_ceil(PANEL) * PANEL).ok_or(QGemmError::TooLarge)?;
        let to = domain(kernel.path(a_signed, b.signed), a_signed, b.signed).1;
        let (panels, sums) = pack::pack_b(b.data, b.ld, (n, k), (b.signed, to));
        Ok(PackedQuantB { kernel, a_signed, b_signed: b.signed, n, k, panels, sums })
    }

    /// The bytes it holds: its panels and the sum of each column.
    #[must_use]
    pub fn size_in_bytes(&self) -> usize {
        self.panels.len() + self.sums.len() * size_of::<i32>()
    }

    /// Its panels and its sums as bytes, [`PackedQuantB::size_in_bytes`] of them in all.
    #[must_use]
    pub fn buffers(&self) -> [&[u8]; 2] {
        [&self.panels, crate::plain::bytes_of(&self.sums)]
    }

    /// The bytes a `B` of `k × n` takes once packed, the same with every kernel: the panels have one layout for all of
    /// them. `None` past the address space.
    #[must_use]
    pub fn bytes_for(n: usize, k: usize) -> Option<usize> {
        let panel_len = (padded_k(k) / 4).checked_mul(GROUP_BYTES)?;
        n.div_ceil(PANEL).checked_mul(panel_len)?.checked_add(n.checked_mul(size_of::<i32>())?)
    }
}

/// The signs the kernel of `path` takes, `(A, B)`.
fn domain(path: Path, a_signed: bool, b_signed: bool) -> (bool, bool) {
    path.domain().unwrap_or((a_signed, b_signed))
}

impl QGemm<'_> {
    /// Runs the product on `C` of `m × n` with leading dimension `ldc`, with `kernel`.
    ///
    /// # Errors
    ///
    /// [`QGemmError`] if a leading dimension, a slice or the zero points are too short for the shape, or a packed `B`
    /// is for another kernel, sign of `A` or shape; `C` is then untouched.
    pub fn run(&self, kernel: QuantKernel, c: &mut [i32], ldc: usize) -> Result<(), QGemmError> {
        let (m, n, k) = (self.m, self.n, self.k);
        check(self.a.data.len(), (m, k), self.a.ld, QGemmError::ShortA)?;
        let b_signed = match self.b {
            QuantB::Plain(b) => {
                check(b.data.len(), (k, n), b.ld, QGemmError::ShortB)?;
                b.signed
            }
            QuantB::Packed(p) => {
                if p.kernel != kernel || p.a_signed != self.a.signed || p.n != n || p.k != k {
                    return Err(QGemmError::PackedMismatch);
                }
                p.b_signed
            }
        };
        check(c.len(), (m, n), ldc, QGemmError::ShortC)?;
        if let ZeroPointB::Column(z) = self.zero_point_b
            && z.len() < n
        {
            return Err(QGemmError::ShortZeroPoints);
        }
        if m == 0 || n == 0 {
            return Ok(());
        }
        if k == 0 {
            for row in c.chunks_mut(ldc).take(m) {
                row[..n].fill(0);
            }
            return Ok(());
        }
        let path = kernel.path(self.a.signed, b_signed);
        let (to_a, to_b) = domain(path, self.a.signed, b_signed);
        let owned;
        let (panels, col_sums) = match self.b {
            QuantB::Plain(b) => {
                owned = pack::pack_b(b.data, b.ld, (n, k), (b_signed, to_b));
                (&owned.0[..], &owned.1[..])
            }
            QuantB::Packed(p) => (&p.panels[..], &p.sums[..]),
        };
        let (rows, row_sums) = pack::pack_a(self.a.data, self.a.ld, (m, k), (self.a.signed, to_a));
        let za = value(to_sign(self.zero_point_a, self.a.signed, to_a), to_a);
        let zb: Vec<i32> = (0..n)
            .map(|j| {
                let z = match self.zero_point_b {
                    ZeroPointB::Tensor(z) => z,
                    ZeroPointB::Column(z) => z[j],
                };
                value(to_sign(z, b_signed, to_b), to_b)
            })
            .collect();
        let sums = Sums { rows: &row_sums, cols: col_sums, za, zb: &zb, k: k as i32 };
        let kp = padded_k(k);
        let panel_len = kp / 4 * GROUP_BYTES;
        let mut raw = [0i32; ROWS * PANEL];
        for (rb, a_block) in rows.chunks_exact(ROWS * kp).enumerate() {
            for (p, panel) in panels.chunks_exact(panel_len).enumerate() {
                match path {
                    Path::Scalar => scalar::raw(a_block, kp, panel, (to_a, to_b), &mut raw),
                    simd => kernels::run(simd, a_block, kp, panel, &mut raw),
                }
                sums.write(&raw, (rb * ROWS, p * PANEL), (m, n), c, ldc);
            }
        }
        Ok(())
    }
}

/// The sums that take the zero points out of the raw products, in the signs of the kernel.
struct Sums<'a> {
    rows: &'a [i32],
    cols: &'a [i32],
    za: i32,
    zb: &'a [i32],
    k: i32,
}

impl Sums<'_> {
    /// Writes the outputs of one call of a kernel, at row `r0` and column `c0`, that fall inside `m × n`.
    fn write(
        &self,
        raw: &[i32; ROWS * PANEL],
        (r0, c0): (usize, usize),
        (m, n): (usize, usize),
        c: &mut [i32],
        ldc: usize,
    ) {
        for r in 0..ROWS.min(m - r0) {
            let row_sum = self.rows[r0 + r];
            let out = &mut c[(r0 + r) * ldc..];
            for j in 0..PANEL.min(n - c0) {
                let col = c0 + j;
                let zb = self.zb[col];
                out[col] = raw[r * PANEL + j]
                    .wrapping_sub(zb.wrapping_mul(row_sum))
                    .wrapping_sub(self.za.wrapping_mul(self.cols[col]))
                    .wrapping_add(self.k.wrapping_mul(self.za).wrapping_mul(zb));
            }
        }
    }
}

/// The scale of [`scale_bias_output`]: one for the whole matrix or one per column.
#[derive(Clone, Copy, Debug)]
pub enum OutputScale<'a> {
    /// One for the whole matrix.
    Tensor(f32),
    /// One per column.
    Column(&'a [f32]),
}

/// The original's output processor of scale and bias (`MLAS_QGEMM_SCALE_BIAS_OUTPUT_PROCESSOR`):
/// `out[m][n] = scale · C[m][n] + bias[n]`, in `f32`, for `C` of `m × n` with leading dimension `ldc`.
///
/// # Errors
///
/// [`QGemmError`] if a leading dimension or a slice is too short for the shape.
pub fn scale_bias_output(
    c: &[i32],
    ldc: usize,
    [m, n]: [usize; 2],
    scale: OutputScale<'_>,
    bias: Option<&[f32]>,
    out: &mut [f32],
    ldo: usize,
) -> Result<(), QGemmError> {
    check(c.len(), (m, n), ldc, QGemmError::ShortC)?;
    check(out.len(), (m, n), ldo, QGemmError::ShortC)?;
    let short_scale = matches!(scale, OutputScale::Column(s) if s.len() < n);
    if short_scale || bias.is_some_and(|b| b.len() < n) {
        return Err(QGemmError::ShortZeroPoints);
    }
    for r in 0..m {
        for col in 0..n {
            let s = match scale {
                OutputScale::Tensor(s) => s,
                OutputScale::Column(s) => s[col],
            };
            let mut v = s * c[r * ldc + col] as f32;
            if let Some(b) = bias {
                v += b[col];
            }
            out[r * ldo + col] = v;
        }
    }
    Ok(())
}
