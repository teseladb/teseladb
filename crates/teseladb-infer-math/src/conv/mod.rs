// Origin: b96bd7e1d7718089cba66edf2da5ee680b9cf9e2b3ea48a2cdbd61de4022724d
//! Convolution of `f32` tensors in 1, 2 or 3 spatial dimensions (026 FR-081), from the original's `MlasConvPrepare`
//! and `MlasConv`: groups, dilations, padding and strides per axis, a bias per filter, the activations the original's
//! tests check (identity and `Relu`) and an output scaled by `beta` before the sum is added.
//!
//! As the original, the preparation picks one algorithm ([`Algorithm`]): the matrix product straight on the input for
//! a pointwise convolution and for a kernel as wide (or as tall and one wide) as a single-channel input; the expansion
//! of the whole input by columns and one product when there are more filters than outputs; on aarch64 the 3×3
//! depthwise kernel with stride 1 and padding of at most 1; on x86_64 with AVX-512F the 7×7 kernel with two filters
//! per group, stride 2 and padding 3; and otherwise the expansion by segments of the original's tile (128 columns by
//! 128 rows of the product), each followed by its product, with a working buffer of one tile. The expansion of one and
//! three dimensions is the one of two with axes of size 1 in front, which gives the same columns as the original's
//! `MlasConvIm2Col` and `MlasConvVol2Col`. The original splits the batches and groups among threads; here a
//! convolution runs on the thread that calls it, and the executor's parallel trait (T280) splits the work above it.

use std::fmt;

use crate::gemm::{Gemm, Transpose};
use crate::platform::FloatKernel;

mod kernels;
pub mod sym;
#[cfg(test)]
mod tests;

/// The columns of one tile of the original's `f32` product (`MLAS_SGEMM_STRIDEN`).
const SGEMM_STRIDE_N: usize = 128;
/// The rows of one tile of the original's `f32` product (`MLAS_SGEMM_STRIDEK`).
const SGEMM_STRIDE_K: usize = 128;
/// The working buffer of one thread of the expansion by segments (`MLAS_CONV_WORKING_BUFFER_SIZE_PER_THREAD`).
const WORKING_BUFFER_PER_THREAD: usize = SGEMM_STRIDE_N * SGEMM_STRIDE_K;
/// The spatial axes of the work, those of a shape with fewer axes of size 1 in front.
const AXES: usize = 3;

/// The activation applied after the bias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// The value as it is.
    Identity,
    /// The value if it is greater than zero, zero otherwise.
    Relu,
}

/// How a convolution runs, as the original's `MLAS_CONV_ALGORITHM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Algorithm {
    /// The matrix product straight on the input.
    GemmDirect,
    /// The expansion of the whole input by columns, then one product.
    ExpandThenGemm,
    /// The expansion by segments of one tile, each followed by its product.
    ExpandThenGemmSegmented,
    /// The 3×3 depthwise kernel of aarch64.
    Depthwise,
    /// The 7×7 kernel with two filters per group of x86_64 with AVX-512F.
    DepthwiseMultiplierGreaterThan1,
}

/// Why a convolution was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConvError {
    /// The input has not 1, 2 or 3 spatial axes.
    Dimensions,
    /// The kernel, dilations, strides, padding or output do not match the input's axes, or the output is not the one
    /// of the shape.
    ShapeMismatch,
    /// A group, channel, filter, kernel, dilation or stride count of zero.
    Zero,
    /// A size does not fit the address space.
    TooLarge,
    /// The input slice is shorter than the shape.
    ShortInput,
    /// The filter slice is shorter than the shape.
    ShortFilter,
    /// The bias slice is shorter than the filters.
    ShortBias,
    /// The output slice is shorter than the shape.
    ShortOutput,
}

impl fmt::Display for ConvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ConvError::Dimensions => "a convolution takes 1, 2 or 3 spatial axes",
            ConvError::ShapeMismatch => "the convolution's shapes do not match",
            ConvError::Zero => {
                "a convolution's group, channel, filter, kernel, dilation or stride count is zero"
            }
            ConvError::TooLarge => "the convolution's sizes do not fit the address space",
            ConvError::ShortInput => "the convolution's input is shorter than its shape",
            ConvError::ShortFilter => "the convolution's filter is shorter than its shape",
            ConvError::ShortBias => "the convolution's bias is shorter than its filters",
            ConvError::ShortOutput => "the convolution's output is shorter than its shape",
        })
    }
}

