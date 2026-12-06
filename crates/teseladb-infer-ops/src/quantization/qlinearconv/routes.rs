// Origin: 948c0fc59facc58ca0ae7c31450ad30cd96d7535fb14870d95d2181f6b4cc27e
//! The routines of QLinearConv over the images of a run: the symmetric convolution, the depthwise convolution and
//! the general or symmetric product, each split in stripes of output pixels (`qlinearconv_split`), with the
//! transposes of the input and the output and the requantization of the 32-bit sums.

use teseladb_infer::exec::parallel::try_simple_parallel_for;
use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer_math::conv::sym::{ConvSym, ConvSymParams, SymInput};
use teseladb_infer_math::func::{self, TransposeElement};
use teseladb_infer_math::qgemm::symm::{SymmPackedB, SymmQgemm, SymmQgemmData, SymmShape};
use teseladb_infer_math::qgemm::{PackedQuantB, QGemm, QuantB, QuantOperand, ZeroPointB};
use teseladb_infer_math::quant::{
    DepthwiseParams, QuantByte, Requant, Window, conv_depthwise, requantize_output,
};

use super::super::common::invalid;
use super::super::qlinearconv_split::{Split, compute_output_stride};
use super::columns::{gather_columns, indirection};
use super::{
    ConvPath, DEPTHWISE_KERNEL_OUTPUT_COUNT, Geometry, Images, Params, Prepared, PreparedW,
    QLinearConv, act_value,
};

impl QLinearConv {
    /// The symmetric convolution of each image, its input channels last through the indirection buffer of each stripe
    /// (or read directly for a pointwise convolution with strides of 1 and no padding), its output transposed back.
    pub(super) fn run_symmetric<T: QuantByte + TransposeElement + Send + Sync>(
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
    pub(super) fn run_depthwise<T: QuantByte + TransposeElement + Send + Sync>(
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
    pub(super) fn run_gemm<T: QuantByte + TransposeElement + Send + Sync>(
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
    pub(super) fn output_stride(
        &self,
        path: ConvPath,
        im: Images,
        w_signed: bool,
        threads: usize,
    ) -> usize {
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
pub(super) enum Products<'a> {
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
