//! The `sql` command of the drivers' port (025 FR-022, FR-037, FR-042, `contracts/sql-command.md`): a statement of the
//! native SQL over the collections of the cluster, answered as a cursor of documents with a key for each column that
//! `getMore` and `killCursors` follow under the collection `$cmd.sql`.
//!
//! The command reads, in the thread of the command, what the statement needs from the backend: the tables it names,
//! each checked for `find` before it is resolved (FR-024), their schemas and their documents at the statement's read
//! concern. It hands them to [`Backend::sql_run`] as a [`SqlJob`] that owns them, so that a node can run the job in
//! its SQL scheduling group (`teseladb-server`'s `sql` module) while the command's thread waits. [`run_job`] analyses,
//! plans, optimizes and drives the statement with what a [`Runner`] gives it; [`PlainRunner`] drives it in a loop.

pub mod scan;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod double_filter_tests;

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use teseladb_keys::fields::FieldNumbers;
use teseladb_range::read::ReadConcern;
use teseladb_sql::source::scan_request;
use teseladb_sqlplan::common::tree_node::TreeNodeRecursion;
use teseladb_sqlplan::expr::{Expr, TableSource};

use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_auth::privileges::Privilege;
use teseladb_bson::{Decimal128, Document, Value};
use teseladb_columns::array::{Array, ArrayRef, AsArray, RecordBatch, RecordBatchOptions};
use teseladb_columns::datatypes::{DataType, Schema, SchemaRef, TimeUnit};
use teseladb_meta::catalog::Namespace;
use teseladb_meta::sql_schema::{SqlSchemaEntry, SqlSchemaSource};
use teseladb_sql::catalog::{StatementCatalog, TableName, schema_of};
use teseladb_sql::explain::{
    AnalyzeCounters, explain_document_with, explain_text_with, local_counters, local_stages,
};
use teseladb_sql::infer::sample_schema;
use teseladb_sql::introspection::{
    INFORMATION_SCHEMA, PG_CATALOG, SessionFacts, Visible, catalog_tables, functions,
    is_catalog_schema, register, visible,
};
use teseladb_sql::session::{Answer, Session, SessionKey, Sessions};
use teseladb_sql::source::{BatchDecoder, CollectionSource, TableKind};
use teseladb_sql::statement::Analysed;
use teseladb_sql::vars::Vars;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::operator::{Batch, Operator, REACTOR_BATCH_ROWS, StatementEnv};
use teseladb_sqlexec::physical_planner::{
    PhysicalPlan, ScanFactory, ScanSpec, create_physical_plan,
};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlexec::stage::StagedPlan;
use teseladb_sqlparse::parser::ParserError;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::format::ExplainFormat;
use teseladb_sqlplan::common::{ScalarValue, SqlError, TableReference};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::expr::{Show, ShowKind};
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerContext};
use teseladb_sqlplan::sql::scope::StatementKind;

use super::server_params::SqlParams;
use super::{Backend, Ctx, args, lock};
use crate::error::{
    BAD_VALUE, BSON_OBJECT_TOO_LARGE, COMMAND_NOT_FOUND, COMMAND_NOT_SUPPORTED, Code, CommandError,
    FAILED_TO_PARSE, NAMESPACE_NOT_FOUND, TYPE_MISMATCH, UNAUTHORIZED,
};

/// The command.
pub const SQL: &str = "sql";
/// The collection the cursor of a statement goes under, after the database.
pub const CURSOR_COLLECTION: &str = "$cmd.sql";
/// The longest text of a statement, as the largest document (FR-037).
pub const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
/// The rows of a first batch when the command gives no `batchSize`.
const DEFAULT_FIRST_BATCH: usize = 101;

/// A table of a statement, with what the job needs to read it.
#[derive(Debug, Clone)]
pub struct SqlTable {
    /// The table, as the statement names it with the session's database.
    pub name: TableName,
    /// The identifier of its collection in the catalogue.
    pub collection: u32,
    /// The schema the catalog keeps for it, if any.
    pub schema: Option<SqlSchemaEntry>,
    /// The documents the schema is sampled from when the catalog keeps none, as BSON: the first
    /// `sqlSchemaSampleSize`.
    pub sample: Vec<Vec<u8>>,
    /// Where its rows come from.
    pub data: TableData,
}

/// Where the rows of a table of a statement come from.
#[derive(Debug, Clone)]
pub enum TableData {
    /// The stored documents of these spans of keys, read by the statement's [`scan::TableRead`] as it runs: column
    /// blocks whole, the filter's common part where they are read (FR-030).
    Spans {
        /// `[start, end)` of each partition of the collection's documents.
        spans: Vec<(Vec<u8>, Vec<u8>)>,
        /// The dictionary of the collection's field names, which the filter compares by number.
        fields: Option<Arc<FieldNumbers>>,
    },
    /// Documents the command read before, as BSON: the measurements of a time series.
    Documents(Vec<Vec<u8>>),
}

/// A statement and everything it reads, owned, so that the node may run it in another thread of its shard.
pub struct SqlJob {
    /// The statement, as the command parsed and analysed it: its text is parsed once.
    pub statement: Analysed,
    /// The database of the names without one.
    pub database: String,
    /// The logical session whose variables `SET` and `SHOW` change and read, by its `lsid`.
    pub session: Option<Vec<u8>>,
    /// The values of `$1`, `$2`…
    pub parameters: Vec<Value>,
    /// The tables it names.
    pub tables: Vec<SqlTable>,
    /// The statement's instant, in microseconds since the epoch.
    pub now_micros: i64,
    /// The seed of `random()` and `uuid()`.
    pub seed: u64,
    /// The node's SQL parameters when the statement came.
    pub params: SqlParams,
    /// The user that runs it when authorization is on, whom the nodes that read its ranges authorize with their own
    /// state (013 FR-012); `None` without authorization.
    pub user: Option<teseladb_auth::users::UserName>,
    /// The statement's read concern.
    pub concern: ReadConcern,
    /// The `afterClusterTime` of its read concern, as the client gave it: a statement on replicas reads at it or at a
    /// later mark the leaders closed, not at the clock now that the command's read mark raises it to (FR-023, T074b).
    pub after_cluster_time: Option<teseladb_hlc::Hlc>,
    /// What reads its tables.
    pub reader: Box<dyn scan::TableRead>,
    /// With `Some`, the `explain` command asks for the plan of the statement as a document instead of its rows.
    pub explain: Option<ExplainAsk>,
    /// The command asks for the types of the statement's parameters instead of its rows
    /// ([`PARAMETER_TYPES_FIELD`]).
    pub parameter_types: bool,
    /// What the user can list, when the statement reads the tables of the introspection or is a `SHOW`.
    pub introspection: Option<Visible>,
    /// The flag `killOp` raises for the command's operation (FR-025): the statement ends with `Interrupted` (11601)
    /// before its next step once it is raised. `None` for a statement outside an operation of the node.
    pub interrupt: Option<Arc<std::sync::atomic::AtomicBool>>,
}

/// What the `explain` command asks of a statement (FR-037, FR-039).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExplainAsk {
    /// Whether the statement runs and each operator's counters are given (`executionStats`, as `EXPLAIN ANALYZE`).
    pub analyze: bool,
}

impl std::fmt::Debug for SqlJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlJob")
            .field("statement", &self.statement.statement().to_string())
            .field("database", &self.database)
            .field("tables", &self.tables)
            .field("params", &self.params)
            .field("user", &self.user)
            .field("concern", &self.concern)
            .finish_non_exhaustive()
    }
}

/// A place of the node's queue of statements ([`Backend::sql_place`]), let go when dropped.
pub type SqlPlace = Box<dyn std::any::Any>;

/// What a statement answers: its columns (name and type) and its rows as documents.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SqlAnswer {
    /// The names, made unique, and the types of the columns.
    pub columns: Vec<(String, String)>,
    /// A document for each row, with a key for each column in their order.
    pub rows: Vec<Document>,
    /// The plan as a document, when the `explain` command asked for it ([`SqlJob::explain`]).
    pub explained: Option<Document>,
}

/// What a cursor of a statement asks of it at each refill: its next batch, as rows or as Arrow (025 FR-074, FR-076).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SqlWant {
    /// With `true`, the batch comes as the messages of the Arrow stream ([`arrow_documents`]): the schema's at the
    /// first ask, then each batch's; otherwise as a document for each row.
    pub arrow: bool,
    /// With `true`, the ask takes nothing: the statement only lets go of its place in the queue, as a first batch of
    /// zero rows asks (FR-038).
    pub empty: bool,
}

/// The limits of one ask of a statement: those of the command that asks (the `sql` command or a `getMore`).
#[derive(Debug, Clone, Default)]
pub struct SqlLimits {
    /// The time left of its `maxTimeMS` when it asks: the wait for a place in the queue counts for it (FR-038). A
    /// length of time, not an instant: this crate reads no clock (the node turns it into its deadline).
    pub time_left: Option<std::time::Duration>,
    /// The flag `killOp` raises for its operation: the statement ends with `Interrupted` (11601) before its next
    /// step once it is raised (FR-025).
    pub interrupt: Option<Arc<std::sync::atomic::AtomicBool>>,
}

/// What a statement gives for one ask.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SqlPart {
    /// The rows of its next batch, or its Arrow messages.
    pub documents: Vec<Document>,
    /// Whether its rows ended: no ask follows, and the statement let go of everything it held.
    pub done: bool,
}

