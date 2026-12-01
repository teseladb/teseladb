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
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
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
        let limit = usize::try_from(self.params.statement_memory_bytes).unwrap_or(usize::MAX);
        let mut env = env.with_operator_memory_limit(limit);
        env.memory = crate::sql::memory::account(self.node.per_operation, self.node.share_ceiling);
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
        for (to, frame) in out {
            sql_exchange::send(me, to, frame);
        }
        if let Progress::Ended(_) = progress {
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

impl AwayJob {
    /// Taken by the puller of a free reactor: the piece is read on that reactor in an engine thread of the SQL's
    /// scheduling group (FR-028), which gives way between steps, with batches of the fragment's rows (FR-029), so
    /// the puller goes on to the next piece of the queue at once.
    fn on_reactor(self, h: NodeHandle, seed: u64) {
        // The node's `sqlShares` as it is now, as its own fragments take it.
        let shares = driver::group_shares(&params_of(&h), driver::dedicated());
        run_in_background(driver::in_sql_group(shares, move || {
            PIECES_ON_REACTORS.fetch_add(1, Ordering::Relaxed);
            let rows = usize::try_from(self.piece_rows()).unwrap_or(1);
            self.read(ServerBackend::new(h, seed), rows);
        }));
    }

    /// Taken by a fold thread: batches of 8,192 rows when the client set no `sqlBatchRows`, and its number when it set
    /// one (FR-029).
    fn on_fold_thread(self, backend: &mut ServerBackend) {
        PIECES_ON_FOLD_THREADS.fetch_add(1, Ordering::Relaxed);
        let client =
            FragmentSpec::decode(&self.piece.spec).ok().and_then(|spec| spec.client_batch_rows);
        let rows = crate::sql::pieces::fold_thread_rows(client);
        let backend = backend.fresh();
        self.read(backend, rows);
    }

    /// The rows of the fragment's batches, from its specification; 1 when it is not one (its read then fails).
    fn piece_rows(&self) -> u32 {
        FragmentSpec::decode(&self.piece.spec).map_or(1, |spec| spec.batch_rows)
    }

    /// Reads the piece at its mark with `backend`, a batch of `rows` rows a step, into its fragment's mailbox.
    fn read(self, backend: ServerBackend, rows: usize) {
        let AwayJob { piece, post, stop } = self;
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let (spec, root, schema, env) = match plan_away(&piece, backend, rows) {
            Ok(plan) => plan,
            Err(error) => {
                post.post(piece_failed(piece.number, &error));
                return;
            }
        };
        let units = StepOptions::of(&live_params()).units();
        read_away(
            &piece,
            &spec,
            root,
            schema,
            &env,
            units,
            &|| stop.load(Ordering::Relaxed),
            &mut || wait::yield_if_asked(),
            &mut |out| post.post(out),
        );
    }
}

/// The specification of `piece`'s fragment, the operators that read the piece at its mark with `backend` in batches
/// of `rows` rows, their output schema and the statement's environment.
fn plan_away(
    piece: &AwayPiece,
    mut backend: ServerBackend,
    rows: usize,
) -> Result<(FragmentSpec, Node, SchemaRef, StatementEnv)> {
    let spec = FragmentSpec::decode(&piece.spec)?;
    let (functions, config, env) = statement_tools(&spec, rows)?;
    // As where its fragment runs: at its mark, from the view that applied it, or from this node's replica for a
    // statement whose read preference reads replicas (FR-023, FR-045, T074b).
    let read = PieceRead::of(piece.mark, &spec.statement);
    read.apply(&mut backend);
    let source =
        if read.replica.is_some() { &PIECES_AWAY_ON_REPLICAS } else { &PIECES_AWAY_ON_LEADERS };
    source.fetch_add(1, Ordering::Relaxed);
    if let Some((root, schema)) =
        statistics_piece(&mut backend, &spec, &piece.span, piece.mark, (&functions, &config))
    {
        return Ok((spec, root, schema, env));
    }
    // The dynamic filters known when the piece left its fragment (025 FR-052).
    let reader = piece_reader(backend, &spec, &piece.span, &piece.filters, rows)?;
    let (root, schema) = fragment_operators(&spec, Node::leaf(reader), &functions, &config)?;
    Ok((spec, root, schema, env))
}

/// The reader of `span` of the collection of `spec` with `backend`, at the mark `backend` reads at, a batch of `rows`
/// rows a step (025 FR-052). Its scan evaluates the dynamic filters `filters` that are on its columns
/// ([`DynamicFilter::on_scan`]) where it reads the documents, on their stored bytes, and passes over the blocks whose
/// zone maps fall outside them, which count in `teseladb_sql_blocks_total{kind="pruned"}`; it drops the rows they
/// rule out before the fragment's operators see them. A fragment that reads no column (a `count(*)`) reads the
/// documents alone, as they come.
fn piece_reader(
    mut backend: ServerBackend,
    spec: &FragmentSpec,
    span: &KeySpan,
    filters: &[DynamicFilter],
    rows: usize,
) -> Result<Box<dyn Operator>> {
    let schema = read_schema(spec)?;
    let table = table_of(spec);
    let statistics = archive_statistics_of(spec, &schema, backend.sql_read_mark().is_some())
        .filter(|_| filters.is_empty());
    if schema.fields().is_empty() {
        // A range whose collection released windows: its local side, then the files the read takes (025 FR-064).
        // No column is read, so no filter rules out a file.
        if let Some(mut plan) = crate::sql_released::archive_plan(&mut backend, spec, span, None)? {
            // A count: the local part from the blocks of the range when they can give it (025 T240).
            let local = statistics
                .as_ref()
                .and_then(|_| plan.local_statistics(&mut backend, span, &schema));
            let read = Box::new(plan.local_count(backend, Rc::clone(&schema), span, rows));
            return Ok(match (local, statistics) {
                (Some(local), Some(stats)) => {
                    let fallback = plan.clone().union(read, &schema, None, Some(stats.clone()));
                    plan.statistics_first(local, &schema, stats, fallback)
                }
                (_, statistics) => plan.union(read, &schema, None, statistics),
            });
        }
        let (next, end) = (Some(span.start.clone()), span.end.clone());
        return Ok(Box::new(RangeReader { backend, schema, next, end, rows, table }));
    }
    let early: Vec<DynamicFilter> = filters.iter().filter_map(|f| f.on_scan(spec)).collect();
    // Rows that stand for row groups or blocks answered from their statistics are no rows a dynamic filter may drop.
    let statistics = statistics.filter(|_| early.is_empty() && filters.is_empty());
    let mut parts: Vec<Value> =
        early.iter().filter_map(|f| f.prefilter(&schema)).map(Value::from).collect();
    let prefilter = match parts.len() {
        0 => None,
        1 => match parts.pop() {
            Some(Value::Document(doc)) => Some(doc),
            _ => None,
        },
        _ => Some(Document::new().with("$and", parts)),
    };
    // The filter compares the stored fields by their numbers in the collection's dictionary (003 FR-022).
    let fields = match &prefilter {
        Some(_) => {
            documents_of(&mut backend, spec).and_then(|((_, id), _)| backend.field_numbers(id))
        }
        None => None,
    };
    let mut request = ScanRequest {
        fields: schema.fields().iter().map(|field| field.name().clone()).collect(),
        // The column blocks of the piece come whole, under its dynamic filters too: their zone maps rule out the
        // blocks outside them, and `EarlyFiltered` drops the rows of the others they rule out (025 FR-052).
        columns_serve: columns_serve(&schema),
        limit: None,
        prefilter,
        pipeline: None,
        unpack: None,
    };
    // The files are pruned by the same filter and by the fragment's own (025 FR-067), before any is opened; the rows
    // it lets through are filtered again below and by the fragment's operators.
    let archive_prefilter = {
        let own =
            spec.filter.as_ref().and_then(|f| teseladb_sql::source::fragment_prefilter(&schema, f));
        match (request.prefilter.clone(), own) {
            (Some(a), Some(b)) => {
                Some(Document::new().with("$and", vec![Value::from(a), Value::from(b)]))
            }
            (a, b) => a.or(b),
        }
    };
    let mut archive =
        crate::sql_released::archive_plan(&mut backend, spec, span, archive_prefilter.as_ref())?;
    // `min` and `max` without a filter: the local part from the blocks of the range when they can give them.
    let local_statistics = match (&archive, &statistics, &archive_prefilter) {
        (Some(plan), Some(_), None) => plan.local_statistics(&mut backend, span, &schema),
        _ => None,
    };
    let reader: Rc<RefCell<dyn TableRead>> = match &mut archive {
        Some(plan) => Rc::new(RefCell::new(plan.local_read(backend))),
        None => Rc::new(RefCell::new(BackendRead(backend))),
    };
    let projection: Vec<usize> = (0..schema.fields().len()).collect();
    let spans = vec![(span.start.clone(), span.end.clone())];
    let open = |request: &ScanRequest, fields| {
        let reader = Rc::clone(&reader);
        TableScan::new(
            reader,
            Rc::clone(&schema),
            &projection,
            request,
            spans.clone(),
            ReadConcern::Local,
            fields,
        )
    };
    let scan = match open(&request, fields.clone()) {
        Ok(scan) => scan,
        // A query filter the stored documents cannot take: the scan reads without it, and the filters drop the rows.
        Err(_) if request.prefilter.is_some() => {
            request.prefilter = None;
            open(&request, fields).map_err(from_command)?
        }
        Err(error) => return Err(from_command(error)),
    };
    let scan: Box<dyn Operator> = Box::new(scan.of_table(&table.0, &table.1));
    let scan = match (archive, local_statistics, statistics) {
        (Some(plan), Some(local), Some(stats)) => {
            let fallback = plan.clone().union(scan, &schema, None, Some(stats.clone()));
            plan.statistics_first(local, &schema, stats, fallback)
        }
        (Some(plan), _, statistics) => plan.union(scan, &schema, archive_prefilter, statistics),
        (None, _, _) => scan,
    };
    Ok(Box::new(EarlyFiltered { scan, filters: early }))
}

/// What the row groups of the released files a fragment of `spec` reads may give from their statistics (025 T240):
/// for a fragment its coordinator lets answer so ([`teseladb_sqlexec::statistics::archive_statistics`]), at a mark,
/// on the leaders; the columns of `schema`, the columns it reads, are those of its `min` and `max`, or none for a
/// count. `None`: every row group the read takes is read.
fn archive_statistics_of(
    spec: &FragmentSpec,
    schema: &SchemaRef,
    at_mark: bool,
) -> Option<teseladb_sql::archive::ArchiveStatistics> {
    if !at_mark || spec.statement.replica.is_some() {
        return None;
    }
    let shape = teseladb_sqlexec::statistics::archive_statistics(spec)?;
    let columns = shape.columns();
    let fits = schema.fields().iter().all(|field| columns.contains(field.name()));
    fits.then(|| teseladb_sql::archive::ArchiveStatistics {
        columns,
        ..teseladb_sql::archive::ArchiveStatistics::default()
    })
}

/// Whether column blocks can give every column of `schema`, the columns a fragment reads, as a statement's scan asks
/// for them (`teseladb_sql::source::scan_request`): no whole document, no array and no subdocument (a fragment reads
/// top-level fields by name). A block that still lacks one is read again as its documents.
fn columns_serve(schema: &teseladb_columns::datatypes::Schema) -> bool {
    use teseladb_columns::datatypes::DataType;
    schema.fields().iter().all(|field| {
        field.name() != teseladb_sql::schema::DOC_COLUMN
            && !matches!(field.data_type(), DataType::Struct(_) | DataType::List(_))
    })
}

/// The scan of a piece with the dynamic filters on its columns applied to each batch it reads (025 FR-052).
#[derive(Debug)]
struct EarlyFiltered {
    /// The range's scan, and with released windows the scan of their files after it (`crate::sql_released`).
    scan: Box<dyn Operator>,
    filters: Vec<DynamicFilter>,
}

impl Operator for EarlyFiltered {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        match self.scan.step(budget, input, env) {
            Step::Output(batch) => {
                match self.filters.iter().try_fold(batch, |batch, filter| filter.apply(&batch)) {
                    // Every row of the batch ruled out: the scan goes on at the next step.
                    Ok(batch) if batch.num_rows() == 0 => Step::Yield,
                    Ok(batch) => Step::Output(batch),
                    Err(error) => Step::Failed(error),
                }
            }
            other => other,
        }
    }

    fn schema(&self) -> SchemaRef {
        self.scan.schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }

    fn blocks_pruned(&self) -> u64 {
        self.scan.blocks_pruned()
    }

    fn files_pruned(&self) -> u64 {
        self.scan.files_pruned()
    }
}

