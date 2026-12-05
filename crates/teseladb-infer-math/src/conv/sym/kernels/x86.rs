// Origin: ab0e4d96b28bae80c053d47ea2fe683d401569a1f9078059e656b942694fbd72
// Origin: 25d1d8ec364b81e96996fc8d1d810e50c0c8b7d2490965720c735802bc03dfa5
// Origin: cfe81cc510775ee66254fa0b42a9178dd7210b8832190eda52de7ae376917cf2
//! The x86_64 kernels of the symmetric convolution, from the original's `ConvSymKernelAvx2.S` (with its AVX-VNNI
//! kernels), `ConvSymKernelAvx512Core.S` (with its AVX-512 VNNI kernels) and their shared `ConvSymKernelCommon.h`, and
//! the dispatch tables of `convsym.cpp` for x86_64. They take unsigned activations only.
//!
//! The convolution kernels broadcast 4 input channels of each output and multiply them by 4 input channels of 16
//! output channels of the packed filter: AVX2 and AVX-512 (core) with `vpmaddubsw`, which adds each pair of products
//! in 16 bits with saturation, then `vpmaddwd` by ones; AVX-VNNI and AVX-512 VNNI with `vpdpbusds`. The depthwise
//! kernels widen the bytes to 32 bits and multiply them exactly. AVX2 computes 8 or 16 channels of up to 4 outputs
//! (6 with AVX-VNNI), AVX-512 up to 64 channels of up to 6. The requantization adds the bias, converts to `f32`,
//! multiplies by the scale, clips to the range the zero point leaves, rounds to the nearest even integer
//! (`vcvtps2dq`), adds the zero point and packs to bytes with unsigned saturation.

use std::arch::x86_64::{
    __m256, __m256i, __m512i, __mmask16, _mm_loadl_epi64, _mm_loadu_si128, _mm_packus_epi16,
    _mm_packus_epi32, _mm_storel_epi64, _mm_storeu_si128, _mm256_add_epi32, _mm256_castsi256_si128,
    _mm256_cvtepi8_epi32, _mm256_cvtepi32_ps, _mm256_cvtepu8_epi32, _mm256_cvtps_epi32,
    _mm256_dpbusds_avx_epi32, _mm256_extracti128_si256, _mm256_loadu_ps, _mm256_loadu_si256,
    _mm256_madd_epi16, _mm256_maddubs_epi16, _mm256_max_ps, _mm256_min_ps, _mm256_mul_ps,
    _mm256_set1_epi16, _mm256_set1_epi32, _mm256_set1_ps, _mm256_setzero_si256, _mm512_add_epi32,
    _mm512_cvtepi8_epi32, _mm512_cvtepi32_ps, _mm512_cvtepu8_epi32, _mm512_cvtps_epi32,
    _mm512_dpbusds_epi32, _mm512_loadu_si512, _mm512_madd_epi16, _mm512_maddubs_epi16,
    _mm512_mask_cvtusepi32_storeu_epi8, _mm512_maskz_loadu_epi32, _mm512_maskz_loadu_ps,
    _mm512_max_ps, _mm512_min_ps, _mm512_mul_ps, _mm512_set1_epi16, _mm512_set1_epi32,
    _mm512_set1_ps, _mm512_setzero_si512,
};

use super::{ConvArgs, DepthwiseArgs, Dispatch, FLAG_PER_CHANNEL_SCALE, KernelInput, PostProcess};

#[allow(clippy::too_many_arguments)]
const fn table(
    name: &'static str,
    kernel: super::ConvKernel,
    depthwise: super::DepthwiseKernel,
    channels: usize,
    outputs: usize,
    output_alignment: usize,
    depthwise_outputs: usize,
) -> Dispatch {
    Dispatch {
        name,
        kernel,
        kernel_little: kernel,
        depthwise,
        filter_input_channel_pack: 4,
        filter_output_channel_pack: 16,
        kernel_channel_count: channels,
        kernel_output_count: outputs,
        input_channel_alignment: 4,
        output_channel_alignment: output_alignment,
        depthwise_channel_count: channels,
        depthwise_output_count: depthwise_outputs,
        fixup_input_zero_point: false,
    }
}

