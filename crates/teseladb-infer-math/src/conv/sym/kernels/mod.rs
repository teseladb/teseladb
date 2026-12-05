// Origin: c2f7f30d19378ceb2ccb40e068b75e5a40e03ab14e14b1cc56aa92df15a05564
//! The kernels of the symmetric convolution and the loops of the original's `MlasConvSym` and `MlasConvSymDepthwise`
//! that call them. The loops check every slice against the shape before the first call, so each call reads and
//! writes inside them; the kernels take raw addresses, as the original's.
#![allow(unsafe_code)]

use super::{ConvSymError, ConvSymParams, SymInput};

#[cfg(target_arch = "aarch64")]
mod depthwise_neon;
#[cfg(target_arch = "aarch64")]
pub(crate) mod neon;
#[cfg(target_arch = "x86_64")]
pub(crate) mod x86;

/// The input is one row per output (`MLAS_CONV_SYM_FLAG_INPUT_DIRECT`).
pub(crate) const FLAG_INPUT_DIRECT: u32 = 0x1;
/// The scale has one value per output channel (`MLAS_CONV_SYM_FLAG_PER_CHANNEL_SCALE`).
pub(crate) const FLAG_PER_CHANNEL_SCALE: u32 = 0x2;
/// The outputs of one pass of the outer loop (the original's block of 240).
const OUTPUT_BLOCK: usize = 240;

/// The requantization of a whole convolution: the clip of the scaled value and the output zero point.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Requantize {
    #[cfg(target_arch = "x86_64")]
    pub(crate) minimum: f32,
    #[cfg(target_arch = "x86_64")]
    pub(crate) maximum: f32,
    pub(crate) zero_point: i32,
}

/// The requantization of a kernel call (`MLAS_CONV_SYM_POST_PROCESS_PARAMS`): `bias` and `scale` point at the first
/// channel of the call.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PostProcess {
    pub(crate) bias: *const i32,
    pub(crate) scale: *const f32,
    #[cfg(target_arch = "x86_64")]
    pub(crate) minimum: f32,
    #[cfg(target_arch = "x86_64")]
    pub(crate) maximum: f32,
    pub(crate) zero_point: i32,
}

/// Where a kernel reads its rows.
#[derive(Clone, Copy, Debug)]
pub(crate) enum KernelInput {
    /// One row of `input_channels` bytes per output, one after the other.
    Direct(*const u8),
    /// `kernel_size` row addresses per output.
    Indirect(*const *const u8),
}

/// The arguments of one call of a convolution kernel (`MLAS_CONV_SYM_KERNEL`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConvArgs {
    pub(crate) input: KernelInput,
    pub(crate) filter: *const i8,
    pub(crate) output: *mut u8,
    pub(crate) kernel_size: usize,
    pub(crate) input_channels: usize,
    pub(crate) output_channels: usize,
    pub(crate) channel_count: usize,
    pub(crate) output_count: usize,
    pub(crate) post: PostProcess,
    pub(crate) flags: u32,
}

/// The arguments of one call of a depthwise kernel (`MLAS_CONV_SYM_DEPTHWISE_KERNEL`): `filter` and `output` point at
/// channel `channel_offset`, the rows at channel 0.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DepthwiseArgs {
    pub(crate) rows: *const *const u8,
    pub(crate) filter: *const i8,
    pub(crate) output: *mut u8,
    pub(crate) kernel_size: usize,
    pub(crate) channels: usize,
    pub(crate) channel_offset: usize,
    pub(crate) channel_count: usize,
    pub(crate) output_count: usize,
    pub(crate) post: PostProcess,
    pub(crate) flags: u32,
}

