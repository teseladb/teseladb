//! Vectorized functions: exponential, logistic, hyperbolic tangent, error function and softmax.

#[cfg(test)]
mod tests;

use crate::platform::FloatKernel;

/// Why a function did not run: the buffers do not match what it was asked to compute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FuncError {
    /// A buffer holds fewer or more elements than the function reads or writes.
    Length {
        /// The elements the function needs.
        expected: usize,
        /// The elements the buffer holds.
        found: usize,
    },
    /// The rows of a softmax are empty or the input is not a whole number of rows.
    RowWidth(usize),
    /// A rotary dimension that is not even.
    RotaryDim(usize),
}

/// The variant of [`softmax`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoftmaxMode {
    /// The logarithm of the softmax.
    pub log: bool,
    /// The softmax with one more term, `exp(sink)`, in each row's sum.
    pub smooth: bool,
    /// The value of that term.
    pub sink: f32,
}

/// The exponential.
pub fn exp(_kernel: FloatKernel, _input: &[f32], _output: &mut [f32]) -> Result<(), FuncError> {
    Ok(())
}

/// The error function.
pub fn erf(_kernel: FloatKernel, _input: &[f32], _output: &mut [f32]) -> Result<(), FuncError> {
    Ok(())
}

/// The logistic function.
pub fn logistic(
    _kernel: FloatKernel,
    _input: &[f32],
    _output: &mut [f32],
) -> Result<(), FuncError> {
    Ok(())
}

/// The hyperbolic tangent.
pub fn tanh(_kernel: FloatKernel, _input: &[f32], _output: &mut [f32]) -> Result<(), FuncError> {
    Ok(())
}

/// GELU with the error function.
pub fn gelu_erf(
    _kernel: FloatKernel,
    _input: &[f32],
    _output: &mut [f32],
) -> Result<(), FuncError> {
    Ok(())
}

/// SiLU.
pub fn silu(_kernel: FloatKernel, _input: &[f32], _output: &mut [f32]) -> Result<(), FuncError> {
    Ok(())
}

/// The softmax of each row of `d` elements.
pub fn softmax(
    _kernel: FloatKernel,
    _input: &[f32],
    _output: &mut [f32],
    _d: usize,
    _mode: SoftmaxMode,
) -> Result<(), FuncError> {
    Ok(())
}

/// The largest element.
#[must_use]
pub fn reduce_max(_kernel: FloatKernel, _input: &[f32]) -> f32 {
    0.0
}

/// The smallest and the largest element.
#[must_use]
pub fn min_max(_kernel: FloatKernel, _input: &[f32]) -> (f32, f32) {
    (0.0, 0.0)
}

/// Element-wise sum.
pub fn eltwise_add(
    _kernel: FloatKernel,
    _l: &[f32],
    _r: &[f32],
    _out: &mut [f32],
) -> Result<(), FuncError> {
    Ok(())
}

/// Element-wise product.
pub fn eltwise_mul(
    _kernel: FloatKernel,
    _l: &[f32],
    _r: &[f32],
    _out: &mut [f32],
) -> Result<(), FuncError> {
    Ok(())
}

/// Rotary positions of one row.
pub fn rotary_one_row(
    _kernel: FloatKernel,
    _input: &[f32],
    _sin: &[f32],
    _cos: &[f32],
    _interleaved: bool,
    _output: &mut [f32],
) -> Result<(), FuncError> {
    Ok(())
}

/// Rotary positions of one row, element by element.
pub fn rotary_one_row_reference(
    _input: &[f32],
    _sin: &[f32],
    _cos: &[f32],
    _interleaved: bool,
    _output: &mut [f32],
) -> Result<(), FuncError> {
    Ok(())
}

/// The transpose of an `m` by `n` matrix.
pub fn transpose<T: Copy>(
    _input: &[T],
    _output: &mut [T],
    _m: usize,
    _n: usize,
) -> Result<(), FuncError> {
    Ok(())
}

/// 16-bit floats to `f32`.
pub fn half_to_float(_input: &[u16], _output: &mut [f32]) -> Result<(), FuncError> {
    Ok(())
}

/// `f32` to 16-bit floats.
pub fn float_to_half(_input: &[f32], _output: &mut [u16]) -> Result<(), FuncError> {
    Ok(())
}
