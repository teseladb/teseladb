// Origin: e7ba6b42ed38c1a56c48611ad3fc23d2ba8fb76ca9f0f0c1c373efe11aa32b82
// Origin: f29d20693c71cbd304867c6784af1e7a0d0a7624c0ba1465364a3e31e403c003
// Origin: 1c1c1a723ec7dbcd695032def83fac4ca0146a9ceb3dbbb8d922cdb3b8dbd674
// Origin: cf591cdb92060129f5d41ce7bf64df926d20020cb5834cc2a2ab42841293b374
// Origin: d4675eb58cc02b9cc613cbdad07e64c1a906e4cd6fb567106ce90fc70d3115aa
//! The aarch64 kernels of the symmetric convolution, from the original's `ConvSymS8KernelNeon`,
//! `ConvSymU8KernelNeon`, `ConvSymS8KernelDot`, `ConvSymS8KernelDotLd64` and `ConvSymU8KernelDot`, and the dispatch
//! tables of `convsym.cpp` for aarch64.
//!
//! The NEON kernels compute 8 output channels of 1 or 2 outputs: in blocks of 16 input channels, the product of
//! channel `c` and that of channel `c + 8` are added in 16 bits (`smull`, `smlal`, which wrap) before they go to the
//! 32-bit sums (`sadalp`); a last block of 8 channels goes alone. The dot kernels compute every output channel, by
//! blocks of 16, of up to 4 outputs with `sdot`, exact. The kernels of unsigned activations flip the top bit of each
//! byte (`eor 0x80`) and work on signed values. The kernel of the cores with narrow loads (`DotLd64`) loads the filter
//! 64 bits at a time and computes the same sums. All of them requantize as the original: `fcvtns` of the scaled sum,
//! saturated to 16 bits, the zero point added with saturation, saturated to 8 bits.

use std::arch::aarch64::{
    float32x4_t, int8x8_t, int8x16_t, int16x8_t, int32x4_t, uint8x8_t, vaddq_s32, vcombine_s8,
    vcombine_s16, vcvtnq_s32_f32, vcvtq_f32_s32, vdotq_s32, vdup_n_u8, vdupq_n_f32, vdupq_n_s16,
    vdupq_n_s32, veor_u8, vld1_s8, vld1_u8, vld1q_f32, vld1q_s8, vld1q_s32, vmlal_s8, vmull_s8,
    vmulq_f32, vpadalq_s16, vpaddq_s32, vqaddq_s16, vqmovn_s16, vqmovn_s32, vqmovun_s16,
    vreinterpret_s8_u8, vreinterpret_u8_s8, vreinterpretq_s8_s32, vst1_u8,
};

use super::depthwise_neon;
use super::{ConvArgs, Dispatch, FLAG_PER_CHANNEL_SCALE, KernelInput, PostProcess};

const fn neon_table(name: &'static str, unsigned: bool) -> Dispatch {
    let kernel = if unsigned { conv_neon_u8 } else { conv_neon_s8 };
    Dispatch {
        name,
        kernel,
        kernel_little: kernel,
        depthwise: if unsigned {
            depthwise_neon::depthwise_u8
        } else {
            depthwise_neon::depthwise_s8
        },
        depthwise_3x3: Some(if unsigned {
            depthwise_neon::size9_u8
        } else {
            depthwise_neon::size9_s8
        }),
        depthwise_5x5: Some(if unsigned {
            depthwise_neon::size25_u8
        } else {
            depthwise_neon::size25_s8
        }),
        filter_input_channel_pack: 8,
        filter_output_channel_pack: 8,
        kernel_channel_count: 8,
        kernel_output_count: 2,
        input_channel_alignment: 8,
        output_channel_alignment: 8,
        depthwise_channel_count: 16,
        depthwise_output_count: 4,
        fixup_input_zero_point: unsigned,
    }
}

