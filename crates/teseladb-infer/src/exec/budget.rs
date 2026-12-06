//! The budget of a job (026 FR-122): a stub until T276.

use std::fmt;

/// Nodes a job runs at most.
pub const NODE_BUDGET: u64 = 1_000_000;

/// The deadline of a job's operation.
pub trait Deadline {
    /// Whether it passed.
    fn expired(&self) -> bool;
}

/// The cancellation of a job.
pub trait Cancellation {
    /// Whether the job is cancelled.
    fn cancelled(&self) -> bool;
}

/// No deadline.
pub struct NoDeadline;

impl Deadline for NoDeadline {
    fn expired(&self) -> bool {
        false
    }
}

/// No cancellation.
pub struct NotCancelled;

impl Cancellation for NotCancelled {
    fn cancelled(&self) -> bool {
        false
    }
}

/// Why a job stops between two nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetExceeded {
    /// Cancelled.
    Cancelled,
    /// Past its deadline.
    Deadline,
    /// Out of nodes.
    Nodes {
        /// The budget.
        budget: u64,
    },
}

impl fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

/// The budget of a job.
pub struct Budget<'a> {
    _deadline: &'a dyn Deadline,
    _cancellation: &'a dyn Cancellation,
}

impl<'a> Budget<'a> {
    /// A budget.
    #[must_use]
    pub fn new(deadline: &'a dyn Deadline, cancellation: &'a dyn Cancellation) -> Budget<'a> {
        Budget { _deadline: deadline, _cancellation: cancellation }
    }

    /// With a budget of nodes.
    #[must_use]
    pub fn with_node_budget(self, _nodes: u64) -> Budget<'a> {
        self
    }

    /// The budget of nodes.
    #[must_use]
    pub fn node_budget(&self) -> u64 {
        0
    }

    /// Nodes run.
    #[must_use]
    pub fn nodes_run(&self) -> u64 {
        0
    }
}