/// `MlasConvSymDispatchAvx2`.
pub(crate) static AVX2: Dispatch = table("avx2", conv_avx2, depthwise_avx2, 16, 4, 8, 4);
/// `MlasConvSymDispatchAvxVnni`.
pub(crate) static AVX_VNNI: Dispatch =
    table("avxvnni", conv_avxvnni, depthwise_avxvnni, 16, 6, 8, 4);
/// `MlasConvSymDispatchAvx512Core`.
pub(crate) static AVX512_CORE: Dispatch =
    table("avx512core", conv_avx512core, depthwise_avx512core, 64, 6, 4, 6);
/// `MlasConvSymDispatchAvx512Vnni`.
pub(crate) static AVX512_VNNI: Dispatch =
    table("avx512vnni", conv_avx512vnni, depthwise_avx512vnni, 64, 6, 4, 6);

/// The address of row `r` of kernel element `k`.
///
/// # Safety
/// The input holds `output_count` outputs of `kernel_size` rows (or `output_count` direct rows), `r < output_count`.
#[inline(always)]
unsafe fn row(a: &ConvArgs, r: usize, k: usize) -> *const u8 {
    match a.input {
        // SAFETY: the caller's contract.
        KernelInput::Direct(base) => unsafe { base.add(r * a.input_channels) },
        // SAFETY: the caller's contract.
        KernelInput::Indirect(table) => unsafe { *table.add(r * a.kernel_size + k) },
    }
}

/// The 4 activation bytes at `p` as one broadcast word.
///
/// # Safety
/// `p` is valid for 4 bytes.
#[inline(always)]
unsafe fn word(p: *const u8) -> i32 {
    // SAFETY: the caller's contract.
    unsafe { p.cast::<i32>().read_unaligned() }
}

/// 8 channels of 256-bit sums: bias, scale, clip, round, zero point.
#[target_feature(enable = "avx2")]
fn requantize256(acc: __m256i, bias: __m256i, scale: __m256, post: &PostProcess) -> __m256i {
    let v = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_add_epi32(acc, bias)), scale);
    let v =
        _mm256_min_ps(_mm256_max_ps(v, _mm256_set1_ps(post.minimum)), _mm256_set1_ps(post.maximum));
    _mm256_add_epi32(_mm256_cvtps_epi32(v), _mm256_set1_epi32(post.zero_point))
}

/// The bias and the scale of the 8 channels from `c` on.
///
/// # Safety
/// The bias holds those channels, and the scale too when it is per channel.
#[target_feature(enable = "avx2")]
unsafe fn post256(post: &PostProcess, flags: u32, c: usize) -> (__m256i, __m256) {
    // SAFETY: the caller's contract.
    let bias = unsafe { _mm256_loadu_si256(post.bias.add(c).cast()) };
    let scale = if flags & FLAG_PER_CHANNEL_SCALE != 0 {
        // SAFETY: the caller's contract.
        unsafe { _mm256_loadu_ps(post.scale.add(c)) }
    } else {
        // SAFETY: the caller's contract: one scale.
        _mm256_set1_ps(unsafe { *post.scale })
    };
    (bias, scale)
}

/// Packs 8 or 16 requantized channels to bytes and stores them.
///
/// # Safety
/// `out` is valid for `channels` bytes, 8 or 16.
#[target_feature(enable = "avx2")]
unsafe fn store256(out: *mut u8, lo: __m256i, hi: __m256i, channels: usize) {
    let lo = _mm_packus_epi32(_mm256_castsi256_si128(lo), _mm256_extracti128_si256::<1>(lo));
    if channels > 8 {
        let hi = _mm_packus_epi32(_mm256_castsi256_si128(hi), _mm256_extracti128_si256::<1>(hi));
        // SAFETY: the caller's contract.
        unsafe { _mm_storeu_si128(out.cast(), _mm_packus_epi16(lo, hi)) };
    } else {
        // SAFETY: the caller's contract.
        unsafe { _mm_storel_epi64(out.cast(), _mm_packus_epi16(lo, lo)) };
    }
}