const fn dot_table(name: &'static str, unsigned: bool) -> Dispatch {
    Dispatch {
        name,
        kernel: if unsigned { conv_dot_u8 } else { conv_dot_s8 },
        kernel_little: if unsigned { conv_dot_u8 } else { conv_dot_s8_ld64 },
        depthwise: if unsigned {
            depthwise_neon::depthwise_u8
        } else {
            depthwise_neon::depthwise_s8
        },
        depthwise_3x3: Some(if unsigned {
            depthwise_neon::size9_u8
        } else {
            depthwise_neon::size9_s8
        }),
        depthwise_5x5: Some(if unsigned {
            depthwise_neon::size25_u8
        } else {
            depthwise_neon::size25_s8
        }),
        filter_input_channel_pack: 4,
        filter_output_channel_pack: 16,
        kernel_channel_count: 0,
        kernel_output_count: 4,
        input_channel_alignment: 4,
        output_channel_alignment: 16,
        depthwise_channel_count: 16,
        depthwise_output_count: 4,
        fixup_input_zero_point: unsigned,
    }
}

/// `MlasConvSymU8DispatchNeon`.
pub(crate) static U8_NEON: Dispatch = neon_table("neon-u8", true);
/// `MlasConvSymS8DispatchNeon`.
pub(crate) static S8_NEON: Dispatch = neon_table("neon-s8", false);
/// `MlasConvSymU8DispatchDot`.
pub(crate) static U8_DOT: Dispatch = dot_table("dot-u8", true);
/// `MlasConvSymS8DispatchDot`.
pub(crate) static S8_DOT: Dispatch = dot_table("dot-s8", false);

/// The address of row `r` (of `count`) of kernel element `k`; a row past the count is the first one, as the
/// original's.
///
/// # Safety
/// The input holds `count` outputs of `kernel_size` rows (or `count` direct rows).
#[inline(always)]
unsafe fn row(a: &ConvArgs, r: usize, k: usize) -> *const u8 {
    let r = if r < a.output_count { r } else { 0 };
    match a.input {
        // SAFETY: the caller's contract.
        KernelInput::Direct(base) => unsafe { base.add(r * a.input_channels) },
        // SAFETY: the caller's contract.
        KernelInput::Indirect(table) => unsafe { *table.add(r * a.kernel_size + k) },
    }
}

/// The 8 bytes of the activations at `p`, as signed values.
///
/// # Safety
/// `p` is valid for 8 bytes.
#[inline]
#[target_feature(enable = "neon")]
pub(super) unsafe fn load8<const UNSIGNED: bool>(p: *const u8) -> int8x8_t {
    // SAFETY: the caller's contract.
    let v = unsafe { vld1_u8(p) };
    vreinterpret_s8_u8(if UNSIGNED { veor_u8(v, vdup_n_u8(0x80)) } else { v })
}

/// The requantized bytes of 8 sums (bias included) with their 8 scales.
#[inline]
#[target_feature(enable = "neon")]
pub(super) fn requantize8<const UNSIGNED: bool>(
    lo: int32x4_t,
    hi: int32x4_t,
    scale: [float32x4_t; 2],
    zero_point: int16x8_t,
) -> uint8x8_t {
    let lo = vcvtnq_s32_f32(vmulq_f32(vcvtq_f32_s32(lo), scale[0]));
    let hi = vcvtnq_s32_f32(vmulq_f32(vcvtq_f32_s32(hi), scale[1]));
    let words = vqaddq_s16(vcombine_s16(vqmovn_s32(lo), vqmovn_s32(hi)), zero_point);
    if UNSIGNED { vqmovun_s16(words) } else { vreinterpret_u8_s8(vqmovn_s16(words)) }
}

/// The 8 scales of the channels from `c` on.
///
/// # Safety
/// The scale holds the channels' values when it is per channel, one value otherwise.
#[inline]
#[target_feature(enable = "neon")]
pub(super) unsafe fn scales8(post: &PostProcess, flags: u32, c: usize) -> [float32x4_t; 2] {
    if flags & FLAG_PER_CHANNEL_SCALE != 0 {
        // SAFETY: the caller's contract.
        unsafe { [vld1q_f32(post.scale.add(c)), vld1q_f32(post.scale.add(c + 4))] }
    } else {
        // SAFETY: the caller's contract.
        let s = vdupq_n_f32(unsafe { *post.scale });
        [s, s]
    }
}

/// Stores the first `n` of 8 bytes at `p`.
///
/// # Safety
/// `p` is valid for `n` bytes, `n <= 8`.
#[inline]
#[target_feature(enable = "neon")]
pub(super) unsafe fn store8(p: *mut u8, v: uint8x8_t, n: usize) {
    if n >= 8 {
        // SAFETY: the caller's contract.
        unsafe { vst1_u8(p, v) };
        return;
    }
    let mut tmp = [0u8; 8];
    // SAFETY: `tmp` holds 8 bytes.
    unsafe { vst1_u8(tmp.as_mut_ptr(), v) };
    // SAFETY: the caller's contract.
    unsafe { std::ptr::copy_nonoverlapping(tmp.as_ptr(), p, n) };
}