impl std::error::Error for ConvError {}

/// One convolution: the input is `batch × (groups · input_channels) × spatial`, the filter
/// `(groups · filter_count) × input_channels × kernel`, the output `batch × (groups · filter_count) × output`.
#[derive(Clone, Copy, Debug)]
pub struct Conv<'a> {
    /// The images.
    pub batch: usize,
    /// The channel groups.
    pub groups: usize,
    /// The input channels of each group.
    pub input_channels: usize,
    /// The filters (output channels) of each group.
    pub filter_count: usize,
    /// The spatial shape of the input, 1 to 3 axes.
    pub input_shape: &'a [usize],
    /// The kernel per axis.
    pub kernel_shape: &'a [usize],
    /// The dilation per axis.
    pub dilations: &'a [usize],
    /// The padding before each axis, then after each axis.
    pub padding: &'a [usize],
    /// The stride per axis.
    pub strides: &'a [usize],
    /// The spatial shape of the output.
    pub output_shape: &'a [usize],
    /// The activation after the bias.
    pub activation: Activation,
    /// The multiplier of the output before the sum is added; 0 overwrites it.
    pub beta: f32,
}

/// A prepared convolution, as the original's `MLAS_CONV_PARAMETERS`.
#[derive(Clone, Copy, Debug)]
pub struct ConvPlan {
    work: Work,
    algorithm: Algorithm,
    /// The transposition and leading dimension of the input for [`Algorithm::GemmDirect`].
    direct: (Transpose, usize),
    working_buffer_size: usize,
    kernel: FloatKernel,
}

/// The shape of a convolution on 3 axes, those a shape lacks of size 1 in front.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Work {
    pub(crate) dims: usize,
    pub(crate) batch: usize,
    pub(crate) groups: usize,
    pub(crate) channels: usize,
    pub(crate) filters: usize,
    pub(crate) input: [usize; AXES],
    pub(crate) output: [usize; AXES],
    pub(crate) kernel: [usize; AXES],
    pub(crate) dilation: [usize; AXES],
    pub(crate) pad_before: [usize; AXES],
    pub(crate) pad_after: [usize; AXES],
    pub(crate) stride: [usize; AXES],
    pub(crate) input_size: usize,
    pub(crate) output_size: usize,
    /// The rows of the product: channels times kernel size.
    pub(crate) k: usize,
    pub(crate) activation: Activation,
    pub(crate) beta: f32,
}

fn product(values: impl IntoIterator<Item = usize>) -> Result<usize, ConvError> {
    values.into_iter().try_fold(1usize, |acc, v| acc.checked_mul(v).ok_or(ConvError::TooLarge))
}

impl Conv<'_> {
    /// Checks the shapes and picks the algorithm for `kernel`, as the original's `MlasConvPrepare`.
    ///
    /// # Errors
    ///
    /// [`ConvError`] if the shapes do not describe a convolution or their sizes overflow.
    pub fn prepare(&self, kernel: FloatKernel) -> Result<ConvPlan, ConvError> {
        let work = self.work()?;
        let (algorithm, direct, working_buffer_size) = choose(&work, kernel)?;
        Ok(ConvPlan { work, algorithm, direct, working_buffer_size, kernel })
    }

    fn work(&self) -> Result<Work, ConvError> {
        let dims = self.input_shape.len();
        if !(1..=AXES).contains(&dims) {
            return Err(ConvError::Dimensions);
        }
        let per_axis = [self.kernel_shape, self.dilations, self.strides, self.output_shape];
        if per_axis.iter().any(|v| v.len() != dims) || self.padding.len() != 2 * dims {
            return Err(ConvError::ShapeMismatch);
        }
        let counts = [self.groups, self.input_channels, self.filter_count];
        if counts.contains(&0) || per_axis[..3].iter().any(|v| v.contains(&0)) {
            return Err(ConvError::Zero);
        }
        let lead = AXES - dims;
        let axis = |v: &[usize], d: usize, none: usize| if d < lead { none } else { v[d - lead] };
        let input: [usize; AXES] = std::array::from_fn(|d| axis(self.input_shape, d, 1));
        let kernel: [usize; AXES] = std::array::from_fn(|d| axis(self.kernel_shape, d, 1));
        let dilation: [usize; AXES] = std::array::from_fn(|d| axis(self.dilations, d, 1));
        let stride: [usize; AXES] = std::array::from_fn(|d| axis(self.strides, d, 1));
        let output: [usize; AXES] = std::array::from_fn(|d| axis(self.output_shape, d, 1));
        let pad_before: [usize; AXES] = std::array::from_fn(|d| axis(&self.padding[..dims], d, 0));
        let pad_after: [usize; AXES] = std::array::from_fn(|d| axis(&self.padding[dims..], d, 0));
        for d in 0..AXES {
            let span = input[d]
                .checked_add(pad_before[d])
                .and_then(|s| s.checked_add(pad_after[d]))
                .ok_or(ConvError::TooLarge)?;
            let reach = (kernel[d] - 1)
                .checked_mul(dilation[d])
                .and_then(|r| r.checked_add(1))
                .ok_or(ConvError::TooLarge)?;
            if span < reach || output[d] != (span - reach) / stride[d] + 1 {
                return Err(ConvError::ShapeMismatch);
            }
        }
        let work = Work {
            dims,
            batch: self.batch,
            groups: self.groups,
            channels: self.input_channels,
            filters: self.filter_count,
            input,
            output,
            kernel,
            dilation,
            pad_before,
            pad_after,
            stride,
            input_size: product(input)?,
            output_size: product(output)?,
            k: product(kernel.into_iter().chain([self.input_channels]))?,
            activation: self.activation,
            beta: self.beta,
        };
        // The slices the run checks, computed here so that an overflow is refused before any run.
        work.lens()?;
        Ok(work)
    }
}