macro_rules! conv256 {
    ($name:ident, $feature:literal, $rows:literal, |$acc:ident, $b:ident, $w:ident| $madd:expr) => {
        /// A convolution kernel of 8 or 16 channels.
        ///
        /// # Safety
        /// The contract of [`super::ConvKernel`]; the CPU has the kernel's instructions.
        #[target_feature(enable = $feature)]
        unsafe fn $name(a: &ConvArgs) {
            let count = a.output_count.min($rows);
            let mut acc = [[_mm256_setzero_si256(); 2]; $rows];
            let mut f = a.filter;
            for k in 0..a.kernel_size {
                let mut rows = [std::ptr::null::<u8>(); $rows];
                for (r, p) in rows.iter_mut().enumerate().take(count) {
                    // SAFETY: `r < output_count`.
                    *p = unsafe { row(a, r, k) };
                }
                for i in (0..a.input_channels).step_by(4) {
                    // SAFETY: 64 packed bytes of 16 channels by 4 input channels lie at `f`.
                    let w = unsafe {
                        [_mm256_loadu_si256(f.cast()), _mm256_loadu_si256(f.add(32).cast())]
                    };
                    for r in 0..count {
                        // SAFETY: `i + 4 <= input_channels`, inside the row.
                        let $b = _mm256_set1_epi32(unsafe { word(rows[r].add(i)) });
                        for h in 0..2 {
                            let ($acc, $w) = (acc[r][h], w[h]);
                            acc[r][h] = $madd;
                        }
                    }
                    // SAFETY: the next 64 packed bytes.
                    f = unsafe { f.add(64) };
                }
            }
            let halves = if a.channel_count > 8 { 2 } else { 1 };
            let mut out = [[_mm256_setzero_si256(); 2]; $rows];
            for h in 0..halves {
                // SAFETY: the bias and the scale hold the call's channels.
                let (bias, scale) = unsafe { post256(&a.post, a.flags, h * 8) };
                for r in 0..count {
                    out[r][h] = requantize256(acc[r][h], bias, scale, &a.post);
                }
            }
            for r in 0..count {
                // SAFETY: the output holds the call's channels of each of its outputs.
                unsafe {
                    store256(
                        a.output.add(r * a.output_channels),
                        out[r][0],
                        out[r][1],
                        a.channel_count,
                    )
                };
            }
        }
    };
}

conv256!(conv_avx2, "avx2", 4, |acc, b, w| _mm256_add_epi32(
    acc,
    _mm256_madd_epi16(_mm256_maddubs_epi16(b, w), _mm256_set1_epi16(1))
));
conv256!(conv_avxvnni, "avx2,avxvnni", 6, |acc, b, w| _mm256_dpbusds_avx_epi32(acc, b, w));

macro_rules! depthwise256 {
    ($name:ident, $feature:literal, |$acc:ident, $x:ident, $w:ident| $madd:expr) => {
        /// A depthwise kernel of 16 channels of up to 4 outputs.
        ///
        /// # Safety
        /// The contract of [`super::DepthwiseKernel`]; the CPU has the kernel's instructions.
        #[target_feature(enable = $feature)]
        unsafe fn $name(a: &DepthwiseArgs) {
            let count = a.output_count.min(4);
            let mut acc = [[_mm256_setzero_si256(); 2]; 4];
            for k in 0..a.kernel_size {
                // SAFETY: the filter holds `kernel_size` rows of `channels` bytes, 16 from the call's first channel.
                let f = unsafe { a.filter.add(k * a.channels) };
                // SAFETY: as above.
                let w = unsafe {
                    [
                        _mm256_cvtepi8_epi32(_mm_loadl_epi64(f.cast())),
                        _mm256_cvtepi8_epi32(_mm_loadl_epi64(f.add(8).cast())),
                    ]
                };
                for r in 0..count {
                    // SAFETY: the rows of output `r`, each holding 16 bytes from the call's first channel.
                    let x = unsafe { (*a.rows.add(r * a.kernel_size + k)).add(a.channel_offset) };
                    for h in 0..2 {
                        // SAFETY: as above.
                        let bytes = unsafe { _mm_loadl_epi64(x.add(h * 8).cast()) };
                        let $x = _mm256_cvtepu8_epi32(bytes);
                        let ($acc, $w) = (acc[r][h], w[h]);
                        acc[r][h] = $madd;
                    }
                }
            }
            let mut out = [[_mm256_setzero_si256(); 2]; 4];
            for h in 0..2 {
                // SAFETY: the bias and the scale hold the call's channels.
                let (bias, scale) = unsafe { post256(&a.post, a.flags, h * 8) };
                for r in 0..count {
                    out[r][h] = requantize256(acc[r][h], bias, scale, &a.post);
                }
            }
            for r in 0..count {
                // SAFETY: the output holds the call's 16 channels of each of its outputs.
                unsafe { store256(a.output.add(r * a.channels), out[r][0], out[r][1], 16) };
            }
        }
    };
}

