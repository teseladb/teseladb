//! The unary element-wise operators (026 T238, FR-117).

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

/// Registers the kernels of the family in `registry`.
///
/// # Errors
///
/// [`KernelRegistryError::Conflict`] for a kernel already registered.
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    let _ = registry;
    Ok(())
}

#[cfg(test)]
mod tests;
