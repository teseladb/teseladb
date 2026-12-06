//! The budget of a job (026 FR-122, `contracts/graph-runtime.md`, «Ejecución»): the deadline of its operation, its
//! cancellation and a budget of graph nodes run, a million by default, which also bounds `Loop` and `Scan`. The
//! executor asks the budget between two nodes ([`Budget::before_node`]), as the original asks its terminate flag
//! before each step of its plan.
//!
//! The crate reads no clock and shares nothing between threads (FR-130): the deadline and the cancellation are traits
//! the caller implements ([`Deadline`], [`Cancellation`]), over its clock and its flag.

use std::fmt;

/// Nodes of a graph, its subgraphs included, a job runs at most.
pub const NODE_BUDGET: u64 = 1_000_000;

/// The deadline of the operation a job belongs to, which the caller reads on its clock.
pub trait Deadline {
    /// Whether the deadline has passed.
    fn expired(&self) -> bool;
}

/// The cancellation of a job, which the caller sets.
pub trait Cancellation {
    /// Whether the job is cancelled.
    fn cancelled(&self) -> bool;
}

/// A job without a deadline.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoDeadline;

impl Deadline for NoDeadline {
    fn expired(&self) -> bool {
        false
    }
}

/// A job nobody cancels.
#[derive(Clone, Copy, Debug, Default)]
pub struct NotCancelled;

impl Cancellation for NotCancelled {
    fn cancelled(&self) -> bool {
        false
    }
}

/// Why a job stops between two nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetExceeded {
    /// The job was cancelled.
    Cancelled,
    /// The deadline of its operation passed.
    Deadline,
    /// It ran every node its budget allows.
    Nodes {
        /// The budget of nodes.
        budget: u64,
    },
}

impl fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BudgetExceeded::Cancelled => f.write_str("the job was cancelled"),
            BudgetExceeded::Deadline => f.write_str("the deadline of the operation passed"),
            BudgetExceeded::Nodes { budget } => {
                write!(f, "the job ran the {budget} graph nodes of its budget")
            }
        }
    }
}

impl std::error::Error for BudgetExceeded {}

/// The budget of one job: its deadline, its cancellation, and the nodes it may still run.
pub struct Budget<'a> {
    deadline: &'a dyn Deadline,
    cancellation: &'a dyn Cancellation,
    limit: u64,
    run: u64,
}

impl fmt::Debug for Budget<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Budget").field("limit", &self.limit).field("run", &self.run).finish()
    }
}

impl<'a> Budget<'a> {
    /// A budget of [`NODE_BUDGET`] nodes with `deadline` and `cancellation`.
    #[must_use]
    pub fn new(deadline: &'a dyn Deadline, cancellation: &'a dyn Cancellation) -> Budget<'a> {
        Budget { deadline, cancellation, limit: NODE_BUDGET, run: 0 }
    }

    /// The budget with `nodes` nodes in place of [`NODE_BUDGET`].
    #[must_use]
    pub fn with_node_budget(self, nodes: u64) -> Budget<'a> {
        Budget { limit: nodes, ..self }
    }

    /// The budget of nodes.
    #[must_use]
    pub fn node_budget(&self) -> u64 {
        self.limit
    }

    /// Nodes run so far.
    #[must_use]
    pub fn nodes_run(&self) -> u64 {
        self.run
    }

    /// Asked before each node: the job goes on, and the node counts, unless it is cancelled, its deadline passed or it
    /// ran every node of its budget, in that order.
    ///
    /// # Errors
    ///
    /// The [`BudgetExceeded`] that stops the job; the node does not count then.
    pub fn before_node(&mut self) -> Result<(), BudgetExceeded> {
        if self.cancellation.cancelled() {
            return Err(BudgetExceeded::Cancelled);
        }
        if self.deadline.expired() {
            return Err(BudgetExceeded::Deadline);
        }
        if self.run >= self.limit {
            return Err(BudgetExceeded::Nodes { budget: self.limit });
        }
        self.run += 1;
        Ok(())
    }
}
