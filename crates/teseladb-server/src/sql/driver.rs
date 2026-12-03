//! How a shard drives a statement (025 FR-028, FR-029, `contracts/operator-api.md`).
//!
//! The statement's analysis and planning run in an engine thread of the SQL's scheduling group
//! ([`in_sql_group`]), which gives the core back between two rules of the analyzer or the optimizer
//! ([`yield_point`]). Its operators are driven in that same engine thread ([`drive_here`], [`Drive::until_batch_here`]):
//! one operator step at a time with the budget of `sqlStepBudgetMicros`, the core given back between two
//! steps, and the statement's kill and deadline looked at before each step. Each step is timed; one longer than its
//! budget counts in `teseladb_sql_steps_over_budget_total`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::{ExceptionPtr, Future, make_exception_future};
use teseladb::engine::core::scheduling::current_scheduling_group;
use teseladb::engine::core::thread::{Thread, ThreadAttributes};

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::time::DateTime;
use teseladb_io::engine::disk::ShardDisk;
use teseladb_io::engine::stacks;
use teseladb_sqlexec::budget::{Budget, Pace};
use teseladb_sqlexec::driver::{Advance, Node, Stepper, Stepping};
use teseladb_sqlexec::error::{interrupted, max_time_expired};
use teseladb_sqlexec::operator::{
    Batch, FOLD_BATCH_ROWS, IoRequest, IoResult, REACTOR_BATCH_ROWS, StatementEnv,
};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerContext};
use teseladb_wire::commands::server_params::SqlParams;

use super::spill::{self, SqlSpill};
use super::{group, metrics};
use crate::spill::{ShardSpillDisk, TempStore};

/// The units of work a step may spend for each microsecond of `sqlStepBudgetMicros` before its operator's steps are
/// measured: a row costs one unit and 64 bytes another. From there each operator of a statement gets the units its
/// own steps do in a microsecond ([`Pace`]), so that a step with its whole budget lasts its microseconds
/// (`contracts/operator-api.md`).
pub const UNITS_PER_MICRO: u64 = 16;

/// What ends a statement between two of its steps: a kill (`killOp`, `killCursors`, a closed connection) and its
/// deadline (`maxTimeMS`).
#[derive(Debug, Clone)]
pub struct Control {
    deadline: Option<Instant>,
    killed: Arc<AtomicBool>,
}

impl Control {
    /// A statement that ends at `deadline`, if it has one, and that nothing killed yet.
    #[must_use]
    pub fn new(deadline: Option<Instant>) -> Self {
        Self { deadline, killed: Arc::default() }
    }

    /// A statement that ends at `deadline`, if it has one, or once `killed` is raised: the flag `killOp` raises for
    /// the command's operation (FR-025).
    #[must_use]
    pub fn with_killer(deadline: Option<Instant>, killed: Arc<AtomicBool>) -> Self {
        Self { deadline, killed }
    }

    /// What kills the statement from any thread: set it and the statement ends before its next step.
    #[must_use]
    pub fn killer(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.killed)
    }

    /// The deadline, if the statement has one.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Whether the statement may take another step.
    ///
    /// # Errors
    ///
    /// `Interrupted` (11601) once killed, `MaxTimeMSExpired` (50) once past its deadline.
    pub fn check(&self) -> Result<()> {
        if self.killed.load(Ordering::Acquire) {
            return Err(interrupted("operation was interrupted"));
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(max_time_expired("operation exceeded time limit"));
        }
        Ok(())
    }
}

/// How long a step may work before it gives the core back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepOptions {
    /// `sqlStepBudgetMicros`.
    pub budget: Duration,
}

impl StepOptions {
    /// The options the node's parameters give.
    #[must_use]
    pub fn of(params: &SqlParams) -> Self {
        Self {
            budget: Duration::from_micros(u64::try_from(params.step_budget_micros).unwrap_or(1)),
        }
    }