/// `MlasConvSymS8KernelNeon`.
///
/// # Safety
/// The contract of [`super::ConvKernel`]; the CPU has NEON.
unsafe fn conv_neon_s8(a: &ConvArgs) {
    // SAFETY: the caller's contract.
    unsafe { conv_neon::<false>(a) }
}

/// `MlasConvSymU8KernelNeon`.
///
/// # Safety
/// As [`conv_neon_s8`].
unsafe fn conv_neon_u8(a: &ConvArgs) {
    // SAFETY: the caller's contract.
    unsafe { conv_neon::<true>(a) }
}

/// 8 channels of 1 or 2 outputs with 16-bit pairs of products.
///
/// # Safety
/// As [`conv_neon_s8`].
#[target_feature(enable = "neon")]
unsafe fn conv_neon<const UNSIGNED: bool>(a: &ConvArgs) {
    let kc = a.input_channels;
    let mut acc = [[vdupq_n_s32(0); 8]; 2];
    let mut f = a.filter;
    for k in 0..a.kernel_size {
        // SAFETY: the caller's contract gives the rows of both outputs (the first one twice for one output).
        let rows = unsafe { [row(a, 0, k), row(a, 1, k)] };
        let mut i = 0;
        while kc - i >= 16 {
            for (r, acc) in acc.iter_mut().enumerate() {
                // SAFETY: `i + 16 <= kc`, inside the row.
                let (x0, x1) = unsafe {
                    (load8::<UNSIGNED>(rows[r].add(i)), load8::<UNSIGNED>(rows[r].add(i + 8)))
                };
                for (j, acc) in acc.iter_mut().enumerate() {
                    // SAFETY: two packed blocks of 8 channels by 8 input channels lie at `f` and `f + 64`.
                    let (w0, w1) = unsafe { (vld1_s8(f.add(j * 8)), vld1_s8(f.add(64 + j * 8))) };
                    *acc = vpadalq_s16(*acc, vmlal_s8(vmull_s8(w0, x0), w1, x1));
                }
            }
            // SAFETY: the next blocks of the packed filter.
            f = unsafe { f.add(128) };
            i += 16;
        }
        if i < kc {
            for (r, acc) in acc.iter_mut().enumerate() {
                // SAFETY: `i + 8 == kc`, inside the row.
                let x0 = unsafe { load8::<UNSIGNED>(rows[r].add(i)) };
                for (j, acc) in acc.iter_mut().enumerate() {
                    // SAFETY: one packed block lies at `f`.
                    let w0 = unsafe { vld1_s8(f.add(j * 8)) };
                    *acc = vpadalq_s16(*acc, vmull_s8(w0, x0));
                }
            }
            // SAFETY: the next block of the packed filter.
            f = unsafe { f.add(64) };
        }
    }
    let post = &a.post;
    // SAFETY: the bias and the scale hold the 8 channels of the call.
    let (bias, scale) =
        unsafe { ([vld1q_s32(post.bias), vld1q_s32(post.bias.add(4))], scales8(post, a.flags, 0)) };
    let zero_point = vdupq_n_s16(post.zero_point as i16);
    for (r, acc) in acc.iter().enumerate().take(a.output_count.min(2)) {
        let lo = vpaddq_s32(vpaddq_s32(acc[0], acc[1]), vpaddq_s32(acc[2], acc[3]));
        let hi = vpaddq_s32(vpaddq_s32(acc[4], acc[5]), vpaddq_s32(acc[6], acc[7]));
        let bytes = requantize8::<UNSIGNED>(
            vaddq_s32(lo, bias[0]),
            vaddq_s32(hi, bias[1]),
            scale,
            zero_point,
        );
        // SAFETY: the output holds the call's channels of each of its outputs.
        unsafe { store8(a.output.add(r * a.output_channels), bytes, a.channel_count) };
    }
}

/// `MlasConvSymS8KernelDot`.
///
/// # Safety
/// The contract of [`super::ConvKernel`]; the CPU has NEON and the dot instructions.
unsafe fn conv_dot_s8(a: &ConvArgs) {
    // SAFETY: the caller's contract.
    unsafe { conv_dot::<false, false>(a) }
}

