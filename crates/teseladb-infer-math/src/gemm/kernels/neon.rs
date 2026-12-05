// Origin: f3cbc3a6d8fbbf6ba01697e1093790caa4420cbca9c5dbf9b067133cc8c3f5c7
//! The product kernels with NEON (aarch64): 4, 2 or 1 rows of one panel at a time, four 128-bit vectors per row,
//! each product fused into its sum (`FMLA`), as the original's kernel; the `f64` kernel follows the same shape with
//! two elements per vector (the original runs its portable kernel for `f64` on aarch64).
//!
//! `unsafe` here (D-151): the vector loads and stores go through pointers the kernel body computes inside the rows and
//! panels its caller checked ([`super::run`]); NEON is part of every aarch64 CPU.

pub(super) mod f32k {
    use std::arch::aarch64::{
        float32x4_t, vdupq_n_f32, vfmaq_f32, vld1q_f32, vmulq_f32, vst1q_f32,
    };

    #[inline]
    #[target_feature(enable = "neon")]
    fn zero() -> float32x4_t {
        vdupq_n_f32(0.0)
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn splat(x: f32) -> float32x4_t {
        vdupq_n_f32(x)
    }

    /// # Safety
    ///
    /// `p` points to 4 readable `f32`.
    #[inline]
    #[target_feature(enable = "neon")]
    unsafe fn load(p: *const f32) -> float32x4_t {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { vld1q_f32(p) }
    }

    /// # Safety
    ///
    /// `p` points to 4 writable `f32`.
    #[inline]
    #[target_feature(enable = "neon")]
    unsafe fn store(p: *mut f32, v: float32x4_t) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { vst1q_f32(p, v) }
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn madd(acc: float32x4_t, a: float32x4_t, b: float32x4_t) -> float32x4_t {
        vfmaq_f32(acc, a, b)
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn scale(v: float32x4_t, alpha: f32) -> float32x4_t {
        vmulq_f32(v, vdupq_n_f32(alpha))
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn scale_add(v: float32x4_t, alpha: f32, c: float32x4_t) -> float32x4_t {
        vfmaq_f32(c, v, vdupq_n_f32(alpha))
    }

    float_kernel!(
        feature = "neon",
        elem = f32,
        vector = float32x4_t,
        lanes = 4,
        vectors = 4,
        rows = [4, 2, 1]
    );
}

pub(super) mod f64k {
    use std::arch::aarch64::{
        float64x2_t, vdupq_n_f64, vfmaq_f64, vld1q_f64, vmulq_f64, vst1q_f64,
    };

    #[inline]
    #[target_feature(enable = "neon")]
    fn zero() -> float64x2_t {
        vdupq_n_f64(0.0)
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn splat(x: f64) -> float64x2_t {
        vdupq_n_f64(x)
    }

    /// # Safety
    ///
    /// `p` points to 2 readable `f64`.
    #[inline]
    #[target_feature(enable = "neon")]
    unsafe fn load(p: *const f64) -> float64x2_t {
        // SAFETY: the caller's contract; the load takes no alignment.
        unsafe { vld1q_f64(p) }
    }

    /// # Safety
    ///
    /// `p` points to 2 writable `f64`.
    #[inline]
    #[target_feature(enable = "neon")]
    unsafe fn store(p: *mut f64, v: float64x2_t) {
        // SAFETY: the caller's contract; the store takes no alignment.
        unsafe { vst1q_f64(p, v) }
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn madd(acc: float64x2_t, a: float64x2_t, b: float64x2_t) -> float64x2_t {
        vfmaq_f64(acc, a, b)
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn scale(v: float64x2_t, alpha: f64) -> float64x2_t {
        vmulq_f64(v, vdupq_n_f64(alpha))
    }

    #[inline]
    #[target_feature(enable = "neon")]
    fn scale_add(v: float64x2_t, alpha: f64, c: float64x2_t) -> float64x2_t {
        vfmaq_f64(c, v, vdupq_n_f64(alpha))
    }

    float_kernel!(
        feature = "neon",
        elem = f64,
        vector = float64x2_t,
        lanes = 2,
        vectors = 4,
        rows = [4, 2, 1]
    );
}
