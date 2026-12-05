//! GroupQueryAttention of the original's own domain (026 T262): the kernel is not translated yet; the tests of the
//! original run against this stub, which refuses every node.

use teseladb_infer::exec::{
    KernelContext, KernelCreateFn, KernelError, KernelInfo, KernelRegistry, KernelRegistryError,
    OpKernel,
};
use teseladb_infer::tensor::DataType;

use super::def;

const GROUP_QUERY_ATTENTION: &str = "GroupQueryAttention";

/// The switches the original reads from its environment.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Options {
    /// The original's `ORT_GQA_DISABLE_FLASH_ATTENTION`.
    pub(super) disable_flash: bool,
}

struct GroupQueryAttention {
    options: Options,
}

impl OpKernel for GroupQueryAttention {
    fn compute(&self, _ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        Err(KernelError::Invalid(format!(
            "GroupQueryAttention is not translated (flash attention off: {})",
            self.options.disable_flash
        )))
    }
}

/// The kernel with `options`, which the tests set as the original's tests set its environment.
pub(super) fn create_with(
    _info: &KernelInfo<'_>,
    options: Options,
) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(GroupQueryAttention { options }))
}

fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with(info, Options::default())
}

/// Registers the kernel built by `create`.
pub(super) fn register_with(
    registry: &mut KernelRegistry,
    create: KernelCreateFn,
) -> Result<(), KernelRegistryError> {
    registry.register(def(GROUP_QUERY_ATTENTION, &[DataType::F32]), create)
}

/// Registers the kernel.
pub(super) fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    register_with(registry, create)
}
