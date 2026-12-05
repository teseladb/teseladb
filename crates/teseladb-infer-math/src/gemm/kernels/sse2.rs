// Origin: e21f4f3e50a1a5ae65d9162d1de5d2816c11374f2706f0593d18f416eeb6cd99
// Origin: 1af49fe10ba6805ee39411be3126a68f3459e87d1a44888cdbbb0dabf302ea07
// Origin: ffa27b12b0109ddf890cb9f57d755f43c0f66f371ca7c1afde9628a3425a1b93
//! The product kernels with SSE2 (x86_64): 2 or 1 rows of one panel at a time, four 128-bit vectors per row, each
//! product rounded and then added (SSE2 has no fused multiply-add), as the original's kernels.
//!
//! `unsafe` here (D-151): the vector loads and stores go through pointers the kernel body computes inside the rows and
//! panels its caller checked ([`super::run`]); SSE2 is part of every x86_64 CPU.

pub(super) mod f32k {
    use std::arch::x86_64::{
        __m128, _mm_add_ps, _mm_loadu_ps, _mm_mul_ps, _mm_set1_ps, _mm_setzero_ps, _mm_storeu_ps,
    };

    #[inline]
    #[target_feature(enable = "sse2")]
    fn zero() -> __m128 {
        _mm_setzero_ps()
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn splat(x: f32) -> __m128 {
        _mm_set1_ps(x)
    }

    /// # Safety
    ///
    /// `p` points to 4 readable `f32`.
    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn load(p: *const f32) -> __m128 {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm_loadu_ps(p) }
    }

    /// # Safety
    ///
    /// `p` points to 4 writable `f32`.
    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn store(p: *mut f32, v: __m128) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm_storeu_ps(p, v) }
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn madd(acc: __m128, a: __m128, b: __m128) -> __m128 {
        _mm_add_ps(acc, _mm_mul_ps(a, b))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn scale(v: __m128, alpha: f32) -> __m128 {
        _mm_mul_ps(v, _mm_set1_ps(alpha))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn scale_add(v: __m128, alpha: f32, c: __m128) -> __m128 {
        _mm_add_ps(_mm_mul_ps(v, _mm_set1_ps(alpha)), c)
    }

    float_kernel!(
        feature = "sse2",
        elem = f32,
        vector = __m128,
        lanes = 4,
        vectors = 4,
        rows = [2, 1]
    );
}

pub(super) mod f64k {
    use std::arch::x86_64::{
        __m128d, _mm_add_pd, _mm_loadu_pd, _mm_mul_pd, _mm_set1_pd, _mm_setzero_pd, _mm_storeu_pd,
    };

    #[inline]
    #[target_feature(enable = "sse2")]
    fn zero() -> __m128d {
        _mm_setzero_pd()
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn splat(x: f64) -> __m128d {
        _mm_set1_pd(x)
    }

    /// # Safety
    ///
    /// `p` points to 2 readable `f64`.
    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn load(p: *const f64) -> __m128d {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm_loadu_pd(p) }
    }

    /// # Safety
    ///
    /// `p` points to 2 writable `f64`.
    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn store(p: *mut f64, v: __m128d) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm_storeu_pd(p, v) }
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn madd(acc: __m128d, a: __m128d, b: __m128d) -> __m128d {
        _mm_add_pd(acc, _mm_mul_pd(a, b))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn scale(v: __m128d, alpha: f64) -> __m128d {
        _mm_mul_pd(v, _mm_set1_pd(alpha))
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    fn scale_add(v: __m128d, alpha: f64, c: __m128d) -> __m128d {
        _mm_add_pd(_mm_mul_pd(v, _mm_set1_pd(alpha)), c)
    }

    float_kernel!(
        feature = "sse2",
        elem = f64,
        vector = __m128d,
        lanes = 2,
        vectors = 4,
        rows = [2, 1]
    );
}
