//! The leaf fragments a node runs for the statements of the cluster (025 FR-024, FR-038, FR-044, `lanes/B5`'s
//! seam): the production [`FragmentHost`] and the loop that drives a [`FragmentRun`].
//!
//! An `SqlFragment` that reaches the node ([`serve`] registers the opener with the exchange) runs on the core that
//! holds the start of its range, in an engine thread of the SQL's scheduling group, without a place in the node's
//! queue of statements (FR-038: the coordinator's statement holds it). The host checks the specification against the
//! node's catalogue (the collection exists; a schema the catalogue keeps is at the version the coordinator planned
//! with, else `CommandNotSupported`), authorizes `find` on the collection for the frame's user with the node's own
//! users and roles (013 FR-012; a statement of a node without authorization names no user), and reads each piece of
//! the range at the statement's mark through the node's scan, decoding the documents into batches of the columns the
//! coordinator planned with (`teseladb_sql::source`), under the fragment's filter and projection.
//!
//! The pieces wait in the node's common queue of pieces (FR-045, T102): a fold thread reads them when the node has
//! them, and the first free reactor otherwise, in the SQL's scheduling group; each builds the piece's operators again
//! from the specification and sends its rows, encoded for the exchange, to the fragment's mailbox. A node with one
//! reactor and no fold thread, or told to fold on its cores (`TESELADB_FOLD_PIECES=0`), reads them here.
//!
//! The loop steps the fragment, sends what it gives, takes the frames of its endpoints (credits, dynamic filters,
//! its end) and parks the engine thread while it waits for credit. Its inbox listens to the endpoints of its attempt:
//! a retry of the fragment on the same node does not lose its route when the old attempt's inbox goes (task 3).

