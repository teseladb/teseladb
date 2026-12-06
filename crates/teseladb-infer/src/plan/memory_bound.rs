//! The bound of the memory of a prepared model, worked out at import (026 FR-121, `contracts/graph-runtime.md`,
//! «Carga y preparación en el nodo»).
//!
//! The descriptor declares it, and with it `loadEmbeddingModel` checks that the model fits in every node before it
//! accepts the first slice; the node refuses a model that takes more once prepared. The importer does not know the
//! CPU of the nodes, so the bound holds on all of them. The CPUs differ in two ways:
//!
//! - the adjustment of the weights ([`super::cpu_adjust`]): x86_64 where the 8-bit products saturate turns the `i8`
//!   weights outside 7 bits into `u8`, with the original's conditions and only where the converted node has a kernel,
//!   and every other CPU keeps them;
//! - the layout each kernel packs its weights in, which its math kernel sets.
//!
//! The bound runs the pass of the preparation ([`super::prepare`]) once per adjustment, with the same conversion as the
//! preparation of those CPUs, the kernels built for the portable math kernels and with the constants their nodes read,
//! and each kernel giving the bytes its packing would keep with the math kernel that takes the most among those of every
//! instruction set ([`crate::exec::kernel::OpKernel::pre_pack_bound`]) instead of packing; the weights it would pack are
//! released as the preparation releases them. Each pass gives the constants still read plus those bytes, the most any
//! CPU of that adjustment takes, and the bound is the largest of them.
//!
//! The conversion keeps the weight of a node whose converted form no kernel takes (`i8` activations with `u8` weights),
//! so an adjustment leaves a node without a kernel only when the graph of the file has none. An adjustment that leaves a
//! node without a kernel or that a kernel refuses is one whose CPUs cannot prepare the model: it takes no memory there
//! and does not count. A model no adjustment prepares is refused with the error of the CPUs that keep their
//! weights. The bound has no original: the original prepares on the machine that runs the model and bounds nothing.

use super::cpu_adjust::CpuTarget;
use super::prepack::PackPass;
use super::prepare::{PrepareError, adjusted_constants, build_kernels};
use crate::exec::registry::KernelRegistry;
use crate::model::{Model, Weight};

/// The adjustments of the weights the CPUs make, by whether they turn the `i8` weights that saturate into `u8`: every
/// CPU but x86_64 without VNNI keeps them, and that one turns them.
const ADJUSTMENTS: [bool; 2] = [false, true];

/// The most memory `model`, with its table of tensors `weights`, takes once prepared with the kernels of `registry`
/// on any CPU.
///
/// # Errors
///
/// The [`PrepareError`] of a node without a kernel, of a node its kernel refuses or of a weight that cannot be held,
/// when no CPU can prepare the model.
pub fn memory_bound(
    model: &Model,
    weights: &[Weight<'_>],
    registry: &KernelRegistry,
) -> Result<usize, PrepareError> {
    let mut bound: Option<usize> = None;
    let mut refused: Option<PrepareError> = None;
    for converts in ADJUSTMENTS {
        match adjustment_bound(model, weights, registry, converts) {
            Ok(bytes) => bound = Some(bound.map_or(bytes, |b| b.max(bytes))),
            Err(e) => {
                refused.get_or_insert(e);
            }
        }
    }
    match (bound, refused) {
        (Some(bytes), _) => Ok(bytes),
        (None, Some(e)) => Err(e),
        (None, None) => Ok(0),
    }
}

/// The most memory `model` takes on the CPUs that make adjustment `converts`.
fn adjustment_bound(
    model: &Model,
    weights: &[Weight<'_>],
    registry: &KernelRegistry,
    converts: bool,
) -> Result<usize, PrepareError> {
    let mut model = model.clone();
    let cpu = CpuTarget::portable();
    let mut constants = adjusted_constants(&mut model, weights, converts, registry)?;
    let mut kernels = build_kernels(&mut Vec::new(), &model.graph, &constants, registry, cpu)?;
    constants.pack(&mut Vec::new(), &model.graph, &mut kernels, PackPass::Bound)?;
    Ok(constants.kept_bytes().saturating_add(constants.bound_bytes()))
}

/// The main graph of `model` after each adjustment the bound works out, in the order of [`ADJUSTMENTS`]: the graphs the
/// preparation gives on every CPU.
#[cfg(test)]
pub(crate) fn bound_graphs(
    model: &Model,
    weights: &[Weight<'_>],
    registry: &KernelRegistry,
) -> Result<Vec<crate::model::Graph>, PrepareError> {
    ADJUSTMENTS
        .iter()
        .map(|&converts| {
            let mut model = model.clone();
            adjusted_constants(&mut model, weights, converts, registry)?;
            Ok(model.graph)
        })
        .collect()
}