/// A statement whose operators wait in their shard for the cursor that reads it (FR-025, FR-038). Dropping the last
/// handle ends it there: its operators, its memory and its spill files go.
pub trait SqlStream: Send + Sync + std::fmt::Debug {
    /// Its next batch, stepping its operators until the batch is made or its rows end.
    ///
    /// # Errors
    ///
    /// What it failed with, a kill or its deadline; it has then ended.
    fn more(&self, want: SqlWant, limits: SqlLimits) -> Result<SqlPart, CommandError>;
}

/// A statement that a cursor reads, shared by the clones of the cursor's state.
#[derive(Clone)]
pub struct SqlRows(pub Arc<dyn SqlStream>);

impl SqlRows {
    /// The statement's next batch ([`SqlStream::more`]).
    ///
    /// # Errors
    ///
    /// What the statement failed with.
    pub fn more(&self, want: SqlWant, limits: SqlLimits) -> Result<SqlPart, CommandError> {
        self.0.more(want, limits)
    }
}

impl PartialEq for SqlRows {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for SqlRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SqlRows").field(&self.0).finish()
    }
}

/// What [`Backend::sql_open`] gives.
#[derive(Debug)]
pub enum SqlOpened {
    /// The whole answer, computed.
    Whole(SqlAnswer),
    /// A statement whose rows are made as the cursor asks, with its columns (names made unique, types).
    Stream {
        /// The names and the types of its columns.
        columns: Vec<(String, String)>,
        /// The statement.
        rows: SqlRows,
    },
}

/// A statement planned and ready to give its rows ([`open_job`]).
pub enum Opened {
    /// An answer made whole while it was planned: `SHOW TABLES`, `SHOW COLUMNS`, `EXPLAIN` and the `explain`
    /// command's document.
    Answer(SqlAnswer),
    /// Batches already computed: a `SET` (none), a `SHOW` of a variable, `SHOW FUNCTIONS`, a plan run across ranges.
    Batches {
        /// The schema of the result.
        schema: SchemaRef,
        /// The batches.
        batches: Vec<Batch>,
    },
    /// The tree of operators under `root`, to drive as the rows are asked for.
    Tree {
        /// The root of the tree, whose batches are the result's.
        root: Node,
        /// The statement's environment.
        env: Rc<StatementEnv>,
    },
    /// Rows its runner makes its own way as they are asked for (a node's plan spread over ranges, with its
    /// exchanges), which only that runner's node drives.
    Running {
        /// The schema of the result.
        schema: SchemaRef,
        /// What the runner made.
        rows: Box<dyn std::any::Any>,
    },
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Opened::Answer(a) => f.debug_tuple("Answer").field(a).finish(),
            Opened::Batches { batches, .. } => {
                f.debug_struct("Batches").field("batches", &batches.len()).finish()
            }
            Opened::Tree { root, .. } => {
                f.debug_struct("Tree").field("root", &root.op().name()).finish()
            }
            Opened::Running { .. } => f.write_str("Running"),
        }
    }
}

/// What runs the parts of a statement that may give the core back: its optimization and its operators.
pub trait Runner {
    /// The optimized plan of `plan` as of the statement's instant.
    ///
    /// # Errors
    ///
    /// The error of the analyzer or of a rule.
    fn optimize(
        &mut self,
        plan: LogicalPlan,
        options: &ConfigOptions,
        now_micros: i64,
    ) -> Result<LogicalPlan, SqlError>;

    /// Every batch of the tree under `root`.
    ///
    /// # Errors
    ///
    /// The error an operator failed with.
    fn drive(&mut self, root: Node, env: Rc<StatementEnv>) -> Result<Vec<Batch>, SqlError>;

    /// The memory account of the statement where it runs (FR-034): by default without a limit and outside any share;
    /// a node's runner gives one in its shard's share, limited by `internalQueryMaxMemoryUsageBytesPerOperation`.
    fn memory(&self) -> teseladb_columns::account::MemoryAccount {
        teseladb_columns::account::MemoryAccount::new(usize::MAX)
    }

    /// The ranges table `table` of the plan is spread over, which the physical planner cuts the plan's stages by
    /// (`table` as the statement names it: resolve it with [`TableName::resolve`] and the session's database). None,
    /// by default: the plan runs whole on this shard.
    fn ranges(&self, _table: &TableReference, _database: &str) -> Vec<RangeInfo> {
        Vec::new()
    }

    /// Whether the fragments over table `table` (its name, as a leaf stage names it) read the files of windows its
    /// collection released to the cold tier beside their ranges, which `EXPLAIN` shows (025 FR-064). None, by
    /// default.
    fn archived(&self, _table: &str) -> bool {
        false
    }

    /// Every batch of `plan`: by default its operators are made here with `scans` and driven with
    /// [`Runner::drive`]. A node whose tables are spread over ranges of other nodes runs it across them instead: the
    /// leaf fragments where their ranges are, the exchanges between them and the rest at this coordinator.
    ///
    /// # Errors
    ///
    /// The error an operator or a fragment failed with.
    fn run_plan(
        &mut self,
        plan: PhysicalPlan,
        scans: &mut dyn ScanFactory,
        env: Rc<StatementEnv>,
    ) -> Result<Vec<Batch>, SqlError> {
        let root = plan.instantiate(scans)?;
        self.drive(root, env)
    }

    /// The rows of `plan` for a cursor ([`open_job`]): by default every batch, computed with [`Runner::run_plan`]. A
    /// runner that drives the operators as the cursor asks gives the tree of a plan that runs whole on its shard.
    ///
    /// # Errors
    ///
    /// The error of the plan's operators, or of an operator or a fragment when the plan runs whole.
    fn open_plan(
        &mut self,
        plan: PhysicalPlan,
        scans: &mut dyn ScanFactory,
        env: Rc<StatementEnv>,
    ) -> Result<Opened, SqlError> {
        let schema = Rc::clone(&plan.schema);
        let batches = self.run_plan(plan, scans, env)?;
        Ok(Opened::Batches { schema, batches })
    }

    /// The stages `EXPLAIN` shows of `plan`, as [`Runner::run_plan`] would run them: by default the whole plan in
    /// one stage at this coordinator ([`local_stages`]).
    ///
    /// # Errors
    ///
    /// The error of the cut of the plan into stages.
    fn stages(&self, plan: &PhysicalPlan) -> Result<StagedPlan, SqlError> {
        Ok(local_stages(plan))
    }

    /// [`Runner::run_plan`] for `EXPLAIN ANALYZE`: every batch of `plan` and what each operator of
    /// [`Runner::stages`] did. By default the plan runs here with its operators counted.
    ///
    /// # Errors
    ///
    /// The error an operator or a fragment failed with.
    fn analyze_plan(
        &mut self,
        plan: PhysicalPlan,
        scans: &mut dyn ScanFactory,
        env: Rc<StatementEnv>,
    ) -> Result<(Vec<Batch>, AnalyzeCounters), SqlError> {
        let (root, stats) = plan.instantiate_counted(scans)?;
        let batches = self.drive(root, env)?;
        Ok((batches, local_counters(&stats)))
    }
}

/// A [`Runner`] that optimizes and drives in the calling thread, without giving the core back.
#[derive(Debug, Default)]
pub struct PlainRunner;

impl Runner for PlainRunner {
    fn optimize(
        &mut self,
        plan: LogicalPlan,
        options: &ConfigOptions,
        now_micros: i64,
    ) -> Result<LogicalPlan, SqlError> {
        teseladb_sql::planning::prepare_thread();
        let plan = Analyzer::new().execute_and_check(plan, options, |_, _| {})?;
        let mut context = OptimizerContext::new_with_config_options(Rc::new(options.clone()))
            .with_skip_failing_rules(false)
            .with_function_registry(teseladb_sql::catalog::function_registry());
        if let Some(instant) = teseladb_columns::time::DateTime::from_timestamp_micros(now_micros) {
            context = context.with_query_execution_start_time(instant);
        }
        Optimizer::new().optimize(plan, &context, |_, _| {})
    }

    fn drive(&mut self, mut root: Node, env: Rc<StatementEnv>) -> Result<Vec<Batch>, SqlError> {
        Driver::new(&env, Budget::unlimited).run(&mut root)
    }
}

thread_local! {
    /// The sessions of the SQL of this shard (one per shard, FR-007), by the `lsid` of their commands.
    static SESSIONS: RefCell<Sessions> = RefCell::new(Sessions::default());
    /// The texts of statements this thread parsed.
    static PARSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The texts of statements the command parsed in this thread: each text once, its tables, its privileges and its plan
/// all taken from that one analysis.
pub fn statements_parsed() -> u64 {
    PARSED.get()
}

/// The one statement of `text`, parsed and analysed.
fn parse_one(text: &str) -> Result<Analysed, CommandError> {
    PARSED.set(PARSED.get() + 1);
    let mut statements = Analysed::parse_all(text).map_err(|e| command_error(&e))?;
    match (statements.pop(), statements.is_empty()) {
        (Some(statement), true) => Ok(statement),
        _ => Err(CommandError::new(BAD_VALUE, "the sql command runs one statement")),
    }
}

/// The command.
///
/// # Errors
///
/// The codes of `contracts/sql-command.md`.
pub fn sql<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let want = SqlWant { arrow: arrow_asked(ctx.cmd)?, empty: false };
    let job = prepare(ctx)?;
    let sampled: Vec<(u32, u64, Option<u64>)> = job
        .tables
        .iter()
        .filter_map(|t| {
            let entry = t.schema.as_ref()?;
            let record = entry.schema.as_ref()?;
            matches!(record.source, SqlSchemaSource::Sampled).then_some((
                t.collection,
                entry.version,
                record.sampled_at,
            ))
        })
        .collect();
    let opened = match ctx.backend.sql_open(job) {
        // A column a sampled schema lacks may have come to the documents since the sample (FR-019): the schemas old
        // enough are sampled again and the statement runs once more.
        Err(e) if is_unknown_column(&e) && resample(ctx, &sampled)? => {
            let job = prepare(ctx)?;
            ctx.backend.sql_open(job)?
        }
        opened => opened?,
    };
    match opened {
        SqlOpened::Whole(answer) if !want.arrow => reply(ctx, answer),
        SqlOpened::Whole(_) => Err(CommandError::new(
            COMMAND_NOT_SUPPORTED,
            "this node gives the rows of a statement as Arrow only from its SQL group",
        )),
        SqlOpened::Stream { columns, rows } => {
            let source = super::query::Source::Sql { rows, want };
            cursor_reply(ctx, columns, source, VecDeque::new())
        }
    }
}

