// Origin: f4ebc91c162bd3136376be0620a4bf5414eb21971b93f97db2686eba7c3cf3c7
// Origin: f7260fb5cb0e20e5510b07420b18c8123920784cc5ebb182be91310fa05fa688
// Origin: 1355d9d7a8c1a75582f946e83a0528673dea3a73eccd49bc8fe5622befec0ddb
// Origin: 1e123896ce086c0d8c2af872293d2e3ea0a226142b3c79a7e232b5a30d18721e
// Origin: 2c19304da1a50efce29bee283a50c813153b5baf6953cba97fd2b8a1e2adc235
// Origin: 031452b8ee16158674a0c3f26b9f981d435d18a323952464b1bd819105298e17
//! The aarch64 kernels of groups of 4: NEON with 16-bit products (`QgemmU8X8KernelNeon`, `QgemmS8S8KernelNeon`), and
//! the dot instructions (`QgemmU8X8KernelUdot`, `QgemmS8S8KernelSdot`). One vector holds 4 columns.
//!
//! The NEON kernel widens both operands to 16 bits and multiplies them into 32 (`smull`), then adds the 4 products
//! of each column pairwise (`addp`); it takes both operands signed, the other sign flipped by the packing. `UDOT` and
//! `SDOT` add the 4 products of each column into its lane at once.
//!
//! `unsafe`: the loads and stores through raw pointers, inside the bounds that [`super::run`] checks.

/// NEON, 16-bit products, both operands signed.
pub(super) mod widen {
    use std::arch::aarch64::{
        int8x16_t, int32x4_t, vaddq_s32, vdup_n_u32, vdupq_n_s8, vdupq_n_s32, vget_low_s8,
        vget_low_s16, vld1q_s8, vmovl_high_s8, vmovl_s8, vmull_high_s16, vmull_s16, vpaddq_s32,
        vreinterpret_s8_u32, vst1q_s32,
    };

    #[target_feature(enable = "neon")]
    fn zero() -> int32x4_t {
        vdupq_n_s32(0)
    }

    #[target_feature(enable = "neon")]
    fn zero_b() -> int8x16_t {
        vdupq_n_s8(0)
    }

    /// # Safety
    ///
    /// `p` holds 16 bytes.
    #[target_feature(enable = "neon")]
    unsafe fn load(p: *const u8) -> int8x16_t {
        // SAFETY: the caller's contract.
        unsafe { vld1q_s8(p.cast()) }
    }

    /// # Safety
    ///
    /// `p` holds 4 elements.
    #[target_feature(enable = "neon")]
    unsafe fn store(p: *mut i32, v: int32x4_t) {
        // SAFETY: the caller's contract.
        unsafe { vst1q_s32(p, v) }
    }

    #[target_feature(enable = "neon")]
    fn dot4(acc: int32x4_t, a4: u32, b: int8x16_t) -> int32x4_t {
        let a16 = vmovl_s8(vreinterpret_s8_u32(vdup_n_u32(a4)));
        let lo = vmovl_s8(vget_low_s8(b));
        let hi = vmovl_high_s8(b);
        let c0 = vmull_s16(vget_low_s16(lo), vget_low_s16(a16));
        let c1 = vmull_high_s16(lo, a16);
        let c2 = vmull_s16(vget_low_s16(hi), vget_low_s16(a16));
        let c3 = vmull_high_s16(hi, a16);
        vaddq_s32(acc, vpaddq_s32(vpaddq_s32(c0, c1), vpaddq_s32(c2, c3)))
    }

    group4_kernel!(feature = "neon", acc = int32x4_t, bvec = int8x16_t, lanes = 4);
}

/// `UDOT`, both operands unsigned.
pub(super) mod udot {
    use std::arch::aarch64::{
        uint8x16_t, uint32x4_t, vdotq_u32, vdupq_n_u8, vdupq_n_u32, vld1q_u8, vreinterpretq_u8_u32,
        vst1q_u32,
    };

    #[target_feature(enable = "neon,dotprod")]
    fn zero() -> uint32x4_t {
        vdupq_n_u32(0)
    }

    #[target_feature(enable = "neon,dotprod")]
    fn zero_b() -> uint8x16_t {
        vdupq_n_u8(0)
    }

    /// # Safety
    ///
    /// `p` holds 16 bytes.
    #[target_feature(enable = "neon,dotprod")]
    unsafe fn load(p: *const u8) -> uint8x16_t {
        // SAFETY: the caller's contract.
        unsafe { vld1q_u8(p) }
    }

    /// # Safety
    ///
    /// `p` holds 4 elements; a sum of 32 bits is the same bits as unsigned or signed.
    #[target_feature(enable = "neon,dotprod")]
    unsafe fn store(p: *mut i32, v: uint32x4_t) {
        // SAFETY: the caller's contract.
        unsafe { vst1q_u32(p.cast(), v) }
    }

    #[target_feature(enable = "neon,dotprod")]
    fn dot4(acc: uint32x4_t, a4: u32, b: uint8x16_t) -> uint32x4_t {
        vdotq_u32(acc, b, vreinterpretq_u8_u32(vdupq_n_u32(a4)))
    }

    group4_kernel!(feature = "neon,dotprod", acc = uint32x4_t, bvec = uint8x16_t, lanes = 4);
}

/// `SDOT`, both operands signed.
pub(super) mod sdot {
    use std::arch::aarch64::{
        int8x16_t, int32x4_t, vdotq_s32, vdupq_n_s8, vdupq_n_s32, vdupq_n_u32, vld1q_s8,
        vreinterpretq_s8_u32, vst1q_s32,
    };

    #[target_feature(enable = "neon,dotprod")]
    fn zero() -> int32x4_t {
        vdupq_n_s32(0)
    }

    #[target_feature(enable = "neon,dotprod")]
    fn zero_b() -> int8x16_t {
        vdupq_n_s8(0)
    }

    /// # Safety
    ///
    /// `p` holds 16 bytes.
    #[target_feature(enable = "neon,dotprod")]
    unsafe fn load(p: *const u8) -> int8x16_t {
        // SAFETY: the caller's contract.
        unsafe { vld1q_s8(p.cast()) }
    }

    /// # Safety
    ///
    /// `p` holds 4 elements.
    #[target_feature(enable = "neon,dotprod")]
    unsafe fn store(p: *mut i32, v: int32x4_t) {
        // SAFETY: the caller's contract.
        unsafe { vst1q_s32(p, v) }
    }

    #[target_feature(enable = "neon,dotprod")]
    fn dot4(acc: int32x4_t, a4: u32, b: int8x16_t) -> int32x4_t {
        vdotq_s32(acc, b, vreinterpretq_s8_u32(vdupq_n_u32(a4)))
    }

    group4_kernel!(feature = "neon,dotprod", acc = int32x4_t, bvec = int8x16_t, lanes = 4);
}
