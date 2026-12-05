// Origin: 3ec5194205f631c8b4439ae03ada43e4dfa3c3610900ebf02754cc9ee9cb62b7
//! The NEON kernel of a product of one row (`MlasGemvFloatKernel`): `c[..n] (+)= a[..k] · B`, `B` stored `k × n`
//! and read where it is stored.
//!
//! As the original, the columns go 64 at a time, then the rest at once; each output starts from `C` (or from zero
//! when `C` is overwritten) and adds `a[k] · B[k][col]` fused, in the order of `K`. The original handles the last
//! two columns and the last one with registers of two and one lane; here they pass through a vector padded with
//! zeros, which gives the same lanes.
//!
//! `unsafe`: the loads and stores through raw pointers, inside the bounds that `super::check_single_row` checked.

use std::arch::aarch64::{float32x4_t, vdupq_n_f32, vfmaq_f32, vld1q_f32, vst1q_f32};

use super::SingleRowArgs;

/// The lanes of one vector.
const LANES: usize = 4;
/// The columns of one block of the original (16 vectors).
const BLOCK: usize = 64;

/// `MlasGemvFloatKernel`.
///
/// # Safety
///
/// The bounds of `super::check_single_row` with `B` not transposed hold.
#[target_feature(enable = "neon")]
pub(super) unsafe fn gemv(args: SingleRowArgs<'_, f32>) {
    let SingleRowArgs { a, b, ldb, c, k, n, zero_mode } = args;
    let (a, b, c) = (a.as_ptr(), b.as_ptr(), c.as_mut_ptr());
    let mut col = 0;
    while col < n {
        let width = (n - col).min(BLOCK);
        // SAFETY: columns `col..col + width ≤ n` of `B` (all `k` rows) and of `c`, and `k` elements of `a`.
        unsafe { block(Block { a, b: b.add(col), ldb, c: c.add(col), k, width, zero_mode }) };
        col += width;
    }
}

/// One block of at most 64 columns.
struct Block {
    a: *const f32,
    b: *const f32,
    ldb: usize,
    c: *mut f32,
    k: usize,
    width: usize,
    zero_mode: bool,
}

/// The block's outputs in 16 vectors and one padded vector for the last columns.
///
/// # Safety
///
/// `a` holds `k` elements, `b` holds `width` columns of `k` rows `ldb` apart, `c` holds `width` elements.
#[target_feature(enable = "neon")]
unsafe fn block(blk: Block) {
    let Block { a, b, ldb, c, k, width, zero_mode } = blk;
    let full = width / LANES;
    let tail = width % LANES;
    let mut acc = [vdupq_n_f32(0.0); BLOCK / LANES + 1];
    if !zero_mode {
        for (j, v) in acc.iter_mut().enumerate().take(full) {
            // SAFETY: columns `4j..4j + 4 ≤ width` of `c`.
            *v = unsafe { vld1q_f32(c.add(j * LANES)) };
        }
        if tail > 0 {
            // SAFETY: the `tail` columns after the full vectors are inside `c`.
            acc[full] = unsafe { load_part(c.add(full * LANES), tail) };
        }
    }
    for kk in 0..k {
        // SAFETY: element `kk < k` of `a`, and row `kk` of `B`.
        let (s, row) = unsafe { (vdupq_n_f32(*a.add(kk)), b.add(kk * ldb)) };
        for (j, v) in acc.iter_mut().enumerate().take(full) {
            // SAFETY: columns `4j..4j + 4 ≤ width` of row `kk`.
            *v = vfmaq_f32(*v, unsafe { vld1q_f32(row.add(j * LANES)) }, s);
        }
        if tail > 0 {
            // SAFETY: the `tail` columns after the full vectors are inside row `kk`.
            let bv = unsafe { load_part(row.add(full * LANES), tail) };
            acc[full] = vfmaq_f32(acc[full], bv, s);
        }
    }
    for (j, v) in acc.iter().enumerate().take(full) {
        // SAFETY: columns `4j..4j + 4 ≤ width` of `c`.
        unsafe { vst1q_f32(c.add(j * LANES), *v) };
    }
    if tail > 0 {
        let mut tmp = [0.0f32; LANES];
        // SAFETY: `tmp` holds one vector; the `tail` columns after the full vectors are inside `c`.
        unsafe {
            vst1q_f32(tmp.as_mut_ptr(), acc[full]);
            std::ptr::copy_nonoverlapping(tmp.as_ptr(), c.add(full * LANES), tail);
        }
    }
}

/// Loads `count < 4` elements from `p`, the rest zero.
///
/// # Safety
///
/// `p` holds `count` elements.
#[target_feature(enable = "neon")]
unsafe fn load_part(p: *const f32, count: usize) -> float32x4_t {
    let mut tmp = [0.0f32; LANES];
    // SAFETY: `p` holds `count < 4` elements and `tmp` 4.
    unsafe {
        std::ptr::copy_nonoverlapping(p, tmp.as_mut_ptr(), count);
        vld1q_f32(tmp.as_ptr())
    }
}
