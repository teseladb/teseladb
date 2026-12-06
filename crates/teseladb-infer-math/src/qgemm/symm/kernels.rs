// Origin: 9c71dc8d3b41b137546eacc2da74be8ba6f6555fc2f75463a5e14b5c43370997
// Origin: a28bd578e3932f328fc0bc1284e415df41a725b10dc7c4d988d65f0351d0917d
// Origin: 239704650e8b969cbffe87d9d2e364971a75c584046313e50b1430428a2f8d94
// Origin: 9130cd6c69f2358d75bb09de981f725b70fac76fdf4838c59c65bdf30ffd0901
// Origin: 031452b8ee16158674a0c3f26b9f981d435d18a323952464b1bd819105298e17
//! The aarch64 kernels of the symmetric product and their packings of `B`, as the original's
//! `MlasSymmQgemmS8DispatchNeon` and `MlasSymmQgemmS8DispatchSdot` (`qgemm_kernel_neon.cpp`, `qgemm_kernel_sdot.cpp`):
//!
//! - NEON (`SymQgemmS8KernelNeon.S`): `B` in blocks of 4 columns, each column 16 values of `K` at a time
//!   (`MlasGemmQuantCopyPackB<MLAS_GEMM_X8S8_KERNEL_NEON>`); 4, 2 or 1 rows per call. For each 16 values of `K` it
//!   multiplies values 0 to 7 into 16 bits (`smull`) and adds them pairwise into 32 bits (`sadalp`), then values 8 to
//!   15 the same way, so no two products share a 16-bit sum; exact sums.
//! - `SDOT` (`SymQgemmS8KernelSdot.S`, and `SymQgemmS8KernelSdotLd64.S` for the cores with narrow loads, which loads
//!   `B` 64 bits at a time): `B` in blocks of 16 columns, each column 4 values of `K` at a time
//!   (`MlasGemmQuantCopyPackB<MLAS_SYMM_GEMM_S8S8_KERNEL_SDOT>`); up to 4 rows per call; exact sums.
//!
//! Every kernel starts from the column sums that the packing scaled by `-zero point of A` and reads each row of `A`
//! a whole number of 16 values of `K`; the packed `B` is zero past `K`. The packings are written here over the layout
//! the original's vector code stores, value by value.
//!
//! `unsafe`: the loads and stores through raw pointers, inside the bounds the operation of `super` checks.
#![allow(unsafe_code)]

use std::arch::aarch64::{
    int8x16_t, int32x4_t, vaddq_s32, vcombine_s8, vdotq_s32, vdupq_n_s32, vdupq_n_u32, vget_low_s8,
    vld1_s8, vld1q_s8, vld1q_s32, vmull_high_s8, vmull_s8, vpadalq_s16, vpaddq_s32,
    vreinterpretq_s8_u32, vst1q_s32,
};

use super::{Dispatch, KernelArgs};

/// The values of `K` of one packed step of both kernels (`PackedK`).
pub(super) const PACKED_K: usize = 16;
/// The rows of a full call of both kernels (`StrideM`).
const STRIDE_M: usize = 4;

/// The NEON dispatch (`MlasSymmQgemmS8DispatchNeon`): one kernel for every core.
pub(super) static NEON: Dispatch = Dispatch {
    name: "neon",
    little: neon,
    big: neon,
    pack: pack_neon,
    stride_m: STRIDE_M,
    packed_k: PACKED_K,
};

/// The `SDOT` dispatch (`MlasSymmQgemmS8DispatchSdot`): 64-bit loads of `B` on the cores with narrow loads.
pub(super) static SDOT: Dispatch = Dispatch {
    name: "sdot",
    little: sdot_ld64,
    big: sdot,
    pack: pack_sdot,
    stride_m: STRIDE_M,
    packed_k: PACKED_K,
};

/// `MlasGemmQuantCopyPackB<MLAS_GEMM_X8S8_KERNEL_NEON>`: blocks of 4 columns; in each, for each 16 values of `K`,
/// the 16 values of each column. `panels` holds the blocks of every column up to the next multiple of 4, `sums` one
/// value per column.
fn pack_neon(b: &[i8], ldb: usize, (n, k): (usize, usize), panels: &mut [i8], sums: &mut [i32]) {
    let kp = k.div_ceil(PACKED_K) * PACKED_K;
    for block in 0..n.div_ceil(4) {
        let base = block * 4 * kp;
        for col in 0..4 {
            let column = block * 4 + col;
            if column >= n {
                continue;
            }
            let mut sum = 0i32;
            for kk in 0..k {
                let v = b[kk * ldb + column];
                panels[base + (kk / PACKED_K) * 64 + col * 16 + kk % PACKED_K] = v;
                sum += i32::from(v);
            }
            sums[column] = sum;
        }
    }
}

