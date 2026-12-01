//! A statement of the `sql` command on the node (025 FR-028, FR-038): it waits for its place in the node's queue,
//! then runs in an engine thread of the SQL's scheduling group, which analyses and plans it giving the core back
//! between rules and drives its operators from a coroutine, while the command's engine thread waits parked. The place
//! is let go once the answer is ready: a cursor between two `getMore` holds none.
//!
//! The `sql` command opens its statement with [`open`]: the engine thread stays with the statement's operators after
//! the plan, and makes its rows as the cursor asks for them ([`super::cursor`]).

use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb_columns::account::MemoryAccount;
use teseladb_io::engine::{answer, wait};
use teseladb_sql::explain::{AnalyzeCounters, local_counters, local_stages};
use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::operator::{Batch, REACTOR_BATCH_ROWS, StatementEnv};
use teseladb_sqlexec::physical_planner::{PhysicalPlan, ScanFactory};
use teseladb_sqlexec::stage::{RangeInfo, StagedPlan};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{SqlError, TableReference};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_wire::commands::sql::{
    Opened, PlainRunner, Runner, SqlAnswer, SqlJob, SqlOpened, command_error, run_job,
};
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use super::cursor::{self, Head, Serving};
use super::driver::{self, Control, StepOptions};
use super::horizon::Horizon;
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
    /// Whether the plan is opened for a cursor ([`open`]): its operators are kept to be driven as the rows are
    /// asked for, instead of run whole.
    streaming: bool,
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

    fn archived(&self, table: &str) -> bool {
        self.placement.archived(table)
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

    /// The stages the statement runs in (FR-039): over tables spread over ranges, the leaves and keyed stages
    /// [`Runner::run_plan`] opens, by the same cut ([`sql_dist::stages`]); else the whole plan at this coordinator.
    fn stages(&self, plan: &PhysicalPlan) -> Result<StagedPlan, SqlError> {
        if !self.placement.spreads(plan) {
            return Ok(local_stages(plan));
        }
        let batch_rows = u32::try_from(REACTOR_BATCH_ROWS).unwrap_or(u32::MAX);
        sql_dist::stages(plan, &self.placement, batch_rows)
    }

    /// [`Runner::run_plan`] with what each operator of [`Runner::stages`] did (FR-039): a spread plan runs as it always
    /// runs, its fragments and partitions counting where they run ([`sql_dist::run_counted`]); a plan of this shard
    /// runs here counted.
    fn analyze_plan(
        &mut self,
        plan: PhysicalPlan,
        scans: &mut dyn ScanFactory,
        env: Rc<StatementEnv>,
    ) -> Result<(Vec<Batch>, AnalyzeCounters), SqlError> {
        if !self.placement.spreads(&plan) {
            let (root, stats) = plan.instantiate_counted(scans)?;
            let batches = self.drive(root, env)?;
            return Ok((batches, local_counters(&stats)));
        }
        let sizes = (self.seed, self.credit);
        let control = (&self.control, self.options, self.node.temp.clone());
        sql_dist::run_counted(&plan, scans, &env, control, &self.placement, sizes)
    }

    fn open_plan(
        &mut self,
        plan: PhysicalPlan,
        scans: &mut dyn ScanFactory,
        env: Rc<StatementEnv>,
    ) -> Result<Opened, SqlError> {
        if !self.streaming {
            let schema = Rc::clone(&plan.schema);
            let batches = self.run_plan(plan, scans, env)?;
            return Ok(Opened::Batches { schema, batches });
        }
        if !self.placement.spreads(&plan) {
            let root = plan.instantiate(scans)?;
            return Ok(Opened::Tree { root, env });
        }
        let sizes = (self.seed, self.credit);
        let control = (&self.control, self.node.temp.clone());
        let run = sql_dist::open(&plan, scans, &env, control, &self.placement, sizes)?;
        Ok(Opened::Running { schema: run.schema(), rows: Box::new(run) })
    }
}

/// `job` with the rows of the node's batches: on a node dedicated to reads the batches have a fold thread's rows
/// (FR-029, FR-082); `sqlBatchRows` set by hand still wins.
fn with_node_rows(mut job: SqlJob) -> SqlJob {
    if driver::dedicated() && job.params.batch_rows == 0 {
        let rows = driver::batch_rows(&job.params, true);
        job.params.batch_rows = i64::try_from(rows).unwrap_or(i64::MAX);
    }
    job
}