    /// The units of work of one step.
    #[must_use]
    pub fn units(&self) -> u64 {
        u64::try_from(self.budget.as_micros())
            .unwrap_or(u64::MAX)
            .saturating_mul(UNITS_PER_MICRO)
            .max(1)
    }
}

/// The tag of a node dedicated to reads (025 FR-082), with `--non-voting`.
pub const WORKLOAD_TAG: (&str, &str) = ("workload", "analytics");

/// Whether this node is dedicated to reads: started with `--non-voting` and the tag `workload=analytics` (FR-082).
/// Set once at the node's start; a process runs one node.
static DEDICATED: AtomicBool = AtomicBool::new(false);

/// Whether a node with `non_voting` and `tags` is dedicated to reads (FR-082).
#[must_use]
pub fn is_dedicated(non_voting: bool, tags: &[(String, String)]) -> bool {
    non_voting && tags.iter().any(|(k, v)| k == WORKLOAD_TAG.0 && v == WORKLOAD_TAG.1)
}

/// Records whether the node of this process is dedicated to reads (FR-082): its statements' batches have the rows of
/// a fold thread's, as nothing transactional runs there to give the cores back to.
pub fn set_dedicated(dedicated: bool) {
    DEDICATED.store(dedicated, Ordering::Relaxed);
}

/// Whether the node of this process is dedicated to reads.
#[must_use]
pub fn dedicated() -> bool {
    DEDICATED.load(Ordering::Relaxed)
}

/// The rows of a statement's batches (FR-029): `sqlBatchRows` when set, else 8,192, on a reactor as on a node
/// dedicated to reads.
#[must_use]
pub fn batch_rows(params: &SqlParams, dedicated: bool) -> usize {
    let default = if dedicated { FOLD_BATCH_ROWS } else { REACTOR_BATCH_ROWS };
    usize::try_from(params.batch_rows).ok().filter(|&r| r > 0).unwrap_or(default)
}

/// The shares of the SQL's scheduling group on a node dedicated to reads (FR-082, `contracts/operator-api.md`): those of
/// the engine's main group, so the fragments meet no competition on any reactor.
pub const DEDICATED_SHARES: f32 = 1000.0;

/// The shares the SQL's scheduling group is made with (FR-028, FR-082): `sqlShares`, or [`DEDICATED_SHARES`] on a node
/// dedicated to reads, where no transaction runs to give the cores back to.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "a share is a small number of the parameter's range"
)]
pub fn group_shares(params: &SqlParams, dedicated: bool) -> f32 {
    if dedicated { DEDICATED_SHARES } else { params.shares as f32 }
}

/// Gives the SQL's scheduling group, when a statement already made it, the share `params` ask for on this node
/// ([`group_shares`]): what `setParameter sqlShares` does (FR-028, FR-084). The change goes on in the background; a
/// thread that is not the engine's (a command-line tool, a unit test) has no group to change.
pub fn apply_shares(params: &SqlParams) {
    if !teseladb_io::engine::wait::in_engine_thread() {
        return;
    }
    let shares = group_shares(params, dedicated());
    teseladb::engine::core::reactor::internal_misc::run_in_background(group::set_shares(shares));
}

/// The rows of the batches of a leaf fragment on this node (FR-029, FR-082): on a node dedicated to reads its own,
/// from `own` (`sqlBatchRows` of this node, or 8,192); elsewhere the `asked` rows of the coordinator.
#[must_use]
pub fn leaf_batch_rows(asked: u32, own: &SqlParams, dedicated: bool) -> usize {
    if dedicated {
        return batch_rows(own, true);
    }
    usize::try_from(asked).unwrap_or(usize::MAX).max(1)
}

/// The environment of a statement on a reactor: its instant, its seed, its memory account, and the batch and operator
/// limits of the node's parameters.
#[must_use]
pub fn statement_env(now_micros: i64, seed: u64, params: &SqlParams) -> StatementEnv {
    let limit = usize::try_from(params.statement_memory_bytes).unwrap_or(usize::MAX);
    let rows = batch_rows(params, dedicated());
    StatementEnv::new(now_micros, seed, MemoryAccount::new(usize::MAX))
        .with_batch_rows(rows)
        .with_client_batch_rows(usize::try_from(params.batch_rows).ok())
        .with_operator_memory_limit(limit)
}