/// The collection of `spec` and the keys of its documents, from this node's catalogue.
#[expect(
    clippy::type_complexity,
    reason = "the collection's ids and its document span, used together once"
)]
fn documents_of(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
) -> Option<((u32, u32), (Vec<u8>, Vec<u8>))> {
    let (db, coll) = spec.scan.collection.split_once('.')?;
    let ns = Namespace { db: db.to_owned(), coll: coll.to_owned() };
    let entry = backend.collection(&ns).ok()??;
    Some(((entry.tenant, entry.id), teseladb_wire::commands::query::documents_of(&entry)))
}

/// The count of `piece` at `mark` from its range's statistics (025, `teseladb_sqlexec::statistics`): when the
/// coordinator lets the fragment answer so, it only counts its rows, it reads the leaders at a mark, and the view of
/// the piece's range on this node holds the count of the piece exactly at `mark`. `None`: the piece is read.
fn piece_count(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
) -> Option<u64> {
    if !(spec.statistics && counts_only(spec))
        || !mark_is_set(mark)
        || spec.statement.replica.is_some()
    {
        return None;
    }
    let (coll, (start, end)) = documents_of(backend, spec)?;
    let span = (piece.start.as_slice(), piece.end.as_slice());
    backend.range_count_at(coll, (span, (start.as_slice(), end.as_slice())), mark)
}

