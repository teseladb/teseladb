// Origin: 948c0fc59facc58ca0ae7c31450ad30cd96d7535fb14870d95d2181f6b4cc27e
//! QLinearConv of the standard domain (026 T260, FR-117), from the original's `qlinearconv.cc`, on `u8` with filters
//! of `u8` or `i8` and on `i8` with filters of `i8`: the checks of the scales, zero points and bias in the original's
//! order and words, the shapes of Conv ([`ConvAttributes`]), then for each image and group the product of the
//! input's columns (padding filled with the input's zero point) by the group's filters reordered as the original's
//! `ReorderFilter` reorders them, with the filters' zero point for the tensor or per output channel, into 32-bit sums
//! of the output's channels-last layout; the sums are requantized with the bias, the scale
//! `x_scale · w_scale / y_scale` of each channel and the output's zero point (`MlasRequantizeOutput`) and the result
//! goes back to channels first, as the original transposes it.
//!
//! The original picks among several routines that give the same values: the symmetric convolution and the symmetric
//! product (`MlasConvSym`, `MlasSymmQgemmBatch`), which it prepares only when the zero points and the bias are
//! constants of the graph, and the depthwise loop (`MlasConvDepthwise`). The kernel context here does not show the
//! constants of the graph to a kernel, so every convolution takes the original's general product (`MlasGemm` over
//! the filters packed once with `MlasGemmPackB`), which computes the same sums.

use std::borrow::Cow;

use teseladb_infer::exec::parallel::degree_of_parallelism;
use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::{DataType, Element, Tensor};
use teseladb_infer_math::parallel::try_simple_parallel;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::{
    PackedQuantB, QGemm, QuantB, QuantKernel, QuantOperand, ZeroPointB,
};
use teseladb_infer_math::quant::{QuantByte, Requant, RequantScale, Window, requantize_output};

use super::common::{bytes, def, invalid, is_scalar_or_1_element_vector};
use super::conv_integer::{ColumnGeometry, im2col_bytes};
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

/// The filters packed before the first run: one packed matrix per group.
struct PackedW {
    groups: Vec<PackedQuantB>,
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
    packed_w: Option<PackedW>,
}

fn enforce(condition: bool, message: impl Into<String>) -> Result<(), KernelError> {
    if condition { Ok(()) } else { Err(invalid(message)) }
}

/// The original's `IsValidQuantParam`: a scalar, or one value, or `n` values.
fn is_valid_quant_param(t: &Tensor<'_>, n: i64) -> bool {
    let dims = t.shape().dims();
    dims.is_empty() || (dims.len() == 1 && (dims[0] == 1 || dims[0] as i64 == n))
}

/// The original's `ReorderFilter` for one group: filter `oc` of `group_output_channels`, of `kernel_dim` values, becomes
/// column `oc` of a `kernel_dim × group_output_channels` matrix.
fn reorder_group(w: &[u8], group_output_channels: usize, kernel_dim: usize) -> Vec<u8> {
    let mut out = vec![0u8; kernel_dim * group_output_channels];
    for oc in 0..group_output_channels {
        for kd in 0..kernel_dim {
            out[kd * group_output_channels + oc] = w[oc * kernel_dim + kd];
        }
    }
    out
}

/// The shapes of one convolution: groups, filters per group and values per filter.
#[derive(Clone, Copy)]
struct GroupShape {
    groups: usize,
    output_channels: usize,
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
                let b = reorder_group(&w[g * per_group..], self.output_channels, self.kernel_dim);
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

/// What one run computes with: the quantization parameters read and checked.
struct Params<'a> {
    x_zero_point: u8,
    y_zero_point: i32,
    output_scales: Vec<f32>,
    w_zero_points: Cow<'a, [u8]>,
    w_zero_point_is_uniform: bool,
    bias: Option<&'a [i32]>,
}

/// The original's `ComputeOutputStride` (`qlinearconv.cc:126-167`): the output pixels of one task, a multiple of the
/// rows the kernel computes at once, at least enough for 65,536 multiplications, no more tasks than a bound on the
/// threads, and the pixels shared among the threads when the filters are large and the output small.
fn output_stride(
    degree_of_parallelism: usize,
    output_image_size: usize,
    weights: usize,
    compute_stride: usize,
) -> usize {
    const MIN_COMPLEXITY: f64 = 64.0 * 1024.0;
    const BIG_WEIGHT: usize = 1024 * 1024;
    let compute_stride = compute_stride.max(1);
    let min_stride = (MIN_COMPLEXITY / weights.max(1) as f64).ceil() as usize;
    let mut stride = compute_stride;
    if stride < min_stride {
        stride = min_stride.div_ceil(stride) * stride;
    }
    let task_count = output_image_size.div_ceil(stride);
    let large_jobs = if cfg!(target_arch = "aarch64") {
        degree_of_parallelism << 6
    } else {
        degree_of_parallelism * 5
    };
    if task_count > large_jobs {
        stride = output_image_size.div_ceil(large_jobs).div_ceil(compute_stride) * compute_stride;
    }
    if weights >= BIG_WEIGHT && task_count < degree_of_parallelism / 8 {
        stride = output_image_size.div_ceil(degree_of_parallelism).max(min_stride);
    }
    stride.max(1)
}

