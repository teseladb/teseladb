// Origin: bb8c57cad9ba807c4b2a2d47e8723f8e4f91801548384de72978c15e4011377b
// Origin: 8fd7398cdfa0f7737e54dd2d747061034d7d2138ea6187b5f11f848be5cf813d
// Origin: 153b9a41db2635d5d0354e2d4157d00cd6cde1c0c09f557885fb07a4bfd5eb23
//! The product kernels with FMA3 (x86_64): from 6 down to 1 rows of one panel at a time, two 256-bit vectors per row,
//! each product fused into its sum (`VFMADD231`), and `alpha · sum + C` fused too, as the original's kernels.
//!
//! `unsafe` here (D-151): the vector loads and stores go through pointers the kernel body computes inside the rows and
//! panels its caller checked ([`super::run`]); a kernel of this file runs only after FMA3 and AVX2 were detected
//! with AVX's registers saved by the system ([`crate::platform::FloatKernel`]).

pub(super) mod f32k {
    use std::arch::x86_64::{
        __m256, _mm256_fmadd_ps, _mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_setzero_ps,
        _mm256_storeu_ps,
    };

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn zero() -> __m256 {
        _mm256_setzero_ps()
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn splat(x: f32) -> __m256 {
        _mm256_set1_ps(x)
    }

    /// # Safety
    ///
    /// `p` points to 8 readable `f32`.
    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    unsafe fn load(p: *const f32) -> __m256 {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm256_loadu_ps(p) }
    }

    /// # Safety
    ///
    /// `p` points to 8 writable `f32`.
    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    unsafe fn store(p: *mut f32, v: __m256) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm256_storeu_ps(p, v) }
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn madd(acc: __m256, a: __m256, b: __m256) -> __m256 {
        _mm256_fmadd_ps(a, b, acc)
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn scale(v: __m256, alpha: f32) -> __m256 {
        _mm256_mul_ps(v, _mm256_set1_ps(alpha))
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn scale_add(v: __m256, alpha: f32, c: __m256) -> __m256 {
        _mm256_fmadd_ps(v, _mm256_set1_ps(alpha), c)
    }

    float_kernel!(
        feature = "avx,avx2,fma",
        elem = f32,
        vector = __m256,
        lanes = 8,
        vectors = 2,
        rows = [6, 5, 4, 3, 2, 1]
    );
}

pub(super) mod f64k {
    use std::arch::x86_64::{
        __m256d, _mm256_fmadd_pd, _mm256_loadu_pd, _mm256_mul_pd, _mm256_set1_pd,
        _mm256_setzero_pd, _mm256_storeu_pd,
    };

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn zero() -> __m256d {
        _mm256_setzero_pd()
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn splat(x: f64) -> __m256d {
        _mm256_set1_pd(x)
    }

    /// # Safety
    ///
    /// `p` points to 4 readable `f64`.
    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    unsafe fn load(p: *const f64) -> __m256d {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm256_loadu_pd(p) }
    }

    /// # Safety
    ///
    /// `p` points to 4 writable `f64`.
    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    unsafe fn store(p: *mut f64, v: __m256d) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm256_storeu_pd(p, v) }
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn madd(acc: __m256d, a: __m256d, b: __m256d) -> __m256d {
        _mm256_fmadd_pd(a, b, acc)
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn scale(v: __m256d, alpha: f64) -> __m256d {
        _mm256_mul_pd(v, _mm256_set1_pd(alpha))
    }

    #[inline]
    #[target_feature(enable = "avx,avx2,fma")]
    fn scale_add(v: __m256d, alpha: f64, c: __m256d) -> __m256d {
        _mm256_fmadd_pd(v, _mm256_set1_pd(alpha), c)
    }

    float_kernel!(
        feature = "avx,avx2,fma",
        elem = f64,
        vector = __m256d,
        lanes = 4,
        vectors = 2,
        rows = [6, 5, 4, 3, 2, 1]
    );
}