/// `MlasGemmQuantCopyPackB<MLAS_SYMM_GEMM_S8S8_KERNEL_SDOT>`: blocks of 16 columns; in each, for each 4 values of
/// `K`, the 4 values of each column.
fn pack_sdot(b: &[i8], ldb: usize, (n, k): (usize, usize), panels: &mut [i8], sums: &mut [i32]) {
    let kp = k.div_ceil(PACKED_K) * PACKED_K;
    for column in 0..n {
        let (block, col) = (column / 16, column % 16);
        let base = block * 16 * kp;
        let mut sum = 0i32;
        for kk in 0..k {
            let v = b[kk * ldb + column];
            panels[base + (kk / 4) * 64 + col * 4 + kk % 4] = v;
            sum += i32::from(v);
        }
        sums[column] = sum;
    }
}

/// Stores the first `count` lanes of `v` at `p`.
///
/// # Safety
///
/// `p` holds `count.min(4)` elements.
#[target_feature(enable = "neon")]
unsafe fn store(p: *mut i32, v: int32x4_t, count: usize) {
    if count >= 4 {
        // SAFETY: the caller's contract.
        unsafe { vst1q_s32(p, v) };
        return;
    }
    let mut lanes = [0i32; 4];
    // SAFETY: `lanes` holds 4 elements.
    unsafe { vst1q_s32(lanes.as_mut_ptr(), v) };
    for (i, &lane) in lanes.iter().enumerate().take(count) {
        // SAFETY: the caller's contract, `i < count`.
        unsafe { p.add(i).write(lane) };
    }
}

/// `MlasSymQgemmS8KernelNeon`: 4 rows when there are 4 or more, else 2 when there are 2 or 3, else 1.
///
/// # Safety
///
/// The contract of [`super::SymmKernel`].
#[target_feature(enable = "neon")]
unsafe fn neon(p: &KernelArgs) -> usize {
    // SAFETY: the caller's contract, for the rows each branch handles.
    unsafe {
        match p.count_m {
            0 | 1 => neon_rows::<1>(p),
            2 | 3 => neon_rows::<2>(p),
            _ => neon_rows::<4>(p),
        }
    }
}

/// The NEON kernel over `R` rows.
///
/// # Safety
///
/// The contract of [`super::SymmKernel`] for `R` rows.
#[target_feature(enable = "neon")]
unsafe fn neon_rows<const R: usize>(p: &KernelArgs) -> usize {
    let blocks_k = p.packed_count_k;
    let mut b = p.b;
    let mut c = p.c;
    let mut sums = p.column_sums;
    let mut left = p.count_n;
    while left > 0 {
        let mut acc = [[vdupq_n_s32(0); 4]; R];
        for g in 0..blocks_k {
            // SAFETY: the block of 4 columns holds `blocks_k` steps of 64 bytes.
            let bv: [int8x16_t; 4] =
                std::array::from_fn(|j| unsafe { vld1q_s8(b.add(g * 64 + j * 16)) });
            for (r, acc_r) in acc.iter_mut().enumerate() {
                // SAFETY: each row holds `blocks_k · 16` bytes.
                let av = unsafe { vld1q_s8(p.a.add(r * p.lda + g * 16).cast()) };
                for (j, acc_rj) in acc_r.iter_mut().enumerate() {
                    // Each group of 8 products goes into 32 bits before the next multiply: two products of
                    // -128 · -128 overflow a 16-bit sum.
                    let low = vmull_s8(vget_low_s8(av), vget_low_s8(bv[j]));
                    *acc_rj = vpadalq_s16(*acc_rj, low);
                    *acc_rj = vpadalq_s16(*acc_rj, vmull_high_s8(av, bv[j]));
                }
            }
        }
        // SAFETY: the column sums go up to the next multiple of 16 columns.
        let column_sums = unsafe { vld1q_s32(sums) };
        for (r, acc_r) in acc.iter().enumerate() {
            let v = vpaddq_s32(vpaddq_s32(acc_r[0], acc_r[1]), vpaddq_s32(acc_r[2], acc_r[3]));
            // SAFETY: row `r` of `C` holds the `left` columns from `c`.
            unsafe { store(c.add(r * p.ldc), vaddq_s32(v, column_sums), left) };
        }
        // The next block of columns, read only while `left > 0`.
        b = b.wrapping_add(blocks_k * 64);
        sums = sums.wrapping_add(4);
        c = c.wrapping_add(4);
        left = left.saturating_sub(4);
    }
    R
}

