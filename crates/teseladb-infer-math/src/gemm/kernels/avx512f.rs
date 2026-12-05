// Origin: f8b9a2da8d0c565cdc633a7c08fcca33d4c1ccaad78dcc948a680d3a676e0454
// Origin: b95c86580fae0945c95e92668a6571ba1e69607c6d4a3f7e4324ff091628aeed
// Origin: 087c70e4469e2cb4c02d4dd3253c5c577825f85f32ef6e251cc686a41e7a413a
//! The product kernels with AVX-512F (x86_64): 12 rows, or from 6 down to 1, of two panels at a time (one 512-bit
//! vector each) and of one panel for the last columns, each product fused into its sum and `alpha · sum + C` fused
//! too, as the original's kernels. The original writes the last columns with a mask register; here they go through a
//! buffer of one vector, with the same arithmetic.
//!
//! `unsafe` here (D-151): the vector loads and stores go through pointers the kernel body computes inside the rows and
//! panels its caller checked ([`super::run`]); a kernel of this file runs only after AVX-512F was detected with its
//! registers saved by the system ([`crate::platform::FloatKernel`]).

pub(super) mod f32k {
    use std::arch::x86_64::{
        __m512, _mm512_fmadd_ps, _mm512_loadu_ps, _mm512_mul_ps, _mm512_set1_ps, _mm512_setzero_ps,
        _mm512_storeu_ps,
    };

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn zero() -> __m512 {
        _mm512_setzero_ps()
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn splat(x: f32) -> __m512 {
        _mm512_set1_ps(x)
    }

    /// # Safety
    ///
    /// `p` points to 16 readable `f32`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn load(p: *const f32) -> __m512 {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm512_loadu_ps(p) }
    }

    /// # Safety
    ///
    /// `p` points to 16 writable `f32`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn store(p: *mut f32, v: __m512) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm512_storeu_ps(p, v) }
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn madd(acc: __m512, a: __m512, b: __m512) -> __m512 {
        _mm512_fmadd_ps(a, b, acc)
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn scale(v: __m512, alpha: f32) -> __m512 {
        _mm512_mul_ps(v, _mm512_set1_ps(alpha))
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn scale_add(v: __m512, alpha: f32, c: __m512) -> __m512 {
        _mm512_fmadd_ps(v, _mm512_set1_ps(alpha), c)
    }

    float_kernel!(
        feature = "avx512f",
        elem = f32,
        vector = __m512,
        lanes = 16,
        vectors = 2,
        rows = [12, 6, 5, 4, 3, 2, 1]
    );
}

pub(super) mod f64k {
    use std::arch::x86_64::{
        __m512d, _mm512_fmadd_pd, _mm512_loadu_pd, _mm512_mul_pd, _mm512_set1_pd,
        _mm512_setzero_pd, _mm512_storeu_pd,
    };

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn zero() -> __m512d {
        _mm512_setzero_pd()
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn splat(x: f64) -> __m512d {
        _mm512_set1_pd(x)
    }

    /// # Safety
    ///
    /// `p` points to 8 readable `f64`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn load(p: *const f64) -> __m512d {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { _mm512_loadu_pd(p) }
    }

    /// # Safety
    ///
    /// `p` points to 8 writable `f64`.
    #[inline]
    #[target_feature(enable = "avx512f")]
    unsafe fn store(p: *mut f64, v: __m512d) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { _mm512_storeu_pd(p, v) }
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn madd(acc: __m512d, a: __m512d, b: __m512d) -> __m512d {
        _mm512_fmadd_pd(a, b, acc)
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn scale(v: __m512d, alpha: f64) -> __m512d {
        _mm512_mul_pd(v, _mm512_set1_pd(alpha))
    }

    #[inline]
    #[target_feature(enable = "avx512f")]
    fn scale_add(v: __m512d, alpha: f64, c: __m512d) -> __m512d {
        _mm512_fmadd_pd(v, _mm512_set1_pd(alpha), c)
    }

    float_kernel!(
        feature = "avx512f",
        elem = f64,
        vector = __m512d,
        lanes = 8,
        vectors = 2,
        rows = [12, 6, 5, 4, 3, 2, 1]
    );
}
