//! Batched row sums with NEON (AArch64), 16 dimensions at a time.
//!
//! For each block of 16 dimensions the kernel keeps the 16 accumulators in four registers while it adds every row of
//! the batch: it widens the 16 int8 values to i16, multiplies them by the weight (an i8 times a value up to 255 fits an
//! i16 exactly) and adds the products, widened to i32, with wrapping addition. The dimensions past the last full block
//! go through the scalar sum. The result is the scalar one: the same exact products, added with the same wrapping.
//!
//! `unsafe` here (D-151 of the architecture decisions): the vector loads and stores go through pointers into the
//! block `[d, d + 16)` of a row or of the accumulators, which the loop bounds keep inside the slices; NEON is part of
//! every AArch64 target. The tests compare the kernel with the scalar sum on every length and alignment, also under
//! Miri (`scripts/miri-embed.sh`).
#![allow(unsafe_code)]

use std::arch::aarch64::{
    vaddw_high_s16, vaddw_s16, vdupq_n_s16, vget_low_s8, vget_low_s16, vld1q_s8, vld1q_s32,
    vmovl_high_s8, vmovl_s8, vmulq_s16, vst1q_s32,
};

use super::super::pool::add_row;
use super::WeightedRow;

/// Dimensions of one block.
const LANES: usize = 16;

/// Adds `weight × row` of each row to `acc`. Every row is as long as `acc` (the caller checks it).
#[target_feature(enable = "neon")]
pub(super) fn add_rows(acc: &mut [i32], rows: &[WeightedRow<'_>]) {
    let full = acc.len() / LANES * LANES;
    let mut d = 0;
    while d < full {
        let at = acc[d..d + LANES].as_mut_ptr();
        // SAFETY: `at` points to the 16 i32 of `acc[d..d + 16]`, in bounds since `d + 16 <= full <= acc.len()`;
        // the loads take no alignment.
        let (mut a0, mut a1, mut a2, mut a3) = unsafe {
            (vld1q_s32(at), vld1q_s32(at.add(4)), vld1q_s32(at.add(8)), vld1q_s32(at.add(12)))
        };
        for &(row, weight) in rows {
            // SAFETY: `row` is as long as `acc`, so `row[d..d + 16]` is in bounds, and the load takes no alignment.
            let v = unsafe { vld1q_s8(row[d..d + LANES].as_ptr()) };
            let w = vdupq_n_s16(i16::from(weight));
            let lo = vmulq_s16(vmovl_s8(vget_low_s8(v)), w);
            let hi = vmulq_s16(vmovl_high_s8(v), w);
            a0 = vaddw_s16(a0, vget_low_s16(lo));
            a1 = vaddw_high_s16(a1, lo);
            a2 = vaddw_s16(a2, vget_low_s16(hi));
            a3 = vaddw_high_s16(a3, hi);
        }
        // SAFETY: the same 16 i32 of `acc` as the loads, borrowed mutably; the stores take no alignment.
        unsafe {
            vst1q_s32(at, a0);
            vst1q_s32(at.add(4), a1);
            vst1q_s32(at.add(8), a2);
            vst1q_s32(at.add(12), a3);
        }
        d += LANES;
    }
    if full < acc.len() {
        for &(row, weight) in rows {
            add_row(&mut acc[full..], &row[full..], weight);
        }
    }
}