mod host;
mod pieces;
mod reader;
mod vector;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use teseladb::engine::core::future::{Future, make_ready_future};
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_auth::users::UserName;
use teseladb_bson::{Document, Value};
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::ArrayRef;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::time::DateTime;
use teseladb_io::engine::wait;
use teseladb_io::peer::{KeySpan, SqlFragment, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_meta::catalog::Namespace;
use teseladb_range::read::ReadConcern;
use teseladb_sql::source::{BatchDecoder, ScanRequest};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::error::{CodedError, not_supported};
use teseladb_sqlexec::fragment::FragmentSpec;
use teseladb_sqlexec::fragment_expr::{NodeFunctions, node_functions};
use teseladb_sqlexec::fragment_plan::{
    fragment_operators, fragment_operators_sending, read_schema,
};
use teseladb_sqlexec::keyed::StageSpec;
use teseladb_sqlexec::operator::{FunctionEnv, Inputs, Operator, StatementEnv, Step};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::statistics::{
    bound_states, bounds_only, count_states, counts_only, from_statistics,
};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_types::NodeId;
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::roles::Graph;
use teseladb_wire::commands::server_params::SqlParams;
use teseladb_wire::commands::sql::scan::{BackendRead, TableRead, TableScan};
use teseladb_wire::error::CommandError;

use crate::backend::{NodeHandle, ServerBackend};
use crate::spill::TempStore;
use crate::sql::driver::{self, StepOptions};
use crate::sql::spill::FragmentStore;
use crate::sql_exchange::{self, Endpoint, Inbox, PiecePost};
use crate::sql_filters::DynamicFilter;
use crate::sql_fragments::{
    AwayPiece, FragmentHost, FragmentRun, PieceOut, Progress, end_frame, piece_failed, read_away,
    span_within,
};

pub(crate) use pieces::number_of_key;
use pieces::{on_shard, piece_count, piece_reader, statistics_piece};
use reader::{mark_is_set, read_mark_at, table_of};
pub use vector::vector_searches;

/// How long the loop of a fragment parks at most while it waits for a frame: it looks at its deadline and at the
/// coordinator's liveness again after it.
const WAIT: Duration = Duration::from_millis(100);

/// The node whose fragments this process runs (one node per process, D4).
static NODE: Mutex<Option<NodeHandle>> = Mutex::new(None);

/// Fragments this node ran, and the cores (as bits) they ran on.
static FRAGMENTS: AtomicU64 = AtomicU64::new(0);
static CORES: AtomicU64 = AtomicU64::new(0);

/// The fragments that came while [`hold_fragments`] holds them, in the order they came; `None`: none is held.
static HELD: Mutex<Option<Vec<(NodeId, SqlFrame)>>> = Mutex::new(None);

/// Makes the fragments that reach this node wait, unopened, until [`release_fragments`]: a test puts a write between
/// a statement's mark and its reads with it.
pub fn hold_fragments() {
    *HELD.lock().unwrap_or_else(PoisonError::into_inner) = Some(Vec::new());
}

/// The fragments [`hold_fragments`] holds.
pub fn fragments_held() -> usize {
    HELD.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(0, Vec::len)
}

/// Opens the fragments [`hold_fragments`] held, and every later one as it comes.
pub fn release_fragments() {
    let held = HELD.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_default();
    for (from, frame) in held {
        open(from, frame);
    }
}

/// Makes this node run the fragments that reach it.
pub fn serve(handle: NodeHandle) {
    *NODE.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
    sql_exchange::set_opener(open);
}

/// The fragments this node ran since it started, and the cores they ran on, as bits (core `i` is bit `i`).
pub fn fragments_run() -> (u64, u64) {
    (FRAGMENTS.load(Ordering::Relaxed), CORES.load(Ordering::Relaxed))
}

/// Leaf fragments this node ran for a coordinator on another node.
static FROM_OTHER_NODES: AtomicU64 = AtomicU64::new(0);

/// The leaf fragments this node ran since it started for a statement whose coordinator is another node
/// (`serverStatus.sql.fragmentsFromOtherNodes`): what a leaf placed here from elsewhere leaves behind, however short it
/// ran, where `serverStatus.sql.fragments` counts only those running when asked.
pub fn fragments_from_other_nodes() -> u64 {
    FROM_OTHER_NODES.load(Ordering::Relaxed)
}

/// How long a leaf fragment on this node's replica for another node's coordinator waits before it sends its end, once
/// it gave every batch, in milliseconds: 0 (none) unless a test sets it ([`hold_replica_leaves`]).
static HOLD_REPLICA_MS: AtomicU64 = AtomicU64::new(0);
/// The leaves [`hold_replica_leaves`] held since the node started.
static HELD_REPLICA_LEAVES: AtomicU64 = AtomicU64::new(0);

/// Test seam, as `sql_stage::hold_feeding_partitions`: every leaf fragment this node runs on its replica (a statement
/// with a read preference that reads replicas, T074b) for a coordinator on another node waits `hold` once it gave
/// every batch before it sends its end. A test that loses this node meanwhile loses a leaf that has not ended, which
/// its coordinator runs again on another replica at the statement's mark (FR-055), however short the leaf's read.
/// `Duration::ZERO` lets them end at once again.
pub fn hold_replica_leaves(hold: Duration) {
    HOLD_REPLICA_MS.store(u64::try_from(hold.as_millis()).unwrap_or(u64::MAX), Ordering::Relaxed);
}

/// The leaves [`hold_replica_leaves`] held since the node started.
pub fn replica_leaves_held() -> u64 {
    HELD_REPLICA_LEAVES.load(Ordering::Relaxed)
}

/// How long a leaf that ends now waits before its end goes out ([`hold_replica_leaves`]): of a statement on replicas
/// (`replica`), for a coordinator on another node; `None`, at once.
/// `replica` is asked only while a test holds leaves.
fn replica_hold(
    replica: impl FnOnce() -> Option<bool>,
    (coordinator, me): (NodeId, NodeId),
) -> Option<Duration> {
    let ms = HOLD_REPLICA_MS.load(Ordering::Relaxed);
    (ms > 0 && coordinator != me && replica().is_some()).then(|| Duration::from_millis(ms))
}

/// Counts a leaf fragment this node `me` runs for `coordinator` when that is another node.
fn note_leaf_from(coordinator: NodeId, me: NodeId) {
    if coordinator != me {
        FROM_OTHER_NODES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Leaf fragments and keyed-stage partitions running on this node now.
static RUNNING: AtomicU64 = AtomicU64::new(0);

/// The leaf fragments and keyed-stage partitions running on this node now (`serverStatus.sql.fragments`): what a
/// statement that ended, or whose coordinator was lost, must not leave behind.
pub fn fragments_running() -> u64 {
    RUNNING.load(Ordering::Relaxed)
}

/// One fragment or partition counted in [`fragments_running`] while it lives.
pub(crate) struct Running(());

impl Running {
    /// Counts one more running.
    pub(crate) fn start() -> Running {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        Running(())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

fn node() -> Option<NodeHandle> {
    NODE.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The parameters of the native SQL of the node whose fragments this process runs, as `setParameter` left them
/// (FR-028, FR-084): the shares of its group, the budget of its steps, its batches. The defaults before it serves.
pub fn live_params() -> SqlParams {
    node().map_or_else(SqlParams::default, |handle| params_of(&handle))
}

/// The parameters of the native SQL of the node of `handle`.
fn params_of(handle: &NodeHandle) -> SqlParams {
    teseladb_wire::commands::lock(&handle.sessions).params.sql
}

/// The core of this node that holds the start of `frame`'s range, where the fragment runs.
fn core_of(handle: &NodeHandle, frame: &SqlFragment) -> u32 {
    let core = if StageSpec::is_stage(&frame.spec) {
        // A partition of a keyed stage runs on the core the coordinator's cut gave it.
        StageSpec::decode(&frame.spec).map_or(0, |stage| stage.core)
    } else {
        let start =
            FragmentSpec::decode(&frame.spec).map(|spec| spec.scan.start).unwrap_or_default();
        handle.routes.lookup(&start).map_or(0, |entry| u32::from(entry.core))
    };
    if (core as usize) < handle.senders.len() { core } else { 0 }
}

/// Takes an `SqlFragment` from `from`, the coordinator: runs it on its core.
fn open(from: NodeId, frame: SqlFrame) {
    if let Some(held) = HELD.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        held.push((from, frame));
        return;
    }
    let SqlFrame::Fragment(fragment) = frame else { return };
    let Some(handle) = node() else { return };
    let core = core_of(&handle, &fragment);
    let stage = StageSpec::is_stage(&fragment.spec);
    // The node's `sqlShares` as it is now; on a node dedicated to reads the fragments meet no competition on any
    // reactor (FR-082).
    let shares = driver::group_shares(&params_of(&handle), driver::dedicated());
    // The coordinator as this node saw it when its frame came: a loss of it from now on ends the fragment.
    let seen = crate::sql::peers::losses(from);
    let (me, statement, number) = (handle.node, fragment.statement, fragment.fragment);
    // A post fails only once the node's engine stopped: the coordinator then loses its link to this node.
    let _ = wait::post(
        core,
        Box::new(move || {
            let ran = driver::in_sql_group(shares, move || {
                // Made on the shard: the temporary store's handle is let go there.
                let node = FragmentNode::of(&handle);
                if stage {
                    crate::sql_stage::run(handle.node, (from, seen), *fragment, &node);
                } else {
                    run(handle, (from, seen), *fragment, node);
                }
            });
            run_in_background(ran.then_wrapped(move |done: Future<()>| {
                if let Err(e) = done.get() {
                    // Its engine thread could not be made: the coordinator hears it, as a failure another attempt
                    // may not meet, instead of waiting for a fragment that never runs; this node's log says why.
                    crate::log::defer_failure(
                        crate::log::Level::Warn,
                        "A fragment of a SQL statement could not start",
                        &e,
                    );
                    let error = unstarted();
                    sql_exchange::send(me, from, end_frame(statement, number, &error));
                }
                make_ready_future(())
            }));
        }),
    );
}

/// What a leaf fragment or a partition of a keyed stage takes of the node that runs it, as the node has it when the
/// fragment opens: its parameters of the SQL (`sqlStepBudgetMicros`, `sqlStatementMemoryLimitBytes`), its temporary
/// store and the limits of its statements' memory (FR-034, FR-035, FR-038). Before, the fragments ran with the
/// parameters' defaults and an account without limit outside the shard's share.
#[derive(Debug, Clone)]
pub struct FragmentNode {
    /// The node's parameters of the SQL.
    pub params: SqlParams,
    /// The node's temporary store and limits of memory.
    pub node: crate::sql::statement::NodeSql,
}

impl FragmentNode {
    /// What the node of `handle` gives now.
    #[must_use]
    pub fn of(handle: &NodeHandle) -> FragmentNode {
        let sessions = teseladb_wire::commands::lock(&handle.sessions);
        FragmentNode {
            params: sessions.params.sql,
            node: crate::sql::statement::NodeSql::of(
                &sessions.spill,
                sessions.params.operation_memory,
            ),
        }
    }

    /// The units of work of one step of the fragment's operators.
    #[must_use]
    pub fn units(&self) -> u64 {
        StepOptions::of(&self.params).units()
    }

    /// How long one step may last before it counts over budget (`sqlStepBudgetMicros`).
    #[must_use]
    pub fn budget(&self) -> Duration {
        StepOptions::of(&self.params).budget
    }

    /// The node's temporary store, which the fragment's operators spill to; `None` for a node without a data
    /// directory.
    #[must_use]
    pub fn temp(&self) -> Option<Arc<TempStore>> {
        self.node.temp.clone()
    }

    /// The environment of the fragment, on the shard that runs it: its account in this shard's share.
    #[must_use]
    pub fn env(&self, functions: FunctionEnv, rows: usize) -> StatementEnv {
        let memory = crate::sql::memory::account(self.node.per_operation, self.node.share_ceiling);
        driver::fragment_env(functions, rows, &self.params, memory)
    }

    /// `env` with this node's limits, on the shard that runs the fragment: its account in this shard's share and the
    /// node's `sqlStatementMemoryLimitBytes` for each operator (FR-034, FR-038).
    #[must_use]
    pub fn bound(&self, env: StatementEnv) -> StatementEnv {
        let memory = crate::sql::memory::account(self.node.per_operation, self.node.share_ceiling);
        let mut env = env.with_operator_memory_limit(self.params.operator_memory_limit(&memory));
        env.memory = memory;
        env
    }
}

/// The error of a fragment whose engine thread could not be made: `HostUnreachable` (6), one the coordinator runs again.
fn unstarted() -> SqlError {
    coded(6, "HostUnreachable", "the node could not start an engine thread for the fragment")
}

/// Runs the fragment `frame` that `coordinator` opened, to its end, or until this node loses its link to the
/// coordinator, which had been lost `seen` times when the frame came.
fn run(
    handle: NodeHandle,
    (coordinator, seen): (NodeId, u64),
    frame: SqlFragment,
    node: FragmentNode,
) {
    let me = handle.node;
    let (statement, fragment) = (frame.statement, frame.fragment);
    let Ok(mut inbox) = Inbox::open() else { return };
    inbox.listen(Endpoint::Fragment { statement, fragment });
    inbox.listen(Endpoint::Sender { statement, exchange: frame.exchange, sender: fragment });
    // A statement that ended while this fragment was being opened (a `LIMIT` met, a kill, an error) sent its end
    // before the fragment listened, and dropped its credit: run, it would wait for credit for good.
    if sql_exchange::has_ended(statement) {
        return;
    }
    let _running = Running::start();
    FRAGMENTS.fetch_add(1, Ordering::Relaxed);
    note_leaf_from(coordinator, me);
    if let Some(core) = wait::this_shard().filter(|&core| core < 64) {
        CORES.fetch_or(1 << core, Ordering::Relaxed);
    }
    // The operators of the fragment spill to the node's temporary store through this shard's disk executor (FR-035);
    // a node without a data directory has none and spills to memory.
    let units = node.units();
    let store = match FragmentStore::on_shard(node.temp()) {
        Ok(store) => store,
        Err(message) => {
            let error = SqlError::Internal(message);
            sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
            return;
        }
    };
    let mut host = NodeHost::new(handle, Some(inbox.piece_post()), node);
    host.peers.watch_from(coordinator, seen);
    // A test that loses this node in the middle of a statement on replicas holds the leaf's end (test seam).
    let replica = || FragmentSpec::decode(&frame.spec).ok().and_then(|spec| spec.statement.replica);
    let hold = replica_hold(replica, (coordinator, me));
    let mut run = match FragmentRun::open(coordinator, frame, &mut host) {
        Ok(run) => run.with_spill(Box::new(store)),
        Err(error) => {
            sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
            return;
        }
    };
    let env =
        host.env.take().unwrap_or_else(|| StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX)));
    loop {
        let mut out = Vec::new();
        let progress = run.step(&mut host, &env, units, &mut out);
        let ended = matches!(progress, Progress::Ended(_));
        if ended && let Some(hold) = hold {
            // Its last frames and its end wait: the leaf is still running if its node is lost meanwhile.
            HELD_REPLICA_LEAVES.fetch_add(1, Ordering::Relaxed);
            wait::sleep(hold);
        }
        for (to, frame) in out {
            sql_exchange::send(me, to, frame);
        }
        if ended {
            return;
        }
        let mut heard = false;
        while let Some((_, frame)) = inbox.try_recv() {
            heard = true;
            if let Err(error) = run.on_frame(&frame) {
                sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
                return;
            }
        }
        // Frames for the fragment were dropped (its credits, its filters, its end): it ends and says why.
        if inbox.overflowed() {
            let error = sql_exchange::mailbox_overflow();
            sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
            return;
        }
        while let Some(out) = inbox.try_piece() {
            heard = true;
            run.on_piece(if host.copies_away() { on_shard(out) } else { out });
        }
        if progress == Progress::Waiting && !heard {
            if let Some((_, frame)) = inbox.recv_until(Instant::now() + WAIT)
                && let Err(error) = run.on_frame(&frame)
            {
                sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
                return;
            }
        } else {
            wait::yield_if_asked();
        }
    }
}

fn coded(code: i32, name: &'static str, message: impl Into<String>) -> SqlError {
    SqlError::External(Box::new(CodedError {
        code,
        name,
        message: message.into(),
        retryable: false,
    }))
}

pub(crate) fn from_command(error: CommandError) -> SqlError {
    coded(error.code.code, error.code.name, error.errmsg)
}

/// The functions, the configuration and the environment of the statement a fragment of `spec` runs for, with
/// batches of `rows` rows: what [`NodeHost::admit`] sets for the fragment and what a thread that reads one of its
/// pieces away builds again.
fn statement_tools(
    spec: &FragmentSpec,
    rows: usize,
) -> Result<(NodeFunctions, Rc<ConfigOptions>, StatementEnv)> {
    let statement = &spec.statement;
    let instant = DateTime::from_timestamp_micros(statement.now_micros)
        .unwrap_or_else(|| DateTime::from_timestamp_nanos(0));
    let functions = FunctionEnv::new(instant, statement.seed, statement.zone.clone());
    let node = node_functions().with_functions(functions.seeded_functions());
    let mut config = ConfigOptions::default();
    functions.configure(&mut config)?;
    let env = StatementEnv::with_functions(functions, MemoryAccount::new(usize::MAX))
        .with_batch_rows(rows.max(1));
    Ok((node, Rc::new(config), env))
}

/// Pieces of fragments read where their fragment runs, by a reactor that took them from the node's queue, and by a
/// fold thread, since the process started (FR-045).
static PIECES_HERE: AtomicU64 = AtomicU64::new(0);
static PIECES_ON_REACTORS: AtomicU64 = AtomicU64::new(0);
static PIECES_ON_FOLD_THREADS: AtomicU64 = AtomicU64::new(0);

/// The pieces of fragments this node read since it started: where their fragment runs, by a reactor that took them
/// from the node's common queue, and by a fold thread (025 FR-045, 012 FR-037 and FR-039).
pub fn pieces_read() -> (u64, u64, u64) {
    (
        PIECES_HERE.load(Ordering::Relaxed),
        PIECES_ON_REACTORS.load(Ordering::Relaxed),
        PIECES_ON_FOLD_THREADS.load(Ordering::Relaxed),
    )
}

/// Pieces read away from their fragment (FR-045) on this node's replicas, for a statement whose read preference reads
/// replicas (T074b), and on the leaders, since the process started.
static PIECES_AWAY_ON_REPLICAS: AtomicU64 = AtomicU64::new(0);
static PIECES_AWAY_ON_LEADERS: AtomicU64 = AtomicU64::new(0);

/// The pieces this node read away from their fragment, on a reactor or a fold thread, since it started (FR-045): from
/// its replicas, as a statement whose read preference reads replicas asks (T074b), and from the leaders
/// (`serverStatus.sql.piecesAway`).
pub fn pieces_away_by_source() -> (u64, u64) {
    (
        PIECES_AWAY_ON_REPLICAS.load(Ordering::Relaxed),
        PIECES_AWAY_ON_LEADERS.load(Ordering::Relaxed),
    )
}

/// A piece of a fragment in the node's common queue (FR-045): the piece, where what it reads goes, and whether its
/// fragment ended.
struct AwayJob {
    piece: AwayPiece,
    post: PiecePost,
    stop: Arc<AtomicBool>,
}

/// The scan of a piece with the dynamic filters on its columns applied to each batch it reads (025 FR-052).
#[derive(Debug)]
struct EarlyFiltered {
    /// The range's scan, and with released windows the scan of their files after it (`crate::sql_released`).
    scan: Box<dyn Operator>,
    filters: Vec<DynamicFilter>,
    /// For a piece read where its fragment runs: the fragment's filters as they come, which it takes at its next step.
    live: Option<pieces::LivePiece>,
}

/// What a fragment needs of this node.
struct NodeHost {
    /// The node: its routes and the views its cores publish, to cut a range into pieces.
    handle: NodeHandle,
    backend: ServerBackend,
    functions: NodeFunctions,
    config: Rc<ConfigOptions>,
    env: Option<StatementEnv>,
    /// Where the pieces read away send what they read: the fragment's mailbox; `None`, every piece is read here.
    post: Option<PiecePost>,
    /// Set when the fragment ends: its pieces still in the queue or being read away stop.
    stop: Arc<AtomicBool>,
    /// What the fragment takes of the node: its parameters and limits of memory.
    node: FragmentNode,
    /// The coordinator as this node saw it when the fragment came: a loss of the link to it since ends the fragment.
    peers: crate::sql::peers::Watch,
    /// Whether the fragment searches the vector index of its range (026 FR-053): it reads its range as one piece, here.
    vector: bool,
    /// The statement's deadline, Unix milliseconds: the most the search of a vector index waits for its segments.
    deadline_ms: u64,
}

impl Drop for NodeHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// How a piece of a fragment is read, wherever it is read: where its fragment runs ([`NodeHost::piece_plan`]) or away
/// from it, on a reactor or a fold thread ([`plan_away`]). Both read it the same way, so a piece that leaves its
/// fragment's core reads what it would have read there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PieceRead {
    /// The statement's mark, exactly, without a window of uncertainty (FR-023); none when no mark was given.
    mark: Option<teseladb_txn::causal::ReadMark>,
    /// Whether a range whose view applied the mark serves the piece on the thread that reads it (025 FR-023, FR-045).
    view: bool,
    /// Of a statement whose read preference reads replicas (T074b): this node's replica, and whether the range's
    /// leader may serve the mark when the replica cannot (never under `secondary`). `None`: the leaders.
    replica: Option<bool>,
}

/// Reads the documents of one piece of a range through the node's scan, a batch of the statement's rows a step.
struct RangeReader {
    backend: ServerBackend,
    schema: SchemaRef,
    next: Option<Vec<u8>>,
    end: Vec<u8>,
    rows: usize,
    /// The database and the collection it reads, which the values that do not fit their column count under
    /// (`teseladb_sql_schema_mismatches_total{db,collection}`).
    table: (String, String),
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_sqlexec::fragment::StatementSpec;

    use super::*;

    #[test]
    fn a_leaf_run_for_another_node_s_statement_is_counted_and_one_of_this_node_is_not() {
        // The counter is the process's: other tests may add to it meanwhile, never take from it.
        let before = fragments_from_other_nodes();
        note_leaf_from(NodeId(2), NodeId(1));
        let after = fragments_from_other_nodes();
        assert!(after > before, "{before} -> {after}");
        // Of this node's own statement: not counted. Other tests of this binary run no fragments for another node,
        // so the counter stays where it was.
        note_leaf_from(NodeId(1), NodeId(1));
        assert_eq!(fragments_from_other_nodes(), after);
    }

    #[test]
    fn only_a_replica_leaf_for_another_node_waits_and_only_while_a_test_holds_them() {
        let (other, here) = ((NodeId(2), NodeId(1)), (NodeId(1), NodeId(1)));
        // Nothing held: the leaf's spec is not even read.
        assert_eq!(replica_hold(|| panic!("not asked"), other), None);
        hold_replica_leaves(Duration::from_millis(250));
        let wait = Some(Duration::from_millis(250));
        assert_eq!(replica_hold(|| Some(false), other), wait, "secondary");
        assert_eq!(replica_hold(|| Some(true), other), wait, "secondaryPreferred or nearest");
        assert_eq!(replica_hold(|| None, other), None, "on the leaders");
        assert_eq!(replica_hold(|| Some(false), here), None, "this node's own statement");
        hold_replica_leaves(Duration::ZERO);
        assert_eq!(replica_hold(|| Some(false), other), None);
    }

    #[test]
    fn a_piece_read_away_from_its_fragment_reads_the_replica_its_statement_reads() {
        let mark = Hlc { physical: 1_700_000_000_000, logical: 3 };
        let exact =
            Some(teseladb_txn::causal::ReadMark { at: mark, learned: false, uncertain_to: None });
        // `secondary`: this node's replica, never the leader; `secondaryPreferred`: the leader when it cannot.
        for replica in [Some(false), Some(true)] {
            let statement = StatementSpec { replica, ..StatementSpec::default() };
            assert_eq!(
                PieceRead::of(mark, &statement),
                PieceRead { mark: exact, view: true, replica },
                "{replica:?}"
            );
        }
        // On the leaders, from the views that applied the mark.
        let read = PieceRead::of(mark, &StatementSpec::default());
        assert_eq!(read, PieceRead { mark: exact, view: true, replica: None });
        // Without a mark, each range is read as of its latest write.
        assert_eq!(
            PieceRead::of(Hlc { physical: 0, logical: 0 }, &StatementSpec::default()).mark,
            None
        );
    }
}