depthwise256!(depthwise_avx2, "avx2", |acc, x, w| _mm256_add_epi32(acc, _mm256_madd_epi16(x, w)));
depthwise256!(depthwise_avxvnni, "avx2,avxvnni", |acc, x, w| _mm256_dpbusds_avx_epi32(acc, x, w));

/// The mask of the channels of block `j` of a call of `channels` channels.
fn mask_of(channels: usize, j: usize) -> __mmask16 {
    let n = channels.saturating_sub(j * 16).min(16);
    ((1u32 << n) - 1) as __mmask16
}

/// Requantizes 16 channels of 512-bit sums and stores the masked ones.
///
/// # Safety
/// The bias holds the masked channels from `c` on, the scale too when it is per channel; `out` is valid for the
/// masked bytes.
#[target_feature(enable = "avx512f")]
unsafe fn post512(
    acc: __m512i,
    post: &PostProcess,
    flags: u32,
    c: usize,
    mask: __mmask16,
    out: *mut u8,
) {
    // SAFETY: the caller's contract; the masked-off lanes are not read.
    let bias = unsafe { _mm512_maskz_loadu_epi32(mask, post.bias.add(c)) };
    let scale = if flags & FLAG_PER_CHANNEL_SCALE != 0 {
        // SAFETY: as the bias.
        unsafe { _mm512_maskz_loadu_ps(mask, post.scale.add(c)) }
    } else {
        // SAFETY: the caller's contract: one scale.
        _mm512_set1_ps(unsafe { *post.scale })
    };
    let v = _mm512_mul_ps(_mm512_cvtepi32_ps(_mm512_add_epi32(acc, bias)), scale);
    let v =
        _mm512_min_ps(_mm512_max_ps(v, _mm512_set1_ps(post.minimum)), _mm512_set1_ps(post.maximum));
    let v = _mm512_add_epi32(_mm512_cvtps_epi32(v), _mm512_set1_epi32(post.zero_point));
    // SAFETY: the caller's contract; the masked-off bytes are not written.
    unsafe { _mm512_mask_cvtusepi32_storeu_epi8(out.cast(), mask, v) };
}

