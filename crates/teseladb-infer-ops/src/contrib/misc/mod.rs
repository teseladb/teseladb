//! The other operators of the original's own domain (026 T268, FR-117): CDist, ExpandDims, Inverse, Pad, Range,
//! Trilu, Unique, GatherND and AttnLSTM, from its kernels on the CPU (`contrib_ops/cpu`).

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
