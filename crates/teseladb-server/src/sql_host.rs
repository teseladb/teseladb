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
//! The loop steps the fragment, sends what it gives, takes the frames of its endpoints (credits, dynamic filters,
//! its end) and parks the engine thread while it waits for credit. Its inbox listens to the endpoints of its attempt:
//! a retry of the fragment on the same node does not lose its route when the old attempt's inbox goes (task 3).

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_auth::users::UserName;
use teseladb_columns::account::MemoryAccount;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::time::DateTime;
use teseladb_io::engine::wait;
use teseladb_io::peer::{KeySpan, SqlFragment, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_meta::catalog::Namespace;
use teseladb_range::read::ReadConcern;
use teseladb_sql::source::BatchDecoder;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::error::{CodedError, not_supported};
use teseladb_sqlexec::fragment::FragmentSpec;
use teseladb_sqlexec::fragment_expr::{NodeFunctions, node_functions};
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
use teseladb_sqlexec::keyed::StageSpec;
use teseladb_sqlexec::operator::{FunctionEnv, Inputs, Operator, StatementEnv, Step};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_types::NodeId;
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::roles::Graph;
use teseladb_wire::commands::server_params::SqlParams;
use teseladb_wire::error::CommandError;

use crate::backend::{NodeHandle, ServerBackend};
use crate::spill::TempStore;
use crate::sql::driver::{self, StepOptions};
use crate::sql::spill::FragmentStore;
use crate::sql_exchange::{self, Endpoint, Inbox};
use crate::sql_filters::DynamicFilter;
use crate::sql_fragments::{FragmentHost, FragmentRun, Progress, end_frame};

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

fn node() -> Option<NodeHandle> {
    NODE.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
    // The node's `sqlShares` as it is now, as a statement of this node runs with.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a share is a small number of the parameter's range"
    )]
    let shares = teseladb_wire::commands::lock(&handle.sessions).params.sql.shares as f32;
    // A post fails only once the node's engine stopped: the coordinator then sees the node fall (007 liveness).
    let _ = wait::post(
        core,
        Box::new(move || {
            run_in_background(driver::in_sql_group(shares, move || {
                // Made on the shard: the temporary store's handle is let go there.
                let node = FragmentNode::of(&handle);
                if stage {
                    crate::sql_stage::run(handle.node, from, *fragment, &node);
                } else {
                    run(handle, from, *fragment, node);
                }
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
}

/// Runs the fragment `frame` that `coordinator` opened, to its end.
fn run(handle: NodeHandle, coordinator: NodeId, frame: SqlFragment, node: FragmentNode) {
    let me = handle.node;
    let (statement, fragment) = (frame.statement, frame.fragment);
    let Ok(mut inbox) = Inbox::open() else { return };
    inbox.listen(Endpoint::Fragment { statement, fragment });
    inbox.listen(Endpoint::Sender { statement, exchange: frame.exchange, sender: fragment });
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
    let mut host = NodeHost::new(handle, node);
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

fn from_command(error: CommandError) -> SqlError {
    coded(error.code.code, error.code.name, error.errmsg)
}

/// What a fragment needs of this node.
struct NodeHost {
    /// The node: its routes and the views its cores publish, to cut a range into pieces.
    handle: NodeHandle,
    backend: ServerBackend,
    functions: NodeFunctions,
    config: Rc<ConfigOptions>,
    env: Option<StatementEnv>,
    /// What the fragment takes of the node: its parameters and limits of memory.
    node: FragmentNode,
}

impl NodeHost {
    fn new(handle: NodeHandle, node: FragmentNode) -> Self {
        let seed = handle.node.0;
        Self {
            handle: handle.clone(),
            backend: ServerBackend::new(handle, seed),
            functions: node_functions(),
            config: Rc::new(ConfigOptions::default()),
            env: None,
            node,
        }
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
        let statement = &spec.statement;
        let instant = DateTime::from_timestamp_micros(statement.now_micros)
            .unwrap_or_else(|| DateTime::from_timestamp_nanos(0));
        let functions = FunctionEnv::new(instant, statement.seed, statement.zone.clone());
        self.functions = node_functions().with_functions(functions.seeded_functions());
        let mut config = ConfigOptions::default();
        functions.configure(&mut config)?;
        self.config = Rc::new(config);
        spec.check_functions(|name| self.functions.knows(name))?;
        let rows = usize::try_from(spec.batch_rows).unwrap_or(1);
        self.env = Some(self.node.env(functions, rows));
        self.backend.set_read_mark(read_mark_at(frame.mark));
        Ok(())
    }

    fn output_schema(&mut self, spec: &FragmentSpec) -> Result<SchemaRef> {
        let empty = Node::leaf(Box::new(BatchSource::new(read_schema(spec)?, Vec::new())));
        Ok(fragment_operators(spec, empty, &self.functions, &self.config)?.1)
    }

    fn pieces(&mut self, spec: &FragmentSpec, _mark: Hlc) -> Result<Vec<KeySpan>> {
        // FR-045: by the block bounds of the view of the range that holds the span, when this node's core
        // publishes one; the pieces are cut on the latest LSM version, which bounds the blocks at any mark too.
        let (start, end) = (&spec.scan.start, &spec.scan.end);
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
        _filters: &[DynamicFilter],
    ) -> Result<Node> {
        let mut backend = self.backend.fresh();
        // The mark the fragment reads at (`sql_fragments::read_mark`), not the frame's: the seam of T083 may move it.
        backend.set_read_mark(read_mark_at(mark));
        // A range whose view applied the mark serves the piece on this thread (025 FR-023).
        backend.set_view_reads_at_mark(true);
        // A statement with a read preference that reads replicas reads this node's replica (T074b).
        backend.set_replica_reads_at_mark(spec.statement.replica);
        let reader = RangeReader {
            backend,
            schema: read_schema(spec)?,
            next: Some(piece.start.clone()),
            end: piece.end.clone(),
            rows: usize::try_from(spec.batch_rows).unwrap_or(1).max(1),
        };
        Ok(fragment_operators(spec, Node::leaf(Box::new(reader)), &self.functions, &self.config)?.0)
    }

    fn is_alive(&self, _node: NodeId) -> bool {
        true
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

/// Reads the documents of one piece of a range through the node's scan, a batch of the statement's rows a step.
struct RangeReader {
    backend: ServerBackend,
    schema: SchemaRef,
    next: Option<Vec<u8>>,
    end: Vec<u8>,
    rows: usize,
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
