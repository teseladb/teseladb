// Origin: 1554aa0b046c3c02734613ef8ab1105bd55449f7d76116d342d17e1c630cb523
// Origin: aa95926873218bc2b0fbd73190a3debf861a57e297bb7536a1b2f98207306c20
//! The copies the products make before the kernels run, from the original's `sgemm` and `dgemm`: `B` into panels,
//! the rows of a transposed `A` into a buffer, and `C` times `beta`.
//!
//! A panel holds [`PANEL_BYTES`] of columns of `op(B)`, 16 `f32` or 8 `f64`, one row of the slice after another, and
//! the last panel of a slice is padded with zeros: the kernels read whole panel rows and never past the last panel.
//! The original moves the elements with vector loads and stores; the copies here give the same buffer element for
//! element, in safe code.

use crate::inplace::StridedMut;

/// The width of a panel in bytes: one 512-bit register, two 256-bit ones or four 128-bit ones.
pub(crate) const PANEL_BYTES: usize = 64;

/// The columns of one panel for elements of `T`.
pub(crate) const fn panel<T>() -> usize {
    PANEL_BYTES / size_of::<T>()
}

/// The length of the panels of `cols` columns and `rows` rows: whole panels.
pub(crate) const fn packed_len<T>(cols: usize, rows: usize) -> usize {
    cols.div_ceil(panel::<T>()) * panel::<T>() * rows
}

/// Copies `rows × cols` of `b` (stored row by row with `ldb`) into panels at the start of `d`
/// (`MlasSgemmCopyPackB`).
pub(crate) fn copy_pack_b<T: Copy + Default>(
    d: &mut [T],
    b: &[T],
    ldb: usize,
    cols: usize,
    rows: usize,
) {
    let p = panel::<T>();
    let mut at = 0;
    for start in (0..cols).step_by(p) {
        let width = p.min(cols - start);
        for y in 0..rows {
            let src = &b[y * ldb + start..y * ldb + start + width];
            d[at..at + width].copy_from_slice(src);
            d[at + width..at + p].fill(T::default());
            at += p;
        }
    }
}

/// Copies the transposition of `cols × rows` of `b` (stored row by row with `ldb`: each stored row is one column of
/// the panels) into panels at the start of `d` (`MlasSgemmTransposePackB`).
pub(crate) fn transpose_pack_b<T: Copy + Default>(
    d: &mut [T],
    b: &[T],
    ldb: usize,
    cols: usize,
    rows: usize,
) {
    let p = panel::<T>();
    let mut at = 0;
    for start in (0..cols).step_by(p) {
        let width = p.min(cols - start);
        for y in 0..rows {
            for (j, out) in d[at..at + width].iter_mut().enumerate() {
                *out = b[(start + j) * ldb + y];
            }
            d[at + width..at + p].fill(T::default());
            at += p;
        }
    }
}

/// Copies `count_k` elements of each of `rows` rows of `op(A)`, with `A` stored transposed (`a` starts at the first
/// row's first element, `lda` apart between elements of a row), into `d` row by row, `count_k` apart
/// (`MlasSgemmTransposeA`).
pub(crate) fn transpose_a<T: Copy>(d: &mut [T], a: &[T], lda: usize, rows: usize, count_k: usize) {
    for (row, out) in d.chunks_exact_mut(count_k).take(rows).enumerate() {
        for (x, cell) in out.iter_mut().enumerate() {
            *cell = a[x * lda + row];
        }
    }
}

/// Multiplies `rows × cols` of `c` by `beta` (`MlasSgemmMultiplyBeta`).
pub(crate) fn multiply_beta<T: Copy + std::ops::Mul<Output = T>>(
    c: &mut StridedMut<'_, T>,
    rows: usize,
    cols: usize,
    beta: T,
) {
    for r in 0..rows {
        for cell in &mut c.row_mut(r)[..cols] {
            *cell = *cell * beta;
        }
    }
}