/// The environment of a leaf fragment or of a partition of a keyed stage that this node runs for a statement (FR-034,
/// FR-038): the statement's functions and the batch rows its coordinator planned with, `memory` (its account in this
/// shard's share of the SQL) and this node's `sqlStatementMemoryLimitBytes` for each operator, past which it spills.
#[must_use]
pub fn fragment_env(
    functions: teseladb_sqlexec::operator::FunctionEnv,
    rows: usize,
    params: &SqlParams,
    memory: MemoryAccount,
) -> StatementEnv {
    let limit = usize::try_from(params.statement_memory_bytes).unwrap_or(usize::MAX);
    StatementEnv::with_functions(functions, memory)
        .with_batch_rows(rows)
        .with_operator_memory_limit(limit)
}

thread_local! {
    /// Whether this shard gave the plan's rules the execution's physical expressions.
    static PREPARED: Cell<bool> = const { Cell::new(false) };
    /// The times the planning of this shard's statements could give the core back.
    static YIELD_POINTS: Cell<u64> = const { Cell::new(0) };
}

/// Gives this shard's thread what the planning of a statement needs, once (`teseladb_sql::planning::prepare_thread`):
/// the first statement of the shard does it, so a node without SQL never does.
pub fn prepare_shard() {
    if !PREPARED.replace(true) {
        teseladb_sql::planning::prepare_thread();
    }
}

/// A point between two parts of a statement's analysis or planning: the engine thread gives the core back if the
/// engine asks for it. Off a reactor (a fold thread, a test) the point is only counted: `running_in_thread` asserts the
/// engine's thread machinery was set up on the calling OS thread, which only a reactor does.
pub fn yield_point() {
    YIELD_POINTS.set(YIELD_POINTS.get() + 1);
    if teseladb::engine::core::reactor::engine_is_ready() && Thread::running_in_thread() {
        Thread::maybe_yield();
    }
}

/// The yield points the planning on this shard passed.
#[must_use]
pub fn yield_points() -> u64 {
    YIELD_POINTS.get()
}

/// Analyses and optimizes `plan` as of the statement's instant `now_micros`, with a [`yield_point`] after each rule.
///
/// # Errors
///
/// The error of the analyzer or of a rule.
pub fn optimize(
    plan: LogicalPlan,
    options: &ConfigOptions,
    now_micros: i64,
) -> Result<LogicalPlan> {
    let plan = Analyzer::new().execute_and_check(plan, options, |_, _| yield_point())?;
    let mut context = OptimizerContext::new_with_config_options(Rc::new(options.clone()))
        .with_skip_failing_rules(false)
        .with_function_registry(teseladb_sql::catalog::function_registry());
    if let Some(instant) = DateTime::from_timestamp_micros(now_micros) {
        context = context.with_query_execution_start_time(instant);
    }
    Optimizer::new().optimize(plan, &context, |_, _| yield_point())
}

/// Runs `job` in an engine thread of the SQL's scheduling group of this shard, made with `shares` if no statement made
/// it yet, and gives its result.
pub fn in_sql_group<T: 'static>(shares: f32, job: impl FnOnce() -> T + 'static) -> Future<T> {
    group::get_or_create(shares).then(move |g| in_thread_of(g, job))
}

