// Origin: 948c0fc59facc58ca0ae7c31450ad30cd96d7535fb14870d95d2181f6b4cc27e
//! QLinearConv of the standard domain (026 T260, FR-117), from the original's `qlinearconv.cc`, on `u8` with filters
//! of `u8` or `i8` and on `i8` with filters of `i8`: the checks of the scales, zero points and bias in the original's
//! order and words, the shapes of Conv ([`ConvAttributes`]), then one of the original's routines:
//!
//! - the symmetric convolution (`MlasConvSym`, and `MlasConvSymDepthwise` for one input and one output channel per
//!   group), which the original prepares when it packs a filter of `i8` whose zero points are all 0, the input's zero
//!   point and the filters' are constants of the graph ([`KernelInfo::try_get_constant_input`]) and the bias is a
//!   constant or absent (`TryConvSymPrepack`): the bias folded with the input's zero point into the column sums, the
//!   requantization inside the kernel;
//! - the symmetric product (`MlasSymmQgemmBatch` over the filters packed per group with `MlasSymmQgemmPackB`), which
//!   `TryConvSymPrepack` takes for the same constants when the symmetric convolution packs nothing for the shape or
//!   the bias is not a constant, the filters are not one channel per group, and the CPU has the symmetric product
//!   (aarch64 with an `i8` input): the input's zero point folded into the column sums of the filters;
//! - the depthwise convolution (`MlasConvDepthwise`) for one input and one output channel per group and one zero point
//!   of the filters, over the filters reordered `ReorderFilter`'s way;
//! - the general product (`MlasGemm` over the filters packed per group with `MlasGemmPackB`, or packed at each run when
//!   the filters are not constant) of the input's columns, padding filled with the input's zero point.
//!
//! The last three give 32-bit sums of the output's channels-last layout, requantized with the bias, the scale
//! `x_scale · w_scale / y_scale` of each channel and the output's zero point (`MlasRequantizeOutput`). Every routine
//! reads the input channels last, transposed from each image with the job's threads (`MlasTranspose` with the pool,
//! `qlinearconv.cc:823`), and the output is transposed back the same way (`:1037`). The convolutions read the input
//! through the original's indirection buffer (`Im2col` of `math_cpu.cc` for `NHWC`), with a row of the input's zero
//! point as padding; the products read the columns of `Im2col` for `NHWC` (kernel element, then input channel), with
//! the filters reordered the same way (`ReorderFilter`), or the input itself for a pointwise convolution with strides
//! of 1 and no padding.
//!
//! The split follows the original's `Compute`: the pixels of each image in stripes of `ComputeOutputStride`
//! (`qlinearconv_split`), one task per stripe with `TrySimpleParallelFor`, each building the indirection or the columns
//! of its own pixels (for kernels of more than two axes the columns of every group are built before the tasks, as the
//! original does) and writing its own pixels of the output. The original's `parallel_batch`, the stripes of every
//! image in one parallel section, runs only for its channels-last kernel (`NhwcQLinearConv` of its own domain), which
//! the copy does not register.

use std::borrow::Cow;

use teseladb_infer::exec::parallel::try_simple_parallel_for;
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::conv::sym::{ConvSym, ConvSymParams, SymInput};
use teseladb_infer_math::func::{self, TransposeElement};
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::symm::{SymmPackedB, SymmQgemm, SymmQgemmData, SymmShape};
use teseladb_infer_math::qgemm::{
    PackedQuantB, QGemm, QuantB, QuantKernel, QuantOperand, ZeroPointB,
};
use teseladb_infer_math::quant::{
    DepthwiseParams, QuantByte, Requant, RequantScale, Window, conv_depthwise, requantize_output,
};

use super::common::{bytes, def, invalid, is_scalar_or_1_element_vector};
use super::conv_integer::ColumnGeometry;
use super::qlinearconv_split::{Split, compute_output_stride};
use crate::nn::conv::conv_attributes::{ConvAttributes, signed_dims};
use crate::nn::conv::convolution::shape_of;

const IN_X: usize = 0;
const IN_X_SCALE: usize = 1;
const IN_X_ZERO_POINT: usize = 2;
const IN_W: usize = 3;
const IN_W_SCALE: usize = 4;
const IN_W_ZERO_POINT: usize = 5;
const IN_Y_SCALE: usize = 6;
const IN_Y_ZERO_POINT: usize = 7;
const IN_BIAS: usize = 8;
/// The outputs of one call of the depthwise kernel (`MlasConvDepthwiseGetKernelOutputCnt`).
const DEPTHWISE_KERNEL_OUTPUT_COUNT: usize = 4;

/// The routine a run takes, in the order of the original's tests in `Compute`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConvPath {
    /// `MlasConvSym`.
    Symmetric,
    /// `MlasConvSymDepthwise`.
    SymmetricDepthwise,
    /// `MlasConvDepthwise`.
    Depthwise,
    /// `MlasSymmQgemmBatch`.
    SymmetricGemm,
    /// `MlasGemm`.
    Gemm,
}

#[cfg(test)]
thread_local! {
    /// The routine of the last run on this thread, for the tests.
    pub(crate) static LAST_PATH: std::cell::Cell<Option<ConvPath>> = const { std::cell::Cell::new(None) };
}

/// The constants of the graph the original reads when it packs the filters (`TryConvSymPrepack`).
#[derive(Default)]
struct Constants {
    /// The input's zero point, when it is a constant scalar or a constant of one value, in the input's type.
    x_zero_point: Option<i32>,
    /// The bytes and shape of the filters' zero point, when it is a constant.
    w_zero_point: Option<(Vec<u8>, Vec<usize>)>,
    /// Whether the node has a bias.
    has_bias_input: bool,
    /// The bias and its shape, when it is a constant.
    bias: Option<(Vec<i32>, Vec<usize>)>,
}

/// The filters as the original keeps them after `PrePack`.
enum PreparedW {
    /// Packed per group for the general product.
    Gemm(Vec<PackedQuantB>),
    /// Reordered by `ReorderFilter`, for the depthwise convolution.
    Reordered(Vec<u8>),
    /// Packed for the symmetric convolution, with the column sums that fold the bias and the input's zero point.
    Symmetric { packed: Vec<i8>, column_sums: Vec<i32> },
    /// Packed per group for the symmetric product, with the input's zero point folded into the column sums.
    SymmetricGemm(Vec<SymmPackedB>),
}

