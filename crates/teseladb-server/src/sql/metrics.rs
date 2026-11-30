//! What the native SQL counts (025 `contracts/options-metrics.md`): the statements of the node in the node's atomics,
//! the steps of each shard in that shard's thread-locals, which nothing else writes. No metric holds the text of a
//! statement, a value or a credential.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// `teseladb_sql_statements_running`.
static RUNNING: AtomicU64 = AtomicU64::new(0);
/// `teseladb_sql_statements_queued`.
static QUEUED: AtomicU64 = AtomicU64::new(0);

/// The steps of one shard.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShardSteps {
    /// The steps taken (the count of `teseladb_sql_step_micros{shard}`).
    pub steps: u64,
    /// Their time, in microseconds (the sum of `teseladb_sql_step_micros{shard}`).
    pub micros: u64,
    /// `teseladb_sql_steps_over_budget_total{shard,operator}`, by operator.
    pub over_budget: BTreeMap<String, u64>,
}

impl ShardSteps {
    /// The steps over budget of every operator.
    #[must_use]
    pub fn over_budget_total(&self) -> u64 {
        self.over_budget.values().sum()
    }
}

thread_local! {
    static STEPS: RefCell<ShardSteps> = RefCell::new(ShardSteps::default());
}

/// Counts a step of `operator` that took `took`, over its budget when longer than `budget`.
pub fn step(operator: &str, took: Duration, budget: Duration) {
    STEPS.with(|s| {
        let mut s = s.borrow_mut();
        s.steps += 1;
        s.micros = s.micros.saturating_add(u64::try_from(took.as_micros()).unwrap_or(u64::MAX));
        if took > budget {
            *s.over_budget.entry(operator.to_owned()).or_default() += 1;
        }
    });
}

/// The steps of the calling shard.
#[must_use]
pub fn shard_steps() -> ShardSteps {
    STEPS.with(|s| s.borrow().clone())
}

/// The statements running as coordinator on the node.
#[must_use]
pub fn running() -> u64 {
    RUNNING.load(Ordering::Relaxed)
}

/// The statements waiting in the node's queue.
#[must_use]
pub fn queued() -> u64 {
    QUEUED.load(Ordering::Relaxed)
}

/// A gauge of the node moved by one, back when dropped.
#[derive(Debug)]
pub struct Gauge(&'static AtomicU64);

impl Gauge {
    /// One more statement running until the returned gauge drops.
    #[must_use]
    pub fn running() -> Gauge {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        Gauge(&RUNNING)
    }

    /// One more statement queued until the returned gauge drops.
    #[must_use]
    pub fn queued() -> Gauge {
        QUEUED.fetch_add(1, Ordering::Relaxed);
        Gauge(&QUEUED)
    }
}

impl Drop for Gauge {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
