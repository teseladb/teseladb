// Origin: c086cabba3bc51ccbe3dd9f8d16c67f1cbd198890c6ab44ddea370ca2cb4f801
// Origin: fc7e4bbe3600761500c9750298d7208d116c121f661d1ed9493b72ea8d443985
//! The lookup tables of the quantized activations (026 T266, FR-117), from the original's `qlinear_lookup_table.cc`
//! and `qlinear_lookup_table.h`: each of the 256 values of an 8-bit type dequantized, transformed and quantized
//! again, then each element of X replaced by the table's value at its byte.

use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer::tensor::Tensor;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::quantize_linear;

use super::common::{Q8, first, invalid, is_scalar_or_1_element_vector, quant_error};

/// The values of an 8-bit type.
pub(crate) const TABLE_SIZE: usize = 256;
/// The elements of X one task of the transform takes.
const ELEMENTS_PER_TASK: usize = 16 * 1024;

/// A transform of the dequantized values into the dequantized outputs.
pub(crate) type ArrayTransformer<'a> = &'a dyn Fn(&[f32], &mut [f32]) -> Result<(), KernelError>;

/// The original's `QlinearBuildLookupTable<T>`: the table of the 256 bytes of `T`, from X's and Y's scales and zero
/// points (a missing zero point is 0).
pub(crate) fn build_lookup_table<T: Q8>(
    kernel: FloatKernel,
    x_scale: &Tensor<'_>,
    x_zero_point: Option<&Tensor<'_>>,
    y_scale: &Tensor<'_>,
    y_zero_point: Option<&Tensor<'_>>,
    transform: ArrayTransformer<'_>,
) -> Result<[u8; TABLE_SIZE], KernelError> {
    let check = |ok: bool, what: &str| if ok { Ok(()) } else { Err(invalid(what.to_string())) };
    check(
        is_scalar_or_1_element_vector(x_scale),
        "QlinearBuildLookupTable : input X_scale must be a scalar or 1D tensor of size 1",
    )?;
    check(
        x_zero_point.is_none_or(is_scalar_or_1_element_vector),
        "QlinearBuildLookupTable : input X_zero_point must be a scalar or 1D tensor of size 1",
    )?;
    check(
        is_scalar_or_1_element_vector(y_scale),
        "QlinearBuildLookupTable : input Y_scale must be a scalar or 1D tensor of size 1",
    )?;
    check(
        y_zero_point.is_none_or(is_scalar_or_1_element_vector),
        "QlinearBuildLookupTable : input Y_zero_point must be a scalar or 1D tensor of size 1",
    )?;
    let x_scale = first::<f32>(x_scale)?;
    let x_zero_point = x_zero_point.map_or(Ok(T::default()), first::<T>)?;
    let y_scale = first::<f32>(y_scale)?;
    let y_zero_point = y_zero_point.map_or(Ok(T::default()), first::<T>)?;
    let dequantized_input: Vec<f32> = (0..TABLE_SIZE)
        .map(|i| x_scale * (T::from_i32(i as i32).to_i32() - x_zero_point.to_i32()) as f32)
        .collect();
    let mut dequantized_output = vec![0.0f32; TABLE_SIZE];
    transform(&dequantized_input, &mut dequantized_output)?;
    let mut quantized = [T::default(); TABLE_SIZE];
    quantize_linear(kernel, &dequantized_output, &mut quantized, y_scale, y_zero_point)
        .map_err(quant_error)?;
    let mut table = [0u8; TABLE_SIZE];
    for (byte, q) in table.iter_mut().zip(quantized) {
        *byte = q.to_i32() as u8;
    }
    Ok(table)
}

/// The original's `QLinearLookupTableTransform` over the job's threads: each byte of `x` replaced by the table's
/// value at it.
pub(crate) fn lookup_table_transform(
    parallel: &dyn Parallel,
    x: &[u8],
    table: &[u8; TABLE_SIZE],
    y: &mut [u8],
) {
    let run = |x: &[u8], y: &mut [u8]| {
        for (out, &byte) in y.iter_mut().zip(x) {
            *out = table[usize::from(byte)];
        }
    };
    if parallel.degree_of_parallelism() <= 1 || x.len() <= ELEMENTS_PER_TASK {
        run(x, y);
        return;
    }
    let mut tasks: Vec<_> = x
        .chunks(ELEMENTS_PER_TASK)
        .zip(y.chunks_mut(ELEMENTS_PER_TASK))
        .map(|(x, y)| move || run(x, y))
        .collect();
    let mut refs: Vec<&mut (dyn FnMut() + Send)> =
        tasks.iter_mut().map(|t| t as &mut (dyn FnMut() + Send)).collect();
    parallel.run(&mut refs);
}
