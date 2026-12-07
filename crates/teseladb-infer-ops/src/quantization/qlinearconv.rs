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
//!
//! This module checks the inputs, chooses the routine and keeps the kernel; the filters' packing is in [`packing`],
//! the indirection and the columns in [`columns`], the routines with their stripes in [`routes`], and the size of a
//! stripe in `qlinearconv_split`.

use std::borrow::Cow;

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::conv::sym::ConvSym;
use teseladb_infer_math::func::TransposeElement;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::symm::{SymmPackedB, SymmQgemm};
use teseladb_infer_math::qgemm::{PackedQuantB, QuantKernel};
use teseladb_infer_math::quant::{QuantByte, Requant, RequantScale};

use super::common::{bytes, def, invalid, is_scalar_or_1_element_vector};
use super::conv_integer::ColumnGeometry;
use super::qlinearconv_split::Split;
use crate::nn::conv::conv_attributes::{ConvAttributes, signed_dims};
use crate::nn::conv::convolution::shape_of;
use packing::{GroupShape, reorder_group, unreorder_depthwise};
use routes::Products;

mod columns;
mod packing;
mod routes;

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
    /// Whether the last symmetric convolution on this thread read its input directly, for the tests.
    pub(crate) static LAST_SYMMETRIC_DIRECT: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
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
        let depthwise_shape = group_input_channels == 1 && group_output_channels == 1;
        // The filters reordered for the depthwise convolution: kept by `PrePack`, or reordered at this run when the
        // filters are not constant.
        let reordered: Option<Cow<'_, [u8]>> = match (&self.prepared, w_input) {
            (Some(Prepared { w: PreparedW::Reordered(r), .. }), _) => Some(Cow::Borrowed(r)),
            (None, Some(w)) if depthwise_shape => {
                Some(Cow::Owned(reorder_group(&bytes(w)?, m as usize, 1, kernel_size as usize)))
            }
            _ => None,
        };
        // MlasConvDepthwise takes one zero point of the filters.
        let depthwise = params.w_zero_point_is_uniform && depthwise_shape;
        let route = match (self.prepared.as_ref().map(|p| &p.w), reordered) {
            (Some(PreparedW::Symmetric { packed, column_sums }), _) => {
                Route::Symmetric { packed, column_sums, depthwise }
            }
            (Some(PreparedW::SymmetricGemm(packs)), _) => Route::SymmetricGemm(packs),
            (_, Some(filter)) if depthwise => Route::Depthwise(filter),
            (Some(PreparedW::Gemm(groups)), _) => Route::PackedGemm(groups),
            (_, reordered) => Route::Gemm(reordered),
        };
        let path = route.path();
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
        match route {
            Route::Symmetric { packed, column_sums, .. } => {
                let filters = (path, split, (packed, column_sums));
                self.run_symmetric(&x_data, y, &params, &geometry, images, filters)
            }
            Route::Depthwise(filter) => {
                let filter = (&filter[..], w_signed, split);
                self.run_depthwise(&x_data, y, &params, &geometry, images, filter)
            }
            Route::SymmetricGemm(packs) => {
                let products = (Products::Symmetric(packs), split);
                self.run_gemm(&x_data, y, &params, &geometry, images, products)
            }
            Route::PackedGemm(groups) => {
                let products = (Products::General(groups), split);
                self.run_gemm(&x_data, y, &params, &geometry, images, products)
            }
            Route::Gemm(reordered) => {
                let w_bytes: Cow<'_, [u8]> = match (w_input, &reordered) {
                    (Some(w), _) => bytes(w)?,
                    // Filters reordered for a depthwise shape whose zero points differ: back to one filter after
                    // the other.
                    (None, Some(r)) => {
                        Cow::Owned(unreorder_depthwise(r, images.m, images.kernel_size))
                    }
                    (None, None) => return Err(KernelError::MissingInput { index: IN_W }),
                };
                let shape = GroupShape::of(&w_dims, self.conv_attrs.group).ok_or_else(|| {
                    invalid("QLinearConv : the filters do not split into the groups")
                })?;
                let packs = shape.pack(self.kernel, self.act_signed, (&w_bytes, w_signed))?;
                let products = (Products::General(&packs), split);
                self.run_gemm(&x_data, y, &params, &geometry, images, products)
            }
        }
    }
}

/// The routine of a run with the filters it reads: packed by `PrePack`, reordered, or the node's input.
enum Route<'a> {
    Symmetric {
        packed: &'a [i8],
        column_sums: &'a [i32],
        depthwise: bool,
    },
    Depthwise(Cow<'a, [u8]>),
    SymmetricGemm(&'a [SymmPackedB]),
    PackedGemm(&'a [PackedQuantB]),
    /// The filters packed at this run, from the input or from the filters reordered for a depthwise shape.
    Gemm(Option<Cow<'a, [u8]>>),
}

impl Route<'_> {
    fn path(&self) -> ConvPath {
        match self {
            Route::Symmetric { depthwise: true, .. } => ConvPath::SymmetricDepthwise,
            Route::Symmetric { .. } => ConvPath::Symmetric,
            Route::Depthwise(_) => ConvPath::Depthwise,
            Route::SymmetricGemm(_) => ConvPath::SymmetricGemm,
            Route::PackedGemm(_) | Route::Gemm(_) => ConvPath::Gemm,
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
