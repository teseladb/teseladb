//! Operators of attention and of the layers of language models, of the standard domain (026 T258, FR-117), from the
//! original's kernels on the CPU (`core/providers/cpu/llm`): Attention (opsets 23 and 24) and RotaryEmbedding
//! (opset 23). Each operator is in its own module.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};

mod attention;
mod attention_helper;
mod rotary_embedding;
pub(crate) mod rotary_embedding_int32_utils;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod attention_helper_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod attention_reference_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod rotary_embedding_check_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod rotary_embedding_reference_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(crate) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    attention::register(registry)?;
    rotary_embedding::register(registry)
}
