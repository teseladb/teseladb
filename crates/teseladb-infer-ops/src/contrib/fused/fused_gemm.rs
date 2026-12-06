// Origin: 777a7845502cc7e9a50819bac84cf544d94ef2684cbf65721c9d3bd67c8e606c
//! FusedGemm of the original's own domain on float (026 T264, FR-117), the original's `FusedGemm<float>`: the kernel
//! of Gemm (`math::linalg::gemm`) with the element-wise activation named by `activation`, its parameters the node's
//! attributes whose names start with `activation_` (`activation_alpha` is the activation's `alpha`), applied to Y
//! after the product as the original's `ElementWiseRangedTransform`.

use teseladb_infer::exec::{KernelError, KernelInfo, OpKernel};

use crate::activation::Activation;
use crate::math::linalg::gemm::create_with_activation;

/// The prefix of the attributes that are the activation's.
const ACTIVATION_NAME_PREFIX: &str = "activation_";

pub(super) fn create_fused_gemm(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    let kind = info.attr_string_or("activation", b"")?;
    let kind = String::from_utf8_lossy(kind);
    let attributes = &info.node().attributes;
    // The original keeps the names longer than the prefix that start with it, without the prefix.
    let lookup = |name: &str| {
        attributes.iter().find_map(|a| {
            let stripped = a.name.strip_prefix(ACTIVATION_NAME_PREFIX)?;
            (!stripped.is_empty() && stripped == name).then_some(&a.value)
        })
    };
    let activation = Activation::create(&kind, &lookup)?;
    create_with_activation(info, Some(activation))
}
