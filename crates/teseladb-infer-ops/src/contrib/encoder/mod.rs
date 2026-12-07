//! Attention and the fused pieces of an encoder, of the original's own domain (026 T262, FR-117), from its kernels on
//! the CPU (`contrib_ops/cpu` and `contrib_ops/cpu/bert`). Each operator is in its own module.

use teseladb_infer::exec::{KernelDef, KernelRegistry, KernelRegistryError};
use teseladb_infer::tensor::DataType;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

/// The version of every kernel of the original's own domain.
const CONTRIB_VERSION: i64 = 1;
/// The type constraint of the floats of the family.
const T: &str = "T";

/// The definition of a kernel of `op` of the original's own domain, for `types` of constraint `T`.
fn def(op: &'static str, types: &[DataType]) -> KernelDef {
    KernelDef::builder(op)
        .domain(ONNX_DOMAIN_CONTRIB)
        .since_version(CONTRIB_VERSION)
        .type_constraint(T, types)
        .build()
}

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    attention::register(registry)?;
    embed_layer_norm::register(registry)?;
    group_query_attention::register(registry)?;
    linear_attention::register(registry)?;
    mrotary_embedding::register(registry)?;
    multihead_attention::register(registry)?;
    rotary_embedding::register(registry)?;
    simplified_layer_norm::register(registry)?;
    skip_layer_norm::register(registry)
}

pub(crate) mod attention;
pub(crate) mod attention_base;
pub(crate) mod attention_cpu_base;
pub(crate) mod embed_layer_norm;
mod gqa_attention_base;
mod group_query_attention;
mod group_query_attention_helper;
mod group_query_attention_window;
mod linear_attention;
mod mrotary_embedding;
mod multihead_attention;
mod multihead_attention_helper;
mod rotary_embedding;
mod simplified_layer_norm;
mod skip_layer_norm;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod attention_base_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod attention_cpu_base_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod attention_edge_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod attention_split_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod attention_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod attention_threads_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod embed_layer_norm_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod embed_layer_norm_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod gqa_attention_base_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod group_query_attention_flash_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod group_query_attention_helper_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod group_query_attention_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod group_query_attention_window_op_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod linear_attention_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod linear_attention_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod mrotary_embedding_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod multihead_attention_beam_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod multihead_attention_dispatch_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod multihead_attention_helper_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod multihead_attention_past_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod multihead_attention_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod rotary_embedding_attr_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod rotary_embedding_check_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod rotary_embedding_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod simplified_layer_norm_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod skip_layer_norm_refusal_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod skip_layer_norm_tests;