/// Opens `job` for the `sql` command's cursor (FR-025, FR-038): once it has its place, an engine thread of the SQL's
/// group plans it and stays with its operators, which make its rows as the cursor asks ([`cursor::serve`]). What it
/// answered without operators (an `EXPLAIN`, `SHOW TABLES`) comes back whole when it is the `explain` command's
/// document; everything else comes as a stream.
///
/// Each ask of the cursor first checks with `horizon` that the ranges still keep the statement's mark (FR-023).
///
/// # Errors
///
/// The statement's error before its first row, with its code; `MaxTimeMSExpired` (50) when its time ends in the queue.
///
/// How it ends counts under `port`, the port it came by (`teseladb_sql_statements_total{port}`): the BI tools' port,
/// REST, MCP and Flight SQL open their statements through the `sql` command too.
pub fn open(
    job: SqlJob,
    deadline: Option<Instant>,
    placement: Placement,
    (node, horizon): (NodeSql, Horizon),
    port: metrics::Port,
) -> Result<SqlOpened, CommandError> {
    let job = with_node_rows(job);
    let limit = admission::limit_of(&job.params);
    if !wait::in_engine_thread() {
        // A thread that is not the engine's (a command-line tool, a unit test) has no group to run in.
        let answer = run_job(job, &mut PlainRunner);
        metrics::finished(port, answer.is_ok());
        return answer.map(SqlOpened::Whole);
    }
    let queued = Instant::now();
    let permit = match admission::acquire(limit, deadline) {
        Ok(permit) => permit,
        Err(e) => {
            metrics::finished(port, false);
            return Err(command_error(&e));
        }
    };
    metrics::queue_wait(queued.elapsed());
    let control = match &job.interrupt {
        Some(killed) => Control::with_killer(deadline, Arc::clone(killed)),
        None => Control::new(deadline),
    };
    // A `killOp` that came while the statement waited in the queue ends it before its first step.
    if let Err(e) = control.check() {
        metrics::finished(port, false);
        return Err(command_error(&e));
    }
    let options = StepOptions::of(&job.params);
    // On a node dedicated to reads the group meets no competition (FR-082), as for a statement run whole.
    let shares = driver::group_shares(&job.params, driver::dedicated());
    let (seed, credit) =
        (job.seed, u64::try_from(job.params.exchange_credit_bytes).unwrap_or(1 << 20));
    // Both channels are made on this shard, where the statement's thread runs: their receivers stay here.
    let (head_tx, head_rx) = answer::channel::<Result<Head, CommandError>>();
    let (ask_tx, ask_rx) = answer::channel::<cursor::Ask>();
    let temp = node.temp.clone();
    let serving = Serving { permit, limit, options, temp, horizon, port };
    run_in_background(driver::in_sql_group(shares, move || {
        let mut runner =
            ReactorRunner { control, options, placement, seed, credit, node, streaming: true };
        cursor::serve(job, &mut runner, serving, &head_tx, &ask_rx);
    }));
    match head_rx.recv() {
        Ok(Ok(Head::Whole(answer))) => Ok(SqlOpened::Whole(answer)),
        Ok(Ok(Head::Stream { columns })) => {
            Ok(SqlOpened::Stream { columns, rows: cursor::Live::rows(ask_tx) })
        }
        Ok(Err(e)) => Err(e),
        Err(_) => {
            Err(CommandError::new(INTERNAL_ERROR, "the statement's thread ended without an answer"))
        }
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
    job: SqlJob,
    deadline: Option<Instant>,
    placement: Placement,
    node: NodeSql,
) -> Result<SqlAnswer, CommandError> {
    let job = with_node_rows(job);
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
    // On a node dedicated to reads the group meets no competition (FR-082).
    let shares = driver::group_shares(&job.params, driver::dedicated());
    let (seed, credit) =
        (job.seed, u64::try_from(job.params.exchange_credit_bytes).unwrap_or(1 << 20));
    let (tx, rx) = answer::channel::<Result<SqlAnswer, CommandError>>();
    run_in_background(driver::in_sql_group(shares, move || {
        let mut runner =
            ReactorRunner { control, options, placement, seed, credit, node, streaming: false };
        let answer = run_job(job, &mut runner);
        // A send fails only when the command that waits is gone: nobody reads the answer any more.
        let _ = tx.send(answer);
    }));
    rx.recv().unwrap_or_else(|_| {
        Err(CommandError::new(INTERNAL_ERROR, "the statement's thread ended without an answer"))
    })
}
