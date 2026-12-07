//! Convolution and pooling operators (026 FR-117), from the original's kernels on the CPU (`core/providers/cpu/nn`).
//!
//! - [`convolution`], Conv, with its attributes ([`conv_attributes`]);
//! - [`conv_transpose`], ConvTranspose, with its attributes ([`conv_transpose_attributes`]);
//! - [`columns`], the expansions between images and columns the two call;
//! - [`pool`], the poolings, with their attributes ([`pool_attributes`]) and their loops ([`pool_functors`]).

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

pub mod columns;
pub mod conv_attributes;
pub mod conv_transpose;
pub mod conv_transpose_attributes;
pub mod convolution;
pub mod pool;
pub mod pool_attributes;
pub mod pool_functors;

/// Registers the kernels of the convolutions and the poolings.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    convolution::register(registry)?;
    conv_transpose::register(registry)?;
    pool::register(registry)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