/// The field of the `sql` command that asks for its rows as the messages of the Arrow stream (025 FR-074, FR-076).
pub const ARROW_FIELD: &str = "arrow";

/// The field of the `sql` command that asks, instead of the statement's rows, for no row and one column per parameter
/// (`$1`, `$2`…) of the type its plan infers, Null where it cannot (025 FR-076): what Flight SQL announces of a
/// prepared statement's parameters. The statement is planned, not run.
pub const PARAMETER_TYPES_FIELD: &str = "parameterTypes";

/// Whether the command asks for its rows as Arrow ([`ARROW_FIELD`]).
fn arrow_asked(cmd: &Document) -> Result<bool, CommandError> {
    match cmd.get(ARROW_FIELD) {
        None => Ok(false),
        Some(Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(CommandError::new(TYPE_MISMATCH, "arrow must be a boolean")),
    }
}

/// Samples again the schemas of `sampled` (collection, version, mark of its sample) whose sample is at least a minute
/// old, each proposed once at its version (FR-019, contracts/schema-catalog.md); whether any was.
fn resample<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    sampled: &[(u32, u64, Option<u64>)],
) -> Result<bool, CommandError> {
    let now = ctx.backend.wall_ms();
    let params = lock(ctx.shared).params.sql;
    let n = usize::try_from(params.schema_sample_size).unwrap_or(usize::MAX);
    let concern = args::read_concern(ctx.cmd, SQL)?;
    let mut any = false;
    let collections = ctx.backend.collections()?;
    for &(id, version, at) in sampled {
        if !teseladb_sql::catalog::should_resample(at, now, true) {
            continue;
        }
        let Some((_, entry)) = collections.iter().find(|(_, e)| e.id == id) else { continue };
        let documents = sample_of(ctx, entry, n, concern)?
            .into_iter()
            .map(Document::from_stored)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                CommandError::new(BAD_VALUE, format!("a stored document is not BSON: {e:?}"))
            })?;
        let schema =
            teseladb_sql::schema::SqlSchema { sampled_at: Some(now), ..sample_schema(&documents) };
        let record = teseladb_sql::catalog::record_of(&schema)
            .map_err(|e| CommandError::new(BAD_VALUE, e.to_string()))?;
        ctx.backend.propose_sql_schema(id, version, Some(record), schema_request(id, version))?;
        any = true;
    }
    Ok(any)
}

/// `explain` of the `sql` command `inner` (FR-037): the plan of its statement as a document, and with `analyze`
/// (`executionStats` and above) the counters of each operator after running it. It reads and authorizes the tables
/// as the command does (FR-024).
///
/// # Errors
///
/// The codes of the command.
pub fn explain<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    inner: &Document,
    analyze: bool,
) -> Result<Document, CommandError> {
    let mut sub = Ctx { backend: &mut *ctx.backend, shared: ctx.shared, db: ctx.db, cmd: inner };
    let job = SqlJob { explain: Some(ExplainAsk { analyze }), ..prepare(&mut sub)? };
    let answer = ctx.backend.sql_run(job)?;
    let explained = answer.explained.unwrap_or_default();
    Ok(explained.with("command", inner.clone()).with("ok", 1.0))
}

/// The job of the statement of the command: its text parsed, its tables authorized and resolved, their schemas and
/// where their rows come from.
fn prepare<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<SqlJob, CommandError> {
    let params = lock(ctx.shared).params.sql;
    // The node's switch and its user's tenant's (FR-079): every port of the SQL runs its statements here.
    let tenant = ctx.backend.tenant();
    let tenant_off = tenant != teseladb_meta::tenants::DEFAULT_TENANT
        && ctx.backend.tenant_state(tenant).is_some_and(|s| !s.limits.sql_enabled);
    if !params.enabled || tenant_off {
        return Err(CommandError::new(COMMAND_NOT_FOUND, format!("no such command: '{SQL}'")));
    }
    // A node of the version before would get frames it does not read (FR-056, SC-017).
    if !ctx.backend.sql_frames() {
        return Err(CommandError::new(
            COMMAND_NOT_SUPPORTED,
            "the sql command runs once every node of the cluster runs a version with the SQL",
        ));
    }
    let Value::String(text) = ctx.first() else {
        return Err(CommandError::new(
            TYPE_MISMATCH,
            "the sql command takes the text of a statement",
        ));
    };
    let text = text.clone();
    if text.len() > MAX_TEXT_BYTES {
        return Err(CommandError::new(
            BSON_OBJECT_TOO_LARGE,
            "the text of the statement is over 16 MiB",
        ));
    }
    // Inside a transaction: 263 (`contracts/sql-command.md`), as the transaction's backend refuses it.
    if matches!(ctx.cmd.get("autocommit"), Some(Value::Boolean(false))) {
        return Err(super::txn::sql_in_transaction());
    }
    let concern = args::read_concern(ctx.cmd, SQL)?;
    let after_cluster_time = crate::concerns::ReadConcernArgs::parse(ctx.cmd, SQL)?
        .and_then(|rc| rc.after_cluster_time)
        .map(teseladb_hlc::from_timestamp);
    let statement = parse_one(&text)?;
    let named = statement.tables(ctx.db).map_err(|e| command_error(&e))?;
    let privileges = ctx.backend.privileges();
    if privileges.is_some() && ctx.backend.authenticated_user().is_none() {
        return Err(CommandError::new(
            UNAUTHORIZED,
            format!("command {SQL} requires authentication"),
        ));
    }
    // The tables of the introspection are computed from what the user can list, not read or authorized as
    // collections; the tools of the BI protocol name those of its catalogue without their schema. A collection of
    // the database named like one of them (`pg_class`) is that collection only for a user who may read it: for any
    // other the name is the catalogue's, so whether the collection exists is never looked up for them.
    let mut names = Vec::with_capacity(named.len());
    // A statement without tables (`SELECT current_setting(...)`, `SELECT version()`, `SELECT current_schema()`)
    // may call the catalogue's functions, which the tools send on their own.
    let mut catalogue = named.is_empty();
    for name in named {
        let unqualified_catalogue = name.database == ctx.db
            && name.collection.starts_with("pg_")
            && (!may_find(privileges.as_deref(), &name)
                || ctx
                    .backend
                    .collection(&Namespace {
                        db: name.database.clone(),
                        coll: name.collection.clone(),
                    })?
                    .is_none());
        if is_catalog_schema(&name.database) || unqualified_catalogue {
            catalogue = true;
        } else {
            names.push(name);
        }
    }
    // `find` on every table before any is resolved: one the user may not read answers 13 whether it exists or not.
    for name in &names {
        if !may_find(privileges.as_deref(), name) {
            return Err(CommandError::new(
                UNAUTHORIZED,
                format!("not authorized on {} to execute command {{ {SQL}: ... }}", name.database),
            ));
        }
    }
    let sample = usize::try_from(params.schema_sample_size).unwrap_or(usize::MAX);
    let reader = ctx.backend.sql_reader();
    let mut snapshot = reader.is_none().then(scan::Snapshot::default);
    let mut tables = Vec::with_capacity(names.len());
    for name in names {
        tables.push(table_of_statement(ctx, name, sample, concern, snapshot.as_mut())?);
    }
    let reader: Box<dyn scan::TableRead> = match (reader, snapshot) {
        (Some(reader), _) => reader,
        (None, snapshot) => Box::new(snapshot.unwrap_or_default()),
    };
    // After the tables: the schema a table of the statement recorded just now is the one listed.
    let introspection = match catalogue || statement.kind() == StatementKind::Show {
        true => Some(visible_of(ctx, privileges.as_deref())?),
        false => None,
    };
    let session = args::lsid(ctx.cmd)?.map(|l| l.to_be_bytes().to_vec());
    let parameters = match ctx.cmd.get("parameters") {
        None => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        Some(_) => return Err(CommandError::new(TYPE_MISMATCH, "parameters must be an array")),
    };
    Ok(SqlJob {
        statement,
        database: ctx.db.to_owned(),
        session,
        parameters,
        tables,
        now_micros: i64::try_from(ctx.backend.wall_ms()).unwrap_or(i64::MAX).saturating_mul(1_000),
        seed: ctx.backend.random(),
        params,
        user: privileges.as_ref().and_then(|_| ctx.backend.authenticated_user()),
        concern,
        after_cluster_time,
        reader,
        explain: None,
        parameter_types: matches!(ctx.cmd.get(PARAMETER_TYPES_FIELD), Some(Value::Boolean(true))),
        introspection,
        interrupt: None,
    })
}

/// Whether a user with `privileges` may read table `name` (`find`, FR-024); every table without authorization.
fn may_find(privileges: Option<&[Privilege]>, name: &TableName) -> bool {
    let target = Target::collection(&name.database, &name.collection);
    privileges.is_none_or(|p| authz::allows(p, &target, ActionType::Find))
}

