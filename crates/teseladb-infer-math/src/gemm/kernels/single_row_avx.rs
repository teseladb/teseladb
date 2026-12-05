// Origin: ccb357614b6fdd1d3ed9c10e06b6acdc97f6262bb5a3250c49e4f351a8bdda08
// Origin: ef4ae01180ae17ad685d4a127544e438674ad62630e67cd758bd74266c42f4e5
//! The AVX kernels of a product of one row (`MlasSgemmKernelM1Avx` and `MlasSgemmKernelM1TransposeBAvx`), which
//! read `B` where it is stored instead of packing it.
//!
//! Each keeps the order of the original's operations lane for lane: with `B` not transposed, four rows of `B` at a
//! time are multiplied and summed (then two, then one) before the sum is added to `C`; with `B` transposed, eight
//! columns of `K` at a time go into one sum per output, reduced by the original's sequence of unpacks. The original
//! loads and stores the last columns with a mask; here they pass through a buffer of one vector padded with zeros,
//! which gives the same lanes. When `C` is overwritten the original clears it with a mask (`vandnps`) and adds it, so
//! that a `NaN` in `C` is not read; the same happens here.
//!
//! `unsafe`: the loads and stores through raw pointers, inside the bounds that `super::check_single_row` checked.

use std::arch::x86_64::{
    __m128, __m256, _mm_add_ps, _mm_add_ss, _mm_andnot_ps, _mm_loadu_ps, _mm_movehl_ps,
    _mm_storeu_ps, _mm256_add_ps, _mm256_andnot_ps, _mm256_castpd_ps, _mm256_castps_pd,
    _mm256_castps256_ps128, _mm256_castsi256_ps, _mm256_extractf128_ps, _mm256_hadd_ps,
    _mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_epi32, _mm256_set1_ps, _mm256_setzero_ps,
    _mm256_storeu_ps, _mm256_unpackhi_pd, _mm256_unpackhi_ps, _mm256_unpacklo_pd,
    _mm256_unpacklo_ps,
};

use super::SingleRowArgs;

/// The lanes of one vector.
const LANES: usize = 8;

/// Loads `count ≤ 8` elements from `p`, the rest zero (`vmaskmovps` with the mask of the last columns).
///
/// # Safety
///
/// `p` holds `count` elements.
#[target_feature(enable = "avx")]
unsafe fn load_part(p: *const f32, count: usize) -> __m256 {
    let mut tmp = [0.0f32; LANES];
    // SAFETY: `p` holds `count ≤ 8` elements and `tmp` 8.
    unsafe { std::ptr::copy_nonoverlapping(p, tmp.as_mut_ptr(), count) };
    // SAFETY: `tmp` holds one vector.
    unsafe { _mm256_loadu_ps(tmp.as_ptr()) }
}

/// Stores the first `count ≤ 8` lanes of `v` at `p`.
///
/// # Safety
///
/// `p` holds `count` elements.
#[target_feature(enable = "avx")]
unsafe fn store_part(p: *mut f32, v: __m256, count: usize) {
    let mut tmp = [0.0f32; LANES];
    // SAFETY: `tmp` holds one vector.
    unsafe { _mm256_storeu_ps(tmp.as_mut_ptr(), v) };
    // SAFETY: `p` holds `count ≤ 8` elements.
    unsafe { std::ptr::copy_nonoverlapping(tmp.as_ptr(), p, count) };
}

/// The mask of the original for `C`: every bit set while `C` is overwritten, none once it is added to.
#[target_feature(enable = "avx")]
fn c_mask(zero_mode: bool) -> __m256 {
    _mm256_castsi256_ps(_mm256_set1_epi32(if zero_mode { -1 } else { 0 }))
}

/// `MlasSgemmKernelM1Avx`: `c[..n] (+)= a[..k] · B`, `B` stored `k × n` with `ldb`.
///
/// # Safety
///
/// The bounds of `super::check_single_row` with `B` not transposed hold; the CPU has AVX.
#[target_feature(enable = "avx")]
pub(super) unsafe fn m1(args: SingleRowArgs<'_, f32>) {
    let SingleRowArgs { a, b, ldb, c, k, n, zero_mode } = args;
    let (a, b, c) = (a.as_ptr(), b.as_ptr(), c.as_mut_ptr());
    let mut mask = c_mask(zero_mode);
    let mut k0 = 0;
    while k0 < k {
        let group = match k - k0 {
            1 => 1,
            2 | 3 => 2,
            _ => 4,
        };
        let mut col = 0;
        while col < n {
            let count = (n - col).min(LANES);
            // SAFETY: rows `k0..k0 + group ≤ k` of `B` and columns `col..col + count ≤ n`; elements `k0..k0 + group`
            // of `a`; columns `col..col + count` of `c`.
            unsafe {
                let row = |r: usize| b.add((k0 + r) * ldb + col);
                let load = |p: *const f32| {
                    if count == LANES { _mm256_loadu_ps(p) } else { load_part(p, count) }
                };
                let mut sum = _mm256_mul_ps(_mm256_set1_ps(*a.add(k0)), load(row(0)));
                for r in 1..group {
                    let x = _mm256_mul_ps(_mm256_set1_ps(*a.add(k0 + r)), load(row(r)));
                    sum = _mm256_add_ps(sum, x);
                }
                let cp = c.add(col);
                let out = _mm256_add_ps(sum, _mm256_andnot_ps(mask, load(cp)));
                if count == LANES {
                    _mm256_storeu_ps(cp, out);
                } else {
                    store_part(cp, out, count);
                }
            }
            col += count;
        }
        mask = _mm256_setzero_ps();
        k0 += group;
    }
}

