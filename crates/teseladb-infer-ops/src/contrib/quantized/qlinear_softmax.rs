// Origin: 47a7d000cc4b30399fb31e926a96367d36fc8060cf5a3e5368672e0bbdd82293
// Origin: 84ddc3062d6c829ff6d678708c4c9468c75f3878dded111548883724ebaff5c2
//! QLinearSoftmax (026 T266, FR-117), from the original's kernel on the CPU (`qlinear_softmax.cc`,
//! `qlinear_softmax.h`): a float table of the exponentials of the 256 byte values, shifted so that the greatest
//! element of each row reads the table's last entry, summed per row, and each element's share requantized with the
//! reciprocal of Y's scale floored. Up to opset 12 a row is everything from the axis on; from 13 it is the axis
//! alone, moved last when it is not. When X's scale is a weight and X's shape is declared, the table is built once
//! with the kernel (`BuildLookupTableIfFixed`, through [`KernelInfo::try_get_constant_input`]).

use teseladb_infer::exec::{KernelContext, KernelError, KernelInfo, OpKernel, Parallel};
use teseladb_infer::tensor::{DataType, Dim};

use super::common::{first, invalid, is_scalar_or_1_element_vector};
use super::qlinear_lookup_table::TABLE_SIZE;
use crate::quantization::common::bytes;

/// The first opset whose softmax takes the axis alone.
const OPSET13: i64 = 13;

/// The original's `QlinearBuildLookupTableUint32` with float entries: `exp((i - 255 + shift) · x_scale)` for each
/// byte, a signed type's bytes in the order of their values.
fn build_lookup_table(x_scale: f32, reduce_len: usize, is_signed: bool) -> [f32; TABLE_SIZE] {
    // Keeps the sum of the exponentials under the greatest float.
    let bit_shift = (f64::from(f32::MAX) / reduce_len as f64).ln();
    let reserve_bit = 5.0;
    let bit_shift = (bit_shift - reserve_bit).max(0.0) / f64::from(x_scale);
    let mut table = [0.0f32; TABLE_SIZE];
    for i in 0..TABLE_SIZE as i32 {
        let scaled_exp_xi = ((f64::from(i) - 255.0 + bit_shift) * f64::from(x_scale)).exp();
        let index = (if is_signed { i - 128 } else { i }) as u8;
        table[usize::from(index)] = scaled_exp_xi as f32;
    }
    table
}

/// The kernel of QLinearSoftmax.
struct QLinearSoftmax {
    is_signed: bool,
    opset: i64,
    axis: i64,
    fixed_lookup_table: Option<[f32; TABLE_SIZE]>,
}

/// `HandleNegativeAxis`.
fn handle_negative_axis(axis: i64, rank: usize) -> Result<usize, KernelError> {
    let rank = rank as i64;
    if axis < -rank || axis >= rank {
        return Err(invalid(format!("axis {axis} is not in valid range [-{rank},{}]", rank - 1)));
    }
    Ok(if axis < 0 { axis + rank } else { axis } as usize)
}

pub(super) fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let is_signed = info.input_type(0) == Some(DataType::I8);
    let opset = info
        .attr_int("opset")
        .map_err(|_| invalid("opset must be existed in attributes of QlinearSoftmax"))?;
    let default_axis = if opset < OPSET13 { 1 } else { -1 };
    let mut axis = info.attr_int_or("axis", default_axis)?;
    let mut fixed_lookup_table = None;
    if let Some(shape) = info.input_shape(0).filter(|s| !s.dims().is_empty()) {
        let dims = shape.dims();
        let at = handle_negative_axis(axis, dims.len())?;
        axis = at as i64;
        let fixed = |range: &[Dim]| -> Option<usize> {
            range
                .iter()
                .try_fold(1usize, |acc, d| if let Dim::Value(v) = d { Some(acc * v) } else { None })
        };
        let reduce_size = if opset < OPSET13 { fixed(&dims[at..]) } else { fixed(&dims[at..=at]) };
        if let Some(reduce_size) = reduce_size.filter(|&n| n > 0) {
            let x_scale = info.try_get_constant_input(1);
            if let Some(x_scale) = x_scale {
                if !is_scalar_or_1_element_vector(x_scale) {
                    return Err(invalid(
                        "QlinearBuildLookupTable : input X_scale must be a scalar or 1D tensor of size 1",
                    ));
                }
                fixed_lookup_table =
                    Some(build_lookup_table(first::<f32>(x_scale)?, reduce_size, is_signed));
            }
        }
    }
    Ok(Box::new(QLinearSoftmax { is_signed, opset, axis, fixed_lookup_table }))
}