/// The operators of `piece` answered from the count of its range ([`piece_count`]): one batch of the states of the
/// counts, of the fragment's output schema, which it gives with them. `None`: the piece is read.
fn counted_piece(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
    (functions, config): (&NodeFunctions, &Rc<ConfigOptions>),
) -> Option<(Node, SchemaRef)> {
    let rows = piece_count(backend, spec, piece, mark)?;
    let empty = Node::leaf(Box::new(BatchSource::new(read_schema(spec).ok()?, Vec::new())));
    let schema = fragment_operators(spec, empty, functions, config).ok()?.1;
    let batch = count_states(&schema, rows).ok()?;
    crate::backend::note_counted_at_mark();
    let source = BatchSource::new(Rc::clone(&schema), vec![batch]);
    Some((Node::leaf(Box::new(source)), schema))
}

/// The operators of `piece` answered from the bounds of its column blocks (025, `min` and `max` without a filter,
/// `teseladb_sqlexec::statistics::bounds_only`): one batch of the states of the aggregates, each the least or the
/// greatest value its column takes in the piece at `mark`, when the coordinator lets the fragment answer so, it reads
/// the leaders at a mark, every column block of the piece the scan takes whole at `mark` keeps the bounds of the
/// column's field (the documents outside them count by their values), and the column's type can be read from them.
/// `None`: the piece is read.
fn bounded_piece(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
    (functions, config): (&NodeFunctions, &Rc<ConfigOptions>),
) -> Option<(Node, SchemaRef)> {
    if !spec.statistics || !mark_is_set(mark) || spec.statement.replica.is_some() {
        return None;
    }
    let bounds = bounds_only(spec)?;
    let ((_, collection), _) = documents_of(backend, spec)?;
    let read = read_schema(spec).ok()?;
    let span = (piece.start.as_slice(), piece.end.as_slice());
    // Each column's bounds are read once, whatever the aggregates over it.
    let mut columns: Vec<(String, (ArrayRef, ArrayRef))> = Vec::new();
    let mut values = Vec::with_capacity(bounds.len());
    for b in &bounds {
        if !columns.iter().any(|(c, _)| *c == b.column) {
            let field = read.field_with_name(&b.column).ok()?;
            let kept = backend.range_bounds_at(collection, span, &b.column, mark)?;
            let pair = teseladb_sql::source::bounds::min_max(field.data_type(), &kept)?;
            columns.push((b.column.clone(), pair));
        }
        let (_, (lo, hi)) = columns.iter().find(|(c, _)| *c == b.column)?;
        values.push(Rc::clone(if b.greatest { hi } else { lo }));
    }
    let empty = Node::leaf(Box::new(BatchSource::new(Rc::clone(&read), Vec::new())));
    let schema = fragment_operators(spec, empty, functions, config).ok()?.1;
    let batch = bound_states(&schema, values).ok()?;
    crate::backend::note_bounded_at_mark();
    let source = BatchSource::new(Rc::clone(&schema), vec![batch]);
    Some((Node::leaf(Box::new(source)), schema))
}

