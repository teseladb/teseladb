//! Quantization operators of the standard domain (026 T260, FR-117), from the original's kernels on the CPU
//! (`core/providers/cpu/quantization`).
//!
//! - [`quantize_linear`], QuantizeLinear and DequantizeLinear;
//! - [`dynamic_quantize_linear`], DynamicQuantizeLinear;
//! - [`matmul_integer`], MatMulInteger, and [`quantize_linear_matmul`], QLinearMatMul, over the quantized product of
//!   `teseladb-infer-math`;
//! - [`conv_integer`], ConvInteger, and [`qlinearconv`], QLinearConv;
//! - [`common`], what they share, and [`qmath`], the original's quantization helpers of `core/util/qmath.h`.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

pub mod common;
pub mod conv_integer;
pub mod dynamic_quantize_linear;
pub mod matmul_integer;
pub mod qlinearconv;
mod qlinearconv_split;
pub mod qmath;
pub mod quantize_linear;
pub mod quantize_linear_matmul;

/// Registers the kernels of the quantization operators.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    quantize_linear::register(registry)?;
    dynamic_quantize_linear::register(registry)?;
    matmul_integer::register(registry)?;
    quantize_linear_matmul::register(registry)?;
    conv_integer::register(registry)?;
    qlinearconv::register(registry)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