/// Whether a user with `privileges` can list collection `collection` of `database` (FR-024, FR-072): with
/// `listCollections` on the database or any privilege on the collection, as `listCollections` with
/// `authorizedCollections` shows it; every collection without authorization.
pub fn can_list(privileges: Option<&[Privilege]>, database: &str, collection: &str) -> bool {
    privileges.is_none_or(|p| {
        authz::allows(p, &Target::database(database), ActionType::ListCollections)
            || p.iter().any(|x| x.resource.covers(&Target::collection(database, collection)))
    })
}

/// What the command's user can list of the cluster's catalogue, for the tables of the introspection and `SHOW`.
fn visible_of<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    privileges: Option<&[Privilege]>,
) -> Result<Visible, CommandError> {
    let mut catalog = teseladb_meta::catalog::Catalog::default();
    for (namespace, entry) in ctx.backend.collections()? {
        if namespace.coll.starts_with("system.") {
            continue;
        }
        if let Some(schema) = ctx.backend.sql_schema(entry.id) {
            catalog.sql_schemas.insert(entry.id, schema);
        }
        catalog.collections.insert(namespace, entry);
    }
    let user = ctx.backend.authenticated_user().map(|u| u.user).unwrap_or_default();
    visible(&catalog, &user, ctx.db, |db, coll| can_list(privileges, db, coll))
        .map_err(|e| CommandError::new(BAD_VALUE, e.to_string()))
}

/// The table `name` of a statement: its catalogue entry, its kept schema or a sample of its documents, and where its
/// rows come from. With `snapshot`, the backend gives no reader of its own and the documents are read now.
fn table_of_statement<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    name: TableName,
    sample: usize,
    concern: ReadConcern,
    snapshot: Option<&mut scan::Snapshot>,
) -> Result<SqlTable, CommandError> {
    let ns = Namespace { db: name.database.clone(), coll: name.collection.clone() };
    let Some(entry) = ctx.backend.collection(&ns)? else {
        return Err(CommandError::new(
            NAMESPACE_NOT_FOUND,
            format!("table '{}' not found", name.namespace()),
        ));
    };
    // The windows a range released are read from the archive's files (FR-063), which this node cannot read yet:
    // the statement is refused instead of answering without them.
    if ctx.backend.archive_state(entry.id).is_some_and(|s| s.entries.values().any(|e| e.released)) {
        return Err(CommandError::new(
            COMMAND_NOT_SUPPORTED,
            format!(
                "table '{}' has released windows, which the sql command does not read yet",
                name.namespace()
            ),
        ));
    }
    let schema = ctx.backend.sql_schema(entry.id);
    let kept = schema.as_ref().is_some_and(|e| e.schema.is_some());
    if super::query::reads_measurements(&entry, ctx.cmd)? {
        pin_statement_mark(ctx.backend);
        let mut documents = Vec::new();
        super::query::for_each_doc(
            ctx.backend,
            (&entry, ctx.cmd),
            &Document::new(),
            None,
            None,
            concern,
            |_, bytes| {
                documents.push(bytes.to_vec());
                Ok(true)
            },
        )?;
        let sample: Vec<Vec<u8>> =
            if kept { Vec::new() } else { documents.iter().take(sample).cloned().collect() };
        let schema = if kept { schema } else { record_schema(ctx, &entry, schema, &sample)? };
        let data = TableData::Documents(documents);
        return Ok(SqlTable { name, collection: entry.id, schema, sample, data });
    }
    let (start, end) = super::query::documents_of(&entry);
    let sample: Vec<Vec<u8>> = match kept {
        true => Vec::new(),
        false => ctx
            .backend
            .scan(&start, &end, sample, concern)?
            .into_iter()
            .map(|(_, stored)| teseladb_keys::stored::strip(stored))
            .collect(),
    };
    let schema = if kept { schema } else { record_schema(ctx, &entry, schema, &sample)? };
    let spans =
        super::partition_spans(ctx.backend, &start, &end).unwrap_or_else(|| vec![(start, end)]);
    if let Some(snapshot) = snapshot {
        snapshot.read_from(ctx.backend, &spans, concern)?;
    }
    let fields = ctx.backend.field_numbers(entry.id);
    let data = TableData::Spans { spans, fields };
    Ok(SqlTable { name, collection: entry.id, schema, sample, data })
}

/// Fixes the statement's mark before the command reads the measurements of a time series (FR-023): the clock now,
/// exactly there, when the read concern gives none. The measurements are read here, before the statement runs; with
/// the mark fixed, they and the ranges of its other tables, which its fragments read later, are at the same mark (the
/// node takes the command's read mark as the statement's).
fn pin_statement_mark<B: Backend + ?Sized>(backend: &mut B) {
    if backend.read_mark().is_some() {
        return;
    }
    let at = backend.cluster_mark();
    backend.set_read_mark(Some(teseladb_txn::causal::ReadMark {
        at,
        learned: false,
        uncertain_to: None,
    }));
}

/// The schema of a collection that has no record (FR-019): that of its validator's `$jsonSchema`, or a sample of its
/// documents, proposed once as its record with a request every node makes the same; then the record the catalogue
/// applied, which may be another statement's. A backend that keeps none gives the one computed here.
pub(crate) fn record_schema<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    entry: &teseladb_meta::catalog::CollectionEntry,
    found: Option<SqlSchemaEntry>,
    sample: &[Vec<u8>],
) -> Result<Option<SqlSchemaEntry>, CommandError> {
    let bad = |e: teseladb_sql::schema::SchemaError| CommandError::new(BAD_VALUE, e.to_string());
    let computed = match teseladb_sql::catalog::validator_schema(&entry.options).map_err(bad)? {
        Some(schema) => schema,
        None => {
            let docs = sample
                .iter()
                .map(|bytes| Document::from_stored(bytes.clone()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| {
                    CommandError::new(BAD_VALUE, format!("a stored document is not BSON: {e:?}"))
                })?;
            let sampled_at = Some(ctx.backend.wall_ms());
            teseladb_sql::schema::SqlSchema { sampled_at, ..sample_schema(&docs) }
        }
    };
    let record = teseladb_sql::catalog::record_of(&computed).map_err(bad)?;
    let expected_version = found.as_ref().map_or(0, |e| e.version);
    let request = schema_request(entry.id, expected_version);
    ctx.backend.propose_sql_schema(entry.id, expected_version, Some(record.clone()), request)?;
    let applied = ctx.backend.sql_schema(entry.id).filter(|e| e.schema.is_some());
    Ok(applied.or(Some(SqlSchemaEntry { version: expected_version + 1, schema: Some(record) })))
}

/// At most `n` documents of collection `entry` as BSON, the measurements of a time series unpacked: what a schema is
/// sampled from (FR-019).
pub(crate) fn sample_of<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    entry: &teseladb_meta::catalog::CollectionEntry,
    n: usize,
    concern: ReadConcern,
) -> Result<Vec<Vec<u8>>, CommandError> {
    if n == 0 {
        return Ok(Vec::new());
    }
    if super::query::reads_measurements(entry, ctx.cmd)? {
        let mut documents = Vec::new();
        super::query::for_each_doc(
            ctx.backend,
            (entry, ctx.cmd),
            &Document::new(),
            None,
            None,
            concern,
            |_, bytes| {
                documents.push(bytes.to_vec());
                Ok(documents.len() < n)
            },
        )?;
        return Ok(documents);
    }
    let (start, end) = super::query::documents_of(entry);
    Ok(ctx
        .backend
        .scan(&start, &end, n, concern)?
        .into_iter()
        .map(|(_, stored)| teseladb_keys::stored::strip(stored))
        .collect())
}

/// The request of the proposal of a schema record for collection `collection` at `expected_version`
/// ([`teseladb_sql::catalog::proposal_id`]): the first eight bytes of its digest, the same on every node.
pub fn schema_request(collection: u32, expected_version: u64) -> u64 {
    let id = teseladb_sql::catalog::proposal_id(&collection.to_string(), expected_version);
    let digest = id.rsplit('-').next().unwrap_or_default();
    u64::from_str_radix(digest, 16).unwrap_or_default()
}

/// The cursor of `answer`, with its first batch and its columns.
fn reply<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    answer: SqlAnswer,
) -> Result<Document, CommandError> {
    let rows = VecDeque::from(answer.rows);
    cursor_reply(ctx, answer.columns, super::query::Source::Done, rows)
}

/// The rows of the first batch the command asks for (`batchSize`), 101 without one.
fn first_batch(cmd: &Document) -> Result<usize, CommandError> {
    Ok(match cmd.get("batchSize") {
        None => DEFAULT_FIRST_BATCH,
        Some(v) => match v {
            Value::Int32(n) => usize::try_from(*n).ok(),
            Value::Int64(n) => usize::try_from(*n).ok(),
            Value::Double(n) if n.is_finite() && *n >= 0.0 => usize::try_from(*n as u64).ok(),
            _ => None,
        }
        .ok_or_else(|| {
            CommandError::new(BAD_VALUE, "batchSize must be a number of zero or more")
        })?,
    })
}

