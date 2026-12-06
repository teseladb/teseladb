// Origin: 948c0fc59facc58ca0ae7c31450ad30cd96d7535fb14870d95d2181f6b4cc27e
//! The input of QLinearConv as its products and convolutions read it: the original's indirection buffer and the
//! columns of `Im2col` for `NHWC`.

use super::super::conv_integer::ColumnGeometry;

/// The original's `Im2col<T, StorageOrder::NHWC>` that fills an indirection buffer, over the outputs `outputs`: for
/// each output and each element of the kernel, the offset of its input pixel (`channels` values) in an image stored
/// channels last, or `padding` where the element falls in the padding.
pub(super) fn indirection(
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
pub(super) fn gather_columns(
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
