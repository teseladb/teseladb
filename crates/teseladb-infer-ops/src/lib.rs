//! The operator kernels of the graph executor of level 2 (026 FR-117, FR-130), grouped by family. A Rust translation
//! adapted to TeselaDB (D-231); its origin, version and licence are in the crate's `NOTICE`, and the file-by-file
//! provenance in the specification's inventory (`import/runtime-files.tsv`).
//!
//! Logic with no I/O and no unsafe code (principle II, FR-130): the kernels take their tensors from
//! `teseladb-infer` and leave the work that needs the instructions of a CPU to `teseladb-infer-math`.
//!
//! - [`math`], elementwise and linear algebra operators.
//! - [`activation`], activation operators.
//! - [`tensor`], operators that change the layout of a tensor or index into it.
//! - [`reduction`], reduction operators.
//! - [`nn`], normalization and convolution operators.
//! - [`rnn`], recurrent operators.
//! - [`llm`], operators of attention and of the layers of language models.
//! - [`quantization`], quantization and dequantization operators.
//! - [`contrib`], operators outside the standard domain.
//! - [`cpu`], the math kernels a kernel computes with, those of the CPU the model is prepared for.
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod activation;
pub mod contrib;
pub mod cpu;
pub mod llm;
pub mod math;
pub mod nn;
pub mod quantization;
pub mod reduction;
pub mod rnn;
pub(crate) mod spans;
pub mod tensor;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

/// The kernels of the CPU, every family's, in one registry: the one a prepared model finds its kernels in, as the
/// original's CPU provider registers its kernels (026 FR-117). Each family adds its kernels here as it is written; the
/// conformance cases (`tests/conformance.rs`) run with this registry.
///
/// # Errors
///
/// [`KernelRegistryError::Conflict`] for two kernels that cannot be told apart.
pub fn cpu_kernels() -> Result<KernelRegistry, KernelRegistryError> {
    let mut registry = KernelRegistry::new();
    math::unary::register(&mut registry)?;
    math::binary::register(&mut registry)?;
    math::linalg::register(&mut registry)?;
    activation::register(&mut registry)?;
    tensor::layout::register(&mut registry)?;
    tensor::index::register(&mut registry)?;
    reduction::register(&mut registry)?;
    nn::norm::register(&mut registry)?;
    nn::conv::register(&mut registry)?;
    rnn::register(&mut registry)?;
    llm::register(&mut registry)?;
    quantization::register(&mut registry)?;
    contrib::register(&mut registry)?;
    teseladb_infer::exec::controlflow::register(&mut registry)?;
    Ok(registry)
}