/// The cursor of a statement with `columns`, whose rows are `buffered` and then those of `source`: its first batch
/// (`batchSize`), which a statement that makes its rows as they are asked makes now, and the cursor that keeps the
/// rest. A result that ended in the first batch leaves no cursor.
fn cursor_reply<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    columns: Vec<(String, String)>,
    source: super::query::Source,
    buffered: VecDeque<Document>,
) -> Result<Document, CommandError> {
    let first = first_batch(ctx.cmd)?;
    let mut state = super::query::QueryCursor {
        source,
        buffered,
        skip: 0,
        left: None,
        tail: None,
        read_mark: ctx.backend.read_mark(),
        stream: None,
        origin: None,
        held: 0,
        return_key: false,
    };
    // A failure here drops the state, and with it the statement.
    let (batch, short) = state.batch(&mut *ctx.backend, Some(first))?;
    if let super::query::Source::Sql { rows, want } = &state.source
        && first == 0
    {
        // A first batch of no rows computes none: the statement lets go of its place until the first `getMore`.
        let release = SqlWant { empty: true, ..*want };
        ctx.backend.sql_more(rows, release, SqlLimits::default())?;
    }
    let batch: Vec<Value> = batch.into_iter().map(Value::Document).collect();
    let ns = format!("{}.{CURSOR_COLLECTION}", ctx.db);
    let exhausted =
        short || (state.source == super::query::Source::Done && state.buffered.is_empty());
    let id = super::query::keep(ctx, &ns, state, exhausted, false)?;
    let columns: Vec<Value> = columns
        .into_iter()
        .map(|(name, ty)| Value::Document(Document::new().with("name", name).with("type", ty)))
        .collect();
    let cursor = Document::new().with("id", id).with("ns", ns).with("firstBatch", batch);
    Ok(Document::new().with("cursor", cursor).with("columns", columns).with("ok", 1.0))
}

/// Runs `job` with `runner`: analysed, planned over its tables, optimized, made physical and driven, in the thread
/// that calls it.
///
/// # Errors
///
/// The statement's error with its code.
pub fn run_job(job: SqlJob, runner: &mut dyn Runner) -> Result<SqlAnswer, CommandError> {
    match open_job(job, runner)? {
        Opened::Answer(answer) => Ok(answer),
        Opened::Batches { schema, batches } => answer_of(&schema, &batches),
        Opened::Tree { root, env } => {
            let schema = root.op().schema();
            let batches = runner.drive(root, env).map_err(|e| command_error(&e))?;
            answer_of(&schema, &batches)
        }
        Opened::Running { .. } => Err(CommandError::new(
            crate::error::INTERNAL_ERROR,
            "a statement opened for a cursor runs whole only through its node",
        )),
    }
}

/// Plans `job` with `runner` up to where its rows begin, in the thread that calls it: analysed, planned over its
/// tables, optimized and made physical; then its tree of operators to drive ([`Runner::open_plan`]), or what it
/// answered without operators.
///
/// # Errors
///
/// The statement's error with its code.
pub fn open_job(job: SqlJob, runner: &mut dyn Runner) -> Result<Opened, CommandError> {
    if job
        .interrupt
        .as_ref()
        .is_some_and(|killed| killed.load(std::sync::atomic::Ordering::Acquire))
    {
        return Err(CommandError::new(crate::error::INTERRUPTED, "operation was interrupted"));
    }
    let statement = &job.statement;
    let mut catalog = StatementCatalog::new(job.database.clone());
    let mut tables = BTreeMap::new();
    for table in job.tables {
        let schema = table_schema(&table).map_err(|e| command_error(&e))?;
        let source =
            Rc::new(CollectionSource::new(table.name.clone(), schema, TableKind::Collection));
        catalog = catalog.with_source(table.name.clone(), Rc::clone(&source) as _);
        tables.insert(table.name, (source, table.data));
    }
    let reader: Rc<RefCell<dyn scan::TableRead>> = Rc::new(RefCell::new(job.reader));
    let start = || Vars::new(Vec::new()).map_err(|e| CommandError::new(BAD_VALUE, e.to_string()));
    let mut catalogue = BTreeMap::new();
    if let Some(visible) = &job.introspection {
        // `pg_settings` and the functions show the variables of the statement's session, as `SET` left them (FR-072,
        // FR-077); a statement without a session has the defaults.
        let vars = match &job.session {
            Some(lsid) => {
                let fresh = start()?;
                SESSIONS.with(|s| {
                    let mut s = s.borrow_mut();
                    s.get_or_start(SessionKey::Logical(lsid.clone()), || fresh).vars().clone()
                })
            }
            None => start()?,
        };
        let tables = catalog_tables(visible, &vars);
        let facts = SessionFacts {
            // The protocol's name, then what the BI port announces as `server_version`: the connectors of the
            // protocol (the SQL toolkit behind several BI tools) read the major number after that name.
            version: format!(
                "{} {} (TeselaDB {})",
                teseladb_names::SQL_WIRE_PROTOCOL,
                teseladb_names::sql_wire_types::ANNOUNCED_SERVER_VERSION,
                env!("CARGO_PKG_VERSION")
            ),
            backend_pid: 0,
        };
        catalog = register(catalog, &tables, functions(visible, &vars, &facts));
        catalogue.extend(tables.into_iter().map(|table| (table.name, table.rows)));
    }
    if job.parameter_types {
        let types = teseladb_sql::session::parameter_types(statement, &catalog)
            .map_err(|e| command_error(&e))?;
        let fields: Vec<teseladb_columns::datatypes::Field> = types
            .into_iter()
            .enumerate()
            .map(|(i, ty)| {
                let ty = ty.unwrap_or(DataType::Null);
                teseladb_columns::datatypes::Field::new(format!("${}", i + 1), ty, true)
            })
            .collect();
        return Ok(Opened::Batches { schema: Rc::new(Schema::new(fields)), batches: Vec::new() });
    }
    let answer = match job.session {
        Some(lsid) => {
            let vars = start()?;
            SESSIONS.with(|s| {
                let mut s = s.borrow_mut();
                let session = s.get_or_start(SessionKey::Logical(lsid), || vars);
                session.run(statement, &catalog, &job.parameters)
            })
        }
        None => Session::new(start()?).run(statement, &catalog, &job.parameters),
    }
    .map_err(|e| command_error(&e))?;
    let computed = |batch: Batch| Opened::Batches { schema: batch.schema(), batches: vec![batch] };
    let opened = match answer {
        Answer::Plan(LogicalPlan::Show(Show {
            kind: kind @ (ShowKind::Tables | ShowKind::Columns { .. }),
            ..
        })) => Opened::Answer(shown(&kind, &catalogue, &job.database)?),
        Answer::Plan(LogicalPlan::Show(Show { kind: ShowKind::Functions { filter }, .. })) => {
            computed(functions_shown(filter.as_deref()).map_err(|e| command_error(&e))?)
        }
        Answer::Plan(plan) => {
            // `EXPLAIN` and `EXPLAIN ANALYZE` plan the statement they wrap; the `explain` command, the statement.
            let (plan, explaining) = match plan {
                LogicalPlan::Explain(e) => (
                    Rc::unwrap_or_clone(e.plan),
                    Some(Explaining::Rows { format: e.explain_format, analyze: false }),
                ),
                LogicalPlan::Analyze(a) => (
                    Rc::unwrap_or_clone(a.input),
                    Some(Explaining::Rows { format: ExplainFormat::Indent, analyze: true }),
                ),
                plan => (plan, job.explain.map(|ask| Explaining::Document(ask.analyze))),
            };
            let plan = runner
                .optimize(plan, catalog.config(), job.now_micros)
                .map_err(|e| command_error(&e))?;
            let database = job.database.as_str();
            let physical =
                create_physical_plan(&plan, &|t: &TableReference| runner.ranges(t, database))
                    .map_err(|e| command_error(&e))?;
            let rows = usize::try_from(job.params.batch_rows).ok().filter(|&r| r > 0);
            let rows = rows.unwrap_or(REACTOR_BATCH_ROWS);
            let mut scans = Scans {
                database,
                tables: &tables,
                rows,
                logical: logical_scans(&plan),
                reader,
                concern: job.concern,
                catalogue: &catalogue,
            };
            let limit = usize::try_from(job.params.statement_memory_bytes).unwrap_or(usize::MAX);
            let env = StatementEnv::new(job.now_micros, job.seed, runner.memory())
                .with_batch_rows(rows)
                .with_client_batch_rows(usize::try_from(job.params.batch_rows).ok())
                .with_operator_memory_limit(limit);
            let env = Rc::new(env);
            match explaining {
                None => {
                    runner.open_plan(physical, &mut scans, env).map_err(|e| command_error(&e))?
                }
                Some(explaining) => {
                    let plans = Plans { logical: &plan, physical };
                    let answer = explained(explaining, plans, runner, &mut scans, env)
                        .map_err(|e| command_error(&e))?;
                    Opened::Answer(answer)
                }
            }
        }
        Answer::Rows(batch) => computed(batch),
        Answer::Set | Answer::Accepted(_) | Answer::Cleaned => {
            Opened::Batches { schema: Rc::new(Schema::empty()), batches: Vec::new() }
        }
    };
    Ok(opened)
}

/// `SHOW FUNCTIONS [LIKE <pattern>]` (FR-072): a row for each function of the node, with its name and its kind
/// (`scalar`, `aggregate`, `window`), sorted by name then kind; `pattern` takes `%` for any text and `_` for one
/// character, as `LIKE` does.
fn functions_shown(pattern: Option<&str>) -> Result<Batch, SqlError> {
    use teseladb_columns::array::StringArray;
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    let registry = teseladb_sql::catalog::function_registry();
    let mut rows: Vec<(String, &'static str)> = [
        (registry.udfs(), "scalar"),
        (registry.udafs(), "aggregate"),
        (registry.udwfs(), "window"),
    ]
    .into_iter()
    .flat_map(|(names, kind)| names.into_iter().map(move |name| (name, kind)))
    .filter(|(name, _)| pattern.is_none_or(|p| like(name, p)))
    .collect();
    rows.sort_unstable();
    let schema = Rc::new(Schema::new(vec![
        Field::new("function_name", DataType::Utf8, false),
        Field::new("function_type", DataType::Utf8, false),
    ]));
    let names = StringArray::from_iter_values(rows.iter().map(|(name, _)| name.as_str()));
    let kinds = StringArray::from_iter_values(rows.iter().map(|(_, kind)| *kind));
    Ok(RecordBatch::try_new(schema, vec![Rc::new(names), Rc::new(kinds)])?)
}