/// The operators of `piece` answered from statistics: its count ([`counted_piece`]) or its bounds
/// ([`bounded_piece`]). `None`: the piece is read.
fn statistics_piece(
    backend: &mut ServerBackend,
    spec: &FragmentSpec,
    piece: &KeySpan,
    mark: Hlc,
    tools: (&NodeFunctions, &Rc<ConfigOptions>),
) -> Option<(Node, SchemaRef)> {
    if !from_statistics(spec) {
        return None;
    }
    counted_piece(backend, spec, piece, mark, tools)
        .or_else(|| bounded_piece(backend, spec, piece, mark, tools))
}

/// `out` in the memory of the fragment's shard: rows a fold thread read were reserved off the shards, and a batch is
/// freed where it was reserved (FR-036), so the fragment sends a copy and the thread's bytes are freed here, at once.
fn on_shard(out: PieceOut) -> PieceOut {
    match out {
        PieceOut::Rows { piece, partition, bytes } => {
            PieceOut::Rows { piece, partition, bytes: bytes.as_slice().to_vec() }
        }
        other => other,
    }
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
}

impl Drop for NodeHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl NodeHost {
    fn new(handle: NodeHandle, post: Option<PiecePost>, node: FragmentNode) -> Self {
        let seed = handle.node.0;
        Self {
            handle: handle.clone(),
            backend: ServerBackend::new(handle, seed),
            functions: node_functions(),
            config: Rc::new(ConfigOptions::default()),
            env: None,
            post,
            stop: Arc::new(AtomicBool::new(false)),
            node,
            peers: crate::sql::peers::Watch::default(),
        }
    }

