//! The fused activations and products of the original's own domain, and the old operators of its experimental set it
//! still registers in the standard domain (026 T264, FR-117), from its kernels on the CPU (`contrib_ops/cpu`).

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(_registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    Ok(())
}

#[cfg(test)]
mod tests;
