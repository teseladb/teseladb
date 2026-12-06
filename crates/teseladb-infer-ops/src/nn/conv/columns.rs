//! The expansions between an image and its columns that the convolutions on the CPU call (026 T254, FR-117), from
//! the original's `math::Im2col<float, NCHW>` of any rank, `math::Col2im<float, CPUMathUtil, NCHW>` and
//! `math::Col2imNd` (`core/util/math_cpu.cc`), with the original's `math::Gemm<float>` over the product of
//! `teseladb-infer-math`. The import's inventory lists no file of `core/util`: these are the parts the convolutions
//! of `conv.cc` and `conv_transpose.cc` reach.

use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer_math::gemm::{Gemm, Transpose, gemm_batch};
use teseladb_infer_math::platform::FloatKernel;

use super::conv_attributes::invalid;

/// The original's `math::Gemm<float>` with the job's threads: `C = alpha · op(A) · op(B) + beta · C` of `m × n` by
/// `k`, with the leading dimensions of matrices stored without gaps, split over the threads as its `MlasGemm`.
///
/// # Errors
///
/// [`KernelError`] when a slice is shorter than its matrix.
pub(crate) fn gemm(
    (parallel, kernel): (&dyn Parallel, FloatKernel),
    (trans_a, trans_b): (Transpose, Transpose),
    (m, n, k): (usize, usize, usize),
    (a, b): (&[f32], &[f32]),
    beta: f32,
    c: &mut [f32],
) -> Result<(), KernelError> {
    let lda = if trans_a == Transpose::No { k } else { m };
    let ldb = if trans_b == Transpose::No { n } else { k };
    let product = Gemm { trans_a, trans_b, m, n, k, alpha: 1.0, a, lda, b, ldb, beta };
    gemm_batch(parallel, kernel, &[product], vec![c], n).map_err(|e| invalid(e.to_string()))
}

/// The original's `NextPosition`: the next index of `shape`, counting from the last axis; false after the last one.
fn next_position(shape: &[i64], dims: &mut [i64]) -> bool {
    for d_i in (0..shape.len()).rev() {
        if dims[d_i] == shape[d_i] - 1 {
            dims[d_i] = 0;
        } else {
            dims[d_i] += 1;
            return true;
        }
    }
    false
}

/// The geometry of an expansion of any rank: the image's spatial shape, the columns' spatial shape, the kernel, the
/// strides, the dilations and the padding before each axis.
pub(crate) struct Geometry<'a> {
    pub(crate) image: &'a [i64],
    pub(crate) columns: &'a [i64],
    pub(crate) kernel: &'a [i64],
    pub(crate) strides: &'a [i64],
    pub(crate) dilations: &'a [i64],
    pub(crate) pads: &'a [i64],
}

/// The loop of the original's `Im2col<float, NCHW>` of any rank: for each of the `channels_col` rows (channel and
/// kernel point) and each point of the columns, `f(index in the columns, index in the image or None in the padding)`.
fn for_each_position(g: &Geometry<'_>, channels_col: i64, mut f: impl FnMut(usize, Option<usize>)) {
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
            f(index_col as usize, (!is_padding).then_some(index_im as usize));
            if !next_position(g.columns, &mut d_iter) {
                break;
            }
        }
    }
}

/// The original's `Im2col<float, NCHW>` of any rank: the columns of `data_im`, 0 in the padding.
pub(crate) fn im2col_nd(
    g: &Geometry<'_>,
    channels_col: i64,
    data_im: &[f32],
    data_col: &mut [f32],
) {
    for_each_position(g, channels_col, |col, im| {
        data_col[col] = im.map_or(0.0, |im| data_im[im]);
    });
}

/// The original's `Col2imNd<float, CPUMathUtil, NCHW>`: the image of `img_size` elements set to 0, then each column
/// value added to the image point it came from (the original's `Im2col` with `accumulate_output`).
pub(crate) fn col2im_nd(
    g: &Geometry<'_>,
    channels_col: i64,
    data_col: &[f32],
    img_size: usize,
    data_img: &mut [f32],
) {
    data_img[..img_size].fill(0.0);
    for_each_position(g, channels_col, |col, im| {
        if let Some(im) = im {
            data_img[im] += data_col[col];
        }
    });
}

/// The original's `Col2im<float, CPUMathUtil, NCHW>` of two spatial axes: the image of `channels × height × width`
/// set to 0, then each column value added to the image point it came from, the columns read in order. The original
/// takes a loop without bounds checks when there is no padding and no dilation; it adds the same values in the same
/// order as this one.
pub(crate) fn col2im(
    data_col: &[f32],
    (channels, height, width): (i64, i64, i64),
    (kernel_h, kernel_w): (i64, i64),
    (dilation_h, dilation_w): (i64, i64),
    (pad_t, pad_l, pad_b, pad_r): (i64, i64, i64, i64),
    (stride_h, stride_w): (i64, i64),
    data_im: &mut [f32],
) {
    let output_h = (height + pad_b + pad_t - (dilation_h * (kernel_h - 1) + 1)) / stride_h + 1;
    let output_w = (width + pad_l + pad_r - (dilation_w * (kernel_w - 1) + 1)) / stride_w + 1;
    let hw = height * width;
    data_im[..(hw * channels) as usize].fill(0.0);
    let mut src = 0usize;
    for c in 0..channels {
        let dst = &mut data_im[(c * hw) as usize..((c + 1) * hw) as usize];
        for kh in 0..kernel_h {
            let h_offset = (-pad_t + kh * dilation_h) * width;
            for kw in 0..kernel_w {
                let w_offset = -pad_l + kw * dilation_w;
                for oh in 0..output_h {
                    let h = h_offset + oh * stride_h * width;
                    if !(0..hw).contains(&h) {
                        src += output_w as usize;
                        continue;
                    }
                    for ow in 0..output_w {
                        let w = w_offset + ow * stride_w;
                        if (0..width).contains(&w) {
                            dst[(h + w) as usize] += data_col[src];
                        }
                        src += 1;
                    }
                }
            }
        }
    }
}
