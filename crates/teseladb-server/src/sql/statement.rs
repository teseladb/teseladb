//! A statement of the `sql` command on the node (025 FR-028, FR-038): it waits for its place in the node's queue,
//! then runs in an engine thread of the SQL's scheduling group, which analyses and plans it giving the core back
//! between rules and drives its operators from a coroutine, while the command's engine thread waits parked. The place
//! is let go once the answer is ready: a cursor between two `getMore` holds none.

use std::sync::Arc;
use std::time::Instant;

use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb_columns::account::MemoryAccount;
use teseladb_io::engine::{answer, wait};
use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::operator::{Batch, StatementEnv};
use teseladb_sqlexec::physical_planner::{PhysicalPlan, ScanFactory};
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{SqlError, TableReference};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_wire::commands::sql::{
    PlainRunner, Runner, SqlAnswer, SqlJob, command_error, run_job,
};
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use super::driver::{self, Control, StepOptions};
use super::{admission, memory, metrics};
use crate::spill::TempStore;
use crate::sql_dist::{self, Placement};

/// What runs a statement's parts on a reactor: the optimizer with a yield point after each rule, the operators from a
/// coroutine of the SQL's group, and a plan over tables with ranges across the cores and nodes of their ranges.
struct ReactorRunner {
    control: Control,
    options: StepOptions,
    placement: Placement,
    seed: u64,
    credit: u64,
    node: NodeSql,
}

/// What a statement takes from its node: the temporary store its operators spill to and the limits of its memory
/// (FR-034, FR-035).
#[derive(Debug, Clone)]
pub struct NodeSql {
    /// The node's temporary store; `None` for a node without a data directory, whose statements spill to memory.
    pub temp: Option<Arc<TempStore>>,
    /// `internalQueryMaxMemoryUsageBytesPerOperation`: past it the statement fails with 146.
    pub per_operation: usize,
    /// The most the statements of a core may hold, a quarter of its memory.
    pub share_ceiling: usize,
}

impl NodeSql {
    /// A node without temporary store nor limits.
    #[must_use]
    pub fn unbounded() -> NodeSql {
        NodeSql { temp: None, per_operation: usize::MAX, share_ceiling: usize::MAX }
    }

    /// What the node of `spill` and `operation_memory` (`internalQueryMaxMemoryUsageBytesPerOperation`) gives.
    #[must_use]
    pub fn of(spill: &teseladb_wire::commands::Spill, operation_memory: i64) -> NodeSql {
        NodeSql {
            temp: spill.sql_temp.clone().and_then(|t| t.downcast::<TempStore>().ok()),
            per_operation: usize::try_from(operation_memory).unwrap_or(usize::MAX),
            share_ceiling: spill.sql_share_bytes.unwrap_or(usize::MAX),
        }
    }
}

impl Runner for ReactorRunner {
    fn optimize(
        &mut self,
        plan: LogicalPlan,
        options: &ConfigOptions,
        now_micros: i64,
    ) -> Result<LogicalPlan, SqlError> {
        self.control.check()?;
        driver::optimize(plan, options, now_micros)
    }

    fn drive(
        &mut self,
        root: Node,
        env: std::rc::Rc<StatementEnv>,
    ) -> Result<Vec<Batch>, SqlError> {
        let temp = self.node.temp.clone();
        driver::drive_here_in(root, env, (self.control.clone(), self.options), temp)
    }

    fn memory(&self) -> MemoryAccount {
        memory::account(self.node.per_operation, self.node.share_ceiling)
    }

    fn ranges(&self, table: &TableReference, _database: &str) -> Vec<RangeInfo> {
        self.placement.ranges(table)
    }

    fn run_plan(
        &mut self,
        plan: PhysicalPlan,
        scans: &mut dyn ScanFactory,
        env: std::rc::Rc<StatementEnv>,
    ) -> Result<Vec<Batch>, SqlError> {
        if !self.placement.spreads(&plan) {
            let root = plan.instantiate(scans)?;
            return self.drive(root, env);
        }
        let sizes = (self.seed, self.credit);
        let control = (&self.control, self.options, self.node.temp.clone());
        sql_dist::run(&plan, scans, &env, control, &self.placement, sizes)
    }
}

/// Runs `job` once it has its place, ending at `deadline` (`maxTimeMS`, which the wait in the queue counts for), and
/// counts how it ended under the port it came by, `port` (`teseladb_sql_statements_total{port}`).
///
/// # Errors
///
/// The statement's error with its code; `MaxTimeMSExpired` (50) when its time ends in the queue or between two steps.
pub fn run(
    job: SqlJob,
    deadline: Option<Instant>,
    (placement, node): (Placement, NodeSql),
    port: metrics::Port,
) -> Result<SqlAnswer, CommandError> {
    let answer = run_admitted(job, deadline, placement, node);
    metrics::finished(port, answer.is_ok());
    answer
}

/// [`run`], without counting how it ended.
fn run_admitted(
    mut job: SqlJob,
    deadline: Option<Instant>,
    placement: Placement,
    node: NodeSql,
) -> Result<SqlAnswer, CommandError> {
    // On a node dedicated to reads the batches have a fold thread's rows (FR-029, FR-082); `sqlBatchRows` set by hand
    // still wins.
    if driver::dedicated() && job.params.batch_rows == 0 {
        let rows = driver::batch_rows(&job.params, true);
        job.params.batch_rows = i64::try_from(rows).unwrap_or(i64::MAX);
    }
    let limit = admission::limit_of(&job.params);
    if !wait::in_engine_thread() {
        // A thread that is not the engine's (a command-line tool, a unit test) has no group to run in.
        return run_job(job, &mut PlainRunner);
    }
    let queued = Instant::now();
    let _permit = admission::acquire(limit, deadline).map_err(|e| command_error(&e))?;
    metrics::queue_wait(queued.elapsed());
    let control = match &job.interrupt {
        Some(killed) => Control::with_killer(deadline, std::sync::Arc::clone(killed)),
        None => Control::new(deadline),
    };
    // A `killOp` that came while the statement waited in the queue ends it before its first step.
    control.check().map_err(|e| command_error(&e))?;
    let options = StepOptions::of(&job.params);
    #[expect(
        clippy::cast_precision_loss,
        reason = "a share is a small number of the parameter's range"
    )]
    let shares = job.params.shares as f32;
    let (seed, credit) =
        (job.seed, u64::try_from(job.params.exchange_credit_bytes).unwrap_or(1 << 20));
    let (tx, rx) = answer::channel::<Result<SqlAnswer, CommandError>>();
    run_in_background(driver::in_sql_group(shares, move || {
        let mut runner = ReactorRunner { control, options, placement, seed, credit, node };
        let answer = run_job(job, &mut runner);
        let _ = tx.send(answer);
    }));
    rx.recv().unwrap_or_else(|_| {
        Err(CommandError::new(INTERNAL_ERROR, "the statement's thread ended without an answer"))
    })
}