/// The sizes a stripe of output pixels works with.
#[derive(Clone, Copy)]
struct Stripe {
    kernel_dim: usize,
    output_image_size: usize,
    gout: usize,
    m: usize,
}

impl QLinearConv {
    /// One task of the original's `conv_worker`: the pixels from `start` on, as many as `sums` has rows; for each group
    /// the product of their columns by the group's filters into `sums`, then their requantization into `out`.
    fn stripe<T: QuantByte>(
        &self,
        s: &Stripe,
        start: usize,
        (cols, packs): (&[u8], &[PackedQuantB]),
        params: &Params<'_>,
        requant: &Requant<'_>,
        (sums, out): (&mut [i32], &mut [T]),
    ) -> Result<(), KernelError> {
        let count = sums.len() / s.m.max(1);
        let mut rows = vec![0u8; count * s.kernel_dim];
        for (g, packed) in packs.iter().enumerate() {
            let col = &cols[g * s.kernel_dim * s.output_image_size..];
            // The columns as the rows of the product: one row per output pixel (channels last).
            for (pixel, row) in rows.chunks_exact_mut(s.kernel_dim.max(1)).enumerate() {
                for (kd, v) in row.iter_mut().enumerate() {
                    *v = col[kd * s.output_image_size + start + pixel];
                }
            }
            let zero_point_b = if params.w_zero_point_is_uniform {
                ZeroPointB::Tensor(params.w_zero_points[0])
            } else {
                ZeroPointB::Column(&params.w_zero_points[g * s.gout..])
            };
            QGemm {
                m: count,
                n: s.gout,
                k: s.kernel_dim,
                a: QuantOperand { data: &rows, ld: s.kernel_dim, signed: self.act_signed },
                zero_point_a: params.x_zero_point,
                b: QuantB::Packed(packed),
                zero_point_b,
            }
            .run(self.kernel, &mut sums[g * s.gout..], s.m)
            .map_err(|e| invalid(e.to_string()))?;
        }
        let window = Window { start_m: 0, start_n: 0, count_m: count, count_n: s.m };
        requantize_output(self.float_kernel, sums, s.m, out, s.m, requant, window)
            .map_err(|e| invalid(format!("{e:?}")))
    }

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
        enforce(is_valid_quant_param(w_scale, m), "QLinearConv : filter scale shape invalid")?;
        let (x_scale, y_scale) = (x_scale.as_slice::<f32>()?[0], y_scale.as_slice::<f32>()?[0]);
        let output_scales =
            w_scale.as_slice::<f32>()?.iter().map(|&w| x_scale * w / y_scale).collect();
        let w_zero_point = ctx.required_input(IN_W_ZERO_POINT)?;
        enforce(
            is_valid_quant_param(w_zero_point, m),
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

    fn run<T: QuantByte + Element>(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(IN_X)?;
        let w_input = if self.packed_w.is_some() { None } else { Some(ctx.required_input(IN_W)?) };
        let (w_dims, w_signed) = match (&self.packed_w, w_input) {
            (Some(p), _) => (p.dims.clone(), p.signed),
            (None, Some(w)) => (signed_dims(w.shape()), w.dtype() == DataType::I8),
            (None, None) => return Err(KernelError::MissingInput { index: IN_W }),
        };
        let x_dims = signed_dims(x.shape());
        let (n, m) = (x_dims[0], w_dims[0]);
        let params = self.params(ctx, m)?;
        self.conv_attrs.validate_input_shape(&x_dims, &w_dims)?;
        let kernel_shape = self.conv_attrs.compute_kernel_shape(&w_dims)?;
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
        let mut y_dims = vec![n, m];
        let input_shape = &x_dims[2..];
        self.conv_attrs.infer_pads_and_output_shape(
            input_shape,
            (&kernel_shape, &strides, &dilations),
            &mut pads,
            &mut y_dims,
        )?;
        let output_shape = y_dims[2..].to_vec();
        let shape = GroupShape::of(&w_dims, self.conv_attrs.group)
            .ok_or_else(|| invalid("QLinearConv : the filters do not split into the groups"))?;
        let owned_packs;
        let packs = match (&self.packed_w, w_input) {
            (Some(p), _) => &p.groups,
            (None, Some(w)) => {
                owned_packs = shape.pack(self.kernel, self.act_signed, (&bytes(w)?, w_signed))?;
                &owned_packs
            }
            (None, None) => return Err(KernelError::MissingInput { index: IN_W }),
        };
        let x_data = bytes(x)?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, shape_of(&y_dims)?)?.as_mut_slice::<T>()?;
        if y.is_empty() {
            return Ok(());
        }
        let input_image_size: usize = input_shape.iter().product::<i64>() as usize;
        let output_image_size: usize = output_shape.iter().product::<i64>() as usize;
        let (m, gout, kernel_dim) = (m as usize, shape.output_channels, shape.kernel_dim);
        let channels = x_dims[1] as usize;
        let group_input = channels / shape.groups;
        let geometry = ColumnGeometry {
            image: input_shape,
            columns: &output_shape,
            kernel: &kernel_shape,
            strides: &strides,
            dilations: &dilations,
            pads: &pads,
        };
        let mut cols = vec![0u8; packs.len() * kernel_dim * output_image_size];
        let mut sums = vec![0i32; output_image_size * m];
        let mut nhwc = vec![T::from_i32(0); output_image_size * m];
        // `qlinearconv.cc:733-752`: stripes of output pixels, as many rows as the product's kernel computes at once.
        let compute_stride = self.kernel.output_count(self.act_signed, w_signed);
        let stride_m = output_stride(
            degree_of_parallelism(parallel),
            output_image_size,
            gout * kernel_dim,
            compute_stride,
        );
        let requant = Requant {
            bias: params.bias,
            scale: if params.output_scales.len() > 1 {
                RequantScale::PerColumn(&params.output_scales)
            } else {
                RequantScale::PerTensor(params.output_scales[0])
            },
            zero_point: params.y_zero_point,
        };
        let stripe = Stripe { kernel_dim, output_image_size, gout, m };
        for image in 0..n as usize {
            let x_image = &x_data[image * channels * input_image_size..];
            for (g, col) in
                cols.chunks_exact_mut((kernel_dim * output_image_size).max(1)).enumerate()
            {
                let x_group = &x_image[g * group_input * input_image_size..];
                im2col_bytes(&geometry, kernel_dim as i64, x_group, col, params.x_zero_point);
            }
            // `qlinearconv.cc:853-1033`: one task per stripe, each with its rows of the product of every group and
            // their requantization, written in place.
            let tasks: Vec<_> = sums
                .chunks_mut(stride_m * m)
                .zip(nhwc.chunks_mut(stride_m * m))
                .enumerate()
                .map(|(task, (sums, out))| {
                    let (cols, packs, params, requant) = (&cols, packs, &params, &requant);
                    move || {
                        self.stripe(
                            &stripe,
                            task * stride_m,
                            (cols, packs),
                            params,
                            requant,
                            (sums, out),
                        )
                    }
                })
                .collect();
            try_simple_parallel(parallel, tasks)?;
            let y_image = &mut y[image * m * output_image_size..];
            for (p, pixel) in nhwc.chunks_exact(m).enumerate() {
                for (c, &v) in pixel.iter().enumerate() {
                    y_image[c * output_image_size + p] = v;
                }
            }
        }
        Ok(())
    }
}