#[cfg(target_arch = "aarch64")]
/// The arguments of a depthwise kernel of a fixed size, 3×3 or 5×5, over every channel and output
/// (`MLAS_SYMM_QCONV_DEPTHWISE_FIXFILTER_PROC`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FixedArgs {
    pub(crate) rows: *const *const u8,
    pub(crate) filter: *const i8,
    pub(crate) channels: usize,
    pub(crate) output: *mut u8,
    pub(crate) output_count: usize,
    pub(crate) post: PostProcess,
    pub(crate) flags: u32,
}

/// A convolution kernel. Safety: every address the arguments give is valid for the reads and writes their sizes ask,
/// and the CPU has the kernel's instructions.
pub(crate) type ConvKernel = unsafe fn(&ConvArgs);
/// A depthwise kernel, with the same contract.
pub(crate) type DepthwiseKernel = unsafe fn(&DepthwiseArgs);
/// A depthwise kernel of a fixed size, with the same contract.
#[cfg(target_arch = "aarch64")]
pub(crate) type FixedKernel = unsafe fn(&FixedArgs);

/// The kernels and block sizes of one instruction set and activation sign (`MLAS_CONV_SYM_DISPATCH`). A dispatch is
/// only handed out for a level whose instructions the CPU has.
#[derive(Debug)]
pub(crate) struct Dispatch {
    pub(crate) name: &'static str,
    pub(crate) kernel: ConvKernel,
    /// The kernel of the cores with narrow loads (aarch64 only; the same kernel elsewhere).
    pub(crate) kernel_little: ConvKernel,
    pub(crate) depthwise: DepthwiseKernel,
    #[cfg(target_arch = "aarch64")]
    pub(crate) depthwise_3x3: Option<FixedKernel>,
    #[cfg(target_arch = "aarch64")]
    pub(crate) depthwise_5x5: Option<FixedKernel>,
    pub(crate) filter_input_channel_pack: usize,
    pub(crate) filter_output_channel_pack: usize,
    /// 0 for every channel in one call.
    pub(crate) kernel_channel_count: usize,
    pub(crate) kernel_output_count: usize,
    pub(crate) input_channel_alignment: usize,
    pub(crate) output_channel_alignment: usize,
    pub(crate) depthwise_channel_count: usize,
    pub(crate) depthwise_output_count: usize,
    pub(crate) fixup_input_zero_point: bool,
}

/// The channels of a depthwise convolution go by multiples of this (`GroupAlign`).
#[cfg(target_arch = "aarch64")]
pub(crate) const GROUP_ALIGN: usize = 8;
#[cfg(not(target_arch = "aarch64"))]
pub(crate) const GROUP_ALIGN: usize = 16;

/// The bytes of the packed filter of one group: the output channels rounded up to the pack, by the input channels
/// rounded up to theirs, by the kernel.
pub(crate) fn packed_filter_len(
    d: &Dispatch,
    input_channels: usize,
    output_channels: usize,
    kernel_size: usize,
) -> Option<usize> {
    let oc = output_channels.div_ceil(d.filter_output_channel_pack) * d.filter_output_channel_pack;
    let ic = input_channels.div_ceil(d.filter_input_channel_pack) * d.filter_input_channel_pack;
    oc.checked_mul(ic)?.checked_mul(kernel_size)
}

/// The rows of a call: the direct input, or the address of every row.
enum Rows {
    Direct(*const u8),
    Indirect(Vec<*const u8>),
}

fn check_counts(p: &ConvSymParams<'_>) -> Result<(), ConvSymError> {
    if p.input_channels == 0 || p.output_channels == 0 || p.kernel_size == 0 {
        return Err(ConvSymError::Shape);
    }
    Ok(())
}

/// The bias, the scale and the output against the shape.
fn check_post(p: &ConvSymParams<'_>, output: &[u8]) -> Result<(), ConvSymError> {
    let scales = if p.per_channel_scale { p.output_channels } else { 1 };
    if p.bias.len() < p.output_channels || p.scale.len() < scales {
        return Err(ConvSymError::ShortBias);
    }
    let out = p.output_count.checked_mul(p.output_channels).ok_or(ConvSymError::TooLarge)?;
    if output.len() < out {
        return Err(ConvSymError::ShortOutput);
    }
    Ok(())
}

