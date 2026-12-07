// Origin: f3487f4a6377c24b7f1a4a014f66d98c5c7461689de23b41c99781cb85256642
// Origin: 5c128c5066b05876f931c58bf23949f5b70bfb35022312b38b871d5989716169
//! Conv on `f32` (026 T254, FR-117), from the original's `Conv<float>` (`conv.cc` and `conv.h` of
//! `core/providers/cpu/nn`): the shapes checked by [`ConvAttributes`], the output's shape from the padding of each
//! axis, then for 1 to 3 spatial axes the convolution of `teseladb-infer-math` (the original's `MlasConvPrepare` and
//! `MlasConv`) with the bias and the activation, and for any other rank the original's loop: each image and group
//! expanded into columns and multiplied by the group's filters, then the bias added and the activation applied
//! (`MlasActivation`).
//!
//! The original's `Conv<float>` also serves the fused convolution of its own domain (FusedConv): a sum input `Z`,
//! copied into the output, which the convolution then adds to (its `beta` 1), and an activation after the bias. A Conv
//! node of the standard domain has neither, so its activation is the identity. The channels-last layout of
//! `NhwcFusedConv`, registered only in builds with KleidiAI, stays out. The convolution of 1 to 3 axes goes with the
//! job's threads to the math library, which splits it as the original's `MlasConv` with its pool (T280); the loop of
//! any other rank hands its products to the math library with the threads, as the original's `math::Gemm`. The
//! constructor of `conv.h` reads the filters and the bias as constants only for `NhwcFusedConv` built with KleidiAI, a
//! library the copy does not carry, so the kernel reads them at each run.

use teseladb_infer::exec::{
    KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel, Parallel,
};
use teseladb_infer::tensor::{DataType, TensorError, TensorShape};
use teseladb_infer_math::conv::{Activation, Conv as MathConv};
use teseladb_infer_math::func;
use teseladb_infer_math::gemm::Transpose;
use teseladb_infer_math::platform::FloatKernel;

use super::columns::{Geometry, gemm, im2col_nd};
use super::conv_attributes::{ConvAttributes, invalid, signed_dims};

const FLOAT: &[DataType] = &[DataType::F32];

/// The kernel of Conv, and of FusedConv with its activation.
struct Conv {
    conv_attrs: ConvAttributes,
    kernel: FloatKernel,
    activation: Activation,
}

/// `values` as sizes, refused when one is negative (the original's `narrow<size_t>`).
pub(crate) fn sizes(values: &[i64]) -> Result<Vec<usize>, KernelError> {
    values
        .iter()
        .map(|&v| usize::try_from(v).map_err(|_| invalid(format!("Invalid dimension: {v}"))))
        .collect()
}

/// The shape of `dims`.
pub(crate) fn shape_of(dims: &[i64]) -> Result<TensorShape, KernelError> {
    TensorShape::new(&sizes(dims)?).map_err(TensorError::from).map_err(KernelError::Tensor)
}

impl OpKernel for Conv {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let w = ctx.required_input(1)?;
        let b = if ctx.input_count() >= 3 { ctx.input(2) } else { None };
        let sum = if ctx.input_count() >= 4 { ctx.input(3) } else { None };
        let (x_dims, w_dims) = (signed_dims(x.shape()), signed_dims(w.shape()));
        self.conv_attrs.validate_input_shape(&x_dims, &w_dims)?;
        let (n, c, m) = (x_dims[0], x_dims[1], w_dims[0]);
        // The original's check of 1.31.1: the bias is a vector of one value per output channel.
        if let Some(b) = b
            && (b.shape().rank() != 1 || b.len() as i64 != m)
        {
            return Err(KernelError::Invalid(format!(
                "Conv : bias must be a 1D tensor of size output_channels ({m})"
            )));
        }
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
        let x_data = x.as_slice::<f32>()?;
        let w_data = w.as_slice::<f32>()?;
        let b_data = b.map(|b| b.as_slice::<f32>()).transpose()?;
        let y_shape = shape_of(&y_dims)?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, y_shape)?.as_mut_slice::<f32>()?;
        // The sum input is copied into Y, which the convolution then adds to.
        let mut beta = 0.0;
        if let Some(sum) = sum {
            if *sum.shape() != y_shape {
                return Err(invalid("output and sum shape must match"));
            }
            y.copy_from_slice(sum.as_slice::<f32>()?);
            beta = 1.0;
        }
        if y.is_empty() {
            return Ok(());
        }
        let group = self.conv_attrs.group;
        if (1..=3).contains(&rank) {
            let (input_shape, kernel_shape) = (sizes(input_shape)?, sizes(&kernel_shape)?);
            let (dilations, pads, strides) = (sizes(&dilations)?, sizes(&pads)?, sizes(&strides)?);
            let output_shape = sizes(&output_shape)?;
            let conv = MathConv {
                batch: n as usize,
                groups: group as usize,
                input_channels: (c / group) as usize,
                filter_count: (m / group) as usize,
                input_shape: &input_shape,
                kernel_shape: &kernel_shape,
                dilations: &dilations,
                padding: &pads,
                strides: &strides,
                output_shape: &output_shape,
                activation: self.activation,
                beta,
            };
            let threads = parallel.degree_of_parallelism();
            let plan =
                conv.prepare_threaded(self.kernel, threads).map_err(|e| invalid(e.to_string()))?;
            return plan
                .run_threaded(parallel, x_data, w_data, b_data, y)
                .map_err(|e| invalid(e.to_string()));
        }
        let shapes =
            Shapes { input_shape, output_shape: &output_shape, kernel_shape: &kernel_shape };
        let geometry = (&strides[..], &dilations[..], &pads[..]);
        let operands = (x_data, w_data, b_data);
        self.compute_any_rank(parallel, (n, c, m), shapes, geometry, operands, (beta, y))
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }
}

