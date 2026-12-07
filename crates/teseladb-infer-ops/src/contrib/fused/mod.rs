//! The fused activations and products of the original's own domain, and the old operators of its experimental set it
//! still registers in the standard domain (026 T264, FR-117), from its kernels on the CPU (`contrib_ops/cpu`).
//!
//! Most are a kernel of another family with what the fusion adds: FusedConv is Conv with an activation and a sum
//! input, FusedGemm Gemm with an element-wise activation, FusedMatMul and TransposeMatMul the MatMul that reads
//! transpositions and a scale, DynamicSlice the Slice of opset 10, and Gelu of this domain the Gelu of the standard
//! one. The rest are here: BiasGelu and FastGelu ([`bias_gelu`]), QuickGelu, ScaledTanh and ParametricSoftplus
//! ([`activations`]), Affine and Scale ([`element_wise_ops`]). The kernels are registered as the original registers
//! them, by domain, version and type, on the types `import/runtime-ops.tsv` keeps.

use teseladb_infer::exec::{KernelCreateFn, KernelDef, KernelRegistry, KernelRegistryError};
use teseladb_infer::tensor::DataType;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

mod activations;
mod bias_gelu;
mod dynamicslice;
mod element_wise_ops;
mod fused_activation;
mod fused_conv;
mod fused_gemm;
mod fused_matmul;

/// The version of every kernel of the family, in either domain.
const VERSION: i64 = 1;
const F32: &[DataType] = &[DataType::F32];
const FLOATS: &[DataType] = &[DataType::F32, DataType::F64];
const INDICES: &[DataType] = &[DataType::I32, DataType::I64];

/// The type constraints of a kernel: each name with its types.
type Constraints = &'static [(&'static str, &'static [DataType])];
/// One kernel of the family: operator, domain, type constraints and constructor.
type Registration = (&'static str, &'static str, Constraints, KernelCreateFn);

/// The definition of a kernel of `op` of `domain` from version 1, with its type constraints.
fn def(op: &'static str, domain: &'static str, types: Constraints) -> KernelDef {
    let builder = KernelDef::builder(op).domain(domain).since_version(VERSION);
    types.iter().fold(builder, |b, &(name, types)| b.type_constraint(name, types)).build()
}

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    const STANDARD: &str = "";
    let float: Constraints = &[("T", F32)];
    let kernels: [Registration; 13] = [
        ("BiasGelu", ONNX_DOMAIN_CONTRIB, float, bias_gelu::create_bias_gelu),
        ("FastGelu", ONNX_DOMAIN_CONTRIB, float, bias_gelu::create_fast_gelu),
        ("Gelu", ONNX_DOMAIN_CONTRIB, float, crate::activation::create_gelu),
        ("QuickGelu", ONNX_DOMAIN_CONTRIB, float, activations::create_quick_gelu),
        ("FusedConv", ONNX_DOMAIN_CONTRIB, float, fused_conv::create_fused_conv),
        ("FusedGemm", ONNX_DOMAIN_CONTRIB, float, fused_gemm::create_fused_gemm),
        ("TransposeMatMul", ONNX_DOMAIN_CONTRIB, float, fused_matmul::create_fused_matmul),
        ("FusedMatMul", ONNX_DOMAIN_CONTRIB, &[("T", FLOATS)], fused_matmul::create_fused_matmul),
        ("Affine", STANDARD, float, element_wise_ops::create_affine),
        ("Scale", STANDARD, float, element_wise_ops::create_scale),
        ("ScaledTanh", STANDARD, float, activations::create_scaled_tanh),
        ("ParametricSoftplus", STANDARD, float, activations::create_parametric_softplus),
        (
            "DynamicSlice",
            STANDARD,
            &[("T", &DataType::ALL), ("Tind", INDICES)],
            dynamicslice::create_dynamic_slice,
        ),
    ];
    for (op, domain, types, create) in kernels {
        registry.register(def(op, domain, types), create)?;
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod bias_gelu_edges_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod reference_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
