// Origin: c0a54b30a0e50da0552975b68d5407dc41a3b385e5a6e82aa5eabed2fb3f3aea
// Origin: 3ddaf8e7cf2a87ebc39c65447c31558092e2a5dd6a6adf30e7703176cfaead04
//! The block copies of a transposed `B` into panels on x86_64 (`MlasSgemmTransposePackB16x4Sse` and
//! `MlasSgemmTransposePackB16x4Avx`): 4 elements of 16 stored rows become 4 rows of one panel. The original takes
//! the SSE2 one with SSE2 and the AVX one from AVX up; `MlasSgemmTransposePackB` calls them on every whole panel, four
//! rows of the slice at a time, and copies the rest element by element, as [`super::super::pack`] does here.
//!
//! `unsafe`: the block copies read and write through raw pointers, inside the bounds that [`transpose_pack_b`] checks.

use std::arch::x86_64::{
    __m128, _mm_castpd_ps, _mm_castps_pd, _mm_loadu_ps, _mm_storeu_ps, _mm_unpackhi_pd,
    _mm_unpackhi_ps, _mm_unpacklo_pd, _mm_unpacklo_ps, _mm256_castpd_ps, _mm256_castps_pd,
    _mm256_castps128_ps256, _mm256_insertf128_ps, _mm256_storeu_ps, _mm256_unpackhi_pd,
    _mm256_unpackhi_ps, _mm256_unpacklo_pd, _mm256_unpacklo_ps,
};

use crate::gemm::pack::{self, packed_len, panel};
use crate::platform::FloatChoice;

/// The columns of a panel of `f32`.
const PANEL: usize = panel::<f32>();
/// The rows of the slice one block copy takes.
const BLOCK_ROWS: usize = 4;

/// [`pack::transpose_pack_b`] with the block copies of `choice` on the whole panels.
///
/// # Panics
///
/// If `d` or `b` is shorter than the shape: the products never call it so.
pub(super) fn transpose_pack_b(
    choice: FloatChoice,
    d: &mut [f32],
    b: &[f32],
    ldb: usize,
    cols: usize,
    rows: usize,
) {
    if cols == 0 || rows == 0 {
        return;
    }
    assert!(d.len() >= packed_len::<f32>(cols, rows), "panels shorter than the slice");
    assert!(ldb >= rows && b.len() >= (cols - 1) * ldb + rows, "matrix B shorter than its rows");
    let whole = cols / PANEL;
    for p in 0..whole {
        let base = p * PANEL * rows;
        let start = p * PANEL;
        let mut y = 0;
        while y + BLOCK_ROWS <= rows {
            let dp = d[base + y * PANEL..base + (y + BLOCK_ROWS) * PANEL].as_mut_ptr();
            let bp = b[start * ldb + y..].as_ptr();
            // SAFETY: `dp` starts 4 whole rows of a panel (64 elements, sliced just above); `bp` reads elements
            // `y..y + 4 ≤ rows` of stored rows `start..start + 16 ≤ cols`, inside `b` by the assertion above. The
            // choice is SSE2 or above (every x86_64 target has SSE2; AVX comes only from a detected kernel).
            unsafe {
                match choice {
                    FloatChoice::Sse2 => block_sse2(dp, bp, ldb),
                    _ => block_avx(dp, bp, ldb),
                }
            }
            y += BLOCK_ROWS;
        }
        for yy in y..rows {
            for (j, out) in d[base + yy * PANEL..base + (yy + 1) * PANEL].iter_mut().enumerate() {
                *out = b[(start + j) * ldb + yy];
            }
        }
    }
    let done = whole * PANEL;
    if done < cols {
        pack::transpose_pack_b(&mut d[done * rows..], &b[done * ldb..], ldb, cols - done, rows);
    }
}

/// The 4 × 4 transposition of the original's SSE2 block, rows `r` into columns.
#[target_feature(enable = "sse2")]
fn transpose4(r: [__m128; 4]) -> [__m128; 4] {
    let t4 = _mm_castps_pd(_mm_unpacklo_ps(r[0], r[1]));
    let t0 = _mm_castps_pd(_mm_unpackhi_ps(r[0], r[1]));
    let t5 = _mm_castps_pd(_mm_unpacklo_ps(r[2], r[3]));
    let t2 = _mm_castps_pd(_mm_unpackhi_ps(r[2], r[3]));
    [
        _mm_castpd_ps(_mm_unpacklo_pd(t4, t5)),
        _mm_castpd_ps(_mm_unpackhi_pd(t4, t5)),
        _mm_castpd_ps(_mm_unpacklo_pd(t0, t2)),
        _mm_castpd_ps(_mm_unpackhi_pd(t0, t2)),
    ]
}

/// `MlasSgemmTransposePackB16x4Sse`: four blocks of 4 stored rows by 4 elements.
///
/// # Safety
///
/// `d` holds 4 rows of 16; `b` holds 4 elements of each of 16 rows `ldb` apart.
#[target_feature(enable = "sse2")]
unsafe fn block_sse2(d: *mut f32, b: *const f32, ldb: usize) {
    for q in 0..PANEL / 4 {
        // SAFETY: stored rows `4q..4q + 4 < 16` of `b`, 4 elements each.
        let r = unsafe { [0, 1, 2, 3].map(|i| _mm_loadu_ps(b.add((4 * q + i) * ldb))) };
        for (row, v) in transpose4(r).into_iter().enumerate() {
            // SAFETY: columns `4q..4q + 4` of row `row < 4` of `d`.
            unsafe { _mm_storeu_ps(d.add(row * PANEL + 4 * q), v) };
        }
    }
}

/// `MlasSgemmTransposePackB16x4Avx`: two blocks of 8 stored rows by 4 elements (`TransposePackB8x4BlockAvx`).
///
/// # Safety
///
/// As [`block_sse2`]; the CPU has AVX.
#[target_feature(enable = "avx")]
unsafe fn block_avx(d: *mut f32, b: *const f32, ldb: usize) {
    for half in 0..2 {
        let rb = |i: usize| {
            // SAFETY: stored rows `8·half + i < 16` of `b`, 4 elements each.
            unsafe { _mm_loadu_ps(b.add((8 * half + i) * ldb)) }
        };
        let r = [0, 1, 2, 3]
            .map(|i| _mm256_insertf128_ps::<1>(_mm256_castps128_ps256(rb(i)), rb(i + 4)));
        let t4 = _mm256_unpacklo_ps(r[0], r[1]);
        let t5 = _mm256_unpackhi_ps(r[0], r[1]);
        let t0 = _mm256_unpacklo_ps(r[2], r[3]);
        let t1 = _mm256_unpackhi_ps(r[2], r[3]);
        let (t4, t5, t0, t1) = (
            _mm256_castps_pd(t4),
            _mm256_castps_pd(t5),
            _mm256_castps_pd(t0),
            _mm256_castps_pd(t1),
        );
        let out = [
            _mm256_castpd_ps(_mm256_unpacklo_pd(t4, t0)),
            _mm256_castpd_ps(_mm256_unpackhi_pd(t4, t0)),
            _mm256_castpd_ps(_mm256_unpacklo_pd(t5, t1)),
            _mm256_castpd_ps(_mm256_unpackhi_pd(t5, t1)),
        ];
        for (row, v) in out.into_iter().enumerate() {
            // SAFETY: columns `8·half..8·half + 8` of row `row < 4` of `d`.
            unsafe { _mm256_storeu_ps(d.add(row * PANEL + 8 * half), v) };
        }
    }
}