/// Runs `job` in an engine thread of `g`, on a stack of its own with a guard below ([`stacks::deep`]): the analysis and
/// the planning recurse over the statement's tree.
fn in_thread_of<T: 'static>(
    g: teseladb::engine::core::scheduling::SchedulingGroup,
    job: impl FnOnce() -> T + 'static,
) -> Future<T> {
    let out: Rc<RefCell<Option<T>>> = Rc::default();
    let filled = Rc::clone(&out);
    let attr = ThreadAttributes { sched_group: Some(g), stack_size: stacks::ENGINE_STACK };
    match Thread::with_attributes(attr, move || {
        prepare_shard();
        let value = stacks::deep(job);
        *filled.borrow_mut() = Some(value);
        Ok(())
    }) {
        Ok(mut th) => {
            let joined = th.join();
            make_coroutine(async move {
                joined.await?;
                drop(th);
                out.borrow_mut().take().ok_or_else(|| {
                    ExceptionPtr::new(std::io::Error::other(
                        "the statement's thread gave no result",
                    ))
                })
            })
        }
        Err(e) => make_exception_future(e),
    }
}

/// Gives the core back between two steps of a statement when the engine asks for it, from the statement's engine
/// thread, which stays the one the next step runs in. Off a reactor (a test) nothing happens.
fn step_yield() {
    if teseladb::engine::core::reactor::engine_is_ready() && Thread::running_in_thread() {
        Thread::maybe_yield();
    }
}

/// A statement's operators on its shard, driven a batch at a time: the tree, the stepper where it stopped and the
/// spill store with its files (FR-028, FR-035). A cursor keeps one between two of its asks (FR-025, FR-038).
pub struct Drive {
    root: Node,
    stepper: Stepper,
    env: Rc<StatementEnv>,
    spill: SqlSpill,
    disk: Option<ShardDisk>,
    /// The units each of its operators does in a microsecond, by what its steps measured: a step's budget is its
    /// microseconds at its operator's pace.
    pace: Pace,
}

impl std::fmt::Debug for Drive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drive").field("root", &self.root.op().name()).finish_non_exhaustive()
    }
}

impl Drive {
    /// The tree under `root`, whose operators spill to `spill`, with the files that `disk` (the shard's executor)
    /// writes, or in memory without one.
    #[must_use]
    pub fn new(
        root: Node,
        env: Rc<StatementEnv>,
        spill: SqlSpill,
        disk: Option<ShardDisk>,
    ) -> Drive {
        Drive { root, stepper: Stepper::new(), env, spill, disk, pace: Pace::new(UNITS_PER_MICRO) }
    }

    /// The tree under `root`, spilling to the node's temporary store `temp` (in memory without one); the shard's
    /// executor of the store opens here, in the statement's engine thread, which may wait for it.
    ///
    /// # Errors
    ///
    /// An internal error when the shard's executor of the temporary store could not be opened.
    pub fn in_temp(
        root: Node,
        env: Rc<StatementEnv>,
        temp: Option<Arc<TempStore>>,
    ) -> Result<Drive> {
        let disk = match &temp {
            Some(t) => {
                Some(ShardSpillDisk::new(t.root().to_path_buf()).shard_disk().map_err(|e| {
                    SqlError::Internal(format!("the temporary store: {}", e.message))
                })?)
            }
            None => None,
        };
        Ok(Drive::new(root, env, SqlSpill::new(temp), disk))
    }

    /// The schema of the batches of its root.
    #[must_use]
    pub fn schema(&self) -> teseladb_columns::datatypes::SchemaRef {
        self.root.op().schema()
    }