/// Whether `text` matches the `LIKE` pattern `pattern` (`%` any text, `_` one character, no escape).
fn like(text: &str, pattern: &str) -> bool {
    let (text, pattern): (Vec<char>, Vec<char>) =
        (text.chars().collect(), pattern.chars().collect());
    // The classic two-pointer match with the last `%` to go back to.
    let (mut t, mut p, mut star, mut mark) = (0, 0, None, 0);
    while t < text.len() {
        match pattern.get(p) {
            Some('%') => {
                star = Some(p);
                mark = t;
                p += 1;
            }
            Some(&c) if c == '_' || c == text[t] => {
                t += 1;
                p += 1;
            }
            _ => match star {
                Some(s) => {
                    p = s + 1;
                    mark += 1;
                    t = mark;
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '%')
}

/// The columns `SHOW COLUMNS` gives of each column of a table, as the original gives them.
const SHOWN_COLUMNS: [&str; 6] =
    ["table_catalog", "table_schema", "table_name", "column_name", "data_type", "is_nullable"];

/// `SHOW TABLES` and `SHOW COLUMNS FROM <table>` (`contracts/sql-command.md`): the rows of `information_schema`'s
/// `tables`, and those of its `columns` of the table, over what the user can list (FR-024).
fn shown(
    kind: &ShowKind,
    catalogue: &BTreeMap<TableName, RecordBatch>,
    database: &str,
) -> Result<SqlAnswer, CommandError> {
    let table = |name: &str| {
        catalogue.get(&TableName::new(INFORMATION_SCHEMA, name)).ok_or_else(|| {
            CommandError::new(BAD_VALUE, format!("no table {INFORMATION_SCHEMA}.{name}"))
        })
    };
    match kind {
        ShowKind::Columns { table_ref, .. } => {
            let name = table_of(table_ref, database).map_err(|e| command_error(&e))?;
            let columns_table = table("columns")?;
            let all = answer_of(&columns_table.schema(), std::slice::from_ref(columns_table))?;
            let of_table = |row: &Document| {
                row.get("table_schema") == Some(&Value::from(name.database.as_str()))
                    && row.get("table_name") == Some(&Value::from(name.collection.as_str()))
            };
            let columns: Vec<(String, String)> = all
                .columns
                .into_iter()
                .filter(|(name, _)| SHOWN_COLUMNS.contains(&name.as_str()))
                .collect();
            let pick = |row: &Document| {
                columns.iter().fold(Document::new(), |out, (key, _)| {
                    out.with(key.as_str(), row.get(key).cloned().unwrap_or(Value::Null))
                })
            };
            let rows = all.rows.iter().filter(|row| of_table(row)).map(pick).collect();
            Ok(SqlAnswer { columns, rows, explained: None })
        }
        _ => {
            let tables = table("tables")?;
            answer_of(&tables.schema(), std::slice::from_ref(tables))
        }
    }
}

/// What an explained statement answers.
#[derive(Debug, Clone)]
enum Explaining {
    /// The rows `plan_type` and `plan` of `EXPLAIN` in `format`, or of `EXPLAIN ANALYZE`.
    Rows { format: ExplainFormat, analyze: bool },
    /// The document of the `explain` command, with the counters when it is `true`.
    Document(bool),
}

/// The plans of an explained statement: the optimized logical one and the physical one.
struct Plans<'a> {
    logical: &'a LogicalPlan,
    physical: PhysicalPlan,
}

/// The answer of an explained statement (FR-039): its plans, and when analyzed, the counters of each operator after
/// running it with `runner` (its rows are not answered).
fn explained(
    explaining: Explaining,
    plans: Plans<'_>,
    runner: &mut dyn Runner,
    scans: &mut dyn ScanFactory,
    env: Rc<StatementEnv>,
) -> Result<SqlAnswer, SqlError> {
    let Plans { logical, physical } = plans;
    let staged = runner.stages(&physical)?;
    let analyze =
        matches!(explaining, Explaining::Rows { analyze: true, .. } | Explaining::Document(true));
    let counters = match analyze {
        true => Some(runner.analyze_plan(physical.clone(), scans, env)?.1),
        false => None,
    };
    let archived = |table: &str| runner.archived(table);
    let rows: Vec<(&str, String)> = match explaining {
        Explaining::Document(_) => {
            let document = explain_document_with(logical, &staged, counters.as_ref(), &archived);
            return Ok(SqlAnswer { explained: Some(document), ..SqlAnswer::default() });
        }
        Explaining::Rows { analyze: true, .. } => {
            let text = explain_text_with(logical, &staged, counters.as_ref(), &archived);
            let stages = text.split_once("Physical plan:\n").map_or(text.as_str(), |(_, s)| s);
            vec![
                ("logical_plan", logical.display_indent().to_string()),
                ("physical_plan_with_metrics", stages.to_owned()),
            ]
        }
        Explaining::Rows { format: ExplainFormat::Indent, .. } => vec![
            ("logical_plan", logical.display_indent().to_string()),
            ("physical_plan", teseladb_sqlexec::stage::explain_with(&staged, &archived)),
        ],
        Explaining::Rows { format: ExplainFormat::Tree, .. } => {
            vec![("physical_plan", physical.to_string())]
        }
        Explaining::Rows { format: ExplainFormat::Graphviz, .. } => {
            vec![("logical_plan", logical.display_graphviz().to_string())]
        }
        Explaining::Rows { format: ExplainFormat::NestedJSON, .. } => {
            vec![("logical_plan", logical.display_pg_json().to_string())]
        }
    };
    let rows = rows
        .into_iter()
        .map(|(kind, plan)| Document::new().with("plan_type", kind).with("plan", plan))
        .collect();
    let columns = ["plan_type", "plan"].map(|name| (name.to_owned(), DataType::Utf8.to_string()));
    Ok(SqlAnswer { columns: columns.to_vec(), rows, explained: None })
}

/// The schema of `table`: the one the catalog keeps, or the one a sample of its documents gives.
fn table_schema(table: &SqlTable) -> Result<SchemaRef, SqlError> {
    let kept = table.schema.as_ref().and_then(|e| e.schema.as_ref().map(|r| (r, e.version)));
    let schema = match kept {
        Some((record, version)) => {
            schema_of(record, version).map_err(|e| SqlError::Plan(e.to_string()))?
        }
        None => {
            let samples = table
                .sample
                .iter()
                .map(|bytes| Document::from_stored(bytes.clone()))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| {
                    SqlError::Execution(format!("a stored document is not BSON: {e:?}"))
                })?;
            sample_schema(&samples)
        }
    };
    Ok(Rc::new(schema.table_schema()))
}

/// A scan of the optimized logical plan: its table, the columns it reads (those of its projection, then those its
/// filters name, as the physical planner orders them), its filters and its limit.
#[derive(Debug)]
struct LogicalScan {
    table: TableReference,
    read: Vec<usize>,
    filters: Vec<Expr>,
    fetch: Option<usize>,
}

/// The scans of `plan` and of its subqueries.
fn logical_scans(plan: &LogicalPlan) -> Vec<LogicalScan> {
    let mut scans = Vec::new();
    // The visit fails only when its closure does, and this one always goes on.
    let _ = plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            let table = scan.source.schema();
            let mut read =
                scan.projection.clone().unwrap_or_else(|| (0..table.fields().len()).collect());
            for filter in &scan.filters {
                for column in filter.column_refs() {
                    if let Ok(index) = table.index_of(&column.name)
                        && !read.contains(&index)
                    {
                        read.push(index);
                    }
                }
            }
            scans.push(LogicalScan {
                table: scan.table_name.clone(),
                read,
                filters: scan.filters.clone(),
                fetch: scan.fetch,
            });
        }
        Ok(TreeNodeRecursion::Continue)
    });
    scans
}

/// The scans of a statement: each reads its table with the statement's reader, or decodes the documents the
/// command read before.
struct Scans<'a> {
    database: &'a str,
    tables: &'a BTreeMap<TableName, (Rc<CollectionSource>, TableData)>,
    rows: usize,
    logical: Vec<LogicalScan>,
    reader: Rc<RefCell<dyn scan::TableRead>>,
    concern: ReadConcern,
    /// The rows of the tables of the introspection the statement may read.
    catalogue: &'a BTreeMap<TableName, RecordBatch>,
}

