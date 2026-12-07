// Origin: 7f4981883f41c7720fe5b96e4f85acd39338325ef81276c4b9fc6911dbca395f
// Origin: 1677936c61fc21d35bb34cc63de634970c70e8d8282156918787ddb835931c07
//! ConvTranspose on `f32` (026 T254, FR-117), from the original's `ConvTranspose<float>` (`conv_transpose.cc` and
//! `conv_transpose.h` of `core/providers/cpu/nn`): the shapes prepared by [`ConvTransposeAttributes`], then for each
//! image and group the product of the group's filters (transposed) by the input into columns, the columns added
//! into the output by `Col2im` (two spatial axes) or `Col2imNd` (any other number), and the bias of each output
//! channel added.
//!
//! As the original's `PrePack`, a filter of more than two axes with more than one row and one column per group is
//! transposed once, group by group, and the product then reads it as it is. The original shares that buffer among
//! sessions; here each kernel keeps its own. The original splits the product among the threads of its pool; here
//! it runs on the job's thread (D-237, T280).

use teseladb_infer::exec::{
    KernelContext, KernelError, KernelInfo, KernelRegistry, KernelRegistryError, OpKernel, Parallel,
};
use teseladb_infer::tensor::Tensor;
use teseladb_infer_math::gemm::Transpose;
use teseladb_infer_math::platform::FloatKernel;

use super::columns::{Geometry, col2im, col2im_nd, gemm};
use super::conv_attributes::signed_dims;
use super::conv_transpose_attributes::{ConvTransposeAttributes, Prepare};
use super::convolution::{def, shape_of};
use crate::math::unary::elements;

/// The kernel of ConvTranspose.
struct ConvTranspose {
    attrs: ConvTransposeAttributes,
    kernel: FloatKernel,
    /// The filter transposed group by group, and the filter's shape, once pre-packed.
    transposed_filter: Option<(Vec<f32>, Vec<i64>)>,
}

impl OpKernel for ConvTranspose {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let filter = match &self.transposed_filter {
            Some((data, dims)) => (data.as_slice(), dims.clone(), Transpose::No),
            None => {
                let f = ctx.required_input(1)?;
                (f.as_slice::<f32>()?, signed_dims(f.shape()), Transpose::Yes)
            }
        };
        let b = if ctx.input_count() == 3 { ctx.input(2) } else { None };
        let b_dims = b.map(|b| signed_dims(b.shape()));
        let p = self.attrs.prepare_for_compute(
            &signed_dims(x.shape()),
            &filter.1,
            b_dims.as_deref(),
        )?;
        let x_data = x.as_slice::<f32>()?;
        let b_data = b.map(Tensor::as_slice::<f32>).transpose()?;
        let parallel = ctx.parallel();
        let y = ctx.required_output(0, shape_of(&p.y_dims)?)?.as_mut_slice::<f32>()?;
        if y.is_empty() {
            return Ok(());
        }
        self.do_conv_transpose(parallel, &p, (x_data, filter.0, filter.2), b_data, y)
    }

    /// The original's `ConvTranspose<float>::PrePack`: the filter (input 1) transposed group by group.
    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        let Some((k, n, group)) = self.packing(input, weight) else { return Ok(false) };
        let dims = signed_dims(weight.shape());
        // A weight of the file is borrowed: its elements are read, not viewed.
        let data = elements::<f32>(weight)?;
        let per_group = n * k;
        let mut packed = vec![0.0f32; per_group * group];
        for (src, dst) in data.chunks_exact(per_group).zip(packed.chunks_exact_mut(per_group)) {
            // The original's `MlasTranspose` of `k` rows by `n` columns.
            for r in 0..k {
                for c in 0..n {
                    dst[c * k + r] = src[r * n + c];
                }
            }
        }
        self.transposed_filter = Some((packed, dims));
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.transposed_filter.as_ref().map_or(0, |(data, _)| data.len() * size_of::<f32>())
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        out.extend(
            self.transposed_filter
                .as_ref()
                .map(|(data, _)| teseladb_infer_math::plain::bytes_of(data)),
        );
    }

    fn math_kernels(&self) -> (Option<&'static str>, Option<&'static str>) {
        (Some(self.kernel.name()), None)
    }

    /// The transposed filter has as many values as the filter, with every kernel.
    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        let (k, n, group) = self.packing(input, weight)?;
        Some(
            k.checked_mul(n)
                .and_then(|x| x.checked_mul(group))
                .and_then(|x| x.checked_mul(size_of::<f32>()))
                .unwrap_or(usize::MAX),
        )
    }
}