/// The filters packed before the first run, with their shape and sign.
struct Prepared {
    w: PreparedW,
    dims: Vec<i64>,
    signed: bool,
}

/// The kernel of QLinearConv.
struct QLinearConv {
    conv_attrs: ConvAttributes,
    kernel: QuantKernel,
    float_kernel: FloatKernel,
    /// Whether the input is `i8`, from the node's declared type.
    act_signed: bool,
    constants: Constants,
    prepared: Option<Prepared>,
}

fn enforce(condition: bool, message: impl Into<String>) -> Result<(), KernelError> {
    if condition { Ok(()) } else { Err(invalid(message)) }
}

/// The original's `IsValidQuantParam`: a scalar, or one value, or `n` values.
fn is_valid_quant_param(dims: &[usize], n: i64) -> bool {
    dims.is_empty() || (dims.len() == 1 && (dims[0] == 1 || dims[0] as i64 == n))
}

/// A byte of the activation's type as a 32-bit value.
fn act_value(b: u8, signed: bool) -> i32 {
    if signed { i32::from(b as i8) } else { i32::from(b) }
}

/// The original's `ReorderFilter` (`qlinearconv.cc:284-297`) for `output_channels` filters of `input_channels ×
/// kernel_size` values: the filters as the columns of a matrix whose rows go by kernel element, then input channel.
fn reorder_group(
    w: &[u8],
    output_channels: usize,
    input_channels: usize,
    kernel_size: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(output_channels * input_channels * kernel_size);
    for k in 0..kernel_size {
        for ic in 0..input_channels {
            for oc in 0..output_channels {
                out.push(w[(oc * input_channels + ic) * kernel_size + k]);
            }
        }
    }
    out
}

/// The shapes of one convolution: groups, filters per group and values per filter.
#[derive(Clone, Copy)]
struct GroupShape {
    groups: usize,
    output_channels: usize,
    input_channels: usize,
    kernel_size: usize,
    kernel_dim: usize,
}

impl GroupShape {
    fn of(w_dims: &[i64], group: i64) -> Option<GroupShape> {
        let m = w_dims[0];
        if group <= 0 || m % group != 0 {
            return None;
        }
        let kernel_size: i64 = w_dims[2..].iter().product();
        Some(GroupShape {
            groups: group as usize,
            output_channels: (m / group) as usize,
            input_channels: w_dims[1] as usize,
            kernel_size: kernel_size as usize,
            kernel_dim: (w_dims[1] * kernel_size) as usize,
        })
    }

    /// The filters of `w` reordered and packed per group.
    fn pack(
        &self,
        kernel: QuantKernel,
        act_signed: bool,
        (w, signed): (&[u8], bool),
    ) -> Result<Vec<PackedQuantB>, KernelError> {
        let per_group = self.output_channels * self.kernel_dim;
        (0..self.groups)
            .map(|g| {
                let b = reorder_group(
                    &w[g * per_group..],
                    self.output_channels,
                    self.input_channels,
                    self.kernel_size,
                );
                let operand = QuantOperand { data: &b, ld: self.output_channels, signed };
                PackedQuantB::new(
                    kernel,
                    act_signed,
                    self.output_channels,
                    self.kernel_dim,
                    operand,
                )
                .map_err(|e| invalid(e.to_string()))
            })
            .collect()
    }
}

/// The original's `Im2col<T, StorageOrder::NHWC>` that fills an indirection buffer, over the outputs `outputs`: for
/// each output and each element of the kernel, the offset of its input pixel (`channels` values) in an image stored
/// channels last, or `padding` where the element falls in the padding.
fn indirection(
    g: &ColumnGeometry<'_>,
    channels: usize,
    padding: usize,
    outputs: std::ops::Range<usize>,
) -> Vec<usize> {
    let rank = g.kernel.len();
    let kernel_size: i64 = g.kernel.iter().product();
    let mut out = Vec::with_capacity(outputs.len() * kernel_size as usize);
    // The position of the first output, as the original's `output_start` split over the axes.
    let mut d_output = vec![0i64; rank];
    let mut rest = outputs.start as i64;
    for d in (0..rank).rev() {
        d_output[d] = rest % g.columns[d].max(1);
        rest /= g.columns[d].max(1);
    }
    for _ in outputs {
        let mut d_kernel = vec![0i64; rank];
        for _ in 0..kernel_size {
            let mut index_im = 0i64;
            let mut is_padding = false;
            for d in 0..rank {
                let d_input = d_output[d] * g.strides[d] - g.pads[d] + d_kernel[d] * g.dilations[d];
                is_padding |= !(0..g.image[d]).contains(&d_input);
                index_im = index_im * g.image[d] + d_input;
            }
            out.push(if is_padding { padding } else { index_im as usize * channels });
            next_position(&mut d_kernel, g.kernel);
        }
        next_position(&mut d_output, g.columns);
    }
    out
}

/// The original's `NextPosition`: the next index of a row-major walk over `dims`.
fn next_position(index: &mut [i64], dims: &[i64]) {
    for d in (0..index.len()).rev() {
        index[d] += 1;
        if index[d] < dims[d] {
            return;
        }
        index[d] = 0;
    }
}

/// The columns of `count` output pixels for one group, from the input stored channels last: for each pixel and each
/// element of the kernel, the group's `input_channels` values of the input pixel `offsets` gives, the padding row
/// where it falls in the padding (the original's `Im2col` for `NHWC` into a column buffer).
fn gather_columns(
    data: &[u8],
    offsets: &[usize],
    (first_channel, input_channels): (usize, usize),
    rows: &mut [u8],
) {
    for (row, &offset) in rows.chunks_exact_mut(input_channels.max(1)).zip(offsets) {
        let from = offset + first_channel;
        row.copy_from_slice(&data[from..from + input_channels]);
    }
}

