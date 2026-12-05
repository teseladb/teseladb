// Origin: 96d464e3b553388e47ccae8db34420af46c257dfb4f41d7e55aef446f41c142f
// Origin: 333b75e80340567aa038824e9d54d6f33b305a9fd878221edf8a3e619d4e058e
// Origin: 5f21e5604e42807972444c94de32a3b0e287999878d7a3b93238a6cf453b20e8
//! The product kernels with AVX (x86_64): 4, 2 or 1 rows of one panel at a time, two 256-bit vectors per row, each
//! product rounded and then added (AVX has no fused multiply-add), as the original's kernels.
//!
//! `unsafe` here (D-151): the vector loads and stores go through pointers the kernel body computes inside the rows and
//! panels its caller checked ([`super::run`]); a kernel of this file runs only after AVX was detected with its
//! registers saved by the system ([`crate::platform::FloatKernel`]).

pub(super) mod f32k {
    use std::arch::x86_64::{
        __m256, _mm256_add_ps, _mm256_loadu_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_setzero_ps,
        _mm256_storeu_ps,
    };

    #[inline]
    #[target_feature(enable = "avx")]
    fn zero() -> __m256 {
        _mm256_setzero_ps()
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn splat(x: f32) -> __m256 {
        _mm256_set1_ps(x)
    }

    /// # Safety
    ///
    /// `p` points to 8 readable `f32`.
    #[inline]
    #[target_feature(enable = "avx")]
    unsafe fn load(p: *const f32) -> __m256 {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm256_loadu_ps(p) }
    }

    /// # Safety
    ///
    /// `p` points to 8 writable `f32`.
    #[inline]
    #[target_feature(enable = "avx")]
    unsafe fn store(p: *mut f32, v: __m256) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm256_storeu_ps(p, v) }
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn madd(acc: __m256, a: __m256, b: __m256) -> __m256 {
        _mm256_add_ps(acc, _mm256_mul_ps(a, b))
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn scale(v: __m256, alpha: f32) -> __m256 {
        _mm256_mul_ps(v, _mm256_set1_ps(alpha))
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn scale_add(v: __m256, alpha: f32, c: __m256) -> __m256 {
        _mm256_add_ps(_mm256_mul_ps(v, _mm256_set1_ps(alpha)), c)
    }

    float_kernel!(
        feature = "avx",
        elem = f32,
        vector = __m256,
        lanes = 8,
        vectors = 2,
        rows = [4, 2, 1]
    );
}

pub(super) mod f64k {
    use std::arch::x86_64::{
        __m256d, _mm256_add_pd, _mm256_loadu_pd, _mm256_mul_pd, _mm256_set1_pd, _mm256_setzero_pd,
        _mm256_storeu_pd,
    };

    #[inline]
    #[target_feature(enable = "avx")]
    fn zero() -> __m256d {
        _mm256_setzero_pd()
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn splat(x: f64) -> __m256d {
        _mm256_set1_pd(x)
    }

    /// # Safety
    ///
    /// `p` points to 4 readable `f64`.
    #[inline]
    #[target_feature(enable = "avx")]
    unsafe fn load(p: *const f64) -> __m256d {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm256_loadu_pd(p) }
    }

    /// # Safety
    ///
    /// `p` points to 4 writable `f64`.
    #[inline]
    #[target_feature(enable = "avx")]
    unsafe fn store(p: *mut f64, v: __m256d) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm256_storeu_pd(p, v) }
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn madd(acc: __m256d, a: __m256d, b: __m256d) -> __m256d {
        _mm256_add_pd(acc, _mm256_mul_pd(a, b))
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn scale(v: __m256d, alpha: f64) -> __m256d {
        _mm256_mul_pd(v, _mm256_set1_pd(alpha))
    }

    #[inline]
    #[target_feature(enable = "avx")]
    fn scale_add(v: __m256d, alpha: f64, c: __m256d) -> __m256d {
        _mm256_add_pd(_mm256_mul_pd(v, _mm256_set1_pd(alpha)), c)
    }

    float_kernel!(
        feature = "avx",
        elem = f64,
        vector = __m256d,
        lanes = 4,
        vectors = 2,
        rows = [4, 2, 1]
    );
}
