//! The other operators of the original's own domain (026 T268, FR-117), from its kernels on the CPU: CDist,
//! ExpandDims, Inverse, Unique and AttnLSTM of `contrib_ops/cpu`, each in its own module, and Pad, Range, Trilu and
//! GatherND, which the original registers in this domain with the class of the standard kernel (`pad.cc`,
//! `range.cc`, `trilu.cc` and `gather_nd.cc` of `core/providers`): here too they run the standard kernel, with the
//! types of the original's registration in this domain.

use teseladb_infer::exec::{KernelDef, KernelRegistry, KernelRegistryError};
use teseladb_infer::tensor::DataType;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tensor::{index, layout};

/// The version of every kernel of the original's own domain.
const CONTRIB_VERSION: i64 = 1;
/// The type constraint of the data.
const T: &str = "T";
/// The type constraint of GatherND's indices.
const TIND: &str = "Tind";
/// The type constraint of AttnLSTM's lengths.
const T1: &str = "T1";
const FLOATS: &[DataType] = &[DataType::F32, DataType::F64];
/// The types of Range, those the original enables for its standard kernel.
const RANGE_TYPES: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I16, DataType::I32, DataType::I64];
/// The types of Trilu in this domain.
const TRILU_TYPES: &[DataType] = &[DataType::F32, DataType::F64, DataType::I64];
/// The index types of GatherND in this domain.
const GATHER_ND_INDEX_TYPES: &[DataType] = &[DataType::I32, DataType::I64];

/// The definition of a kernel of `op` of the original's own domain, with `constraints`.
fn def(op: &'static str, constraints: &[(&'static str, &[DataType])]) -> KernelDef {
    let builder = KernelDef::builder(op).domain(ONNX_DOMAIN_CONTRIB).since_version(CONTRIB_VERSION);
    constraints.iter().fold(builder, |b, (name, types)| b.type_constraint(name, types)).build()
}

/// Registers the kernels of the family.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(def("CDist", &[(T, FLOATS)]), cdist::create)?;
    registry.register(def("ExpandDims", &[(T, &[DataType::F32])]), expand_dims::create)?;
    registry.register(def("Inverse", &[(T, FLOATS)]), inverse::create)?;
    registry.register(def("Unique", &[(T, &[DataType::F32])]), unique::create)?;
    registry.register(
        def("AttnLSTM", &[(T, FLOATS), (T1, &[DataType::I32])]),
        deep_cpu_attn_lstm::create,
    )?;
    registry.register(def("Pad", &[(T, &[DataType::F32])]), layout::create_pad)?;
    registry.register(def("Range", &[(T, RANGE_TYPES)]), layout::create_range)?;
    registry.register(def("Trilu", &[(T, TRILU_TYPES)]), layout::create_trilu)?;
    registry.register(
        def("GatherND", &[(T, &DataType::ALL), (TIND, GATHER_ND_INDEX_TYPES)]),
        index::create_gather_nd,
    )
}

mod attention_wrapper;
mod bahdanau_attention;
mod cdist;
mod deep_cpu_attn_lstm;
mod expand_dims;
mod inverse;
mod uni_dir_attn_lstm;
mod unique;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