/// What one run computes with: the quantization parameters read and checked.
struct Params<'a> {
    x_zero_point: u8,
    y_zero_point: i32,
    output_scales: Vec<f32>,
    w_zero_points: Cow<'a, [u8]>,
    w_zero_point_is_uniform: bool,
    bias: Option<&'a [i32]>,
}

impl Params<'_> {
    fn requant(&self) -> Requant<'_> {
        Requant {
            bias: self.bias,
            scale: if self.output_scales.len() > 1 {
                RequantScale::PerColumn(&self.output_scales)
            } else {
                RequantScale::PerTensor(self.output_scales[0])
            },
            zero_point: self.y_zero_point,
        }
    }
}

/// The geometry of one run after the shapes are inferred.
struct Geometry {
    kernel_shape: Vec<i64>,
    strides: Vec<i64>,
    dilations: Vec<i64>,
    pads: Vec<i64>,
    input_shape: Vec<i64>,
    output_shape: Vec<i64>,
}

impl Geometry {
    fn columns(&self) -> ColumnGeometry<'_> {
        ColumnGeometry {
            image: &self.input_shape,
            columns: &self.output_shape,
            kernel: &self.kernel_shape,
            strides: &self.strides,
            dilations: &self.dilations,
            pads: &self.pads,
        }
    }
}

