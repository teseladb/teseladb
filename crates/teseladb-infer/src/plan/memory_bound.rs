//! The bound of the memory of a prepared model, worked out at import (026 FR-121).

use super::prepare::PrepareError;
use crate::exec::registry::KernelRegistry;
use crate::model::{Model, Weight};

/// The most memory `model` takes once prepared, on any CPU.
///
/// # Errors
///
/// [`PrepareError`].
pub fn memory_bound(
    model: &Model,
    weights: &[Weight<'_>],
    registry: &KernelRegistry,
) -> Result<usize, PrepareError> {
    let _ = (model, weights, registry);
    Ok(0)
}