impl Work {
    /// The elements of the input, filter, bias and output.
    fn lens(&self) -> Result<[usize; 4], ConvError> {
        let bg = product([self.batch, self.groups])?;
        Ok([
            product([bg, self.channels, self.input_size])?,
            product([self.groups, self.filters, self.k])?,
            product([self.groups, self.filters])?,
            product([bg, self.filters, self.output_size])?,
        ])
    }

    fn all(v: [usize; AXES], value: usize) -> bool {
        v.iter().all(|&x| x == value)
    }

    fn padding_is_zero(&self) -> bool {
        Work::all(self.pad_before, 0) && Work::all(self.pad_after, 0)
    }
}

/// The original's choice of algorithm, with the product's transposition and leading dimension of the input for the
/// direct product, and the working buffer, for one thread.
fn choose(
    work: &Work,
    kernel: FloatKernel,
) -> Result<(Algorithm, (Transpose, usize), usize), ConvError> {
    let direct = |trans, ldb| Ok((Algorithm::GemmDirect, (trans, ldb), 0));
    let [_, h, w] = work.input;
    let [kd, kh, kw] = work.kernel;
    if Work::all(work.stride, 1) && work.padding_is_zero() {
        if work.k == work.channels {
            return direct(Transpose::No, work.output_size);
        }
        // A two-dimensional single-channel convolution whose kernel spans the input's width, or its height with a
        // width of 1 (the original promotes one dimension to two, so one dimension takes this path too).
        if work.dims <= 2 && kd == 1 && Work::all(work.dilation, 1) && work.channels == 1 {
            if kw == w {
                return direct(Transpose::Yes, w);
            }
            if kh == h && kw == 1 {
                return direct(Transpose::No, w);
            }
        }
    }
    let none = (Transpose::No, 0);
    if work.filters > work.output_size {
        let size = work.output_size.checked_mul(work.k).ok_or(ConvError::TooLarge)?;
        return Ok((Algorithm::ExpandThenGemm, none, size));
    }
    if kernels::takes_multiplier_two(work, kernel) {
        return Ok((Algorithm::DepthwiseMultiplierGreaterThan1, none, 0));
    }
    if kernels::takes_depthwise(work) {
        return Ok((Algorithm::Depthwise, none, w + 2));
    }
    // One thread: the original's segment is the whole output and its working buffer one tile.
    Ok((Algorithm::ExpandThenGemmSegmented, none, WORKING_BUFFER_PER_THREAD))
}

impl ConvPlan {
    /// The algorithm the preparation picked.
    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    /// The elements of the working buffer the original asks its caller for.
    pub fn working_buffer_size(&self) -> usize {
        self.working_buffer_size
    }