/// The rows of the input, checked: each holds `row_len` bytes of the input.
fn rows_of(p: &ConvSymParams<'_>, row_len: usize) -> Result<Rows, ConvSymError> {
    match p.input {
        SymInput::Direct(data) => {
            if p.kernel_size != 1 {
                return Err(ConvSymError::Shape);
            }
            let len = p.output_count.checked_mul(row_len).ok_or(ConvSymError::TooLarge)?;
            if data.len() < len {
                return Err(ConvSymError::ShortInput);
            }
            Ok(Rows::Direct(data.as_ptr()))
        }
        SymInput::Indirect { data, offsets } => {
            let count = p.output_count.checked_mul(p.kernel_size).ok_or(ConvSymError::TooLarge)?;
            if offsets.len() < count {
                return Err(ConvSymError::ShortInput);
            }
            offsets[..count]
                .iter()
                .map(|&offset| match offset.checked_add(row_len) {
                    Some(end) if end <= data.len() => Ok(data[offset..].as_ptr()),
                    _ => Err(ConvSymError::ShortInput),
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Rows::Indirect)
        }
    }
}

fn post_of(p: &ConvSymParams<'_>, r: Requantize) -> PostProcess {
    PostProcess {
        bias: p.bias.as_ptr(),
        scale: p.scale.as_ptr(),
        #[cfg(target_arch = "x86_64")]
        minimum: r.minimum,
        #[cfg(target_arch = "x86_64")]
        maximum: r.maximum,
        zero_point: r.zero_point,
    }
}

/// The post-processing of the channels from `first` on.
fn post_from(post: PostProcess, first: usize, per_channel: bool) -> PostProcess {
    PostProcess {
        bias: post.bias.wrapping_add(first),
        scale: if per_channel { post.scale.wrapping_add(first) } else { post.scale },
        ..post
    }
}

/// The convolution (`MlasConvSym`) with `kernel`, one of `d`'s.
pub(crate) fn run_conv(
    d: &Dispatch,
    kernel: ConvKernel,
    p: &ConvSymParams<'_>,
    output: &mut [u8],
    r: Requantize,
) -> Result<(), ConvSymError> {
    check_counts(p)?;
    if !p.input_channels.is_multiple_of(d.input_channel_alignment)
        || !p.output_channels.is_multiple_of(d.output_channel_alignment)
    {
        return Err(ConvSymError::Shape);
    }
    let filter_len = packed_filter_len(d, p.input_channels, p.output_channels, p.kernel_size)
        .ok_or(ConvSymError::TooLarge)?;
    if p.filter.len() < filter_len {
        return Err(ConvSymError::ShortFilter);
    }
    check_post(p, output)?;
    let rows = rows_of(p, p.input_channels)?;
    let mut flags = if p.per_channel_scale { FLAG_PER_CHANNEL_SCALE } else { 0 };
    if matches!(rows, Rows::Direct(_)) {
        flags |= FLAG_INPUT_DIRECT;
    }
    let post = post_of(p, r);
    let channel_step =
        if d.kernel_channel_count == 0 { usize::MAX } else { d.kernel_channel_count };
    let (ic, oc, ks) = (p.input_channels, p.output_channels, p.kernel_size);
    let mut outside = 0;
    while outside < p.output_count {
        let block = (p.output_count - outside).min(OUTPUT_BLOCK);
        let mut co = 0;
        while co < oc {
            let channel_count = (oc - co).min(channel_step);
            let mut o = 0;
            while o < block {
                let first = outside + o;
                let count = (block - o).min(d.kernel_output_count);
                let input = match rows {
                    Rows::Direct(base) => KernelInput::Direct(base.wrapping_add(first * ic)),
                    Rows::Indirect(ref table) => {
                        KernelInput::Indirect(table.as_ptr().wrapping_add(first * ks))
                    }
                };
                let args = ConvArgs {
                    input,
                    filter: p.filter.as_ptr().wrapping_add(co * ic * ks),
                    output: output.as_mut_ptr().wrapping_add(first * oc + co),
                    kernel_size: ks,
                    input_channels: ic,
                    output_channels: oc,
                    channel_count,
                    output_count: count,
                    post: post_from(post, co, p.per_channel_scale),
                    flags,
                };
                // SAFETY: the rows were checked to hold `input_channels` bytes each (`output_count` direct rows, or
                // `kernel_size` addresses per output), the filter the packed blocks of every channel from `co` on, the
                // bias and the scale `output_channels` values, the output `output_count × output_channels` bytes; the
                // call covers outputs `first..first + count` and channels `co..co + channel_count` inside them. The
                // dispatch was handed out for instructions this CPU has.
                unsafe { kernel(&args) };
                o += count;
            }
            co += channel_count;
        }
        outside += block;
    }
    Ok(())
}

/// The depthwise convolution (`MlasConvSymDepthwise`) with `d`'s kernels.
pub(crate) fn run_depthwise(
    d: &Dispatch,
    p: &ConvSymParams<'_>,
    output: &mut [u8],
    r: Requantize,
) -> Result<(), ConvSymError> {
    check_counts(p)?;
    let channels = p.output_channels;
    if p.input_channels != channels || !channels.is_multiple_of(GROUP_ALIGN) {
        return Err(ConvSymError::Shape);
    }
    let filter_len = channels.checked_mul(p.kernel_size).ok_or(ConvSymError::TooLarge)?;
    if p.filter.len() < filter_len {
        return Err(ConvSymError::ShortFilter);
    }
    check_post(p, output)?;
    let Rows::Indirect(table) = rows_of(p, channels)? else {
        return Err(ConvSymError::Shape);
    };
    let flags = if p.per_channel_scale { FLAG_PER_CHANNEL_SCALE } else { 0 };
    let post = post_of(p, r);
    #[cfg(target_arch = "aarch64")]
    {
        let fixed = match p.kernel_size {
            9 => d.depthwise_3x3,
            25 => d.depthwise_5x5,
            _ => None,
        };
        if let (Some(fixed), 0) = (fixed, channels & 15) {
            let args = FixedArgs {
                rows: table.as_ptr(),
                filter: p.filter.as_ptr(),
                channels,
                output: output.as_mut_ptr(),
                output_count: p.output_count,
                post,
                flags,
            };
            // SAFETY: the table holds `kernel_size` row addresses per output, each row `channels` bytes; the filter
            // `kernel_size × channels` bytes, the bias and the scale `channels` values, the output `output_count ×
            // channels` bytes. The dispatch was handed out for instructions this CPU has.
            unsafe { fixed(&args) };
            return Ok(());
        }
    }
    let ks = p.kernel_size;
    let mut done = 0;
    while done < p.output_count {
        let count = (p.output_count - done).min(d.depthwise_output_count);
        let mut offset = 0;
        while offset < channels {
            let channel_count = (channels - offset).min(d.depthwise_channel_count);
            let args = DepthwiseArgs {
                rows: table.as_ptr().wrapping_add(done * ks),
                filter: p.filter.as_ptr().wrapping_add(offset),
                output: output.as_mut_ptr().wrapping_add(done * channels + offset),
                kernel_size: ks,
                channels,
                channel_offset: offset,
                channel_count,
                output_count: count,
                post: post_from(post, offset, p.per_channel_scale),
                flags,
            };
            // SAFETY: as the fixed kernel above; the call covers outputs `done..done + count` and channels
            // `offset..offset + channel_count`, inside the checked slices.
            unsafe { (d.depthwise)(&args) };
            offset += channel_count;
        }
        done += count;
    }
    Ok(())
}
