//! Operators outside the standard domain: encoders, fused, quantized and others.
//!
//! - [`encoder`], attention and the fused pieces of an encoder.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

pub mod encoder;

/// Registers the kernels of the families outside the standard domain.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    encoder::register(registry)
}
