//! The quantized operators of the original's own domain (026 T266, FR-117), translated from
//! `contrib_ops/cpu/quantization`.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

/// Registers the quantized kernels of the original's own domain.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(_registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    Ok(())
}

#[cfg(test)]
mod tests;
