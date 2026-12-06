//! The execution frame, the budget of a job, control flow and the split of work over threads.
//!
//! - [`kernel`], the operator kernel, what it is built from and what one run of it gets.
//! - [`registry`], the definition of a kernel and the registry a node finds its kernel in.
//! - [`budget`], the deadline, the cancellation and the budget of nodes of a job, checked between two nodes.

pub mod budget;
pub mod kernel;
pub mod registry;

#[cfg(test)]
mod kernel_tests;

pub use budget::{
    Budget, BudgetExceeded, Cancellation, Deadline, NODE_BUDGET, NoDeadline, NotCancelled,
};
pub use kernel::{
    KernelContext, KernelError, KernelInfo, KernelOutput, OpKernel, Parallel, Sequential,
};
pub use registry::{
    KernelCreateFn, KernelCreateInfo, KernelDef, KernelDefBuilder, KernelLookupError,
    KernelRegistry, KernelRegistryError, OPEN_END,
};