impl QLinearConv {
    /// The original's `ComputeOffset`, `ComputeOutputScale` and checks of the filters' zero point and the bias.
    fn params<'a>(&self, ctx: &KernelContext<'a>, m: i64) -> Result<Params<'a>, KernelError> {
        let x_zero_point = ctx.required_input(IN_X_ZERO_POINT)?;
        let y_zero_point = ctx.required_input(IN_Y_ZERO_POINT)?;
        enforce(
            is_scalar_or_1_element_vector(x_zero_point),
            "QLinearConv : input zero point must be a scalar or 1D tensor of size 1",
        )?;
        enforce(
            is_scalar_or_1_element_vector(y_zero_point),
            "QLinearConv : result zero point must be a scalar or 1D tensor of size 1",
        )?;
        let x_scale = ctx.required_input(IN_X_SCALE)?;
        let w_scale = ctx.required_input(IN_W_SCALE)?;
        let y_scale = ctx.required_input(IN_Y_SCALE)?;
        enforce(
            is_scalar_or_1_element_vector(x_scale),
            "QLinearConv : input scale must be a scalar or 1D tensor of size 1",
        )?;
        enforce(
            is_scalar_or_1_element_vector(y_scale),
            "QLinearConv : result scale must be a scalar or 1D tensor of size 1",
        )?;
        enforce(
            is_valid_quant_param(w_scale.shape().dims(), m),
            "QLinearConv : filter scale shape invalid",
        )?;
        let (x_scale, y_scale) = (x_scale.as_slice::<f32>()?[0], y_scale.as_slice::<f32>()?[0]);
        let output_scales =
            w_scale.as_slice::<f32>()?.iter().map(|&w| x_scale * w / y_scale).collect();
        let w_zero_point = ctx.required_input(IN_W_ZERO_POINT)?;
        enforce(
            is_valid_quant_param(w_zero_point.shape().dims(), m),
            "QLinearConv : filter zero point shape invalid",
        )?;
        let w_zero_points = bytes(w_zero_point)?;
        let w_zero_point_is_uniform = w_zero_points.iter().all(|&v| v == w_zero_points[0]);
        enforce(
            w_zero_point_is_uniform || w_zero_points.len() as i64 == m,
            format!(
                "QLinearConv : non-uniform weight zero point tensor size ({}) must equal number of output \
                 channels ({m})",
                w_zero_points.len()
            ),
        )?;
        let bias = ctx.input(IN_BIAS);
        enforce(
            bias.is_none_or(|b| b.shape().rank() == 1 && b.shape().dims()[0] as i64 == m),
            format!(
                "QLinearConv : bias shape invalid. bias must be a 1D tensor of size output_channels ({m})"
            ),
        )?;
        Ok(Params {
            x_zero_point: bytes(x_zero_point)?[0],
            y_zero_point: match y_zero_point.dtype() {
                DataType::I8 => i32::from(y_zero_point.as_slice::<i8>()?[0]),
                _ => i32::from(y_zero_point.as_slice::<u8>()?[0]),
            },
            output_scales,
            w_zero_points,
            w_zero_point_is_uniform,
            bias: bias.map(|b| b.as_slice::<i32>()).transpose()?,
        })
    }

    /// The original's `TryConvSymPrepack`: the filters packed for the symmetric convolution with the column sums, else
    /// packed per group for the symmetric product, or `None` when the constants or the shape allow neither.
    fn try_conv_sym_prepack(
        &self,
        w: &[u8],
        output_channels: usize,
        (group_count, group_input_channels, group_output_channels): (usize, usize, usize),
        kernel_size: usize,
    ) -> Result<Option<PreparedW>, KernelError> {
        let c = &self.constants;
        let (Some(x_zero_point), Some((w_zero_point, w_zero_point_dims))) =
            (c.x_zero_point, &c.w_zero_point)
        else {
            return Ok(None);
        };
        if !is_valid_quant_param(w_zero_point_dims, output_channels as i64)
            || w_zero_point.iter().any(|&v| v != 0)
        {
            // Symmetric means weight zero point must be zero.
            return Ok(None);
        }
        let runtime_bias = c.has_bias_input && c.bias.is_none();
        let conv_sym = ConvSym::new(self.kernel, self.act_signed);
        let packed_size = conv_sym.map_or(0, |s| {
            s.pack_size(group_count, group_input_channels, group_output_channels, kernel_size)
        });
        let Some(conv_sym) = conv_sym.filter(|_| packed_size != 0 && !runtime_bias) else {
            return self.try_symm_gemm_prepack(
                w,
                x_zero_point,
                (group_count, group_input_channels, group_output_channels),
                kernel_size,
            );
        };
        let bias = match &c.bias {
            Some((b, dims)) if dims.len() == 1 && dims[0] == output_channels => Some(b.as_slice()),
            Some(_) => return Ok(None),
            None => None,
        };
        let fixup = conv_sym.fixup_input_zero_point(x_zero_point);
        let per_filter = kernel_size * group_input_channels;
        let sdata: Vec<i8> = w.iter().map(|&b| b as i8).collect();
        let column_sums = (0..output_channels)
            .map(|oc| {
                let sum = sdata[oc * per_filter..(oc + 1) * per_filter]
                    .iter()
                    .fold(0i32, |s, &v| s.wrapping_add(i32::from(v)));
                bias.map_or(0, |b| b[oc]).wrapping_sub(sum.wrapping_mul(fixup))
            })
            .collect();
        let mut packed = vec![0i8; packed_size];
        conv_sym
            .pack(
                group_count,
                group_input_channels,
                group_output_channels,
                kernel_size,
                &sdata,
                &mut packed,
            )
            .map_err(|e| invalid(e.to_string()))?;
        Ok(Some(PreparedW::Symmetric { packed, column_sums }))
    }

    /// The second half of `TryConvSymPrepack`: the filters of each group reordered and packed for the symmetric
    /// product, unless they are one channel per group (the depthwise convolution's) or the CPU has no symmetric product
    /// for the input's sign (`MlasSymmQgemmPackBSize` of 0).
    fn try_symm_gemm_prepack(
        &self,
        w: &[u8],
        x_zero_point: i32,
        (group_count, group_input_channels, group_output_channels): (usize, usize, usize),
        kernel_size: usize,
    ) -> Result<Option<PreparedW>, KernelError> {
        if group_input_channels == 1 && group_output_channels == 1 {
            return Ok(None);
        }
        let kernel_dim = group_input_channels * kernel_size;
        let Some(symm) = SymmQgemm::new(self.kernel)
            .filter(|s| s.pack_b_size(group_output_channels, kernel_dim, self.act_signed) != 0)
        else {
            return Ok(None);
        };
        let per_group = group_output_channels * kernel_dim;
        let packs = (0..group_count)
            .map(|g| {
                let reordered = reorder_group(
                    &w[g * per_group..],
                    group_output_channels,
                    group_input_channels,
                    kernel_size,
                );
                let reordered: Vec<i8> = reordered.into_iter().map(|b| b as i8).collect();
                symm.pack_b(
                    (group_output_channels, kernel_dim),
                    &reordered,
                    group_output_channels,
                    self.act_signed,
                    x_zero_point,
                )
                .map_err(|e| invalid(e.to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(PreparedW::SymmetricGemm(packs)))
    }

    /// The shapes of the run, inferred and checked as the original's `Compute` does.
    fn geometry(
        &self,
        x_dims: &[i64],
        w_dims: &[i64],
    ) -> Result<(Geometry, Vec<i64>), KernelError> {
        self.conv_attrs.validate_input_shape(x_dims, w_dims)?;
        let kernel_shape = self.conv_attrs.compute_kernel_shape(w_dims)?;
        let rank = kernel_shape.len();
        let mut pads = self.conv_attrs.pads.clone();
        if pads.is_empty() {
            pads.resize(rank * 2, 0);
        }
        let mut dilations = self.conv_attrs.dilations.clone();
        if dilations.is_empty() {
            dilations.resize(rank, 1);
        }
        let mut strides = self.conv_attrs.strides.clone();
        if strides.is_empty() {
            strides.resize(rank, 1);
        }
        let mut y_dims = vec![x_dims[0], w_dims[0]];
        let input_shape = x_dims[2..].to_vec();
        self.conv_attrs.infer_pads_and_output_shape(
            &input_shape,
            (&kernel_shape, &strides, &dilations),
            &mut pads,
            &mut y_dims,
        )?;
        let output_shape = y_dims[2..].to_vec();
        let g = Geometry { kernel_shape, strides, dilations, pads, input_shape, output_shape };
        Ok((g, y_dims))
    }

    fn run<T: QuantByte + Element + TransposeElement + Send + Sync>(
        &self,
        ctx: &mut KernelContext<'_>,
    ) -> Result<(), KernelError> {
        let parallel = ctx.parallel();
        let x = ctx.required_input(IN_X)?;
        let w_input = if self.prepared.is_some() { None } else { Some(ctx.required_input(IN_W)?) };
        let (w_dims, w_signed) = match (&self.prepared, w_input) {
            (Some(p), _) => (p.dims.clone(), p.signed),
            (None, Some(w)) => (signed_dims(w.shape()), w.dtype() == DataType::I8),
            (None, None) => return Err(KernelError::MissingInput { index: IN_W }),
        };
        let x_dims = signed_dims(x.shape());
        let (n, m) = (x_dims[0], w_dims[0]);
        let params = self.params(ctx, m)?;
        let (geometry, y_dims) = self.geometry(&x_dims, &w_dims)?;
        let y = ctx.required_output(0, shape_of(&y_dims)?)?.as_mut_slice::<T>()?;
        if y.is_empty() {
            return Ok(());
        }
        let kernel_size: i64 = geometry.kernel_shape.iter().product();
        let (group_input_channels, group_output_channels) =
            (w_dims[1], m / self.conv_attrs.group.max(1));
        let symmetric =
            matches!(self.prepared, Some(Prepared { w: PreparedW::Symmetric { .. }, .. }));
        // The filters reordered for the depthwise convolution: kept by `PrePack`, or reordered at this run when the
        // filters are not constant.
        let reordered: Option<Cow<'_, [u8]>> = match (&self.prepared, w_input) {
            (Some(Prepared { w: PreparedW::Reordered(r), .. }), _) => Some(Cow::Borrowed(r)),
            (None, Some(w)) if group_input_channels == 1 && group_output_channels == 1 => {
                Some(Cow::Owned(reorder_group(&bytes(w)?, m as usize, 1, kernel_size as usize)))
            }
            _ => None,
        };
        // MlasConvDepthwise takes one zero point of the filters.
        let is_depthwise = params.w_zero_point_is_uniform
            && (symmetric || reordered.is_some())
            && group_input_channels == 1
            && group_output_channels == 1;
        let symmetric_gemm =
            matches!(self.prepared, Some(Prepared { w: PreparedW::SymmetricGemm(_), .. }));
        let path = match (symmetric, is_depthwise) {
            (true, true) => ConvPath::SymmetricDepthwise,
            (true, false) => ConvPath::Symmetric,
            (false, true) => ConvPath::Depthwise,
            (false, false) if symmetric_gemm => ConvPath::SymmetricGemm,
            (false, false) => ConvPath::Gemm,
        };
        #[cfg(test)]
        LAST_PATH.with(|p| p.set(Some(path)));
        let x_data = bytes(x)?;
        let images = Images {
            n: n as usize,
            channels: x_dims[1] as usize,
            m: m as usize,
            input_pixels: geometry.input_shape.iter().product::<i64>() as usize,
            output_pixels: geometry.output_shape.iter().product::<i64>() as usize,
            kernel_size: kernel_size as usize,
        };
        let split = Split {
            stride_m: self.output_stride(path, images, w_signed, parallel.degree_of_parallelism()),
            parallel,
        };
        match path {
            ConvPath::Symmetric | ConvPath::SymmetricDepthwise => {
                self.run_symmetric(&x_data, y, &params, &geometry, images, (path, split))
            }
            ConvPath::Depthwise => {
                let filter =
                    reordered.ok_or_else(|| invalid("QLinearConv : no reordered filter"))?;
                let filter = (&filter[..], w_signed, split);
                self.run_depthwise(&x_data, y, &params, &geometry, images, filter)
            }
            ConvPath::SymmetricGemm => {
                let Some(Prepared { w: PreparedW::SymmetricGemm(packs), .. }) = &self.prepared
                else {
                    return Err(invalid(
                        "QLinearConv : no filters packed for the symmetric product",
                    ));
                };
                let products = (Products::Symmetric(packs), split);
                self.run_gemm(&x_data, y, &params, &geometry, images, products)
            }
            ConvPath::Gemm => {
                let owned_packs;
                let packs = match (&self.prepared, w_input) {
                    (Some(Prepared { w: PreparedW::Gemm(groups), .. }), _) => groups,
                    _ => {
                        let w_bytes: Cow<'_, [u8]> = match (w_input, &reordered) {
                            (Some(w), _) => bytes(w)?,
                            // Filters reordered for a depthwise shape whose zero points differ: back to one
                            // filter after the other.
                            (None, Some(r)) => {
                                Cow::Owned(unreorder_depthwise(r, images.m, images.kernel_size))
                            }
                            (None, None) => return Err(KernelError::MissingInput { index: IN_W }),
                        };
                        let shape =
                            GroupShape::of(&w_dims, self.conv_attrs.group).ok_or_else(|| {
                                invalid("QLinearConv : the filters do not split into the groups")
                            })?;
                        owned_packs =
                            shape.pack(self.kernel, self.act_signed, (&w_bytes, w_signed))?;
                        &owned_packs
                    }
                };
                let products = (Products::General(packs), split);
                self.run_gemm(&x_data, y, &params, &geometry, images, products)
            }
        }
    }

    /// The symmetric convolution of each image, its input channels last through the indirection buffer of each stripe
    /// (or read directly for a pointwise convolution with strides of 1 and no padding), its output transposed back.
    fn run_symmetric<T: QuantByte + TransposeElement + Send + Sync>(
        &self,
        x_data: &[u8],
        y: &mut [T],
        params: &Params<'_>,
        g: &Geometry,
        im: Images,
        (path, split): (ConvPath, Split<'_>),
    ) -> Result<(), KernelError> {
        let Some(Prepared { w: PreparedW::Symmetric { packed, column_sums }, .. }) = &self.prepared
        else {
            return Err(invalid(
                "QLinearConv : the filters are not packed for the symmetric convolution",
            ));
        };
        let conv_sym = ConvSym::new(self.kernel, self.act_signed)
            .ok_or_else(|| invalid("QLinearConv : no symmetric convolution on this CPU"))?;
        let depthwise = path == ConvPath::SymmetricDepthwise;
        let direct = !depthwise && im.kernel_size == 1 && self.has_strides_one_and_no_padding();
        let input_len = im.channels * im.input_pixels;
        let columns = g.columns();
        let mut data = vec![params.x_zero_point; input_len + im.channels];
        let mut output = vec![0u8; im.output_pixels * im.m];
        let mut nhwc = vec![T::from_i32(0); im.output_pixels * im.m];
        let (ic, ks) = (im.channels, im.kernel_size);
        for image in 0..im.n {
            self.channels_last(split.parallel, &x_data[image * input_len..], &mut data, im)?;
            let data = &data;
            // One stripe of `stride_m` output pixels, its indirection built by the task.
            let work = |t: usize, (out, values): (&mut [u8], &mut [T])| {
                let (start, count) = (t * split.stride_m, out.len() / im.m);
                let offsets = if direct {
                    Vec::new()
                } else {
                    indirection(&columns, im.channels, input_len, start..start + count)
                };
                let input = if direct {
                    SymInput::Direct(&data[start * ic..(start + count) * ic])
                } else {
                    SymInput::Indirect { data, offsets: &offsets[..count * ks] }
                };
                let p = ConvSymParams {
                    input,
                    filter: packed,
                    input_channels: im.channels,
                    output_channels: im.m,
                    output_count: count,
                    kernel_size: im.kernel_size,
                    bias: column_sums,
                    scale: &params.output_scales,
                    per_channel_scale: params.output_scales.len() > 1,
                    output_zero_point: params.y_zero_point,
                };
                let done =
                    if depthwise { conv_sym.run_depthwise(&p, out) } else { conv_sym.run(&p, out) };
                done.map_err(|e| invalid(e.to_string()))?;
                for (v, &b) in values.iter_mut().zip(out.iter()) {
                    *v = T::from_i32(act_value(b, self.act_signed));
                }
                Ok::<(), KernelError>(())
            };
            let step = split.stride_m * im.m;
            let chunks = output.chunks_mut(step).zip(nhwc.chunks_mut(step)).collect();
            try_simple_parallel_for(split.parallel, chunks, &work)?;
            self.channels_first(
                split.parallel,
                &nhwc,
                &mut y[image * im.m * im.output_pixels..],
                im,
            )?;
        }
        Ok(())
    }

    /// The depthwise convolution of each image (`MlasConvDepthwise`) into 32-bit sums, requantized and transposed back.
    fn run_depthwise<T: QuantByte + TransposeElement + Send + Sync>(
        &self,
        x_data: &[u8],
        y: &mut [T],
        params: &Params<'_>,
        g: &Geometry,
        im: Images,
        (filter, w_signed, split): (&[u8], bool, Split<'_>),
    ) -> Result<(), KernelError> {
        let input_len = im.channels * im.input_pixels;
        let columns = g.columns();
        let mut data = vec![params.x_zero_point; input_len + im.channels];
        let mut sums = vec![0i32; im.output_pixels * im.m];
        let mut nhwc = vec![T::from_i32(0); im.output_pixels * im.m];
        let requant = params.requant();
        let ks = im.kernel_size;
        for image in 0..im.n {
            self.channels_last(split.parallel, &x_data[image * input_len..], &mut data, im)?;
            let data = &data;
            let work = |t: usize, (sums, nhwc): (&mut [i32], &mut [T])| {
                let (start, count) = (t * split.stride_m, sums.len() / im.m);
                let offsets = indirection(&columns, im.channels, input_len, start..start + count);
                let rows: Vec<&[u8]> = offsets.iter().map(|&o| &data[o..o + im.channels]).collect();
                let dw = DepthwiseParams {
                    input_zero_point: i32::from(params.x_zero_point),
                    input_signed: self.act_signed,
                    filter_zero_point: i32::from(params.w_zero_points[0]),
                    filter_signed: w_signed,
                    channels: im.m,
                    output_count: count,
                    kernel_size: ks,
                };
                conv_depthwise(self.float_kernel, &rows, filter, sums, &dw)
                    .map_err(|e| invalid(format!("{e:?}")))?;
                self.requantize_rows(sums, nhwc, im.m, &requant)
            };
            let step = split.stride_m * im.m;
            let chunks = sums.chunks_mut(step).zip(nhwc.chunks_mut(step)).collect();
            try_simple_parallel_for(split.parallel, chunks, &work)?;
            self.channels_first(
                split.parallel,
                &nhwc,
                &mut y[image * im.m * im.output_pixels..],
                im,
            )?;
        }
        Ok(())
    }

    /// The general or the symmetric product of each image and group over the filters packed per group, the input
    /// channels last: read in place for a pointwise convolution with strides of 1 and no padding, else through the
    /// columns of each stripe, built by its task for kernels of one or two axes and before the tasks for more.
    fn run_gemm<T: QuantByte + TransposeElement + Send + Sync>(
        &self,
        x_data: &[u8],
        y: &mut [T],
        params: &Params<'_>,
        g: &Geometry,
        im: Images,
        (products, split): (Products<'_>, Split<'_>),
    ) -> Result<(), KernelError> {
        let groups = products.groups();
        let gout = im.m / groups;
        let group_input = im.channels / groups;
        let kernel_dim = group_input * im.kernel_size;
        let input_len = im.channels * im.input_pixels;
        let columns = g.columns();
        let direct = im.kernel_size == 1 && self.has_strides_one_and_no_padding();
        let prebuilt = !direct && g.kernel_shape.len() > 2;
        let mut data = vec![params.x_zero_point; input_len + im.channels];
        // `qlinearconv.cc:835-851`: the columns of every group, built before the tasks for kernels of more than two
        // axes.
        let mut cols = vec![0u8; if prebuilt { groups * im.output_pixels * kernel_dim } else { 0 }];
        let all_offsets = if prebuilt {
            indirection(&columns, im.channels, input_len, 0..im.output_pixels)
        } else {
            Vec::new()
        };
        let mut sums = vec![0i32; im.output_pixels * im.m];
        let mut nhwc = vec![T::from_i32(0); im.output_pixels * im.m];
        let requant = params.requant();
        let symm = SymmQgemm::new(self.kernel);
        let shape = GemmShape { gout, kernel_dim };
        for image in 0..im.n {
            self.channels_last(split.parallel, &x_data[image * input_len..], &mut data, im)?;
            for (group, col) in
                cols.chunks_exact_mut((im.output_pixels * kernel_dim).max(1)).enumerate()
            {
                gather_columns(&data, &all_offsets, (group * group_input, group_input), col);
            }
            let (data, cols) = (&data, &cols);
            let work = |t: usize, (sums, nhwc): (&mut [i32], &mut [T])| {
                let (start, count) = (t * split.stride_m, sums.len() / im.m);
                let offsets = if direct || prebuilt {
                    Vec::new()
                } else {
                    indirection(&columns, im.channels, input_len, start..start + count)
                };
                let mut col = vec![0u8; if direct || prebuilt { 0 } else { count * kernel_dim }];
                for group in 0..groups {
                    let (a, lda): (&[u8], usize) = if direct {
                        (&data[start * im.channels + group * group_input..], im.channels)
                    } else if prebuilt {
                        let from = (group * im.output_pixels + start) * kernel_dim;
                        (&cols[from..from + count * kernel_dim], kernel_dim)
                    } else {
                        gather_columns(
                            data,
                            &offsets,
                            (group * group_input, group_input),
                            &mut col,
                        );
                        (&col, kernel_dim)
                    };
                    self.group_product(
                        (products, symm, params),
                        (group, shape),
                        (a, lda, count),
                        &mut sums[group * gout..],
                        im.m,
                    )?;
                }
                self.requantize_rows(sums, nhwc, im.m, &requant)
            };
            let step = split.stride_m * im.m;
            let chunks = sums.chunks_mut(step).zip(nhwc.chunks_mut(step)).collect();
            try_simple_parallel_for(split.parallel, chunks, &work)?;
            self.channels_first(
                split.parallel,
                &nhwc,
                &mut y[image * im.m * im.output_pixels..],
                im,
            )?;
        }
        Ok(())
    }

    /// The product of one group over `count` rows of `a`, `lda` apart, into `c`, rows `ldc` apart.
    fn group_product(
        &self,
        (products, symm, params): (Products<'_>, Option<SymmQgemm>, &Params<'_>),
        (group, shape): (usize, GemmShape),
        (a, lda, count): (&[u8], usize, usize),
        c: &mut [i32],
        ldc: usize,
    ) -> Result<(), KernelError> {
        let (gout, kernel_dim) = (shape.gout, shape.kernel_dim);
        let done = match products {
            Products::General(packs) => {
                let zero_point_b = if params.w_zero_point_is_uniform {
                    ZeroPointB::Tensor(params.w_zero_points[0])
                } else {
                    ZeroPointB::Column(&params.w_zero_points[group * gout..])
                };
                QGemm {
                    m: count,
                    n: gout,
                    k: kernel_dim,
                    a: QuantOperand { data: a, ld: lda, signed: self.act_signed },
                    zero_point_a: params.x_zero_point,
                    b: QuantB::Packed(&packs[group]),
                    zero_point_b,
                }
                .run(self.kernel, c, ldc)
            }
            Products::Symmetric(packs) => {
                let symm = symm.ok_or_else(|| invalid("QLinearConv : no symmetric product"))?;
                let shape = SymmShape { m: count, n: gout, k: kernel_dim };
                let data = SymmQgemmData { a, lda, b: &packs[group], c, ldc };
                symm.batch(shape, &mut [data])
            }
        };
        done.map_err(|e| invalid(e.to_string()))
    }

    /// An image stored channels first, transposed channels last into the start of `data` with the job's threads
    /// (`MlasTranspose(X, C, input_image_size, thread_pool)`).
    fn channels_last(
        &self,
        parallel: &dyn Parallel,
        image: &[u8],
        data: &mut [u8],
        im: Images,
    ) -> Result<(), KernelError> {
        let len = im.channels * im.input_pixels;
        func::transpose_threaded(
            parallel,
            &image[..len],
            &mut data[..len],
            im.channels,
            im.input_pixels,
        )
        .map_err(|e| invalid(format!("{e:?}")))
    }

    /// An image's output stored channels last, transposed back channels first into `y_image` with the job's threads
    /// (`MlasTranspose(output, Y, output_image_size, M, thread_pool)`).
    fn channels_first<T: TransposeElement + Send + Sync>(
        &self,
        parallel: &dyn Parallel,
        nhwc: &[T],
        y_image: &mut [T],
        im: Images,
    ) -> Result<(), KernelError> {
        let len = im.m * im.output_pixels;
        func::transpose_threaded(parallel, nhwc, &mut y_image[..len], im.output_pixels, im.m)
            .map_err(|e| invalid(format!("{e:?}")))
    }

    /// `MlasRequantizeOutput` of the sums of some output pixels, `m` channels each.
    fn requantize_rows<T: QuantByte>(
        &self,
        sums: &[i32],
        nhwc: &mut [T],
        m: usize,
        requant: &Requant<'_>,
    ) -> Result<(), KernelError> {
        let window = Window { start_m: 0, start_n: 0, count_m: sums.len() / m, count_n: m };
        requantize_output(self.float_kernel, sums, m, nhwc, m, requant, window)
            .map_err(|e| invalid(format!("{e:?}")))
    }

    /// The output pixels of a task (`compute_stride` and `ComputeOutputStride` in `Compute`): the rows of one call of
    /// the kernel the path runs, over the filters of a group (every channel for a depthwise convolution).
    fn output_stride(&self, path: ConvPath, im: Images, w_signed: bool, threads: usize) -> usize {
        let groups = self.conv_attrs.group.max(1) as usize;
        let depthwise = matches!(path, ConvPath::SymmetricDepthwise | ConvPath::Depthwise);
        let (group_input_channels, group_output_channels) =
            if depthwise { (groups, groups) } else { (im.channels / groups, im.m / groups) };
        let conv_sym = ConvSym::new(self.kernel, self.act_signed);
        let compute_stride = match path {
            ConvPath::Symmetric => conv_sym.map_or(1, |s| s.kernel_output_count()),
            ConvPath::SymmetricDepthwise => conv_sym.map_or(1, |s| s.depthwise_output_count()),
            ConvPath::Depthwise => DEPTHWISE_KERNEL_OUTPUT_COUNT,
            ConvPath::SymmetricGemm => {
                SymmQgemm::new(self.kernel).map_or(1, |s| s.kernel_output_count())
            }
            ConvPath::Gemm => self.kernel.kernel_output_count(self.act_signed, w_signed),
        };
        compute_output_stride(
            threads,
            im.output_pixels,
            group_output_channels,
            group_input_channels * im.kernel_size,
            compute_stride,
        )
    }

    /// The original's `ConvAttributes::HasStridesOneAndNoPadding`, over the attributes as given.
    fn has_strides_one_and_no_padding(&self) -> bool {
        self.conv_attrs.strides.iter().all(|&s| s == 1)
            && self.conv_attrs.pads.iter().all(|&p| p == 0)
    }
}

/// The sizes of one group's product.
#[derive(Clone, Copy)]
struct GemmShape {
    gout: usize,
    kernel_dim: usize,
}

/// The filters of a product, packed per group.
#[derive(Clone, Copy)]
enum Products<'a> {
    /// For the general product.
    General(&'a [PackedQuantB]),
    /// For the symmetric product.
    Symmetric(&'a [SymmPackedB]),
}

impl Products<'_> {
    fn groups(&self) -> usize {
        match self {
            Products::General(p) => p.len(),
            Products::Symmetric(p) => p.len(),
        }
    }
}

/// The sizes of a run's images.
#[derive(Clone, Copy)]
struct Images {
    n: usize,
    channels: usize,
    m: usize,
    input_pixels: usize,
    output_pixels: usize,
    kernel_size: usize,
}

/// The filters of a depthwise shape reordered `ReorderFilter`'s way (`kernel_size × m`) back to one filter after the
/// other (`m × kernel_size`).
fn unreorder_depthwise(reordered: &[u8], m: usize, kernel_size: usize) -> Vec<u8> {
    (0..m).flat_map(|oc| (0..kernel_size).map(move |k| reordered[k * m + oc])).collect()
}

impl OpKernel for QLinearConv {
    /// The original's `PrePack` of the filters, when they have spatial axes and split into the groups: packed for the
    /// symmetric convolution when `TryConvSymPrepack` takes them, else packed per group for the general product, else
    /// (one input and one output channel per group) reordered for the depthwise convolution.
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != IN_W || weight.shape().rank() <= 2 {
            return Ok(false);
        }
        let dims = signed_dims(weight.shape());
        let Some(shape) = GroupShape::of(&dims, self.conv_attrs.group) else { return Ok(false) };
        let signed = weight.dtype() == DataType::I8;
        let w = bytes(weight)?;
        let output_channels = dims[0] as usize;
        let group_input_channels = dims[1] as usize;
        let kernel_size = dims[2..].iter().product::<i64>() as usize;
        let groups = (shape.groups, group_input_channels, shape.output_channels);
        let sym = if signed {
            self.try_conv_sym_prepack(&w, output_channels, groups, kernel_size)?
        } else {
            None
        };
        let prepared = match sym {
            Some(sym) => sym,
            None if group_input_channels != 1 || shape.output_channels != 1 => {
                PreparedW::Gemm(shape.pack(self.kernel, self.act_signed, (&w, signed))?)
            }
            None => PreparedW::Reordered(reorder_group(&w, output_channels, 1, kernel_size)),
        };
        self.prepared = Some(Prepared { w: prepared, dims, signed });
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        let Some(prepared) = &self.prepared else { return 0 };
        match &prepared.w {
            PreparedW::Gemm(groups) => groups.iter().map(PackedQuantB::size_in_bytes).sum(),
            PreparedW::Reordered(reordered) => reordered.len(),
            PreparedW::Symmetric { packed, column_sums } => {
                packed.len() + column_sums.len() * size_of::<i32>()
            }
            PreparedW::SymmetricGemm(packs) => packs.iter().map(SymmPackedB::size_in_bytes).sum(),
        }
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        use teseladb_infer_math::plain::bytes_of;
        let Some(prepared) = &self.prepared else { return };
        match &prepared.w {
            PreparedW::Gemm(groups) => out.extend(groups.iter().flat_map(PackedQuantB::buffers)),
            PreparedW::Reordered(reordered) => out.push(reordered),
            PreparedW::Symmetric { packed, column_sums } => {
                out.extend([bytes_of(packed), bytes_of(column_sums)]);
            }
            PreparedW::SymmetricGemm(packs) => {
                out.extend(packs.iter().flat_map(SymmPackedB::buffers));
            }
        }
    }

    /// The largest of the routes [`OpKernel::pre_pack`] may keep the filters for: packed per group for the general
    /// product (one layout for every kernel), reordered for the depthwise convolution (the filters' bytes), and
    /// packed for the symmetric convolution or the symmetric product with each 8-bit kernel of this machine.
    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        if input != IN_W || weight.shape().rank() <= 2 {
            return None;
        }
        let dims = signed_dims(weight.shape());
        let shape = GroupShape::of(&dims, self.conv_attrs.group)?;
        let gemm = PackedQuantB::bytes_for(shape.output_channels, shape.kernel_dim)
            .and_then(|g| g.checked_mul(shape.groups))
            .unwrap_or(usize::MAX);
        let output_channels = dims[0] as usize;
        let group_input_channels = dims[1] as usize;
        let kernel_size = dims[2..].iter().product::<i64>() as usize;
        let symmetric = QuantKernel::available().into_iter().map(|kernel| {
            let conv = ConvSym::new(kernel, self.act_signed).map_or(0, |s| {
                s.pack_size(shape.groups, group_input_channels, shape.output_channels, kernel_size)
                    .saturating_add(output_channels.saturating_mul(size_of::<i32>()))
            });
            let product = SymmQgemm::new(kernel).map_or(0, |s| {
                s.pack_b_size(shape.output_channels, shape.kernel_dim, self.act_signed)
                    .saturating_mul(shape.groups)
            });
            conv.max(product)
        });
        Some(symmetric.fold(gemm.max(weight.size_in_bytes()), usize::max))
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        if self.act_signed { self.run::<i8>(ctx) } else { self.run::<u8>(ctx) }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.float_kernel.name()), Some(self.kernel.name()))
    }
}

