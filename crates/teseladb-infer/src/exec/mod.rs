//! The execution frame, the budget of a job, control flow and the split of work over threads.
//!
//! - [`kernel`], the operator kernel, what it is built from and what one run of it gets.
//! - [`registry`], the definition of a kernel and the registry a node finds its kernel in.
//! - [`arena`], the memory of an inference thread, which its jobs reserve their values from.
//! - [`budget`], the deadline, the cancellation and the budget of nodes of a job, checked between two nodes.
//! - [`frame`], the values of one run of a graph.
//! - [`executor`], the sequential executor: one job of a prepared model on its thread.

pub mod arena;
pub mod budget;
pub mod controlflow;
pub mod executor;
pub mod frame;
pub mod kernel;
pub mod parallel;
pub mod registry;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod kernel_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod parallel_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

pub use arena::{AllocatorStats, Arena};
pub use budget::{
    Budget, BudgetExceeded, Cancellation, Deadline, NODE_BUDGET, NoDeadline, NotCancelled,
};
pub use executor::{Job, RunError, SequentialExecutor};
pub use frame::ExecutionFrame;
pub use kernel::{
    KernelContext, KernelError, KernelInfo, KernelOutput, OpKernel, Parallel, Sequential, Subgraphs,
};
pub use registry::{
    KernelCreateFn, KernelCreateInfo, KernelDef, KernelDefBuilder, KernelLookupError,
    KernelRegistry, KernelRegistryError, OPEN_END,
};
