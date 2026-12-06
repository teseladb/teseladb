//! Control flow: `If`, `Loop` and `Scan` (026 FR-117, FR-122).

use super::kernel::{KernelContext, KernelError, KernelInfo, OpKernel};
use super::registry::{KernelDef, KernelRegistry, KernelRegistryError};

#[cfg(test)]
mod tests;

struct Untranslated;

impl OpKernel for Untranslated {
    fn compute(&self, _: &mut KernelContext<'_>) -> Result<(), KernelError> {
        Err(KernelError::Invalid("control flow is not translated yet".into()))
    }
}

fn create(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(Untranslated))
}

/// Registers the control flow kernels.
///
/// # Errors
///
/// [`KernelRegistryError`] for a kernel that conflicts with one already there.
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    for op in ["If", "Loop", "Scan"] {
        registry.register(KernelDef::builder(op).since_version(1).build(), create)?;
    }
    Ok(())
}