impl OpKernel for QLinearConv {
    /// The original's `PrePack` of the filters: reordered and packed per group, when they have spatial axes and split
    /// into the groups.
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != IN_W || weight.shape().rank() <= 2 {
            return Ok(false);
        }
        let dims = signed_dims(weight.shape());
        let Some(shape) = GroupShape::of(&dims, self.conv_attrs.group) else { return Ok(false) };
        let signed = weight.dtype() == DataType::I8;
        let groups = shape.pack(self.kernel, self.act_signed, (&bytes(weight)?, signed))?;
        self.packed_w = Some(PackedW { groups, dims, signed });
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.packed_w.as_ref().map_or(0, |w| w.groups.iter().map(PackedQuantB::size_in_bytes).sum())
    }

    /// The filters of each group packed, the same with every kernel: the panels have one layout for all of them.
    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        if input != IN_W || weight.shape().rank() <= 2 {
            return None;
        }
        let shape = GroupShape::of(&signed_dims(weight.shape()), self.conv_attrs.group)?;
        let group = PackedQuantB::bytes_for(shape.output_channels, shape.kernel_dim);
        Some(group.and_then(|g| g.checked_mul(shape.groups)).unwrap_or(usize::MAX))
    }

    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        if self.act_signed { self.run::<i8>(ctx) } else { self.run::<u8>(ctx) }
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.float_kernel.name()), Some(self.kernel.name()))
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(QLinearConv {
        conv_attrs: ConvAttributes::new(info)?,
        kernel: crate::cpu::quant_kernel(info),
        float_kernel: crate::cpu::float_kernel(info),
        act_signed: info.input_type(IN_X) == Some(DataType::I8),
        packed_w: None,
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