    /// A seed for the backend of a piece read on another reactor.
    fn backend_seed(&mut self) -> u64 {
        teseladb_wire::commands::Backend::random(&mut self.backend)
    }

    /// Whether what its pieces read away comes from fold threads, whose rows are copied onto the fragment's shard.
    fn copies_away(&self) -> bool {
        self.handle.folds.is_some()
    }

    /// The rows of the batches of the fragment `spec` here (FR-029, FR-082): on a node dedicated to reads, this node's
    /// `sqlBatchRows` or 8,192; elsewhere the coordinator's.
    fn batch_rows(&self, spec: &FragmentSpec) -> usize {
        let dedicated = driver::dedicated();
        if !dedicated {
            return driver::leaf_batch_rows(spec.batch_rows, &self.node.params, false);
        }
        driver::leaf_batch_rows(spec.batch_rows, &self.node.params, true)
    }

    /// Whether `user` may `find` on `ns`, with this node's users and roles.
    fn authorize(&mut self, user: &UserName, ns: &Namespace) -> Result<()> {
        let roles =
            self.backend.user(user).map_err(from_command)?.map(|u| u.roles).unwrap_or_default();
        let privileges =
            Graph::new(&mut self.backend).inherit(&roles, None).map_err(from_command)?.privileges;
        if authz::allows(&privileges, &Target::collection(&ns.db, &ns.coll), ActionType::Find) {
            Ok(())
        } else {
            Err(coded(
                13,
                "Unauthorized",
                format!("not authorized on {} to read {}", ns.db, ns.coll),
            ))
        }
    }
}

