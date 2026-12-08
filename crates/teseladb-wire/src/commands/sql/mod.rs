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
pub mod search;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod double_filter_tests;

mod answer;
pub mod embed_audit;
mod job;
mod tables;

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
    is_catalog_schema, register, visible_with,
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
use teseladb_sqlplan::expr::logical_plan::vector_search::VectorIndex;
use teseladb_sqlplan::expr::{Show, ShowKind};
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerContext};
use teseladb_sqlplan::sql::scope::StatementKind;

use super::server_params::SqlParams;
use super::{Backend, Ctx, args, lock};
use crate::error::{
    BAD_VALUE, BSON_OBJECT_TOO_LARGE, COMMAND_NOT_FOUND, COMMAND_NOT_SUPPORTED, Code, CommandError,
    FAILED_TO_PARSE, NAMESPACE_NOT_FOUND, TYPE_MISMATCH, UNAUTHORIZED,
};

pub use answer::{
    ARROW_BYTES, ARROW_DOCUMENT_BYTES, SqlShape, arrow_bytes, arrow_documents,
    arrow_schema_document, columns_of, command_error, rows_of, stream_schema,
};
use answer::{is_schema_changed, is_unknown_column};
pub use job::{open_job, run_job};
pub use tables::{can_list, schema_request};
pub(crate) use tables::{is_current, record_schema, sample_of};
use tables::{may_find, table_of_statement, visible_of};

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
    /// The path and the dimensions of each vector field of its vector indexes, which read as `VECTOR(n)` (026
    /// FR-050).
    pub vectors: Vec<(String, i32)>,
    /// The searches its `READY` vector indexes offer an order by a distance (026 FR-053).
    pub vector_indexes: Vec<VectorIndex>,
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
    /// What runs its search functions on the node (026 FR-054, FR-055); `None` for a backend without one, whose
    /// statements refuse them.
    pub searcher: Option<Box<dyn teseladb_sql::table_search::TableSearcher>>,
    /// The models its `chunks()` counts with (026 FR-057); `None` for a backend without them, whose statements
    /// refuse the function.
    pub passages: Option<Box<dyn teseladb_sql::table_chunks::PassageModels>>,
    /// The models its `embed()` embeds with (026 FR-056); `None` for a backend without them, whose statements refuse
    /// the function.
    pub embedder: Option<Box<dyn teseladb_sql::embed::SqlEmbedder>>,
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
    /// The sessions of the SQL of this shard (one per shard, FR-007), by the `lsid` of their commands. Borrowed only
    /// for a lookup, never while a statement runs: a statement takes its session out ([`Sessions::take`]), since
    /// running it may give the core back to the other commands of the shard.
    static SESSIONS: RefCell<Sessions> = RefCell::new(Sessions::default());
    /// The texts of statements this thread parsed.
    static PARSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The value of variable `name` of the SQL session of `lsid` on this shard, as its statements left it; `None` for a
/// session that has run none (its variables are still the defaults). While a statement of the session runs, as they
/// were when it started.
pub fn session_var(lsid: &[u8], name: &str) -> Option<String> {
    SESSIONS.with_borrow(|s| {
        let vars = s.vars(&SessionKey::Logical(lsid.to_vec()))?;
        vars.get(name).map(str::to_owned)
    })
}

/// The variables of the SQL session of `lsid` on this shard, started with `start` when it has none yet.
fn session_vars(lsid: &[u8], start: Vars) -> Vars {
    SESSIONS.with_borrow_mut(|s| {
        let key = SessionKey::Logical(lsid.to_vec());
        if let Some(vars) = s.vars(&key) {
            return vars.clone();
        }
        let started = start.clone();
        // A session started here has no statement running: `get_or_start` always gives it.
        let _ = s.get_or_start(key, || started);
        start
    })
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
    let uses = embed_audit::EmbedUses::default();
    let job = prepare(ctx, &uses)?;
    let sampled: Vec<(u32, u64, Option<u64>)> = job
        .tables
        .iter()
        .filter_map(|t| {
            let entry = t.schema.as_ref()?;
            let record = entry.schema.as_ref()?;
            // A validator's schema takes `_id` and the fields it does not type from a sample (F015).
            matches!(record.source, SqlSchemaSource::Sampled | SqlSchemaSource::Validator)
                .then_some((t.collection, entry.version, record.sampled_at))
        })
        .collect();
    let opened = match ctx.backend.sql_open(job) {
        // The schema of a table changed after the statement was planned (F013): it is planned again, once, with the
        // schema its node keeps now.
        Err(e) if is_schema_changed(&e) => {
            uses.write(ctx.backend);
            let job = prepare(ctx, &uses)?;
            ctx.backend.sql_open(job)
        }
        // A column a sampled schema lacks may have come to the documents since the sample (FR-019): the schemas old
        // enough are sampled again and the statement runs once more.
        Err(e) if is_unknown_column(&e) && resample(ctx, &sampled)? => {
            uses.write(ctx.backend);
            let job = prepare(ctx, &uses)?;
            ctx.backend.sql_open(job)
        }
        opened => opened,
    };
    // The texts the statement sent out so far, whether it ran or failed.
    uses.write(ctx.backend);
    match opened? {
        SqlOpened::Whole(answer) if !want.arrow => reply(ctx, answer),
        SqlOpened::Whole(_) => Err(CommandError::new(
            COMMAND_NOT_SUPPORTED,
            "this node gives the rows of a statement as Arrow only from its SQL group",
        )),
        SqlOpened::Stream { columns, rows } => {
            let source = super::query::Source::Sql { rows, want, uses };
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
        let sample = sample_of(ctx, entry, n, concern)?;
        let schema = tables::computed_schema(entry, &sample, now)?;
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
    let uses = embed_audit::EmbedUses::default();
    let job = SqlJob { explain: Some(ExplainAsk { analyze }), ..prepare(&mut sub, &uses)? };
    let answer = ctx.backend.sql_run(job);
    uses.write(ctx.backend);
    let answer = answer?;
    let explained = answer.explained.unwrap_or_default();
    Ok(explained.with("command", inner.clone()).with("ok", 1.0))
}

/// The job of the statement of the command: its text parsed, its tables authorized and resolved, their schemas and
/// where their rows come from.
fn prepare<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    uses: &embed_audit::EmbedUses,
) -> Result<SqlJob, CommandError> {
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
        searcher: ctx.backend.sql_searcher().map(|inner| {
            Box::new(search::Authorized { inner, privileges: privileges.clone() })
                as Box<dyn teseladb_sql::table_search::TableSearcher>
        }),
        passages: ctx.backend.sql_passage_models(),
        // The tenant of the command's operation, whose `embedTokensPerSecond` its texts count against (FR-071).
        // Its batches sent to a provider leave their audit lines (FR-078).
        embedder: ctx.backend.sql_embedder(tenant, ctx.db, privileges).map(|inner| {
            Box::new(embed_audit::Audited::new(inner, uses.clone()))
                as Box<dyn teseladb_sql::embed::SqlEmbedder>
        }),
    })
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
    if let super::query::Source::Sql { rows, want, .. } = &state.source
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

/// The batch of `columns` under `schema` with `rows` rows: a batch without columns keeps its rows by their count.
pub(crate) fn with_rows(
    schema: &SchemaRef,
    columns: Vec<ArrayRef>,
    rows: usize,
) -> Result<RecordBatch, teseladb_columns::error::ArrowError> {
    let options = RecordBatchOptions::new().with_row_count(Some(rows));
    RecordBatch::try_new_with_options(Rc::clone(schema), columns, &options)
}
