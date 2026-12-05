// Origin: f09da057af3fd54fd732d2c01d1076405dc970a684f71a6bda08d309fa9a7986
// Origin: fc562137143d9889d2d131ea9cd17b0a20c743b043ad4e66fe2430b2db063302
// Origin: af631e6ef08d4ee60ca7c2ebc172429c1e2790bd7ab05f510956646baffa0d37
// Origin: 5549c2964f1efaa5aed9ad7c60754fa6733ba1fe402f5ebc604cdbd23b6de7d5
//! The aarch64 kernels of I8MM (`QgemmU8X8KernelUmmla`, `QgemmS8S8KernelSmmla`): `UMMLA` and `SMMLA` multiply a tile
//! of 2 rows by 8 bytes of `A` by a tile of 2 columns by 8 bytes of `B` and add the 2 × 2 sums into one vector. The
//! instructions have no stable intrinsic, so each runs in `asm!` with the original's instruction.
//!
//! The panels keep groups of 4 (`super::super::pack`); two consecutive groups of 4 columns zipped by words give the
//! tiles of 2 columns by 8 (`zip1`, `zip2`), and two rows of 8 bytes of `A` make the tile of `A`.
//!
//! `unsafe`: the loads and stores through raw pointers, inside the bounds that [`super::run`] checks, and the
//! `asm!` of one instruction on registers only.

use std::arch::aarch64::{
    uint8x16_t, uint32x4_t, vcombine_u8, vdupq_n_u32, vgetq_lane_u32, vld1_u8, vld1q_u8,
    vreinterpretq_u8_u32, vreinterpretq_u32_u8, vzip1q_u32, vzip2q_u32,
};

use crate::qgemm::pack::{GROUP_BYTES, PANEL, ROWS};

/// The 2 × 2 tiles of the outputs: [`ROWS`] / 2 pairs of rows by [`PANEL`] / 2 pairs of columns.
const TILES: usize = PANEL / 2;

/// `acc + a · bᵀ` on tiles of 2 × 8, signed or not.
///
/// # Safety
///
/// The CPU has I8MM.
#[target_feature(enable = "neon,i8mm")]
unsafe fn mmla<const SIGNED: bool>(acc: uint32x4_t, a: uint8x16_t, b: uint8x16_t) -> uint32x4_t {
    let mut out = acc;
    // SAFETY: one instruction on three vector registers, no memory, no flags; I8MM by the caller's contract.
    unsafe {
        if SIGNED {
            std::arch::asm!("smmla {0:v}.4s, {1:v}.16b, {2:v}.16b", inout(vreg) out, in(vreg) a, in(vreg) b,
                options(pure, nomem, nostack, preserves_flags));
        } else {
            std::arch::asm!("ummla {0:v}.4s, {1:v}.16b, {2:v}.16b", inout(vreg) out, in(vreg) a, in(vreg) b,
                options(pure, nomem, nostack, preserves_flags));
        }
    }
    out
}

/// The sums of [`ROWS`] rows of `a` by the panel `b`, into `out`.
///
/// # Safety
///
/// `a` holds `ROWS` rows of `kp` bytes, `b` holds `kp / 4` groups of the panel, `out` holds `ROWS · PANEL` elements,
/// `kp` is a multiple of 8; the CPU has I8MM.
#[target_feature(enable = "neon,i8mm")]
pub(super) unsafe fn raw<const SIGNED: bool>(a: *const u8, kp: usize, b: *const u8, out: *mut i32) {
    let mut acc = [[vdupq_n_u32(0); TILES]; ROWS / 2];
    for g8 in 0..kp / 8 {
        let mut bt = [vreinterpretq_u8_u32(vdupq_n_u32(0)); TILES];
        for q in 0..PANEL / 4 {
            // SAFETY: groups `2 · g8` and `2 · g8 + 1 < kp / 4` of the panel, 16 bytes at `16q < 64`.
            let (x, y) = unsafe {
                let p = b.add(2 * g8 * GROUP_BYTES + 16 * q);
                (
                    vreinterpretq_u32_u8(vld1q_u8(p)),
                    vreinterpretq_u32_u8(vld1q_u8(p.add(GROUP_BYTES))),
                )
            };
            bt[2 * q] = vreinterpretq_u8_u32(vzip1q_u32(x, y));
            bt[2 * q + 1] = vreinterpretq_u8_u32(vzip2q_u32(x, y));
        }
        for (p, row) in acc.iter_mut().enumerate() {
            // SAFETY: bytes `8 · g8..8 · g8 + 8 ≤ kp` of rows `2p` and `2p + 1 < ROWS` of `a`.
            let at = unsafe {
                vcombine_u8(
                    vld1_u8(a.add(2 * p * kp + 8 * g8)),
                    vld1_u8(a.add((2 * p + 1) * kp + 8 * g8)),
                )
            };
            for (x, t) in row.iter_mut().zip(&bt) {
                // SAFETY: I8MM by the caller's contract.
                *x = unsafe { mmla::<SIGNED>(*x, at, *t) };
            }
        }
    }
    for (p, row) in acc.iter().enumerate() {
        for (t, x) in row.iter().enumerate() {
            let lanes = [
                vgetq_lane_u32::<0>(*x),
                vgetq_lane_u32::<1>(*x),
                vgetq_lane_u32::<2>(*x),
                vgetq_lane_u32::<3>(*x),
            ];
            for (i, v) in lanes.into_iter().enumerate() {
                let (r, c) = (2 * p + i / 2, 2 * t + i % 2);
                // SAFETY: output `r · PANEL + c` with `r < ROWS` and `c < PANEL`; the bits of a sum of 32 bits.
                unsafe { *out.add(r * PANEL + c) = v as i32 };
            }
        }
    }
}
