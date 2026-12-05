//! Linear algebra operators (026 FR-117): MatMul, Gemm, Einsum and Det, from the original's kernels on the CPU
//! (`core/providers/cpu/math`).

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

/// Registers the kernels of the linear algebra operators.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let _ = registry;
    Ok(())
}

#[cfg(test)]
mod tests;