/// `MlasSgemmKernelM1TransposeBAvx`: `c[..n] (+)= a[..k] · Bᵀ`, `B` stored `n × k` with `ldb`.
///
/// # Safety
///
/// The bounds of `super::check_single_row` with `B` transposed hold; the CPU has AVX.
#[target_feature(enable = "avx")]
pub(super) unsafe fn m1_transpose_b(args: SingleRowArgs<'_, f32>) {
    let SingleRowArgs { a, b, ldb, c, k, n, zero_mode } = args;
    let (a, b, c) = (a.as_ptr(), b.as_ptr(), c.as_mut_ptr());
    let mask = _mm256_castps256_ps128(c_mask(zero_mode));
    let mut row = 0;
    while row < n {
        let rows = match n - row {
            1 => 1,
            2 | 3 => 2,
            _ => 4,
        };
        let mut acc = [_mm256_setzero_ps(); 4];
        let mut x = 0;
        while x < k {
            let count = (k - x).min(LANES);
            // SAFETY: elements `x..x + count ≤ k` of `a` and of rows `row..row + rows ≤ n` of `B`.
            unsafe {
                let load = |p: *const f32| {
                    if count == LANES { _mm256_loadu_ps(p) } else { load_part(p, count) }
                };
                let av = load(a.add(x));
                for (r, s) in acc.iter_mut().enumerate().take(rows) {
                    let bv = load(b.add((row + r) * ldb + x));
                    *s = _mm256_add_ps(*s, _mm256_mul_ps(av, bv));
                }
            }
            x += count;
        }
        // SAFETY: columns `row..row + rows ≤ n` of `c`.
        unsafe {
            let cp = c.add(row);
            match rows {
                4 => output4(cp, &acc, mask),
                2 => output2(cp, &acc, mask),
                _ => output1(cp, acc[0], mask),
            }
        }
        row += rows;
    }
}

/// The original's `Output4x1Block`: the four sums reduced and added to four columns of `C`.
///
/// # Safety
///
/// `cp` holds four elements.
#[target_feature(enable = "avx")]
unsafe fn output4(cp: *mut f32, acc: &[__m256; 4], mask: __m128) {
    let t6 = _mm256_castps_pd(_mm256_unpacklo_ps(acc[0], acc[1]));
    let t1 = _mm256_castps_pd(_mm256_unpackhi_ps(acc[0], acc[1]));
    let t2 = _mm256_castps_pd(_mm256_unpacklo_ps(acc[2], acc[3]));
    let t3 = _mm256_castps_pd(_mm256_unpackhi_ps(acc[2], acc[3]));
    let mut s = _mm256_add_ps(
        _mm256_castpd_ps(_mm256_unpacklo_pd(t6, t2)),
        _mm256_castpd_ps(_mm256_unpackhi_pd(t6, t2)),
    );
    s = _mm256_add_ps(s, _mm256_castpd_ps(_mm256_unpacklo_pd(t1, t3)));
    s = _mm256_add_ps(s, _mm256_castpd_ps(_mm256_unpackhi_pd(t1, t3)));
    let lo = _mm_add_ps(_mm256_castps256_ps128(s), _mm256_extractf128_ps::<1>(s));
    // SAFETY: `cp` holds four elements.
    unsafe {
        let out = _mm_add_ps(lo, _mm_andnot_ps(mask, _mm_loadu_ps(cp)));
        _mm_storeu_ps(cp, out);
    }
}

/// The original's `Output2x1Block`: the two sums reduced and added to two columns of `C`.
///
/// # Safety
///
/// `cp` holds two elements.
#[target_feature(enable = "avx")]
unsafe fn output2(cp: *mut f32, acc: &[__m256; 4], mask: __m128) {
    let lo = _mm256_unpacklo_ps(acc[0], acc[1]);
    let hi = _mm256_unpackhi_ps(acc[0], acc[1]);
    let s = _mm256_add_ps(hi, lo);
    let mut x = _mm_add_ps(_mm256_castps256_ps128(s), _mm256_extractf128_ps::<1>(s));
    x = _mm_add_ps(x, _mm_movehl_ps(x, x));
    let mut tmp = [0.0f32; 4];
    // SAFETY: `cp` holds two elements, `tmp` four.
    unsafe {
        std::ptr::copy_nonoverlapping(cp, tmp.as_mut_ptr(), 2);
        let out = _mm_add_ps(x, _mm_andnot_ps(mask, _mm_loadu_ps(tmp.as_ptr())));
        _mm_storeu_ps(tmp.as_mut_ptr(), out);
        std::ptr::copy_nonoverlapping(tmp.as_ptr(), cp, 2);
    }
}

/// The original's `Output1x1Block`: the sum reduced and added to one column of `C`.
///
/// # Safety
///
/// `cp` holds one element.
#[target_feature(enable = "avx")]
unsafe fn output1(cp: *mut f32, acc: __m256, mask: __m128) {
    let mut s = _mm256_hadd_ps(acc, acc);
    s = _mm256_hadd_ps(s, s);
    let x = _mm_add_ss(_mm256_castps256_ps128(s), _mm256_extractf128_ps::<1>(s));
    let mut tmp = [0.0f32; 4];
    // SAFETY: `cp` holds one element, `tmp` four.
    unsafe {
        tmp[0] = *cp;
        let out = _mm_add_ss(x, _mm_andnot_ps(mask, _mm_loadu_ps(tmp.as_ptr())));
        _mm_storeu_ps(tmp.as_mut_ptr(), out);
        *cp = tmp[0];
    }
}