    /// Steps the tree until its root gives a batch (`Some`) or ends (`None`), one step at a time with the budget of
    /// `options`, the core given back after each ([`step_yield`]), `control` looked at before each and the disk
    /// requests of the spill waited for between two steps. Every step runs in the calling engine thread (the
    /// statement's), also after the core was given back: an operator may wait there for a core's answer (a scan of a
    /// range), which only an engine thread may do, and a step resumed on the reactor aborted the engine.
    ///
    /// # Errors
    ///
    /// What an operator failed with; `Interrupted` (11601) or `MaxTimeMSExpired` (50) from `control`; an internal
    /// error when the engine failed a disk operation's coroutine.
    pub fn until_batch_here(
        &mut self,
        control: &Control,
        options: StepOptions,
    ) -> Result<Option<Batch>> {
        loop {
            control.check()?;
            let operator = self.stepper.operator(&self.root);
            let micros = u64::try_from(options.budget.as_micros()).unwrap_or(u64::MAX);
            let mut budget = Budget::new(self.pace.units(operator, micros));
            let start = Instant::now();
            let stepped = self.stepper.advance_to_io(&mut self.root, &self.env, &mut budget);
            let took = start.elapsed();
            // A step that waited inside (a scan, for the answer of its range's core) measures a pace under its
            // operator's, which never goes under the one it started with.
            let took_micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
            self.pace.took(operator, budget.spent(), took_micros);
            metrics::step(operator, took, options.budget);
            // The time of the step goes to its operator when `EXPLAIN ANALYZE` counts them.
            self.stepper.charge(&self.root, u64::try_from(took.as_micros()).unwrap_or(u64::MAX));
            let given = match stepped? {
                Stepping::Io(request) => {
                    if let IoRequest::SpillWrite { chunk, .. } = &request {
                        metrics::spilled(operator, chunk.len() as u64);
                    }
                    // The disk operation is waited for here, between two steps: the core serves others meanwhile.
                    let result = self.io_here(request)?;
                    self.stepper.complete_io(&mut self.root, result);
                    None
                }
                Stepping::Advanced(Advance::Batch(batch)) => Some(Some(batch)),
                Stepping::Advanced(Advance::Done) => return Ok(None),
                Stepping::Advanced(Advance::Stepped(_)) => None,
            };
            step_yield();
            if let Some(batch) = given {
                return Ok(batch);
            }
        }
    }

    /// The disk request `request` of a step, waited for in the calling engine thread: on the shard's executor, in a
    /// coroutine the thread waits for parked, so that the next step runs in the thread again; in memory without one.
    fn io_here(&mut self, request: IoRequest) -> Result<IoResult> {
        let Some(disk) = self.disk.clone() else {
            return Ok(spill::execute_in(&mut self.spill, None, request));
        };
        let spill = std::mem::replace(&mut self.spill, SqlSpill::new(None));
        let done = make_coroutine(async move {
            let mut spill = spill;
            let result = spill::execute_on_shard(&mut spill, &disk, request).await;
            Ok::<_, ExceptionPtr>((spill, result))
        });
        let (spill, result) = done.get().map_err(|e| {
            SqlError::Internal(format!("the statement's disk operation failed: {e}"))
        })?;
        self.spill = spill;
        Ok(result)
    }

    /// [`Drive::until_batch_here`] in the engine thread that calls it (the statement's): the drive comes back with
    /// what the step gave.
    pub fn next_here(
        mut self,
        control: Control,
        options: StepOptions,
    ) -> (Option<Drive>, Result<Option<Batch>>) {
        let given = self.until_batch_here(&control, options);
        (Some(self), given)
    }

    /// Removes the spill files of its operators: whatever ended the statement, before its answer or once its cursor
    /// let it go.
    pub async fn clear(&mut self) {
        match &self.disk {
            Some(disk) => spill::clear_on_shard(&mut self.spill, disk).await,
            None => drop(self.spill.clear()),
        }
    }

    /// [`Drive::clear`], waited for in the engine thread that calls it.
    pub fn clear_here(self) {
        let future = make_coroutine(async move {
            let mut drive = self;
            drive.clear().await;
            Ok::<_, ExceptionPtr>(())
        });
        // Files that stay are removed at the node's next start; the log says why they stayed.
        if let Err(e) = future.get() {
            crate::log::defer_failure(
                crate::log::Level::Warn,
                "The spill files of a statement were not removed",
                &e,
            );
        }
    }
}

/// Drives the tree under `root` to its end in the engine thread that calls it (that of [`in_sql_group`]) and gives
/// every batch of its root; its operators spill to memory.
///
/// # Errors
///
/// What the statement failed with, or an internal error when the engine failed a disk operation's coroutine.
pub fn drive_here(
    root: Node,
    env: Rc<StatementEnv>,
    control: Control,
    options: StepOptions,
) -> Result<Vec<Batch>> {
    drive_here_in(root, env, (control, options), None)
}