    /// Runs the convolution on `output`, which holds the initial output when `beta` is not 0.
    ///
    /// # Errors
    ///
    /// [`ConvError`] if a slice is shorter than the shape; `output` is then untouched.
    pub fn run(
        &self,
        input: &[f32],
        filter: &[f32],
        bias: Option<&[f32]>,
        output: &mut [f32],
    ) -> Result<(), ConvError> {
        let w = &self.work;
        let [input_len, filter_len, bias_len, output_len] = w.lens()?;
        let checks = [
            (input.len() < input_len, ConvError::ShortInput),
            (filter.len() < filter_len, ConvError::ShortFilter),
            (bias.is_some_and(|b| b.len() < bias_len), ConvError::ShortBias),
            (output.len() < output_len, ConvError::ShortOutput),
        ];
        if let Some(&(_, error)) = checks.iter().find(|(short, _)| *short) {
            return Err(error);
        }
        let mut working = vec![0.0f32; self.working_buffer_size];
        let mut overlap = Vec::new();
        let input_group = w.channels * w.input_size;
        let output_group = w.filters * w.output_size;
        let filter_group = w.filters * w.k;
        for bg in 0..w.batch * w.groups {
            let group = bg % w.groups;
            let input = &input[bg * input_group..][..input_group];
            let filter = &filter[group * filter_group..][..filter_group];
            let output = &mut output[bg * output_group..][..output_group];
            let bias = bias.map(|b| &b[group * w.filters..][..w.filters]);
            match self.algorithm {
                Algorithm::GemmDirect => {
                    let (trans_b, ldb) = self.direct;
                    let rows = overlapping_rows(w, input, trans_b, ldb, &mut overlap);
                    self.gemm((w.filters, w.output_size, w.k), (filter, w.k), rows, output)?;
                    activation(w, output, bias, w.output_size);
                }
                Algorithm::ExpandThenGemm => {
                    expand(w, input, &mut working, (0, w.k), (0, w.output_size));
                    let columns = (&working[..], w.output_size, Transpose::No);
                    self.gemm((w.filters, w.output_size, w.k), (filter, w.k), columns, output)?;
                    activation(w, output, bias, w.output_size);
                }
                Algorithm::Depthwise => {
                    kernels::depthwise(w, self.kernel, input, filter, output);
                    activation(w, output, bias, w.output_size);
                }
                Algorithm::DepthwiseMultiplierGreaterThan1 => {
                    kernels::multiplier_two(w, self.kernel, input, filter, output);
                    activation(w, output, bias, w.output_size);
                }
                Algorithm::ExpandThenGemmSegmented => {
                    self.segmented(input, filter, bias, &mut working, output)?;
                }
            }
        }
        Ok(())
    }

    /// One product `C = op(A) · op(B) + beta · C` of `m × n` by `k`, with `C` of leading dimension `output_size`.
    fn gemm(
        &self,
        (m, n, k): (usize, usize, usize),
        (a, lda): (&[f32], usize),
        (b, ldb, trans_b): (&[f32], usize, Transpose),
        c: &mut [f32],
    ) -> Result<(), ConvError> {
        self.gemm_beta((m, n, k), (a, lda), (b, ldb, trans_b), c, self.work.beta)
    }

    fn gemm_beta(
        &self,
        (m, n, k): (usize, usize, usize),
        (a, lda): (&[f32], usize),
        (b, ldb, trans_b): (&[f32], usize, Transpose),
        c: &mut [f32],
        beta: f32,
    ) -> Result<(), ConvError> {
        Gemm { trans_a: Transpose::No, trans_b, m, n, k, alpha: 1.0, a, lda, b, ldb, beta }
            .run(self.kernel, c, self.work.output_size)
            // The slices were checked against the shape; a refusal here is a defect of this module.
            .map_err(|_| ConvError::TooLarge)
    }

    /// The original's `MlasConvOperation` on the whole output: segments of the output's columns and of the product's
    /// rows of one tile, each expanded and multiplied, then the bias and the activation of each column segment.
    fn segmented(
        &self,
        input: &[f32],
        filter: &[f32],
        bias: Option<&[f32]>,
        columns: &mut [f32],
        output: &mut [f32],
    ) -> Result<(), ConvError> {
        let w = &self.work;
        let (count, k) = (w.output_size, w.k);
        let (mut stride_n, mut stride_k) = (SGEMM_STRIDE_N, SGEMM_STRIDE_K);
        if count >= k {
            while stride_k / 2 >= k {
                stride_n *= 2;
                stride_k /= 2;
            }
        } else {
            while stride_n > 16 && stride_n / 2 >= count {
                stride_k *= 2;
                stride_n /= 2;
            }
        }
        let mut n = 0;
        while n < count {
            let count_n = (count - n).min(stride_n);
            let segment = &mut output[n..];
            let mut beta = w.beta;
            let mut k0 = 0;
            while k0 < k {
                let count_k = (k - k0).min(stride_k);
                expand(w, input, columns, (k0, count_k), (n, count_n));
                let a = (&filter[k0..], k);
                let b = (&columns[..count_k * count_n], count_n, Transpose::No);
                self.gemm_beta((w.filters, count_n, count_k), a, b, segment, beta)?;
                beta = 1.0;
                k0 += count_k;
            }
            activation(w, segment, bias, count_n);
            n += count_n;
        }
        Ok(())
    }
}

