// Origin: 0912a1187a9dd710374174ef07f1cb5614f2f54f1182bbfbd614fa766e591e53
// Origin: e03896d835aa22b5316c531da313d702f260f72ca5fd72be00e19685e705b28e
//! SimplifiedLayerNormalization (026 T262, FR-117), from the original's `contrib_ops/cpu/layer_norm`: the original's
//! `LayerNorm<true>`, its `LayerNormImpl` in the simplified form, which is the kernel of RMSNormalization in
//! [`crate::nn::norm::layer_norm`]. The original registers it in the standard domain at version 1, with `T`, `U` and
//! `V` of one type; the kernels here are those of float and double, the original's 16-bit one stays out with its type.
//! The same file of the original registers LayerNormalization of opsets 1 to 16 in the standard domain: that kernel
//! is in [`crate::nn::norm::layer_norm`] with the others of the operator.

use teseladb_infer::exec::{KernelDef, KernelRegistry, KernelRegistryError};
use teseladb_infer::tensor::DataType;

use crate::nn::norm::layer_norm::create_rms_norm;

const OP: &str = "SimplifiedLayerNormalization";
/// The version the original registers the operator at, in the standard domain.
const SINCE_VERSION: i64 = 1;
const TYPES: &[DataType] = &[DataType::F32, DataType::F64];

/// Registers the kernels of SimplifiedLayerNormalization, one per type, `T`, `U` and `V` of that type.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for &dtype in TYPES {
        let def = KernelDef::builder(OP)
            .since_version(SINCE_VERSION)
            .type_constraint("T", &[dtype])
            .type_constraint("U", &[dtype])
            .type_constraint("V", &[dtype])
            .build();
        registry.register(def, create_rms_norm)?;
    }
    Ok(())
}