/// [`drive_here`] with the operators' spill in the node's temporary store `temp` (in memory without one).
///
/// # Errors
///
/// What the statement failed with, or an internal error when the engine failed the coroutine or the shard's executor
/// of the temporary store could not be opened.
pub fn drive_here_in(
    root: Node,
    env: Rc<StatementEnv>,
    (control, options): (Control, StepOptions),
    temp: Option<Arc<TempStore>>,
) -> Result<Vec<Batch>> {
    debug_assert!(group::known().is_none_or(|g| g == current_scheduling_group()));
    // The shard's executor opens here, in the statement's engine thread, which may wait for it.
    let mut drive = Drive::in_temp(root, env, temp)?;
    let mut out = Vec::new();
    let ended = loop {
        match drive.until_batch_here(&control, options) {
            Ok(Some(batch)) => out.push(batch),
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    // Whatever ended the statement, its files go before the answer (FR-035).
    drive.clear_here();
    ended.map(|()| out)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_fragment_s_environment_takes_its_node_s_operator_limit_and_account() {
        let params = SqlParams { statement_memory_bytes: 4_096, ..SqlParams::default() };
        let functions = teseladb_sqlexec::operator::FunctionEnv::new(
            DateTime::from_timestamp_nanos(0),
            7,
            None,
        );
        let env = fragment_env(functions, 512, &params, MemoryAccount::new(1 << 20));
        assert_eq!(env.operator_memory_limit, 4_096, "the node's sqlStatementMemoryLimitBytes");
        assert_eq!(env.batch_rows, 512, "the coordinator's rows");
        assert_eq!(env.memory.limit(), 1 << 20, "the account it was given");
        assert_eq!(env.seed(), 7);
    }

    #[test]
    fn a_statement_with_no_deadline_and_no_kill_may_step() {
        let control = Control::new(None);
        assert_eq!(control.deadline(), None);
        assert!(control.check().is_ok());
    }

    #[test]
    fn a_raised_killer_ends_the_statement_with_interrupted() {
        let control = Control::new(None);
        control.killer().store(true, Ordering::Release);
        let error = control.check().expect_err("killed");
        assert_eq!(
            teseladb_sqlexec::error::code_of(&error),
            Some(teseladb_sqlexec::error::INTERRUPTED)
        );
    }

    #[test]
    fn the_flag_given_to_with_killer_is_the_one_its_killer_raises() {
        let flag = Arc::new(AtomicBool::new(false));
        let control = Control::with_killer(None, Arc::clone(&flag));
        assert!(control.check().is_ok());
        flag.store(true, Ordering::Release);
        assert!(control.killer().load(Ordering::Acquire), "the same flag");
        assert!(control.check().is_err());
    }

    #[test]
    fn a_passed_deadline_ends_the_statement_with_max_time_ms_expired() {
        let past = Instant::now();
        let control = Control::new(Some(past));
        assert_eq!(control.deadline(), Some(past));
        let error = control.check().expect_err("past its deadline");
        assert_eq!(
            teseladb_sqlexec::error::code_of(&error),
            Some(teseladb_sqlexec::error::MAX_TIME_MS_EXPIRED)
        );
    }

    #[test]
    fn a_kill_wins_over_a_passed_deadline() {
        let control = Control::new(Some(Instant::now()));
        control.killer().store(true, Ordering::Release);
        let error = control.check().expect_err("killed");
        assert_eq!(
            teseladb_sqlexec::error::code_of(&error),
            Some(teseladb_sqlexec::error::INTERRUPTED)
        );
    }

    #[test]
    fn a_far_deadline_lets_the_statement_step() {
        let control = Control::new(Some(Instant::now() + Duration::from_secs(3_600)));
        assert!(control.check().is_ok());
    }

    #[test]
    fn the_step_budget_is_the_parameter_s_microseconds_in_units() {
        let params = SqlParams { step_budget_micros: 200, ..SqlParams::default() };
        let options = StepOptions::of(&params);
        assert_eq!(options.budget, Duration::from_micros(200));
        assert_eq!(options.units(), 200 * UNITS_PER_MICRO);
    }

    #[test]
    fn a_negative_step_budget_becomes_one_microsecond() {
        let params = SqlParams { step_budget_micros: -5, ..SqlParams::default() };
        let options = StepOptions::of(&params);
        assert_eq!(options.budget, Duration::from_micros(1));
        assert_eq!(options.units(), UNITS_PER_MICRO);
    }

    #[test]
    fn a_step_of_no_budget_still_has_one_unit_of_work() {
        let options = StepOptions { budget: Duration::ZERO };
        assert_eq!(options.units(), 1, "a step always makes progress");
    }

    #[test]
    fn a_huge_step_budget_saturates_its_units() {
        let options = StepOptions { budget: Duration::from_secs(u64::MAX) };
        assert_eq!(options.units(), u64::MAX);
    }

    #[test]
    fn the_batch_rows_are_the_parameter_s_or_the_default_of_the_node_s_kind() {
        let unset = SqlParams { batch_rows: 0, ..SqlParams::default() };
        assert_eq!(batch_rows(&unset, false), REACTOR_BATCH_ROWS);
        assert_eq!(batch_rows(&unset, true), FOLD_BATCH_ROWS);
        let negative = SqlParams { batch_rows: -1, ..SqlParams::default() };
        assert_eq!(batch_rows(&negative, false), REACTOR_BATCH_ROWS, "a negative value is unset");
        let set = SqlParams { batch_rows: 300, ..SqlParams::default() };
        assert_eq!(batch_rows(&set, false), 300);
        assert_eq!(batch_rows(&set, true), 300, "the parameter set by hand wins");
    }

    /// A scan gives the documents of a run of column blocks as one batch (010 FR-033): the batches of the
    /// operators after it hold as many rows, so none of them cuts what the scan gave to put it together again.
    #[test]
    fn a_batch_holds_the_rows_of_a_run_of_column_blocks() {
        let unset = SqlParams { batch_rows: 0, ..SqlParams::default() };
        assert!(batch_rows(&unset, false) >= teseladb_keys::columns::RUN_DOCS);
        assert!(batch_rows(&unset, true) >= teseladb_keys::columns::RUN_DOCS);
    }

    #[test]
    fn a_statement_s_environment_takes_the_node_s_limits() {
        let params =
            SqlParams { statement_memory_bytes: 8_192, batch_rows: 256, ..SqlParams::default() };
        let env = statement_env(1_000, 3, &params);
        assert_eq!(env.operator_memory_limit, 8_192);
        assert_eq!(env.batch_rows, 256);
        assert_eq!(env.client_batch_rows, Some(256));
        assert_eq!(env.seed(), 3);
        assert_eq!(env.now_micros(), 1_000);
    }

    #[test]
    fn a_negative_memory_limit_leaves_the_operators_unbounded() {
        let params =
            SqlParams { statement_memory_bytes: -1, batch_rows: 64, ..SqlParams::default() };
        let env = statement_env(0, 0, &params);
        assert_eq!(env.operator_memory_limit, usize::MAX);
        let fragment = fragment_env(
            teseladb_sqlexec::operator::FunctionEnv::new(
                DateTime::from_timestamp_nanos(0),
                0,
                None,
            ),
            0,
            &params,
            MemoryAccount::new(1),
        );
        assert_eq!(fragment.operator_memory_limit, usize::MAX);
        assert_eq!(fragment.batch_rows, 1, "a batch has at least one row");
    }

    #[test]
    fn an_unset_batch_size_gives_the_client_no_batch_of_its_own() {
        let params = SqlParams { batch_rows: 0, ..SqlParams::default() };
        assert_eq!(statement_env(0, 0, &params).client_batch_rows, None);
    }

    #[test]
    fn a_yield_point_outside_an_engine_thread_is_only_counted() {
        let before = yield_points();
        yield_point();
        yield_point();
        assert_eq!(yield_points(), before + 2);
    }
}
