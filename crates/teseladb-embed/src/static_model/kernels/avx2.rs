//! Batched row sums with AVX2 (x86_64), 16 dimensions at a time.
//!
//! For each block of 16 dimensions the kernel keeps the 16 accumulators in two registers while it adds every row of
//! the batch: it sign-extends the 16 int8 values to i16, multiplies them by the weight in i16 (an i8 times a value up
//! to 255 fits exactly), sign-extends each half of the products to i32 and adds them with wrapping addition. The
//! dimensions past the last full block go through the scalar sum. The result is the scalar one.
//!
//! `unsafe` here (D-151 of the architecture decisions): the vector loads and stores go through pointers into the
//! block `[d, d + 16)` of a row or of the accumulators, which the loop bounds keep inside the slices, and the kernel
//! runs only on a CPU that has AVX2: [`super::RowSums`] holds it only after detecting the feature. The tests compare
//! the kernel with the scalar sum on every length and alignment, also under Miri (`scripts/miri-embed.sh`, stretch
//! `avx2`).
#![allow(unsafe_code)]

use std::arch::x86_64::{
    __m128i, __m256i, _mm_loadu_si128, _mm256_add_epi32, _mm256_castsi256_si128,
    _mm256_cvtepi8_epi16, _mm256_cvtepi16_epi32, _mm256_extracti128_si256, _mm256_loadu_si256,
    _mm256_mullo_epi16, _mm256_set1_epi16, _mm256_storeu_si256,
};

use super::super::pool::add_row;
use super::WeightedRow;

/// Dimensions of one block.
const LANES: usize = 16;

/// Adds `weight × row` of each row to `acc`. Every row is as long as `acc` (the caller checks it); the CPU has AVX2
/// (the caller checks it).
#[target_feature(enable = "avx2")]
pub(super) fn add_rows(acc: &mut [i32], rows: &[WeightedRow<'_>]) {
    let full = acc.len() / LANES * LANES;
    let mut d = 0;
    while d < full {
        let at = acc[d..d + LANES].as_mut_ptr().cast::<__m256i>();
        // SAFETY: `at` points to the 16 i32 (two vectors) of `acc[d..d + 16]`, in bounds since
        // `d + 16 <= full <= acc.len()`; the loads take no alignment.
        let (mut a0, mut a1) = unsafe { (_mm256_loadu_si256(at), _mm256_loadu_si256(at.add(1))) };
        for &(row, weight) in rows {
            // SAFETY: `row` is as long as `acc`, so its 16 bytes `row[d..d + 16]` are in bounds; the load takes no
            // alignment.
            let v = unsafe { _mm_loadu_si128(row[d..d + LANES].as_ptr().cast::<__m128i>()) };
            let products =
                _mm256_mullo_epi16(_mm256_cvtepi8_epi16(v), _mm256_set1_epi16(i16::from(weight)));
            a0 = _mm256_add_epi32(a0, _mm256_cvtepi16_epi32(_mm256_castsi256_si128(products)));
            a1 = _mm256_add_epi32(
                a1,
                _mm256_cvtepi16_epi32(_mm256_extracti128_si256::<1>(products)),
            );
        }
        // SAFETY: the same two vectors of `acc` as the loads, borrowed mutably; the stores take no alignment.
        unsafe {
            _mm256_storeu_si256(at, a0);
            _mm256_storeu_si256(at.add(1), a1);
        }
        d += LANES;
    }
    if full < acc.len() {
        for &(row, weight) in rows {
            add_row(&mut acc[full..], &row[full..], weight);
        }
    }
}
