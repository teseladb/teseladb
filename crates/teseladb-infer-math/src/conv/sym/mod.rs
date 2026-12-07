// Origin: c2f7f30d19378ceb2ccb40e068b75e5a40e03ab14e14b1cc56aa92df15a05564
//! The symmetric quantized convolution (026 FR-081), from the original's `convsym.cpp`: 8-bit activations, signed
//! 8-bit filters with a zero point of 0, a 32-bit bias per output channel and a requantization to 8 bits with a scale
//! per tensor or per channel. The input arrives as rows of `input_channels` bytes, either one row per output
//! (`Direct`, a pointwise convolution) or `kernel_size` rows per output picked by offsets (`Indirect`, the original's
//! indirection buffer, whose padding rows are rows of the same buffer).
//!
//! As the original, [`ConvSym::new`] picks the kernels of the CPU's level for the activation's sign
//! (`MLAS_CONV_SYM_DISPATCH`): on x86_64 AVX2, AVX-VNNI, AVX-512 (core) and AVX-512 VNNI for unsigned activations only;
//! on aarch64 NEON or the dot instructions for both signs, with the 3×3 and 5×5 depthwise kernels. A level without
//! kernels gives `None`, and [`ConvSym::pack_size`] gives 0 for the shapes the original leaves to the general path; the
//! caller then takes that path, as the original's operator does. The kernels of unsigned activations on aarch64 flip the
//! top bit of each byte and work on signed values, so the caller moves the input zero point by 128 with
//! [`ConvSym::fixup_input_zero_point`] before it folds the zero point into the bias.
//!
//! The arithmetic of each kernel is the original's: the AVX2 and AVX-512 (core) kernels add each pair of products in
//! 16 bits with saturation (`vpmaddubsw`), the NEON kernels add some pairs of products in 16 bits that wrap
//! (`smlal`); the rest add exactly. The result is `round_to_even(f32(sum + bias) · scale) + zero_point`, saturated to
//! the output's 8 bits.

use std::fmt;

use crate::qgemm::QuantKernel;
use crate::qgemm::kernel::QuantChoice;

mod kernels;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

#[cfg(target_arch = "aarch64")]
use kernels::neon;
#[cfg(target_arch = "x86_64")]
use kernels::x86;
use kernels::{Dispatch, GROUP_ALIGN, Requantize, packed_filter_len};

/// Why a symmetric convolution was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvSymError {
    /// The kernels do not take this shape: a count of zero, channels that are not a multiple of the kernels'
    /// alignment, or a direct input with a kernel of more than one element.
    Shape,
    /// A size does not fit the address space.
    TooLarge,
    /// The input is shorter than the shape, or an offset of the indirect input points past it.
    ShortInput,
    /// The packed filter is shorter than the shape.
    ShortFilter,
    /// The bias or the scale is shorter than the channels.
    ShortBias,
    /// The output is shorter than the shape.
    ShortOutput,
    /// The original packs no filter for this shape.
    Unsupported,
}

impl fmt::Display for ConvSymError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ConvSymError::Shape => "the symmetric convolution's kernels do not take this shape",
            ConvSymError::TooLarge => {
                "the symmetric convolution's sizes do not fit the address space"
            }
            ConvSymError::ShortInput => {
                "the symmetric convolution's input is shorter than its shape"
            }
            ConvSymError::ShortFilter => {
                "the symmetric convolution's filter is shorter than its shape"
            }
            ConvSymError::ShortBias => {
                "the symmetric convolution's bias or scale is shorter than its channels"
            }
            ConvSymError::ShortOutput => {
                "the symmetric convolution's output is shorter than its shape"
            }
            ConvSymError::Unsupported => "the symmetric convolution packs no filter for this shape",
        })
    }
}

impl std::error::Error for ConvSymError {}

/// The input of a symmetric convolution.
#[derive(Clone, Copy, Debug)]
pub enum SymInput<'a> {
    /// One row of `input_channels` bytes per output, one after the other; the kernel has one element.
    Direct(&'a [u8]),
    /// `kernel_size` rows per output, each at its offset in `data`; a row of padding is a row of `data`.
    Indirect {
        /// The bytes the rows are read from.
        data: &'a [u8],
        /// The offset of each row, `kernel_size` per output.
        offsets: &'a [usize],
    },
}

/// One symmetric convolution (`MLAS_CONV_SYM_PARAMS`). The activations are bytes, signed or not as the
/// [`ConvSym`] says; the output has the activation's sign.
#[derive(Clone, Copy, Debug)]
pub struct ConvSymParams<'a> {
    /// The input rows.
    pub input: SymInput<'a>,
    /// The filter packed by [`ConvSym::pack`].
    pub filter: &'a [i8],
    /// The input channels (for a depthwise convolution, the channels).
    pub input_channels: usize,
    /// The output channels (for a depthwise convolution, the channels).
    pub output_channels: usize,
    /// The outputs.
    pub output_count: usize,
    /// The elements of the kernel.
    pub kernel_size: usize,
    /// The bias of each output channel, with the input zero point folded in.
    pub bias: &'a [i32],
    /// The scale, one value or one per output channel.
    pub scale: &'a [f32],
    /// Whether `scale` has one value per output channel.
    pub per_channel_scale: bool,
    /// The zero point of the output.
    pub output_zero_point: i32,
}

