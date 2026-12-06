// Origin: a685c68decf30e80780dfa9ed506fd386f3c3385539323cd9d1781f421511446
//! ConvInteger of the standard domain (026 T260, FR-117), from the original's `conv_integer.cc`: the shapes checked
//! and the output's shape inferred by the convolution attributes of Conv ([`ConvAttributes`]), then for each image and
//! group the input expanded into columns, its padding filled with the input's zero point (the original's
//! `math::Im2col<uint8_t or int8_t, NCHW>`, of two or of any number of spatial axes, which give the same columns), and
//! the quantized product of the group's filters by the columns into the 32-bit output. A pointwise convolution with
//! unit strides and no padding multiplies the input itself, as the original does.

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel,
};
use teseladb_infer::tensor::DataType;
use teseladb_infer_math::qgemm::{
    QGemm, QuantB, QuantKernel, QuantOperand, ZeroPointB, qgemm_batch,
};

use super::common::{bytes, def, first_byte, invalid, is_scalar_or_1_element_vector};
use crate::nn::conv::conv_attributes::{ConvAttributes, signed_dims};
use crate::nn::conv::convolution::shape_of;

/// The geometry of an expansion into columns: spatial shapes of the image and of the columns, kernel, strides,
/// dilations and the padding before each axis.
pub(crate) struct ColumnGeometry<'a> {
    pub(crate) image: &'a [i64],
    pub(crate) columns: &'a [i64],
    pub(crate) kernel: &'a [i64],
    pub(crate) strides: &'a [i64],
    pub(crate) dilations: &'a [i64],
    pub(crate) pads: &'a [i64],
}

/// The original's `NextPosition`.
fn next_position(shape: &[i64], dims: &mut [i64]) -> bool {
    for d in (0..shape.len()).rev() {
        if dims[d] == shape[d] - 1 {
            dims[d] = 0;
        } else {
            dims[d] += 1;
            return true;
        }
    }
    false
}

/// The original's `math::Im2col<T, NCHW>` of any rank on bytes: the `channels_col` rows (channel and kernel point) of
/// columns of `data_im`, `padding_value` where the kernel falls in the padding.
pub(crate) fn im2col_bytes(
    g: &ColumnGeometry<'_>,
    channels_col: i64,
    data_im: &[u8],
    data_col: &mut [u8],
    padding_value: u8,
) {
    let rank = g.kernel.len();
    let kernel_size: i64 = g.kernel.iter().product();
    let mut d_offset = vec![0i64; rank];
    let mut d_iter = vec![0i64; rank];
    for c_col in 0..channels_col {
        let mut offset = c_col;
        for d_i in (0..rank).rev() {
            if d_i < rank - 1 {
                offset /= g.kernel[d_i + 1];
            }
            d_offset[d_i] = offset % g.kernel[d_i];
        }
        loop {
            let mut index_col = c_col;
            let mut index_im = c_col / kernel_size;
            let mut is_padding = false;
            for d_i in 0..rank {
                let d = d_iter[d_i];
                let d_im = d * g.strides[d_i] - g.pads[d_i] + d_offset[d_i] * g.dilations[d_i];
                is_padding |= !(0..g.image[d_i]).contains(&d_im);
                index_col = index_col * g.columns[d_i] + d;
                index_im = index_im * g.image[d_i] + d_im;
            }
            data_col[index_col as usize] =
                if is_padding { padding_value } else { data_im[index_im as usize] };
            if !next_position(g.columns, &mut d_iter) {
                break;
            }
        }
    }
}

/// The kernel of ConvInteger.
struct ConvInteger {
    conv_attrs: ConvAttributes,
    kernel: QuantKernel,
}

/// The zero point of input `index`, 0 when the node leaves it out.
fn zero_point(ctx: &KernelContext<'_>, index: usize, message: &str) -> Result<u8, KernelError> {
    match ctx.input(index) {
        Some(z) if !is_scalar_or_1_element_vector(z) => Err(invalid(message)),
        Some(z) => first_byte(z),
        None => Ok(0),
    }
}