impl FragmentHost for NodeHost {
    fn admit(&mut self, frame: &SqlFragment, spec: &FragmentSpec) -> Result<()> {
        let (db, coll) =
            spec.scan.collection.split_once('.').ok_or_else(|| {
                SqlError::Plan("a fragment's collection without its database".into())
            })?;
        let ns = Namespace { db: db.to_owned(), coll: coll.to_owned() };
        let entry = self.backend.collection(&ns).map_err(from_command)?.ok_or_else(|| {
            coded(26, "NamespaceNotFound", format!("table '{}' not found", spec.scan.collection))
        })?;
        // The keys the fragment reads are the collection's documents (of one of its partitions): the user is
        // authorized below on the collection the specification names, and a span of other keys would read another
        // collection's documents, or its indexes, under that authorization.
        let (first, past) = teseladb_wire::commands::query::documents_of(&entry);
        let spans = teseladb_wire::commands::partition_spans(&mut self.backend, &first, &past)
            .unwrap_or_else(|| vec![(first, past)]);
        let (start, end) = (&spec.scan.start, &spec.scan.end);
        if !spans.iter().any(|(first, past)| span_within(start, end, first, past)) {
            return Err(coded(
                13,
                "Unauthorized",
                format!("a fragment of {} reads keys that are not its documents", ns.coll),
            ));
        }
        if spec.scan.schema_version > 0 {
            let kept = self
                .backend
                .sql_schema(entry.id)
                .map(|schema| i64::try_from(schema.version).unwrap_or(i64::MAX));
            if kept != Some(spec.scan.schema_version) {
                return Err(not_supported(format!(
                    "the schema of {} is not at the version {} the statement was planned with",
                    spec.scan.collection, spec.scan.schema_version
                )));
            }
        }
        if !frame.user.is_empty() {
            let user = UserName { user: frame.user.clone(), db: frame.auth_db.clone() };
            self.authorize(&user, &ns)?;
        }
        // On a node dedicated to reads its own batch rows (lane L, T200); elsewhere the coordinator's.
        let rows = self.batch_rows(spec);
        let (functions, config, env) = statement_tools(spec, rows)?;
        self.functions = functions;
        self.config = config;
        spec.check_functions(|name| self.functions.knows(name))?;
        // In the shard's share and with the node's operator limit (FR-034, FR-038).
        self.env = Some(self.node.bound(env));
        self.backend.set_read_mark(read_mark_at(frame.mark));
        Ok(())
    }

    fn send_away(&mut self, piece: AwayPiece) -> std::result::Result<(), AwayPiece> {
        let Some(post) = self.post else { return Err(piece) };
        let reactors = self.handle.senders.len();
        // As the folds: a node told to fold each range on its core (`TESELADB_FOLD_PIECES=0`) or with one reactor
        // and no fold thread reads each piece where its fragment runs.
        if self.handle.folds.is_none() && (self.handle.fold_pieces == 0 || reactors < 2) {
            return Err(piece);
        }
        let seed = self.backend_seed();
        let h = &self.handle;
        let kept = piece.clone();
        let job = AwayJob { piece, post, stop: Arc::clone(&self.stop) };
        let queued = match h.folds.as_ref() {
            Some(pool) => pool
                .submit(Box::new(move |backend: &mut ServerBackend| job.on_fold_thread(backend)))
                .is_ok(),
            None => {
                let h = NodeHandle { folds: None, fold_pieces: 0, ..h.clone() };
                crate::backend::queue_piece(reactors, Box::new(move || job.on_reactor(h, seed)))
                    .is_ok()
            }
        };
        if queued { Ok(()) } else { Err(kept) }
    }

    fn output_schema(&mut self, spec: &FragmentSpec) -> Result<SchemaRef> {
        let empty = Node::leaf(Box::new(BatchSource::new(read_schema(spec)?, Vec::new())));
        Ok(fragment_operators(spec, empty, &self.functions, &self.config)?.1)
    }

    fn pieces(&mut self, spec: &FragmentSpec, mark: Hlc) -> Result<Vec<KeySpan>> {
        // FR-045: by the block bounds of the view of the range that holds the span, when this node's core
        // publishes one; the pieces are cut on the latest LSM version, which bounds the blocks at any mark too.
        let (start, end) = (&spec.scan.start, &spec.scan.end);
        // A fragment whose range gives the count of its span at the mark reads it as one piece, its count (025,
        // `teseladb_sqlexec::statistics`); if the view moves on before the piece is planned, the piece is read whole.
        let whole = KeySpan { start: start.clone(), end: end.clone() };
        if piece_count(&mut self.backend, spec, &whole, mark).is_some() {
            return Ok(vec![whole]);
        }
        let view = self.handle.routes.lookup(start).and_then(|entry| {
            self.handle.views.get(usize::from(entry.core)).and_then(|views| views.get(entry.group))
        });
        Ok(crate::sql::pieces::pieces_of(view.as_deref(), start, end))
    }