/// `MlasSymQgemmS8KernelSdot`.
///
/// # Safety
///
/// The contract of [`super::SymmKernel`].
#[target_feature(enable = "neon,dotprod")]
unsafe fn sdot(p: &KernelArgs) -> usize {
    // SAFETY: the caller's contract.
    unsafe { sdot_any::<false>(p) }
}

/// `MlasSymQgemmS8KernelSdotLd64`: the same sums, `B` loaded 64 bits at a time.
///
/// # Safety
///
/// The contract of [`super::SymmKernel`].
#[target_feature(enable = "neon,dotprod")]
unsafe fn sdot_ld64(p: &KernelArgs) -> usize {
    // SAFETY: the caller's contract.
    unsafe { sdot_any::<true>(p) }
}

/// The `SDOT` kernel: up to 4 rows.
///
/// # Safety
///
/// The contract of [`super::SymmKernel`].
#[target_feature(enable = "neon,dotprod")]
unsafe fn sdot_any<const LD64: bool>(p: &KernelArgs) -> usize {
    // SAFETY: the caller's contract, for the rows each branch handles.
    unsafe {
        match p.count_m {
            0 | 1 => sdot_rows::<1, LD64>(p),
            2 => sdot_rows::<2, LD64>(p),
            3 => sdot_rows::<3, LD64>(p),
            _ => sdot_rows::<4, LD64>(p),
        }
    }
}

/// 16 bytes of the packed `B`, in one load or in two of 64 bits.
///
/// # Safety
///
/// `p` holds 16 bytes.
#[target_feature(enable = "neon,dotprod")]
unsafe fn load_b<const LD64: bool>(p: *const i8) -> int8x16_t {
    // SAFETY: the caller's contract.
    unsafe { if LD64 { vcombine_s8(vld1_s8(p), vld1_s8(p.add(8))) } else { vld1q_s8(p) } }
}

/// The `SDOT` kernel over `R` rows.
///
/// # Safety
///
/// The contract of [`super::SymmKernel`] for `R` rows.
#[target_feature(enable = "neon,dotprod")]
unsafe fn sdot_rows<const R: usize, const LD64: bool>(p: &KernelArgs) -> usize {
    let groups = p.packed_count_k * (PACKED_K / 4);
    let mut b = p.b;
    let mut c = p.c;
    let mut sums = p.column_sums;
    let mut left = p.count_n;
    while left > 0 {
        // SAFETY: the column sums go up to the next multiple of 16 columns.
        let start: [int32x4_t; 4] = std::array::from_fn(|q| unsafe { vld1q_s32(sums.add(q * 4)) });
        let mut acc = [start; R];
        for g in 0..groups {
            // SAFETY: the block of 16 columns holds `groups` steps of 64 bytes.
            let bv: [int8x16_t; 4] =
                std::array::from_fn(|q| unsafe { load_b::<LD64>(b.add(g * 64 + q * 16)) });
            for (r, acc_r) in acc.iter_mut().enumerate() {
                // SAFETY: each row holds `groups · 4` bytes.
                let a4 = unsafe { p.a.add(r * p.lda + g * 4).cast::<u32>().read_unaligned() };
                let av = vreinterpretq_s8_u32(vdupq_n_u32(a4));
                for (q, acc_rq) in acc_r.iter_mut().enumerate() {
                    *acc_rq = vdotq_s32(*acc_rq, bv[q], av);
                }
            }
        }
        for (r, acc_r) in acc.iter().enumerate() {
            for (q, &v) in acc_r.iter().enumerate() {
                let count = left.saturating_sub(q * 4);
                if count > 0 {
                    // SAFETY: row `r` of `C` holds the `left` columns from `c`.
                    unsafe { store(c.add(r * p.ldc + q * 4), v, count) };
                }
            }
        }
        // The next block of columns, read only while `left > 0`.
        b = b.wrapping_add(groups * 64);
        sums = sums.wrapping_add(16);
        c = c.wrapping_add(16);
        left = left.saturating_sub(16);
    }
    R
}
