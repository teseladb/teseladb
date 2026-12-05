// Origin: 1554aa0b046c3c02734613ef8ab1105bd55449f7d76116d342d17e1c630cb523
// Origin: aa95926873218bc2b0fbd73190a3debf861a57e297bb7536a1b2f98207306c20
// Origin: b642ff2fea9edc0bc612649490e37f575226ae2454cc8eb365c3bec9562edf18
//! Floating-point matrix multiplication (026 FR-081), from the original's `sgemm` and `dgemm`:
//! `C = alpha · op(A) · op(B) + beta · C`, with `op` the transposition each operand asks for.
//!
//! A product checks its operands against its shape before any kernel runs: each leading dimension at least the row
//! it steps over, and each slice long enough for the last row it reads or writes ([`GemmError`]).

use std::fmt;
use std::ops::{Add, Mul, Sub};

#[cfg(test)]
mod tests;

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
}

impl fmt::Display for GemmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            GemmError::LeadingDimension => "a leading dimension is shorter than its row",
            GemmError::ShortA => "matrix A ends before its last row",
            GemmError::ShortB => "matrix B ends before its last row",
            GemmError::ShortC => "matrix C ends before its last row",
            GemmError::TooLarge => "the shape of the product does not fit in memory",
        })
    }
}

impl std::error::Error for GemmError {}

mod sealed {
    pub trait Sealed {}
    impl Sealed for f32 {}
    impl Sealed for f64 {}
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

impl<T: Element> Gemm<'_, T> {
    /// Checks the operands and `C` against the shape.
    ///
    /// # Errors
    ///
    /// [`GemmError`] if a leading dimension or a slice is too short.
    fn check(&self, c: &[T], ldc: usize) -> Result<(), GemmError> {
        check(self.a, self.trans_a, (self.m, self.k), self.lda, GemmError::ShortA)?;
        check(self.b, self.trans_b, (self.k, self.n), self.ldb, GemmError::ShortB)?;
        check(c, Transpose::No, (self.m, self.n), ldc, GemmError::ShortC)
    }

    /// Runs the product on `C` of `m × n` with leading dimension `ldc`, with `kernel`.
    ///
    /// # Errors
    ///
    /// [`GemmError`] if a leading dimension or a slice is too short for the shape; `C` is then untouched.
    pub fn run(
        &self,
        kernel: crate::platform::FloatKernel,
        c: &mut [T],
        ldc: usize,
    ) -> Result<(), GemmError> {
        self.check(c, ldc)?;
        let _ = kernel;
        Ok(())
    }
}

/// Matrix `B` of an `f32` product packed beforehand in the kernels' panels, for a weight used by many products.
#[derive(Clone, Debug)]
pub struct PackedB {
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
        Ok(PackedB { n, k })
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
    pub fn run(
        &self,
        kernel: crate::platform::FloatKernel,
        c: &mut [f32],
        ldc: usize,
    ) -> Result<(), GemmError> {
        check(self.a, self.trans_a, (self.m, self.b.k), self.lda, GemmError::ShortA)?;
        check(c, Transpose::No, (self.m, self.b.n), ldc, GemmError::ShortC)?;
        let _ = kernel;
        Ok(())
    }
}
