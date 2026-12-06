//! Operators outside the standard domain: encoders, fused, quantized and others.
//!
//! - [`encoder`], attention and the fused pieces of an encoder.
//! - [`fused`], the fused activations and products, and the old experimental operators the original keeps.
//! - [`misc`], the other operators of the original's own domain.
//! - [`quantized`], the quantized operators of the original's own domain.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

pub mod encoder;
pub mod fused;
pub mod misc;
pub mod quantized;

/// Registers the kernels of the families outside the standard domain.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    encoder::register(registry)?;
    fused::register(registry)?;
    misc::register(registry)?;
    quantized::register(registry)
}