impl ScanFactory for Scans<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>, SqlError> {
        let name = table_of(&spec.table, self.database)?;
        // A table of the protocol's catalogue may be named without its schema.
        let in_catalogue = self.catalogue.get(&name).or_else(|| match spec.table.schema() {
            None => self.catalogue.get(&TableName::new(PG_CATALOG, spec.table.table())),
            Some(_) => None,
        });
        if let Some(rows) = in_catalogue {
            let read = match &spec.projection {
                Some(columns) => rows.project(columns)?,
                None => rows.clone(),
            };
            // A scan may read no column of the table (`x IN (SELECT ... FROM information_schema...)` that only
            // counts its rows): the batch keeps its rows by their count.
            let batch = with_rows(&spec.schema, read.columns().to_vec(), read.num_rows())?;
            return Ok(Box::new(BatchSource::new(Rc::clone(&spec.schema), vec![batch])));
        }
        let (source, data) = self
            .tables
            .get(&name)
            .ok_or_else(|| SqlError::Plan(format!("table '{}' not found", name.namespace())))?;
        let schema = source.schema();
        let all: Vec<usize> = (0..schema.fields().len()).collect();
        let projection = spec.projection.clone().unwrap_or(all);
        match data {
            TableData::Spans { spans, fields } => {
                // The filters and the limit of the logical scan this one lowers: what the read evaluates where the
                // documents are, and where it may stop.
                let found = self
                    .logical
                    .iter()
                    .position(|l| l.table == spec.table && l.read == projection)
                    .map(|i| self.logical.remove(i));
                let (filters, fetch) = found.map_or((Vec::new(), None), |l| (l.filters, l.fetch));
                let limit = if filters.is_empty() { fetch } else { None };
                let request = scan_request(source, Some(&projection), &filters, limit);
                let scan = scan::TableScan::new(
                    Rc::clone(&self.reader),
                    schema,
                    &projection,
                    &request,
                    spans.clone(),
                    self.concern,
                    fields.clone(),
                )
                .map_err(|e| SqlError::Plan(e.errmsg))?
                .of_table(&name.database, &name.collection);
                Ok(Box::new(scan))
            }
            TableData::Documents(documents) => {
                let mut decoder = BatchDecoder::new(schema, Some(&projection));
                let mut batches = Vec::new();
                for chunk in documents.chunks(self.rows.max(1)) {
                    for document in chunk {
                        decoder
                            .push_row(document)
                            .map_err(|e| SqlError::Execution(e.to_string()))?;
                    }
                    let batch = decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
                    // A scan may read no column (`count(*)`): the batch keeps its rows by their count.
                    batches.push(with_rows(
                        &spec.schema,
                        batch.columns().to_vec(),
                        batch.num_rows(),
                    )?);
                }
                scan::count_mismatches(&name.database, &name.collection, decoder.mismatches());
                Ok(Box::new(BatchSource::new(Rc::clone(&spec.schema), batches)))
            }
        }
    }
}

/// The batch of `columns` under `schema` with `rows` rows: a batch without columns keeps its rows by their count.
pub(crate) fn with_rows(
    schema: &SchemaRef,
    columns: Vec<ArrayRef>,
    rows: usize,
) -> Result<RecordBatch, teseladb_columns::error::ArrowError> {
    let options = RecordBatchOptions::new().with_row_count(Some(rows));
    RecordBatch::try_new_with_options(Rc::clone(schema), columns, &options)
}

/// The table a reference of the plan names: the planner keeps it as the statement wrote it, so a name without a
/// database is of the session's.
fn table_of(reference: &TableReference, database: &str) -> Result<TableName, SqlError> {
    let parts: Vec<&str> = match reference.schema() {
        Some(schema) => vec![schema, reference.table()],
        None => vec![reference.table()],
    };
    TableName::resolve(&parts, database)
        .ok_or_else(|| SqlError::Plan(format!("no table is named {reference}")))
}

/// The columns of `schema` and the rows of `batches`.
fn answer_of(schema: &Schema, batches: &[Batch]) -> Result<SqlAnswer, CommandError> {
    let columns = columns_of(schema);
    let mut rows = Vec::with_capacity(batches.iter().map(RecordBatch::num_rows).sum());
    for batch in batches {
        rows.extend(rows_of(batch, &columns)?);
    }
    Ok(SqlAnswer { columns, rows, explained: None })
}

/// The names and the types of the columns of a result of `schema`; a name that repeats gets `_2`, `_3`…
/// (`contracts/sql-command.md`).
#[must_use]
pub fn columns_of(schema: &Schema) -> Vec<(String, String)> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut columns = Vec::with_capacity(schema.fields().len());
    for field in schema.fields() {
        let n = seen.entry(field.name().as_str()).or_insert(0);
        *n += 1;
        let name = if *n == 1 { field.name().clone() } else { format!("{}_{n}", field.name()) };
        columns.push((name, field.data_type().to_string()));
    }
    columns
}

/// A document for each row of `batch`, with a key for each of `columns` ([`columns_of`] of its schema) in order.
///
/// # Errors
///
/// `BadValue` for a value without a BSON form (a decimal out of the range of Decimal128).
pub fn rows_of(batch: &Batch, columns: &[(String, String)]) -> Result<Vec<Document>, CommandError> {
    let mut rows = Vec::with_capacity(batch.num_rows());
    for row in 0..batch.num_rows() {
        let mut document = Document::new();
        for (i, (name, _)) in columns.iter().enumerate() {
            document.push(name.as_str(), value_at(batch.column(i).as_ref(), row)?);
        }
        rows.push(document);
    }
    Ok(rows)
}

/// The field of a document of a statement's cursor asked for as Arrow ([`SqlWant::arrow`]): the bytes of messages of
/// the Arrow stream, each with its marker and its length, as the stream writes them (the contract of the HTTP and Flight SQL ports).
pub const ARROW_BYTES: &str = "ipc";
/// The most bytes of messages a document carries: a batch whose messages pass it goes in two halves, so that a
/// document stays under the largest document of 16 MiB.
pub const ARROW_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;

fn arrow_error(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(crate::error::INTERNAL_ERROR, format!("the rows do not write as Arrow: {e}"))
}

fn arrow_document(bytes: Vec<u8>) -> Document {
    Document::new().with(ARROW_BYTES, Value::Binary { subtype: 0, bytes })
}

/// The bytes of the messages that document `doc` of a cursor asked for as Arrow carries.
#[must_use]
pub fn arrow_bytes(doc: &Document) -> Option<&[u8]> {
    match doc.get(ARROW_BYTES) {
        Some(Value::Binary { bytes, .. }) => Some(bytes.as_slice()),
        _ => None,
    }
}

/// The schema of the Arrow messages of a result of `schema`: its fields, with their types, nullability and metadata,
/// named with the unique names of `columns` ([`columns_of`]), as the rows' keys are (FR-074, FR-076).
#[must_use]
pub fn stream_schema(schema: &Schema, columns: &[(String, String)]) -> SchemaRef {
    let fields: Vec<teseladb_columns::datatypes::Field> = schema
        .fields()
        .iter()
        .zip(columns)
        .map(|(field, (name, _))| (**field).clone().with_name(name.as_str()))
        .collect();
    Rc::new(Schema::new(fields))
}

/// The document of the schema message of a result of Arrow schema `schema` ([`stream_schema`]): the first a cursor
/// asked for as Arrow gives.
///
/// # Errors
///
/// `InternalError` for a type the format does not write.
pub fn arrow_schema_document(schema: &Schema) -> Result<Document, CommandError> {
    let mut bytes = Vec::new();
    teseladb_columns::ipc::schema_message(schema).map_err(arrow_error)?.encapsulate(&mut bytes);
    Ok(arrow_document(bytes))
}

/// The documents of the messages of `batch` (its dictionaries, then the batch) under Arrow schema `schema`: one, or
/// more when they pass [`ARROW_DOCUMENT_BYTES`]; none for a batch without rows. The batch's columns go as they are,
/// with the types the statement gave them.
///
/// # Errors
///
/// `InternalError` for a batch that does not fit `schema` or a type the format does not write.
pub fn arrow_documents(batch: &Batch, schema: &SchemaRef) -> Result<Vec<Document>, CommandError> {
    if batch.num_rows() == 0 {
        return Ok(Vec::new());
    }
    // A result without columns keeps its rows by their count.
    let batch =
        with_rows(schema, batch.columns().to_vec(), batch.num_rows()).map_err(arrow_error)?;
    let mut out = Vec::new();
    arrow_halves(&batch, &mut out)?;
    Ok(out)
}

/// How a statement's batches go to its cursor: its columns for the rows, its Arrow schema for the messages, and
/// whether the schema's message went already (FR-073, FR-074, FR-076).
#[derive(Debug, Clone)]
pub struct SqlShape {
    /// The names, made unique, and the types of its columns.
    pub columns: Vec<(String, String)>,
    /// The schema of its Arrow messages.
    pub arrow: SchemaRef,
    schema_given: bool,
}

impl SqlShape {
    /// The shape of a result of `schema` ([`columns_of`], [`stream_schema`]).
    #[must_use]
    pub fn of(schema: &Schema) -> SqlShape {
        let columns = columns_of(schema);
        let arrow = stream_schema(schema, &columns);
        SqlShape { columns, arrow, schema_given: false }
    }

    /// The shape of a result with `columns`, whose Arrow messages have schema `arrow`.
    #[must_use]
    pub fn with(columns: Vec<(String, String)>, arrow: SchemaRef) -> SqlShape {
        SqlShape { columns, arrow, schema_given: false }
    }

    /// The answer to an ask `want` with `batch` (none: no rows), `done` once nothing follows: its rows as documents,
    /// or its Arrow messages, after the schema's at the first ask for Arrow. An ask that takes nothing gives nothing.
    ///
    /// # Errors
    ///
    /// `BadValue` for a value without a BSON form; `InternalError` for a type the Arrow format does not write.
    pub fn part(
        &mut self,
        want: SqlWant,
        batch: Option<&Batch>,
        done: bool,
    ) -> Result<SqlPart, CommandError> {
        if want.empty {
            return Ok(SqlPart::default());
        }
        let mut documents = Vec::new();
        if want.arrow && !self.schema_given {
            documents.push(arrow_schema_document(&self.arrow)?);
            self.schema_given = true;
        }
        if let Some(batch) = batch {
            if want.arrow {
                documents.extend(arrow_documents(batch, &self.arrow)?);
            } else {
                documents.extend(rows_of(batch, &self.columns)?);
            }
        }
        Ok(SqlPart { documents, done })
    }
}