/// The original's `QlinearSoftmaxCPU` over `n` rows of `d` bytes, each row's tasks on the job's threads. A row whose
/// sum is 0 ends the task, leaving its rows as they were.
fn softmax_rows(
    parallel: &dyn Parallel,
    (n, d): (usize, usize),
    x: &[u8],
    y: &mut [u8],
    table: &[f32; TABLE_SIZE],
    (y_scale, y_zp): (f32, i32),
    is_signed: bool,
) {
    let row = |x: &[u8], y: &mut [u8]| -> bool {
        // The signed rows move every value by 127 - max; the unsigned ones read the table from 255 - max.
        let shift = if is_signed {
            127 - x.iter().map(|&b| i32::from(b as i8)).max().unwrap_or(0)
        } else {
            255 - x.iter().map(|&b| i32::from(b)).max().unwrap_or(0)
        };
        let index = |v: u8| -> usize {
            if is_signed {
                usize::from((shift + i32::from(v as i8)) as u8)
            } else {
                (shift + i32::from(v)) as usize
            }
        };
        let indices: Vec<usize> = x.iter().map(|&v| index(v)).collect();
        let vsum: f32 = indices.iter().map(|&i| table[i]).sum();
        if vsum == 0.0 {
            return false;
        }
        for (out, &i) in y.iter_mut().zip(&indices) {
            let rounded = ((table[i] * y_scale) / vsum).round_ties_even();
            *out = if is_signed {
                (rounded as i32 + y_zp).clamp(-128, 127) as i8 as u8
            } else {
                let vq = (rounded as u32).wrapping_add(y_zp as u32);
                if vq > 255 { 255 } else { vq as u8 }
            };
        }
        true
    };
    let rows = |x: &[u8], y: &mut [u8]| {
        for (xr, yr) in x.chunks(d).zip(y.chunks_mut(d)) {
            if !row(xr, yr) {
                return;
            }
        }
    };
    if parallel.degree_of_parallelism() <= 1 || n <= 1 {
        rows(x, y);
        return;
    }
    let per_task = n.div_ceil(parallel.degree_of_parallelism()) * d;
    let mut tasks: Vec<_> =
        x.chunks(per_task).zip(y.chunks_mut(per_task)).map(|(x, y)| move || rows(x, y)).collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
}

/// `data` of shape `dims` with axis `axis` and the last swapped (the original's transpose with that permutation,
/// which is its own inverse), and the swapped dimensions.
fn swap_with_last(data: &[u8], dims: &[usize], axis: usize) -> (Vec<u8>, Vec<usize>) {
    let rank = dims.len();
    let mut out_dims = dims.to_vec();
    out_dims.swap(axis, rank - 1);
    let mut in_strides = vec![1usize; rank];
    for i in (0..rank.saturating_sub(1)).rev() {
        in_strides[i] = in_strides[i + 1] * dims[i + 1];
    }
    let mut perm_strides = in_strides.clone();
    perm_strides.swap(axis, rank - 1);
    let mut out = Vec::with_capacity(data.len());
    let mut index = vec![0usize; rank];
    for _ in 0..data.len() {
        out.push(data[index.iter().zip(&perm_strides).map(|(i, s)| i * s).sum::<usize>()]);
        for a in (0..rank).rev() {
            index[a] += 1;
            if index[a] < out_dims[a] {
                break;
            }
            index[a] = 0;
        }
    }
    (out, out_dims)
}

impl OpKernel for QLinearSoftmax {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let x = ctx.required_input(0)?;
        let shape = *x.shape();
        let dims = shape.dims().to_vec();
        if dims.contains(&0) {
            ctx.required_output(0, shape)?;
            return Ok(());
        }
        let axis = handle_negative_axis(self.axis, dims.len())?;
        let d = if self.opset < OPSET13 { dims[axis..].iter().product() } else { dims[axis] };
        let table = match self.fixed_lookup_table {
            Some(table) => table,
            None => build_lookup_table(first::<f32>(ctx.required_input(1)?)?, d, self.is_signed),
        };
        let y_scale = (1.0f32 / first::<f32>(ctx.required_input(3)?)?).floor();
        let y_zp = match ctx.input(4) {
            None => 0,
            Some(t) => {
                let byte = bytes(t)?.first().copied().unwrap_or(0);
                if self.is_signed { i32::from(byte as i8) } else { i32::from(byte) }
            }
        };
        let x_bytes = bytes(x)?.into_owned();
        let parallel = ctx.parallel();
        let size = x_bytes.len();
        let mut y_bytes = vec![0u8; size];
        let transpose = self.opset >= OPSET13 && axis != dims.len() - 1;
        if transpose {
            let (moved, moved_dims) = swap_with_last(&x_bytes, &dims, axis);
            let mut out = vec![0u8; size];
            let last = moved_dims[moved_dims.len() - 1];
            softmax_rows(
                parallel,
                (size / last, last),
                &moved,
                &mut out,
                &table,
                (y_scale, y_zp),
                self.is_signed,
            );
            y_bytes = swap_with_last(&out, &moved_dims, axis).0;
        } else {
            softmax_rows(
                parallel,
                (size / d, d),
                &x_bytes,
                &mut y_bytes,
                &table,
                (y_scale, y_zp),
                self.is_signed,
            );
        }
        let y = ctx.required_output(0, shape)?;
        if self.is_signed {
            for (out, &b) in y.as_mut_slice::<i8>()?.iter_mut().zip(&y_bytes) {
                *out = b as i8;
            }
        } else {
            y.as_mut_slice::<u8>()?.copy_from_slice(&y_bytes);
        }
        Ok(())
    }
}