/// The constants of the node the original reads in `TryConvSymPrepack`.
fn constants(info: &KernelInfo<'_>, act_signed: bool) -> Result<Constants, KernelError> {
    let dims = |t: &Tensor<'_>| t.shape().dims().to_vec();
    let x_zero_point = match info.try_get_constant_input(IN_X_ZERO_POINT) {
        Some(t) if is_scalar_or_1_element_vector(t) => {
            bytes(t)?.first().map(|&b| act_value(b, act_signed))
        }
        _ => None,
    };
    let w_zero_point = match info.try_get_constant_input(IN_W_ZERO_POINT) {
        Some(t) => Some((bytes(t)?.into_owned(), dims(t))),
        None => None,
    };
    let bias = match info.try_get_constant_input(IN_BIAS) {
        Some(t) => Some((t.as_slice::<i32>()?.to_vec(), dims(t))),
        None => None,
    };
    let has_bias_input = info.node().inputs.get(IN_BIAS).copied().flatten().is_some();
    Ok(Constants { x_zero_point, w_zero_point, has_bias_input, bias })
}

pub(crate) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let act_signed = info.input_type(IN_X) == Some(DataType::I8);
    Ok(Box::new(QLinearConv {
        conv_attrs: ConvAttributes::new(info)?,
        kernel: crate::cpu::quant_kernel(info),
        float_kernel: crate::cpu::float_kernel(info),
        act_signed,
        constants: constants(info, act_signed)?,
        prepared: None,
    }))
}

/// Registers the kernels of QLinearConv: `u8` with filters of `u8` or `i8`, and `i8` with filters of `i8`.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    const U8: &[DataType] = &[DataType::U8];
    const I8: &[DataType] = &[DataType::I8];
    const BOTH: &[DataType] = &[DataType::U8, DataType::I8];
    const I32: &[DataType] = &[DataType::I32];
    for (act, filter) in [(U8, BOTH), (I8, I8)] {
        registry.register(
            def(
                "QLinearConv",
                (10, None),
                &[("T1", act), ("T2", filter), ("T3", act), ("T4", I32)],
            ),
            create,
        )?;
    }
    Ok(())
}