/// The input of the direct product as `B`. When the kernel is as wide as the input and taller than one row, the
/// original reads the transposed `B` with a leading dimension of one input row, shorter than its `k` columns, so that
/// its rows overlap; the crate's product takes no overlapping rows, so those rows are copied one after the other into
/// `buffer` first. The values, and so the bits, are the same.
fn overlapping_rows<'a>(
    w: &Work,
    input: &'a [f32],
    trans_b: Transpose,
    ldb: usize,
    buffer: &'a mut Vec<f32>,
) -> (&'a [f32], usize, Transpose) {
    if trans_b == Transpose::No || ldb >= w.k {
        return (input, ldb, trans_b);
    }
    buffer.clear();
    for r in 0..w.output_size {
        buffer.extend_from_slice(&input[r * ldb..][..w.k]);
    }
    (buffer, w.k, trans_b)
}

/// The original's `MlasConvIm2Col` and `MlasConvVol2Col`: rows `k0..k0 + count_k` of the columns (input channel and
/// kernel point) by columns `n0..n0 + count_n` (output point), each the input value the kernel point reads for the
/// output point, or 0 in the padding.
fn expand(
    w: &Work,
    input: &[f32],
    columns: &mut [f32],
    (k0, count_k): (usize, usize),
    (n0, count_n): (usize, usize),
) {
    let kernel_size = w.k / w.channels;
    let [_, oh, ow] = w.output;
    let [_, ih, iw] = w.input;
    for (row, kk) in columns.chunks_exact_mut(count_n).zip(k0..k0 + count_k) {
        let plane = &input[(kk / kernel_size) * w.input_size..][..w.input_size];
        let point = kk % kernel_size;
        let kx = point % w.kernel[2];
        let ky = (point / w.kernel[2]) % w.kernel[1];
        let kz = point / (w.kernel[2] * w.kernel[1]);
        // The input coordinate of output 0 on each axis, wrapping below zero as the original's unsigned arithmetic,
        // so that one comparison with the input size finds the padding on both sides.
        let origin = |d: usize, kd: usize| (kd * w.dilation[d]).wrapping_sub(w.pad_before[d]);
        let (z0, y0, x0) = (origin(0, kz), origin(1, ky), origin(2, kx));
        let n = n0;
        let (mut z, mut y, mut x) = (n / (oh * ow), (n / ow) % oh, n % ow);
        for value in row.iter_mut() {
            let at = |o: usize, d: usize, base: usize| base.wrapping_add(o * w.stride[d]);
            let (iz, iy, ix) = (at(z, 0, z0), at(y, 1, y0), at(x, 2, x0));
            *value = if iz < w.input[0] && iy < ih && ix < iw {
                plane[(iz * ih + iy) * iw + ix]
            } else {
                0.0
            };
            x += 1;
            if x == ow {
                x = 0;
                y += 1;
                if y == oh {
                    y = 0;
                    z += 1;
                }
            }
        }
    }
}

/// The original's `MlasActivation` on `filters` rows of `count` columns with leading dimension `output_size`: the
/// bias of each row added, then the activation.
fn activation(w: &Work, output: &mut [f32], bias: Option<&[f32]>, count: usize) {
    if w.activation == Activation::Identity && bias.is_none() {
        return;
    }
    for f in 0..w.filters {
        let add = bias.map(|b| b[f]);
        for v in &mut output[f * w.output_size..][..count] {
            if let Some(add) = add {
                *v += add;
            }
            if w.activation == Activation::Relu {
                // The original's vector maximum against zero: the value if it is greater, zero otherwise.
                *v = if *v > 0.0 { *v } else { 0.0 };
            }
        }
    }
}
