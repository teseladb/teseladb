// Origin: d5b3a1a220d5c88895e4739a7e778a09fd1e9d3a6fc46b3043429e8975efac00
// Origin: 861d2adbf3266da8e5d37d405ef565d2d6397a717f0b76a51c28f6130ba28f22
// Origin: 711132499fa4e718d286739f0b6cc75a0886089573113b83523deace643e25bf
// Origin: c606dd047e8f37d29dedb596a019846e3ee6ffe7b60b7aaf05fee329852ef985
//! The aarch64 depthwise kernels of the symmetric convolution, from the original's
//! `MlasConvSymDepthwiseS8KernelNeon` and `MlasConvSymDepthwiseU8KernelNeon`, the 3×3 kernels of
//! `DepthwiseQConvKernelSize9Neon` and the 5×5 ones of `qdwconv_kernelsize.cpp`.
//!
//! Each product of a byte and a filter value goes to 16 bits (`smull`), a second one is added in 16 bits that wrap
//! (`smlal`), and the pair goes to the 32-bit sums (`saddw`). The general kernels pair kernel elements 0 and 1, 2 and
//! 3, and so on; the 3×3 kernels pair 0 with 2, 1 with 3, 4 with 6 and 5 with 7, and add 8 alone; the 5×5 kernels pair
//! 0 and 1 up to 22 and 23 and add 24 alone. The kernels of unsigned activations flip the top bit of each byte. They
//! requantize as the convolution kernels.

use std::arch::aarch64::{
    int8x8_t, int16x8_t, int32x4_t, vaddw_high_s16, vaddw_s16, vdupq_n_s16, vget_low_s16, vld1_s8,
    vld1q_s32, vmlal_s8, vmull_s8,
};

use super::neon::{load8, requantize8, scales8, store8};
use super::{DepthwiseArgs, FixedArgs, PostProcess};

/// The 16-bit pairs of the 3×3 kernels.
const PAIRS_3X3: [(usize, Option<usize>); 5] =
    [(0, Some(2)), (1, Some(3)), (4, Some(6)), (5, Some(7)), (8, None)];

/// Which kernel elements a kernel adds in 16 bits.
#[derive(Clone, Copy)]
enum Pairing {
    /// Elements 0 and 1, 2 and 3, and so on, of a kernel of this size; an odd last one alone.
    Consecutive(usize),
    /// The 3×3 kernels' pairs.
    Size9,
}

/// One block of 8 channels of one output: the sums over the kernel's pairs, the bias added, requantized and stored.
///
/// # Safety
/// `rows` holds the kernel's row addresses, each valid for `channel + 8` bytes; `filter` (at channel `channel`) holds
/// `kernel_size` rows of `stride` bytes; the bias and the scale hold the 8 channels; `out` is valid for 8 bytes.
#[target_feature(enable = "neon")]
#[allow(clippy::too_many_arguments)]
unsafe fn block8<const UNSIGNED: bool>(
    rows: *const *const u8,
    channel: usize,
    filter: *const i8,
    stride: usize,
    pairing: Pairing,
    post: &PostProcess,
    flags: u32,
    out: *mut u8,
) {
    // SAFETY: the caller's contract.
    let mut lo: int32x4_t = unsafe { vld1q_s32(post.bias) };
    // SAFETY: the caller's contract.
    let mut hi: int32x4_t = unsafe { vld1q_s32(post.bias.add(4)) };
    // SAFETY: the caller's contract.
    let x = |k: usize| -> int8x8_t { unsafe { load8::<UNSIGNED>((*rows.add(k)).add(channel)) } };
    // SAFETY: the caller's contract.
    let w = |k: usize| -> int8x8_t { unsafe { vld1_s8(filter.add(k * stride)) } };
    let mut add = |first: usize, second: Option<usize>| {
        let mut p: int16x8_t = vmull_s8(w(first), x(first));
        if let Some(second) = second {
            p = vmlal_s8(p, w(second), x(second));
        }
        lo = vaddw_s16(lo, vget_low_s16(p));
        hi = vaddw_high_s16(hi, p);
    };
    match pairing {
        Pairing::Consecutive(ks) => {
            for k in (0..ks).step_by(2) {
                add(k, (k + 1 < ks).then_some(k + 1));
            }
        }
        Pairing::Size9 => {
            for (first, second) in PAIRS_3X3 {
                add(first, second);
            }
        }
    }
    // SAFETY: the caller's contract.
    let scale = unsafe { scales8(post, flags, 0) };
    let bytes = requantize8::<UNSIGNED>(lo, hi, scale, vdupq_n_s16(post.zero_point as i16));
    // SAFETY: the caller's contract.
    unsafe { store8(out, bytes, 8) };
}