    fn piece_plan(
        &mut self,
        spec: &FragmentSpec,
        piece: &KeySpan,
        mark: Hlc,
        filters: &[DynamicFilter],
    ) -> Result<Node> {
        PIECES_HERE.fetch_add(1, Ordering::Relaxed);
        let tools = (&self.functions, &self.config);
        if let Some((root, _)) = statistics_piece(&mut self.backend, spec, piece, mark, tools) {
            return Ok(root);
        }
        let mut backend = self.backend.fresh();
        // The mark the fragment reads at (`sql_fragments::read_mark`), not the frame's: the seam of T083 may move it.
        PieceRead::of(mark, &spec.statement).apply(&mut backend);
        // The dynamic filters the fragment has now: one that came while an earlier piece was read tightens this one
        // (025 FR-052).
        let reader = piece_reader(backend, spec, piece, filters, self.batch_rows(spec))?;
        Ok(fragment_operators(spec, Node::leaf(reader), &self.functions, &self.config)?.0)
    }

    fn is_alive(&self, node: NodeId) -> bool {
        self.peers.is_alive(node)
    }

    fn now_ms(&self) -> u64 {
        crate::clock::wall_ms()
    }
}

/// Whether the coordinator gave a mark to read at; without one each range is read as of its latest write.
fn mark_is_set(mark: Hlc) -> bool {
    mark.physical != 0 || mark.logical != 0
}

/// The read mark of a fragment that reads at `mark`: exactly there, without a window of uncertainty (FR-023); none
/// when the coordinator gave no mark.
fn read_mark_at(mark: Hlc) -> Option<teseladb_txn::causal::ReadMark> {
    mark_is_set(mark).then_some(teseladb_txn::causal::ReadMark {
        at: mark,
        learned: false,
        uncertain_to: None,
    })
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

impl PieceRead {
    /// How a piece of a fragment of `statement` is read at `mark`.
    fn of(mark: Hlc, statement: &teseladb_sqlexec::fragment::StatementSpec) -> PieceRead {
        PieceRead { mark: read_mark_at(mark), view: true, replica: statement.replica }
    }

    /// Sets `backend` to read so.
    fn apply(self, backend: &mut ServerBackend) {
        backend.set_read_mark(self.mark);
        backend.set_view_reads_at_mark(self.view);
        backend.set_replica_reads_at_mark(self.replica);
    }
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

/// The database and the collection of `spec`'s scan, which names it `db.collection`.
fn table_of(spec: &FragmentSpec) -> (String, String) {
    let (database, collection) = spec.scan.collection.split_once('.').unwrap_or(("", ""));
    (database.to_owned(), collection.to_owned())
}

impl std::fmt::Debug for RangeReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangeReader").field("rows", &self.rows).finish_non_exhaustive()
    }
}

impl RangeReader {
    fn read(&mut self, budget: &mut Budget) -> Result<Option<teseladb_sqlexec::operator::Batch>> {
        let Some(next) = self.next.take() else { return Ok(None) };
        let found = self
            .backend
            .scan(&next, &self.end, self.rows, ReadConcern::Local)
            .map_err(from_command)?;
        if found.len() == self.rows
            && let Some((key, _)) = found.last()
        {
            let mut after = key.clone();
            after.push(0);
            self.next = Some(after);
        }
        if found.is_empty() {
            return Ok(None);
        }
        let mut decoder = BatchDecoder::new(Rc::clone(&self.schema), None);
        let mut bytes = 0;
        for (_, document) in &found {
            bytes += document.len();
            decoder.push_row(document).map_err(|e| SqlError::Execution(e.to_string()))?;
        }
        budget.charge(found.len(), bytes);
        let batch = decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
        let (database, collection) = &self.table;
        teseladb_wire::commands::sql::scan::count_mismatches(
            database,
            collection,
            decoder.mismatches(),
        );
        // A fragment of `count(*)` reads no column: its batches are their rows.
        let options = teseladb_columns::record_batch::RecordBatchOptions::new()
            .with_row_count(Some(found.len()));
        Ok(Some(teseladb_columns::record_batch::RecordBatch::try_new_with_options(
            Rc::clone(&self.schema),
            batch.columns().to_vec(),
            &options,
        )?))
    }
}

impl Operator for RangeReader {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        match self.read(budget) {
            Ok(Some(batch)) => Step::Output(batch),
            Ok(None) => Step::Done,
            Err(error) => Step::Failed(error),
        }
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_sqlexec::fragment::StatementSpec;

    use super::*;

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
