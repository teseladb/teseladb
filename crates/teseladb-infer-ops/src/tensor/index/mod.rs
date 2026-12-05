//! The index-selection operators (026 T246, FR-117), from the original's kernels on the CPU
//! (`core/providers/cpu/tensor`, `math` for TopK and `llm` for TensorScatter).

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
