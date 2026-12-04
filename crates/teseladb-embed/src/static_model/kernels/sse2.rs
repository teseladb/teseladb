//! Batched row sums with SSE2 (x86_64), 16 dimensions at a time.
//!
//! For each block of 16 dimensions the kernel keeps the 16 accumulators in four registers while it adds every row of
//! the batch. SSE2 has no sign extension of bytes, so the kernel interleaves the 16 int8 values with themselves and
//! shifts each 16-bit lane right by 8, which leaves the sign-extended value; it multiplies by the weight in i16 (an i8
//! times a value up to 255 fits exactly), widens the products to i32 the same way and adds them with wrapping
//! addition. The dimensions past the last full block go through the scalar sum. The result is the scalar one.
//!
//! `unsafe` here (D-151 of the architecture decisions): the vector loads and stores go through pointers into the
//! block `[d, d + 16)` of a row or of the accumulators, which the loop bounds keep inside the slices; SSE2 is part of
//! every x86_64 CPU. The tests compare the kernel with the scalar sum on every length and alignment, also under Miri
//! (`scripts/miri-embed.sh`, stretch `sse2`).
#![allow(unsafe_code)]

use std::arch::x86_64::{
    __m128i, _mm_add_epi32, _mm_loadu_si128, _mm_mullo_epi16, _mm_set1_epi16, _mm_srai_epi16,
    _mm_srai_epi32, _mm_storeu_si128, _mm_unpackhi_epi8, _mm_unpackhi_epi16, _mm_unpacklo_epi8,
    _mm_unpacklo_epi16,
};

use super::super::pool::add_row;
use super::WeightedRow;

/// Dimensions of one block.
const LANES: usize = 16;

/// Adds `weight × row` of each row to `acc`. Every row is as long as `acc` (the caller checks it).
#[target_feature(enable = "sse2")]
pub(super) fn add_rows(acc: &mut [i32], rows: &[WeightedRow<'_>]) {
    let full = acc.len() / LANES * LANES;
    let mut d = 0;
    while d < full {
        let at = acc[d..d + LANES].as_mut_ptr().cast::<__m128i>();
        // SAFETY: `at` points to the 16 i32 (four vectors) of `acc[d..d + 16]`, in bounds since
        // `d + 16 <= full <= acc.len()`; the loads take no alignment.
        let (mut a0, mut a1, mut a2, mut a3) = unsafe {
            (
                _mm_loadu_si128(at),
                _mm_loadu_si128(at.add(1)),
                _mm_loadu_si128(at.add(2)),
                _mm_loadu_si128(at.add(3)),
            )
        };
        for &(row, weight) in rows {
            // SAFETY: `row` is as long as `acc`, so its 16 bytes `row[d..d + 16]` are in bounds; the load takes no
            // alignment.
            let v = unsafe { _mm_loadu_si128(row[d..d + LANES].as_ptr().cast::<__m128i>()) };
            let w = _mm_set1_epi16(i16::from(weight));
            let lo = _mm_mullo_epi16(_mm_srai_epi16::<8>(_mm_unpacklo_epi8(v, v)), w);
            let hi = _mm_mullo_epi16(_mm_srai_epi16::<8>(_mm_unpackhi_epi8(v, v)), w);
            a0 = _mm_add_epi32(a0, _mm_srai_epi32::<16>(_mm_unpacklo_epi16(lo, lo)));
            a1 = _mm_add_epi32(a1, _mm_srai_epi32::<16>(_mm_unpackhi_epi16(lo, lo)));
            a2 = _mm_add_epi32(a2, _mm_srai_epi32::<16>(_mm_unpacklo_epi16(hi, hi)));
            a3 = _mm_add_epi32(a3, _mm_srai_epi32::<16>(_mm_unpackhi_epi16(hi, hi)));
        }
        // SAFETY: the same four vectors of `acc` as the loads, borrowed mutably; the stores take no alignment.
        unsafe {
            _mm_storeu_si128(at, a0);
            _mm_storeu_si128(at.add(1), a1);
            _mm_storeu_si128(at.add(2), a2);
            _mm_storeu_si128(at.add(3), a3);
        }
        d += LANES;
    }
    if full < acc.len() {
        for &(row, weight) in rows {
            add_row(&mut acc[full..], &row[full..], weight);
        }
    }
}