/// The post-processing of the channels from `c` on.
fn post_at(post: &PostProcess, flags: u32, c: usize) -> PostProcess {
    PostProcess {
        bias: post.bias.wrapping_add(c),
        scale: if flags & super::FLAG_PER_CHANNEL_SCALE != 0 {
            post.scale.wrapping_add(c)
        } else {
            post.scale
        },
        ..*post
    }
}

/// `MlasConvSymDepthwiseS8KernelNeon`.
///
/// # Safety
/// The contract of [`super::DepthwiseKernel`]; the CPU has NEON.
pub(super) unsafe fn depthwise_s8(a: &DepthwiseArgs) {
    // SAFETY: the caller's contract.
    unsafe { depthwise::<false>(a) }
}

/// `MlasConvSymDepthwiseU8KernelNeon`.
///
/// # Safety
/// As [`depthwise_s8`].
pub(super) unsafe fn depthwise_u8(a: &DepthwiseArgs) {
    // SAFETY: the caller's contract.
    unsafe { depthwise::<true>(a) }
}

/// Up to 16 channels (blocks of 8) of up to 4 outputs, with kernel elements paired 0 and 1, 2 and 3, and so on.
///
/// # Safety
/// As [`depthwise_s8`].
#[target_feature(enable = "neon")]
unsafe fn depthwise<const UNSIGNED: bool>(a: &DepthwiseArgs) {
    let ks = a.kernel_size;
    for r in 0..a.output_count {
        for half in 0..a.channel_count / 8 {
            let c = half * 8;
            // SAFETY: the caller's contract: the rows of output `r`, the filter from the call's first channel, the
            // bias and the scale of its channels, the output of its channels.
            unsafe {
                block8::<UNSIGNED>(
                    a.rows.add(r * ks),
                    a.channel_offset + c,
                    a.filter.add(c),
                    a.channels,
                    Pairing::Consecutive(ks),
                    &post_at(&a.post, a.flags, c),
                    a.flags,
                    a.output.add(r * a.channels + c),
                );
            }
        }
    }
}

/// A fixed-size kernel over every channel (a multiple of 16) and output.
///
/// # Safety
/// The contract of [`super::FixedKernel`] with `kernel_size` rows per output; the CPU has NEON.
#[target_feature(enable = "neon")]
unsafe fn fixed<const UNSIGNED: bool>(a: &FixedArgs, kernel_size: usize, pairing: Pairing) {
    for r in 0..a.output_count {
        for c in (0..a.channels).step_by(8) {
            // SAFETY: the caller's contract, as in `depthwise`.
            unsafe {
                block8::<UNSIGNED>(
                    a.rows.add(r * kernel_size),
                    c,
                    a.filter.add(c),
                    a.channels,
                    pairing,
                    &post_at(&a.post, a.flags, c),
                    a.flags,
                    a.output.add(r * a.channels + c),
                );
            }
        }
    }
}

/// `MlasConvSymDepthwiseKernelSize9Arm64S8S8`.
///
/// # Safety
/// The contract of [`super::FixedKernel`] with 9 rows per output; the CPU has NEON.
pub(super) unsafe fn size9_s8(a: &FixedArgs) {
    // SAFETY: the caller's contract.
    unsafe { fixed::<false>(a, 9, Pairing::Size9) }
}

/// `MlasConvSymDepthwiseKernelSize9Arm64U8S8`.
///
/// # Safety
/// As [`size9_s8`].
pub(super) unsafe fn size9_u8(a: &FixedArgs) {
    // SAFETY: the caller's contract.
    unsafe { fixed::<true>(a, 9, Pairing::Size9) }
}

/// `MlasConvSymDepthwiseKernelSize25ArmS8S8`.
///
/// # Safety
/// The contract of [`super::FixedKernel`] with 25 rows per output; the CPU has NEON.
pub(super) unsafe fn size25_s8(a: &FixedArgs) {
    // SAFETY: the caller's contract.
    unsafe { fixed::<false>(a, 25, Pairing::Consecutive(25)) }
}

/// `MlasConvSymDepthwiseKernelSize25ArmU8S8`.
///
/// # Safety
/// As [`size25_s8`].
pub(super) unsafe fn size25_u8(a: &FixedArgs) {
    // SAFETY: the caller's contract.
    unsafe { fixed::<true>(a, 25, Pairing::Consecutive(25)) }
}
