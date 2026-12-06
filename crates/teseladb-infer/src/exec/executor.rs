//! The sequential executor (026 FR-122, FR-123): a stub until T276.

use std::fmt;

use super::arena::Arena;
use super::budget::{Budget, BudgetExceeded};
use super::kernel::{KernelError, Parallel};
use crate::plan::memory_plan::{PlanCache, PlanError};
use crate::plan::prepare::PreparedModel;
use crate::tensor::Tensor;

/// Why a job fails.
#[derive(Clone, Debug, PartialEq)]
pub enum RunError {
    /// The batch has no plan.
    Plan(PlanError),
    /// The batch does not fit.
    Memory {
        /// Bytes it needs.
        needed: usize,
        /// Bytes the thread has.
        available: usize,
    },
    /// The budget cut the job.
    Budget(BudgetExceeded),
    /// A kernel failed.
    Kernel {
        /// Operator.
        op: String,
        /// Node.
        node: String,
        /// Why.
        error: KernelError,
    },
    /// An output with a value that is not finite.
    NonFinite {
        /// The output.
        output: String,
        /// The element.
        index: usize,
    },
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for RunError {}

/// One job.
pub struct Job<'j, 'b> {
    /// Inputs.
    pub inputs: &'j [Tensor<'j>],
    /// Memory of the thread.
    pub arena: &'j mut Arena,
    /// Plans of the thread.
    pub plans: &'j mut PlanCache,
    /// Budget.
    pub budget: &'j mut Budget<'b>,
    /// Threads.
    pub parallel: &'j dyn Parallel,
    /// Second-level cache.
    pub l2_cache_size: usize,
}

/// The executor of a prepared model.
pub struct SequentialExecutor<'m, 'w> {
    _model: &'m PreparedModel<'w>,
}

impl<'m, 'w> SequentialExecutor<'m, 'w> {
    /// The executor of `model`.
    #[must_use]
    pub fn new(model: &'m PreparedModel<'w>) -> SequentialExecutor<'m, 'w> {
        SequentialExecutor { _model: model }
    }

    /// Runs a job.
    ///
    /// # Errors
    ///
    /// Always, so far.
    pub fn execute(&self, _job: Job<'_, '_>) -> Result<Vec<Tensor<'static>>, RunError> {
        Err(RunError::Budget(BudgetExceeded::Cancelled))
    }
}