/// The kernels of the symmetric convolution of one CPU level and activation sign.
#[derive(Clone, Copy, Debug)]
pub struct ConvSym {
    dispatch: &'static Dispatch,
    input_signed: bool,
    /// Whether the core has narrow loads, when a test forces the answer; otherwise each call asks the current core.
    narrow_load_core: Option<bool>,
}

impl ConvSym {
    /// The kernels of this level for this activation sign, if the original has them (`GetConvSymDispatch`).
    #[must_use]
    pub fn new(kernel: QuantKernel, input_signed: bool) -> Option<ConvSym> {
        dispatch_of(kernel.level(), input_signed).map(|dispatch| ConvSym {
            dispatch,
            input_signed,
            narrow_load_core: None,
        })
    }

    /// The same kernels with the answer to whether the core has narrow loads forced, for the tests: the signed
    /// activations then take the kernel of those cores or not. Without it each call asks the core it runs on.
    #[must_use]
    pub fn on_narrow_load_core(self, narrow: bool) -> ConvSym {
        ConvSym { narrow_load_core: Some(narrow), ..self }
    }

    /// Whether a call takes the kernel of the cores with narrow loads: for signed activations on such a core, which
    /// the original asks at each call (`IsCurrentCoreArmv8NarrowLd`), unless a test forced the answer.
    #[must_use]
    pub fn takes_narrow_load_kernel(&self) -> bool {
        self.input_signed
            && self
                .narrow_load_core
                .unwrap_or_else(crate::platform::cores::is_current_core_narrow_load)
    }

    /// The name of the kernels.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.dispatch.name
    }

    /// Whether the activations are signed.
    #[must_use]
    pub fn input_signed(&self) -> bool {
        self.input_signed
    }

    /// The bytes of the packed filter, or 0 if the original packs none for this shape (`MlasConvSymPackWSize`).
    #[must_use]
    pub fn pack_size(
        &self,
        group_count: usize,
        input_channels: usize,
        output_channels: usize,
        kernel_size: usize,
    ) -> usize {
        let d = self.dispatch;
        if group_count > 1 {
            if input_channels != 1
                || output_channels != 1
                || !group_count.is_multiple_of(GROUP_ALIGN)
            {
                return 0;
            }
            return group_count.checked_mul(kernel_size).unwrap_or(0);
        }
        if cfg!(target_arch = "aarch64") && (kernel_size <= 1 || input_channels < 64) {
            return 0;
        }
        let pack = d.filter_output_channel_pack;
        if output_channels < pack
            || !input_channels.is_multiple_of(d.input_channel_alignment)
            || !output_channels.is_multiple_of(d.output_channel_alignment)
        {
            return 0;
        }
        packed_filter_len(d, input_channels, output_channels, kernel_size).unwrap_or(0)
    }

    /// Packs the filter `w` (`groups · output_channels × input_channels × kernel_size`, or for a depthwise filter
    /// `groups × kernel_size`) into `packed`, which must hold [`ConvSym::pack_size`] bytes (`MlasConvSymPackW`).
    ///
    /// # Errors
    /// [`ConvSymError::Unsupported`] when the original packs no filter for this shape, a short error when a slice is
    /// shorter than the shape.
    pub fn pack(
        &self,
        group_count: usize,
        input_channels: usize,
        output_channels: usize,
        kernel_size: usize,
        w: &[i8],
        packed: &mut [i8],
    ) -> Result<(), ConvSymError> {
        let size = self.pack_size(group_count, input_channels, output_channels, kernel_size);
        if size == 0 {
            return Err(ConvSymError::Unsupported);
        }
        if packed.len() < size {
            return Err(ConvSymError::ShortFilter);
        }
        packed[..size].fill(0);
        if group_count > 1 {
            if w.len() < size {
                return Err(ConvSymError::ShortFilter);
            }
            for gc in 0..group_count {
                for k in 0..kernel_size {
                    packed[k * group_count + gc] = w[gc * kernel_size + k];
                }
            }
            return Ok(());
        }
        let kernel_dim = input_channels * kernel_size;
        if w.len() < output_channels * kernel_dim {
            return Err(ConvSymError::ShortFilter);
        }
        pack_blocks(self.dispatch, input_channels, output_channels, kernel_size, w, packed);
        Ok(())
    }

    /// The input zero point the bias is folded with (`MlasConvSymFixupInputZeroPoint`).
    #[must_use]
    pub fn fixup_input_zero_point(&self, zero_point: i32) -> i32 {
        if self.dispatch.fixup_input_zero_point { zero_point - 128 } else { zero_point }
    }

    /// The outputs of one call of the convolution kernel (`MlasConvSymGetKernelOutputCount`).
    #[must_use]
    pub fn kernel_output_count(&self) -> usize {
        self.dispatch.kernel_output_count
    }

    /// The outputs of one call of the depthwise kernel (`MlasConvSymDepthwiseGetKernelOutputCnt`).
    #[must_use]
    pub fn depthwise_output_count(&self) -> usize {
        self.dispatch.depthwise_output_count
    }

    /// The convolution (`MlasConvSym`) into `output`, `output_count × output_channels` bytes.
    ///
    /// # Errors
    /// When the kernels do not take the shape or a slice is shorter than it.
    pub fn run(&self, p: &ConvSymParams<'_>, output: &mut [u8]) -> Result<(), ConvSymError> {
        let d = self.dispatch;
        let kernel = if self.takes_narrow_load_kernel() { d.kernel_little } else { d.kernel };
        kernels::run_conv(d, kernel, p, output, self.requantize(p.output_zero_point))
    }

    /// The depthwise convolution (`MlasConvSymDepthwise`): `input_channels` and `output_channels` are both the
    /// channels, the filter is packed `kernel_size × channels`, the input is indirect.
    ///
    /// # Errors
    /// When the kernels do not take the shape or a slice is shorter than it.
    pub fn run_depthwise(
        &self,
        p: &ConvSymParams<'_>,
        output: &mut [u8],
    ) -> Result<(), ConvSymError> {
        kernels::run_depthwise(self.dispatch, p, output, self.requantize(p.output_zero_point))
    }

    /// The requantization of the whole convolution (`MlasConvSymSetOutputZeroPoint`).
    /// The x86_64 kernels clip the scaled value to the range the zero point leaves; the aarch64 ones saturate after
    /// adding it, which gives the same bytes.
    fn requantize(&self, zero_point: i32) -> Requantize {
        Requantize {
            #[cfg(target_arch = "x86_64")]
            minimum: (self.output_range().0 - zero_point) as f32,
            #[cfg(target_arch = "x86_64")]
            maximum: (self.output_range().1 - zero_point) as f32,
            zero_point,
        }
    }

    /// The range of the output bytes.
    #[cfg(target_arch = "x86_64")]
    fn output_range(&self) -> (i32, i32) {
        if self.input_signed {
            (i32::from(i8::MIN), i32::from(i8::MAX))
        } else {
            (i32::from(u8::MIN), i32::from(u8::MAX))
        }
    }
}