impl OpKernel for ConvInteger {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let w = ctx.required_input(1)?;
        let input_offset = zero_point(ctx, 2, "Must be a scalar or 1D tensor or size 1.")?;
        let filter_offset =
            zero_point(ctx, 3, "Non per-tensor quantization is not supported now.")?;
        let (x_dims, w_dims) = (signed_dims(x.shape()), signed_dims(w.shape()));
        self.conv_attrs.validate_input_shape(&x_dims, &w_dims)?;
        let (n, c, m) = (x_dims[0], x_dims[1], w_dims[0]);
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
        let x_data = bytes(x)?;
        let w_data = bytes(w)?;
        let (x_signed, w_signed) = (x.dtype() == DataType::I8, w.dtype() == DataType::I8);
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, shape_of(&y_dims)?)?.as_mut_slice::<i32>()?;
        if y.is_empty() {
            return Ok(());
        }
        let group = self.conv_attrs.group;
        let input_image_size: i64 = input_shape.iter().product();
        let output_image_size: i64 = output_shape.iter().product();
        let kernel_size: i64 = kernel_shape.iter().product();
        let x_offset = (c / group * input_image_size) as usize;
        let y_offset = y.len() / n as usize / group as usize;
        let w_offset = w_data.len() / group as usize;
        let kernel_dim = c / group * kernel_size;
        // The original's `HasStridesOneAndNoPadding`.
        let pointwise =
            kernel_size == 1 && strides.iter().all(|&s| s == 1) && pads.iter().all(|&p| p == 0);
        let mut col = if pointwise {
            Vec::new()
        } else {
            vec![0u8; (kernel_dim * output_image_size) as usize]
        };
        let geometry = ColumnGeometry {
            image: input_shape,
            columns: &output_shape,
            kernel: &kernel_shape,
            strides: &strides,
            dilations: &dilations,
            pads: &pads,
        };
        let (gm, gn, gk) = ((m / group) as usize, output_image_size as usize, kernel_dim as usize);
        let mut x_at = 0usize;
        let mut y_at = 0usize;
        for _image in 0..n {
            for group_id in 0..group as usize {
                let x_group = &x_data[x_at..];
                if !pointwise {
                    im2col_bytes(&geometry, kernel_dim, x_group, &mut col, input_offset);
                }
                let b_data = if pointwise { x_group } else { &col[..] };
                let product = QGemm {
                    m: gm,
                    n: gn,
                    k: gk,
                    a: QuantOperand {
                        data: &w_data[group_id * w_offset..],
                        ld: gk,
                        signed: w_signed,
                    },
                    zero_point_a: filter_offset,
                    b: QuantB::Plain(QuantOperand { data: b_data, ld: gn, signed: x_signed }),
                    zero_point_b: ZeroPointB::Tensor(input_offset),
                };
                // `conv_integer.cc:211`: `MlasGemm` with the operator's pool, a batch of one.
                let end = (y_at + gm * gn).min(y.len());
                let c = &mut y[y_at..end];
                qgemm_batch(parallel, self.kernel, &[product], vec![c], gn)
                    .map_err(|e| invalid(e.to_string()))?;
                x_at += x_offset;
                y_at += y_offset;
            }
        }
        Ok(())
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (None, Some(self.kernel.name()))
    }
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ConvInteger {
        conv_attrs: ConvAttributes::new(info)?,
        kernel: crate::cpu::quant_kernel(info),
    }))
}

/// Registers the kernel of ConvInteger.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    const BYTES: &[DataType] = &[DataType::U8, DataType::I8];
    registry.register(
        def("ConvInteger", (10, None), &[("T1", BYTES), ("T2", BYTES), ("T3", &[DataType::I32])]),
        create,
    )
}