macro_rules! conv512 {
    ($name:ident, $feature:literal, |$acc:ident, $b:ident, $w:ident| $madd:expr) => {
        /// A convolution kernel of up to 64 channels of up to 6 outputs.
        ///
        /// # Safety
        /// The contract of [`super::ConvKernel`]; the CPU has the kernel's instructions.
        #[target_feature(enable = $feature)]
        unsafe fn $name(a: &ConvArgs) {
            let count = a.output_count.min(6);
            let blocks = a.channel_count.div_ceil(16).min(4);
            let stride = a.input_channels * 16 * a.kernel_size;
            let mut acc = [[_mm512_setzero_si512(); 4]; 6];
            let mut f = a.filter;
            for k in 0..a.kernel_size {
                let mut rows = [std::ptr::null::<u8>(); 6];
                for (r, p) in rows.iter_mut().enumerate().take(count) {
                    // SAFETY: `r < output_count`.
                    *p = unsafe { row(a, r, k) };
                }
                for i in (0..a.input_channels).step_by(4) {
                    let mut w = [_mm512_setzero_si512(); 4];
                    for (j, w) in w.iter_mut().enumerate().take(blocks) {
                        // SAFETY: block `j` of 16 channels lies `j × stride` bytes on, 64 bytes at this step.
                        *w = unsafe { _mm512_loadu_si512(f.add(j * stride).cast()) };
                    }
                    for r in 0..count {
                        // SAFETY: `i + 4 <= input_channels`, inside the row.
                        let $b = _mm512_set1_epi32(unsafe { word(rows[r].add(i)) });
                        for j in 0..blocks {
                            let ($acc, $w) = (acc[r][j], w[j]);
                            acc[r][j] = $madd;
                        }
                    }
                    // SAFETY: the next 64 packed bytes of the first block.
                    f = unsafe { f.add(64) };
                }
            }
            for r in 0..count {
                for j in 0..blocks {
                    let mask = mask_of(a.channel_count, j);
                    // SAFETY: the bias, the scale and the output hold the call's channels.
                    unsafe {
                        post512(
                            acc[r][j],
                            &a.post,
                            a.flags,
                            j * 16,
                            mask,
                            a.output.add(r * a.output_channels + j * 16),
                        )
                    };
                }
            }
        }
    };
}

conv512!(conv_avx512core, "avx512f,avx512bw", |acc, b, w| _mm512_add_epi32(
    acc,
    _mm512_madd_epi16(_mm512_maddubs_epi16(b, w), _mm512_set1_epi16(1))
));
conv512!(conv_avx512vnni, "avx512f,avx512bw,avx512vnni", |acc, b, w| _mm512_dpbusds_epi32(
    acc, b, w
));

macro_rules! depthwise512 {
    ($name:ident, $feature:literal, |$acc:ident, $x:ident, $w:ident| $madd:expr) => {
        /// A depthwise kernel of up to 64 channels of up to 6 outputs.
        ///
        /// # Safety
        /// The contract of [`super::DepthwiseKernel`]; the CPU has the kernel's instructions.
        #[target_feature(enable = $feature)]
        unsafe fn $name(a: &DepthwiseArgs) {
            let count = a.output_count.min(6);
            let blocks = a.channel_count.div_ceil(16).min(4);
            let mut acc = [[_mm512_setzero_si512(); 4]; 6];
            for k in 0..a.kernel_size {
                for j in 0..blocks {
                    // SAFETY: the filter holds `kernel_size` rows of `channels` bytes; the call's channels are a
                    // multiple of 16.
                    let $w = _mm512_cvtepi8_epi32(unsafe {
                        _mm_loadu_si128(a.filter.add(k * a.channels + j * 16).cast())
                    });
                    for r in 0..count {
                        // SAFETY: the rows of output `r`, each holding the call's channels.
                        let x = unsafe {
                            (*a.rows.add(r * a.kernel_size + k)).add(a.channel_offset + j * 16)
                        };
                        // SAFETY: as above.
                        let $x = _mm512_cvtepu8_epi32(unsafe { _mm_loadu_si128(x.cast()) });
                        let $acc = acc[r][j];
                        acc[r][j] = $madd;
                    }
                }
            }
            for r in 0..count {
                for j in 0..blocks {
                    let mask = mask_of(a.channel_count, j);
                    // SAFETY: the bias, the scale and the output hold the call's channels.
                    unsafe {
                        post512(
                            acc[r][j],
                            &a.post,
                            a.flags,
                            j * 16,
                            mask,
                            a.output.add(r * a.channels + j * 16),
                        )
                    };
                }
            }
        }
    };
}

depthwise512!(depthwise_avx512core, "avx512f,avx512bw", |acc, x, w| _mm512_add_epi32(
    acc,
    _mm512_madd_epi16(x, w)
));
depthwise512!(depthwise_avx512vnni, "avx512f,avx512bw,avx512vnni", |acc, x, w| {
    _mm512_dpbusds_epi32(acc, x, w)
});