/// The spatial shapes of a convolution.
struct Shapes<'a> {
    input_shape: &'a [i64],
    output_shape: &'a [i64],
    kernel_shape: &'a [i64],
}

impl Conv {
    /// The original's loop for a rank other than 1 to 3: each image and group expanded into columns by
    /// `Im2col<float, NCHW>` and multiplied by the group's filters (added to Y with `beta`), then the bias of each
    /// filter added and the activation applied by the original's `MlasActivation`.
    fn compute_any_rank(
        &self,
        parallel: &dyn Parallel,
        (n, c, m): (i64, i64, i64),
        shapes: Shapes<'_>,
        (strides, dilations, pads): (&[i64], &[i64], &[i64]),
        (x_data, w_data, b_data): (&[f32], &[f32], Option<&[f32]>),
        (beta, y): (f32, &mut [f32]),
    ) -> Result<(), KernelError> {
        let group = self.conv_attrs.group;
        let input_image_size: i64 = shapes.input_shape.iter().product();
        let output_image_size: i64 = shapes.output_shape.iter().product();
        let kernel_size: i64 = shapes.kernel_shape.iter().product();
        let x_offset = (c / group * input_image_size) as usize;
        let y_offset = y.len() / n as usize / group as usize;
        let w_offset = w_data.len() / group as usize;
        let kernel_dim = c / group * kernel_size;
        let mut col_data = vec![0.0f32; (kernel_dim * output_image_size) as usize];
        let geometry = Geometry {
            image: shapes.input_shape,
            columns: shapes.output_shape,
            kernel: shapes.kernel_shape,
            strides,
            dilations,
            pads,
        };
        let sizes = ((m / group) as usize, output_image_size as usize, kernel_dim as usize);
        for image_id in 0..n as usize {
            let x_image = &x_data[image_id * x_offset * group as usize..];
            let y_image = &mut y[image_id * y_offset * group as usize..];
            for group_id in 0..group as usize {
                im2col_nd(&geometry, kernel_dim, &x_image[group_id * x_offset..], &mut col_data);
                let a = &w_data[group_id * w_offset..];
                let c = &mut y_image[group_id * y_offset..];
                let pool = (parallel, self.kernel);
                gemm(pool, (Transpose::No, Transpose::No), sizes, (a, &col_data), beta, c)?;
            }
            let size = output_image_size as usize;
            func::activation(self.kernel, self.activation, y_image, b_data, m as usize, size, size);
        }
        Ok(())
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with_activation(info, Activation::Identity)
}

/// The kernel of Conv on `f32` with `activation` after the bias, as the original's `Conv<float>` with its
/// `activation_` set by FusedConv.
///
/// # Errors
///
/// Those of [`ConvAttributes::new`].
pub(crate) fn create_with_activation(
    info: &KernelInfo<'_>,
    activation: Activation,
) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Conv {
        conv_attrs: ConvAttributes::new(info)?,
        kernel: crate::cpu::float_kernel(info),
        activation,
    }))
}

/// The ranges the original registers Conv for, on `f32`.
const RANGES: &[(i64, Option<i64>)] = &[(1, Some(10)), (11, Some(21)), (22, None)];

/// Registers the kernels of Conv.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def("Conv", range), create)?;
    }
    Ok(())
}

/// The definition of a kernel of `op` on `f32` for `range`.
pub(super) fn def(op: &'static str, range: (i64, Option<i64>)) -> KernelDef {
    let builder = KernelDef::builder(op);
    let builder = match range {
        (start, Some(end)) => builder.since_versions(start, end),
        (start, None) => builder.since_version(start),
    };
    builder.type_constraint("T", FLOAT).build()
}