/// The blocks of the packed filter: for each block of output channels, for each element of the kernel, for each block
/// of input channels, the block's output channels each with its block of input channels, padded with zeros.
fn pack_blocks(
    d: &Dispatch,
    input_channels: usize,
    output_channels: usize,
    kernel_size: usize,
    w: &[i8],
    packed: &mut [i8],
) {
    let (ic_pack, oc_pack) = (d.filter_input_channel_pack, d.filter_output_channel_pack);
    let kernel_dim = input_channels * kernel_size;
    let mut at = 0;
    for oc in (0..output_channels).step_by(oc_pack) {
        let oc_size = (output_channels - oc).min(oc_pack);
        for ki in 0..kernel_size {
            for ic in (0..input_channels).step_by(ic_pack) {
                let ic_size = (input_channels - ic).min(ic_pack);
                for o in 0..oc_size {
                    for i in 0..ic_size {
                        packed[at] = w[(oc + o) * kernel_dim + (ic + i) * kernel_size + ki];
                        at += 1;
                    }
                    at += ic_pack - ic_size;
                }
                at += (oc_pack - oc_size) * ic_pack;
            }
        }
    }
}

/// The dispatch of a level for a sign, as the original's platform fills `ConvSymU8S8Dispatch` and
/// `ConvSymS8S8Dispatch`. Under Miri, none on aarch64: Miri does not run the NEON instructions these kernels use
/// (`sadalp` first), as it does not run the dot ones of the 8-bit products.
fn dispatch_of(level: QuantChoice, input_signed: bool) -> Option<&'static Dispatch> {
    match level {
        QuantChoice::Scalar => None,
        #[cfg(target_arch = "aarch64")]
        _ if cfg!(miri) => None,
        #[cfg(target_arch = "aarch64")]
        QuantChoice::Neon => Some(if input_signed { &neon::S8_NEON } else { &neon::U8_NEON }),
        #[cfg(target_arch = "aarch64")]
        QuantChoice::Dot | QuantChoice::I8mm => {
            Some(if input_signed { &neon::S8_DOT } else { &neon::U8_DOT })
        }
        #[cfg(target_arch = "x86_64")]
        QuantChoice::Sse2 | QuantChoice::Sse41 => None,
        #[cfg(target_arch = "x86_64")]
        QuantChoice::Avx2 => (!input_signed).then_some(&x86::AVX2),
        #[cfg(target_arch = "x86_64")]
        QuantChoice::AvxVnni => (!input_signed).then_some(&x86::AVX_VNNI),
        #[cfg(target_arch = "x86_64")]
        QuantChoice::Avx512Core => (!input_signed).then_some(&x86::AVX512_CORE),
        #[cfg(target_arch = "x86_64")]
        QuantChoice::Avx512Vnni => (!input_signed).then_some(&x86::AVX512_VNNI),
    }
}
