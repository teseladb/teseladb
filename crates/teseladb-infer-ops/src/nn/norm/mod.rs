//! Normalization operators (026 FR-117): LayerNormalization, BatchNormalization, InstanceNormalization,
//! MeanVarianceNormalization, LpNormalization and RMSNormalization, from the original's kernels on the CPU
//! (`core/providers/cpu/nn` and `core/providers/cpu/tensor`).

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

/// Registers the kernels of the normalization operators.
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