impl ConvTranspose {
    /// The rows and columns of the filter of one group, and the groups, when the kernel packs input `input`. The
    /// filters are float, the one type registered for `T`.
    fn packing(&self, input: usize, weight: &Tensor<'_>) -> Option<(usize, usize, usize)> {
        if input != 1 || weight.shape().rank() <= 2 {
            return None;
        }
        let dims = signed_dims(weight.shape());
        let group = self.attrs.conv.group;
        if group <= 0 {
            return None;
        }
        let k = (dims[0] / group) as usize;
        let n: usize = dims[1..].iter().map(|&d| d as usize).product();
        if n * k == 0 || n == 1 || k == 1 {
            return None;
        }
        Some((k, n, group as usize))
    }

    /// The original's `ConvTranspose<float>::DoConvTranspose` without dynamic padding.
    fn do_conv_transpose(
        &self,
        parallel: &dyn Parallel,
        p: &Prepare,
        (x_data, filter_data, trans_a): (&[f32], &[f32], Transpose),
        b_data: Option<&[f32]>,
        y: &mut [f32],
    ) -> Result<(), KernelError> {
        let group = self.attrs.conv.group;
        // The original's path of 1.31.1 for no input channels: every output channel is its bias, or zero, with no
        // product and no column buffer whatever the spatial sizes.
        if p.num_input_channels == 0 {
            let spatial =
                y.len().checked_div(p.n as usize * p.num_output_channels as usize).unwrap_or(0);
            for (plane, out) in y.chunks_mut(spatial.max(1)).enumerate() {
                let c = plane % p.num_output_channels.max(1) as usize;
                out.fill(b_data.map_or(0.0, |b| b[c]));
            }
            return Ok(());
        }
        let input_image_size: i64 = p.input_shape.iter().product();
        let x_offset = (p.num_input_channels / group * input_image_size) as usize;
        let y_offset = y.len() / p.n as usize / group as usize;
        let w_offset = filter_data.len() / group as usize;
        let kernel_size: i64 = p.kernel_shape.iter().product();
        let kernel_dim =
            (p.num_output_channels / group).checked_mul(kernel_size).ok_or_else(|| {
                KernelError::Invalid("ConvTranspose: the kernel dimension overflows".into())
            })?;
        let output_shape = &p.y_dims[2..];
        let output_size: i64 = output_shape.iter().product();
        let mut col = vec![0.0f32; col_buffer_len(kernel_dim as usize, input_image_size as usize)?];
        let sizes = (
            kernel_dim as usize,
            input_image_size as usize,
            (p.num_input_channels / group) as usize,
        );
        let geometry = Geometry {
            image: output_shape,
            columns: &p.input_shape,
            kernel: &p.kernel_shape,
            strides: &p.strides,
            dilations: &p.dilations,
            pads: &p.pads,
        };
        let image_stride = y_offset * group as usize;
        for image_id in 0..p.n as usize {
            let x_image = &x_data[image_id * x_offset * group as usize..];
            let y_image = &mut y[image_id * image_stride..(image_id + 1) * image_stride];
            for group_id in 0..group as usize {
                let a = &filter_data[group_id * w_offset..];
                let b = &x_image[group_id * x_offset..];
                let pool = (parallel, self.kernel);
                gemm(pool, (trans_a, Transpose::No), sizes, (a, b), 0.0, &mut col)?;
                let y_group = &mut y_image[group_id * y_offset..];
                if p.y_dims.len() == 4 {
                    col2im(
                        &col,
                        (p.num_output_channels / group, p.y_dims[2], p.y_dims[3]),
                        (p.kernel_shape[0], p.kernel_shape[1]),
                        (p.dilations[0], p.dilations[1]),
                        (p.pads[0], p.pads[1], p.pads[2], p.pads[3]),
                        (p.strides[0], p.strides[1]),
                        y_group,
                    );
                } else {
                    col2im_nd(&geometry, kernel_dim, &col, y_offset, y_group);
                }
            }
            if let Some(b) = b_data {
                for (row, &bias) in y_image.chunks_mut(output_size as usize).zip(b) {
                    for v in row {
                        *v += bias;
                    }
                }
            }
        }
        Ok(())
    }
}

/// The original's `conv_transpose_internal::CalculateColBufferSize` of 1.31.1, in elements: the column buffer of
/// `kernel_dim` rows by `input_image_size` columns, refused when its size overflows.
pub(crate) fn col_buffer_len(
    kernel_dim: usize,
    input_image_size: usize,
) -> Result<usize, KernelError> {
    kernel_dim.checked_mul(input_image_size).ok_or_else(|| {
        KernelError::Invalid("ConvTranspose: the column buffer size overflows".into())
    })
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(ConvTranspose {
        attrs: ConvTransposeAttributes::new(info)?,
        kernel: crate::cpu::float_kernel(info),
        transposed_filter: None,
    }))
}

/// The ranges the original registers ConvTranspose for, on `f32`.
const RANGES: &[(i64, Option<i64>)] = &[(1, Some(10)), (11, Some(21)), (22, None)];

/// Registers the kernels of ConvTranspose.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &range in RANGES {
        registry.register(def("ConvTranspose", range), create)?;
    }
    Ok(())
}
