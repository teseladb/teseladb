//! The bound of the memory of a prepared model, worked out at import (026 FR-121, `contracts/graph-runtime.md`,
//! «Carga y preparación en el nodo»).
//!
//! The descriptor declares it, and with it `loadEmbeddingModel` checks that the model fits in every node before it
//! accepts the first slice; the node refuses a model that takes more once prepared. The importer does not know the
//! CPU of the nodes, so the bound holds on all of them: the same pass as the preparation ([`super::prepare`]), with
//! the kernels built for the portable math kernels and with the constants their nodes read, where
//!
//! - every `i8` weight that some CPU turns into `u8` is turned, whatever its values: a copy never takes less than the
//!   weight it replaces, so this is the most the adjustment can take;
//! - each kernel gives the bytes its packing would keep with the math kernel that takes the most among those of every
//!   instruction set ([`crate::exec::kernel::OpKernel::pre_pack_bound`]) instead of packing, and the weights it would
//!   pack are released as the preparation releases them.
//!
//! The bound is then the constants still read plus those bytes. It has no original: the original prepares on the
//! machine that runs the model and bounds nothing.

use super::cpu_adjust::CpuTarget;
use super::prepack::PackPass;
use super::prepare::{PrepareError, adjusted_constants, build_kernels};
use crate::exec::registry::KernelRegistry;
use crate::model::{Model, Weight};

/// The most memory `model`, with its table of tensors `weights`, takes once prepared with the kernels of `registry`
/// on any CPU.
///
/// # Errors
///
/// The [`PrepareError`] of a node without a kernel, of a node its kernel refuses or of a weight that cannot be held.
pub fn memory_bound(
    model: &Model,
    weights: &[Weight<'_>],
    registry: &KernelRegistry,
) -> Result<usize, PrepareError> {
    let mut model = model.clone();
    let cpu = CpuTarget::portable();
    let mut constants = adjusted_constants(&mut model, weights, cpu, true)?;
    let mut kernels = build_kernels(&mut Vec::new(), &model.graph, &constants, registry, cpu)?;
    constants.pack(&mut Vec::new(), &model.graph, &mut kernels, PackPass::Bound)?;
    Ok(constants.kept_bytes().saturating_add(constants.bound_bytes()))
}