/// `MlasConvSymS8KernelDotLd64`.
///
/// # Safety
/// As [`conv_dot_s8`].
unsafe fn conv_dot_s8_ld64(a: &ConvArgs) {
    // SAFETY: the caller's contract.
    unsafe { conv_dot::<false, true>(a) }
}

/// `MlasConvSymU8KernelDot`.
///
/// # Safety
/// As [`conv_dot_s8`].
unsafe fn conv_dot_u8(a: &ConvArgs) {
    // SAFETY: the caller's contract.
    unsafe { conv_dot::<true, false>(a) }
}

/// 16 bytes of the packed filter, in one load or two of 64 bits.
///
/// # Safety
/// `p` is valid for 16 bytes.
#[inline]
#[target_feature(enable = "neon")]
unsafe fn load_filter<const NARROW: bool>(p: *const i8) -> int8x16_t {
    if NARROW {
        // SAFETY: the caller's contract.
        unsafe { vcombine_s8(vld1_s8(p), vld1_s8(p.add(8))) }
    } else {
        // SAFETY: the caller's contract.
        unsafe { vld1q_s8(p) }
    }
}

/// Every channel, by blocks of 16, of up to 4 outputs with `sdot`.
///
/// # Safety
/// As [`conv_dot_s8`].
#[target_feature(enable = "neon,dotprod")]
unsafe fn conv_dot<const UNSIGNED: bool, const NARROW: bool>(a: &ConvArgs) {
    let (ic, ks) = (a.input_channels, a.kernel_size);
    let flip = if UNSIGNED { 0x8080_8080u32 } else { 0 };
    let zero_point = vdupq_n_s16(a.post.zero_point as i16);
    let count = a.output_count.min(4);
    for block in 0..a.channel_count.div_ceil(16) {
        let mut acc = [[vdupq_n_s32(0); 4]; 4];
        // SAFETY: each block of 16 channels holds `16 × ic × ks` packed bytes.
        let mut f = unsafe { a.filter.add(block * 16 * ic * ks) };
        for k in 0..ks {
            // SAFETY: the caller's contract gives the rows of every output (the first one for the missing ones).
            let rows = unsafe { [row(a, 0, k), row(a, 1, k), row(a, 2, k), row(a, 3, k)] };
            for i in (0..ic).step_by(4) {
                // SAFETY: 64 packed bytes of 16 channels by 4 input channels lie at `f`.
                let w = unsafe {
                    [
                        load_filter::<NARROW>(f),
                        load_filter::<NARROW>(f.add(16)),
                        load_filter::<NARROW>(f.add(32)),
                        load_filter::<NARROW>(f.add(48)),
                    ]
                };
                for (r, acc) in acc.iter_mut().enumerate() {
                    // SAFETY: `i + 4 <= ic`, inside the row.
                    let x = unsafe { rows[r].add(i).cast::<u32>().read_unaligned() } ^ flip;
                    let x = vreinterpretq_s8_s32(vdupq_n_s32(x as i32));
                    for q in 0..4 {
                        acc[q] = vdotq_s32(acc[q], w[q], x);
                    }
                }
                // SAFETY: the next 64 packed bytes.
                f = unsafe { f.add(64) };
            }
        }
        let c = block * 16;
        let post = &a.post;
        // SAFETY: the bias and the scale hold the call's channels, a multiple of 16.
        let (bias, scale) = unsafe {
            (
                [
                    vld1q_s32(post.bias.add(c)),
                    vld1q_s32(post.bias.add(c + 4)),
                    vld1q_s32(post.bias.add(c + 8)),
                    vld1q_s32(post.bias.add(c + 12)),
                ],
                [scales8(post, a.flags, c), scales8(post, a.flags, c + 8)],
            )
        };
        for (r, acc) in acc.iter().enumerate().take(count) {
            for half in 0..2 {
                let lo = vaddq_s32(acc[half * 2], bias[half * 2]);
                let hi = vaddq_s32(acc[half * 2 + 1], bias[half * 2 + 1]);
                let bytes = requantize8::<UNSIGNED>(lo, hi, scale[half], zero_point);
                // SAFETY: the output holds the call's channels of each of its outputs.
                unsafe { store8(a.output.add(r * a.output_channels + c + half * 8), bytes, 8) };
            }
        }
    }
}