fn arrow_halves(batch: &RecordBatch, out: &mut Vec<Document>) -> Result<(), CommandError> {
    let mut bytes = Vec::new();
    for message in teseladb_columns::ipc::batch_messages(batch).map_err(arrow_error)? {
        message.encapsulate(&mut bytes);
    }
    let rows = batch.num_rows();
    if bytes.len() <= ARROW_DOCUMENT_BYTES || rows < 2 {
        out.push(arrow_document(bytes));
        return Ok(());
    }
    let half = rows / 2;
    arrow_halves(&compacted(batch, 0, half)?, out)?;
    arrow_halves(&compacted(batch, half, rows - half)?, out)
}

/// Rows `offset..offset + len` of `batch` in buffers of their own: a slice would keep, and the writer write, the
/// buffers of the whole batch.
fn compacted(batch: &RecordBatch, offset: usize, len: usize) -> Result<RecordBatch, CommandError> {
    use teseladb_columns::data::transform::MutableArrayData;
    let mut columns = Vec::with_capacity(batch.num_columns());
    for column in batch.columns() {
        let data = column.to_data();
        let mut copy = MutableArrayData::new(vec![&data], false, len);
        copy.try_extend(0, offset, offset + len).map_err(arrow_error)?;
        columns.push(teseladb_columns::array::make_array(copy.freeze()));
    }
    with_rows(&batch.schema(), columns, len).map_err(arrow_error)
}

/// The BSON value of row `row` of `array` (`contracts/sql-command.md`, types of the result).
fn value_at(array: &dyn Array, row: usize) -> Result<Value, CommandError> {
    // A column of type Null (`SELECT NULL AS role`, as Metabase writes) has no null buffer, so `is_null` is false.
    if array.is_null(row) || *array.data_type() == DataType::Null {
        return Ok(Value::Null);
    }
    match array.data_type() {
        DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(_, _) => {
            let scalar = ScalarValue::try_from_array(array, row).map_err(|e| command_error(&e))?;
            let values = match scalar {
                ScalarValue::List(list) => list.value(0),
                ScalarValue::LargeList(list) => list.value(0),
                ScalarValue::FixedSizeList(list) => list.value(0),
                _ => return Ok(Value::Null),
            };
            (0..values.len())
                .map(|i| value_at(values.as_ref(), i))
                .collect::<Result<_, _>>()
                .map(Value::Array)
        }
        DataType::Struct(fields) => {
            let s = array.as_struct();
            let mut document = Document::new();
            for (i, field) in fields.iter().enumerate() {
                document.push(field.name().as_str(), value_at(s.column(i).as_ref(), row)?);
            }
            Ok(Value::Document(document))
        }
        _ => scalar_value(ScalarValue::try_from_array(array, row).map_err(|e| command_error(&e))?),
    }
}

/// The BSON value of a scalar that is not a list or a structure.
fn scalar_value(scalar: ScalarValue) -> Result<Value, CommandError> {
    let micros_ms = |v: i64, unit: TimeUnit| match unit {
        TimeUnit::Second => v.saturating_mul(1_000),
        TimeUnit::Millisecond => v,
        TimeUnit::Microsecond => v.div_euclid(1_000),
        TimeUnit::Nanosecond => v.div_euclid(1_000_000),
    };
    Ok(match scalar {
        ScalarValue::Boolean(Some(b)) => Value::Boolean(b),
        ScalarValue::Int8(Some(v)) => Value::Int64(v.into()),
        ScalarValue::Int16(Some(v)) => Value::Int64(v.into()),
        ScalarValue::Int32(Some(v)) => Value::Int64(v.into()),
        ScalarValue::Int64(Some(v)) => Value::Int64(v),
        ScalarValue::UInt8(Some(v)) => Value::Int64(v.into()),
        ScalarValue::UInt16(Some(v)) => Value::Int64(v.into()),
        ScalarValue::UInt32(Some(v)) => Value::Int64(v.into()),
        ScalarValue::UInt64(Some(v)) => match i64::try_from(v) {
            Ok(v) => Value::Int64(v),
            Err(_) => Value::Double(v as f64),
        },
        ScalarValue::Float32(Some(v)) => Value::Double(v.into()),
        ScalarValue::Float64(Some(v)) => Value::Double(v),
        ScalarValue::Decimal128(Some(v), _, scale) => {
            Decimal128::from_parts(v < 0, v.unsigned_abs(), -i32::from(scale))
                .map(Value::Decimal128)
                .ok_or_else(|| {
                    CommandError::new(BAD_VALUE, "a decimal out of the range of Decimal128")
                })?
        }
        ScalarValue::Utf8(Some(s))
        | ScalarValue::LargeUtf8(Some(s))
        | ScalarValue::Utf8View(Some(s)) => Value::String(s),
        ScalarValue::FixedSizeBinary(12, Some(bytes)) => {
            match <[u8; 12]>::try_from(bytes.as_slice()) {
                Ok(id) => Value::ObjectId(id),
                Err(_) => Value::Binary { subtype: 0, bytes },
            }
        }
        ScalarValue::Binary(Some(bytes))
        | ScalarValue::LargeBinary(Some(bytes))
        | ScalarValue::BinaryView(Some(bytes))
        | ScalarValue::FixedSizeBinary(_, Some(bytes)) => Value::Binary { subtype: 0, bytes },
        ScalarValue::TimestampSecond(Some(v), _) => Value::DateTime(micros_ms(v, TimeUnit::Second)),
        ScalarValue::TimestampMillisecond(Some(v), _) => Value::DateTime(v),
        ScalarValue::TimestampMicrosecond(Some(v), _) => {
            Value::DateTime(micros_ms(v, TimeUnit::Microsecond))
        }
        ScalarValue::TimestampNanosecond(Some(v), _) => {
            Value::DateTime(micros_ms(v, TimeUnit::Nanosecond))
        }
        ScalarValue::Date32(Some(days)) => {
            Value::DateTime(i64::from(days).saturating_mul(86_400_000))
        }
        ScalarValue::Date64(Some(ms)) => Value::DateTime(ms),
        ScalarValue::IntervalMonthDayNano(Some(v)) => Value::Document(
            Document::new()
                .with("months", i64::from(v.months))
                .with("days", i64::from(v.days))
                .with("nanos", v.nanoseconds),
        ),
        ScalarValue::IntervalYearMonth(Some(months)) => Value::Document(
            Document::new()
                .with("months", i64::from(months))
                .with("days", 0_i64)
                .with("nanos", 0_i64),
        ),
        ScalarValue::IntervalDayTime(Some(v)) => Value::Document(
            Document::new()
                .with("months", 0_i64)
                .with("days", i64::from(v.days))
                .with("nanos", i64::from(v.milliseconds).saturating_mul(1_000_000)),
        ),
        other if other.is_null() => Value::Null,
        other => Value::String(other.to_string()),
    })
}

/// The error of the command for `error`, with the code of `contracts/sql-command.md`.
pub fn command_error(error: &SqlError) -> CommandError {
    if let Some(coded) = teseladb_sqlexec::error::coded_of(error) {
        return CommandError::new(
            Code { code: coded.code, name: coded.name },
            coded.message.clone(),
        );
    }
    let text = error.to_string();
    let code = match error.find_root() {
        SqlError::SQL(e, _) if matches!(**e, ParserError::NotSupported(_)) => COMMAND_NOT_SUPPORTED,
        SqlError::SQL(..) => FAILED_TO_PARSE,
        SqlError::NotImplemented(_) => COMMAND_NOT_SUPPORTED,
        SqlError::Plan(m) if m.contains("not found") && m.starts_with("table") => {
            NAMESPACE_NOT_FOUND
        }
        SqlError::Plan(m) if is_type_mismatch(m) => TYPE_MISMATCH,
        _ => BAD_VALUE,
    };
    let unknown_column = matches!(
        error.find_root(),
        SqlError::SchemaError(e, _)
            if matches!(**e, teseladb_sqlplan::common::error::SchemaError::FieldNotFound { .. })
    );
    let mut error = CommandError::new(code, text);
    if code == COMMAND_NOT_SUPPORTED {
        // A statement out of scope (FR-022): the SQLSTATE the port of the BI tools gives for it.
        error.extra.insert("sqlState", Value::from("0A000"));
    } else if unknown_column {
        // An unknown column (`contracts/sql-command.md`): the command may sample the schema again (FR-019).
        error.extra.insert("sqlState", Value::from(UNKNOWN_COLUMN_SQLSTATE));
    }
    error
}

/// The SQLSTATE of a column the schema does not have.
const UNKNOWN_COLUMN_SQLSTATE: &str = "42703";

/// Whether `error` is that of a column the schema of a table does not have.
fn is_unknown_column(error: &CommandError) -> bool {
    error.extra.get("sqlState") == Some(&Value::from(UNKNOWN_COLUMN_SQLSTATE))
}

/// Whether a planning error says that the types of an expression do not fit together (contract: `TypeMismatch`):
/// the analyzer's coercion finds no common type for an operator, or no signature of a function for its arguments.
fn is_type_mismatch(message: &str) -> bool {
    const TYPE_ERRORS: [&str; 4] = [
        "Cannot infer common",
        "Cannot coerce",
        "Failed to coerce arguments",
        "No function matches the given name and argument types",
    ];
    TYPE_ERRORS.iter().any(|prefix| message.contains(prefix))
}
