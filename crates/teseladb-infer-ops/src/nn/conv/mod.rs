//! Convolution and pooling operators (026 FR-117), from the original's kernels on the CPU (`core/providers/cpu/nn`).
//!
//! - [`pool`], the poolings, with their attributes ([`pool_attributes`]) and their loops ([`pool_functors`]).

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

pub mod pool;
pub mod pool_attributes;
pub mod pool_functors;

/// Registers the kernels of the convolutions and the poolings.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    pool::register(registry)
}

#[cfg(test)]
mod tests;
