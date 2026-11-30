//! The `sql` command of the drivers' port (025 FR-022, FR-037, FR-042, `contracts/sql-command.md`): a statement of the
//! native SQL over the collections of the cluster, answered as a cursor of documents with a key for each column that
//! `getMore` and `killCursors` follow under the collection `$cmd.sql`.
//!
//! The command reads, in the thread of the command, what the statement needs from the backend: the tables it names,
//! each checked for `find` before it is resolved (FR-024), their schemas and their documents at the statement's read
//! concern. It hands them to [`Backend::sql_run`] as a [`SqlJob`] that owns them, so that a node can run the job in
//! its SQL scheduling group (`teseladb-server`'s `sql` module) while the command's thread waits. [`run_job`] analyses,
//! plans, optimizes and drives the statement with what a [`Runner`] gives it; [`PlainRunner`] drives it in a loop.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_bson::{Decimal128, Document, Value};
use teseladb_columns::array::{Array, AsArray, RecordBatch};
use teseladb_columns::datatypes::{DataType, Schema, SchemaRef, TimeUnit};
use teseladb_meta::catalog::Namespace;
use teseladb_meta::sql_schema::SqlSchemaEntry;
use teseladb_sql::catalog::{StatementCatalog, TableName, schema_of};
use teseladb_sql::infer::sample_schema;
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
use teseladb_sqlparse::parser::ParserError;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{ScalarValue, SqlError, TableReference};
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerContext};

use super::server_params::SqlParams;
use super::{Backend, Ctx, args, lock};
use crate::error::{
    BAD_VALUE, BSON_OBJECT_TOO_LARGE, COMMAND_NOT_FOUND, COMMAND_NOT_SUPPORTED, Code, CommandError,
    FAILED_TO_PARSE, NAMESPACE_NOT_FOUND,
    OPERATION_NOT_SUPPORTED_IN_TRANSACTION as NOT_IN_TRANSACTION, TYPE_MISMATCH, UNAUTHORIZED,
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
    /// The schema the catalog keeps for it, if any.
    pub schema: Option<SqlSchemaEntry>,
    /// The documents the schema is sampled from when the catalog keeps none: the first `sqlSchemaSampleSize`.
    pub sample: usize,
    /// Its documents at the statement's read concern, as BSON.
    pub documents: Vec<Vec<u8>>,
}

/// A statement and everything it reads, owned, so that the node may run it in another thread of its shard.
#[derive(Debug, Clone)]
pub struct SqlJob {
    /// The text.
    pub text: String,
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
}

/// What a statement answers: its columns (name and type) and its rows as documents.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SqlAnswer {
    /// The names, made unique, and the types of the columns.
    pub columns: Vec<(String, String)>,
    /// A document for each row, with a key for each column in their order.
    pub rows: Vec<Document>,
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

    /// The ranges table `table` of the plan is spread over, which the physical planner cuts the plan's stages by
    /// (`table` as the statement names it: resolve it with [`TableName::resolve`] and the session's database). None,
    /// by default: the plan runs whole on this shard.
    fn ranges(&self, _table: &TableReference, _database: &str) -> Vec<RangeInfo> {
        Vec::new()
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
            .with_skip_failing_rules(false);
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
}

/// The command.
///
/// # Errors
///
/// The codes of `contracts/sql-command.md`.
pub fn sql<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let params = lock(ctx.shared).params.sql;
    if !params.enabled {
        return Err(CommandError::new(COMMAND_NOT_FOUND, format!("no such command: '{SQL}'")));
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
    if matches!(ctx.cmd.get("autocommit"), Some(Value::Boolean(false))) {
        return Err(CommandError::new(
            NOT_IN_TRANSACTION,
            "Cannot run 'sql' in a multi-document transaction.",
        ));
    }
    let concern = args::read_concern(ctx.cmd, SQL)?;
    let statements = Analysed::parse_all(&text).map_err(|e| command_error(&e))?;
    let [statement] = statements.as_slice() else {
        return Err(CommandError::new(BAD_VALUE, "the sql command runs one statement"));
    };
    let names = statement.tables(ctx.db).map_err(|e| command_error(&e))?;
    let privileges = ctx.backend.privileges();
    if privileges.is_some() && ctx.backend.authenticated_user().is_none() {
        return Err(CommandError::new(
            UNAUTHORIZED,
            format!("command {SQL} requires authentication"),
        ));
    }
    // `find` on every table before any is resolved: one the user may not read answers 13 whether it exists or not.
    for name in &names {
        let target = Target::collection(&name.database, &name.collection);
        if privileges.as_ref().is_some_and(|p| !authz::allows(p, &target, ActionType::Find)) {
            return Err(CommandError::new(
                UNAUTHORIZED,
                format!("not authorized on {} to execute command {{ {SQL}: ... }}", name.database),
            ));
        }
    }
    let sample = usize::try_from(params.schema_sample_size).unwrap_or(usize::MAX);
    let mut tables = Vec::with_capacity(names.len());
    for name in names {
        let ns = Namespace { db: name.database.clone(), coll: name.collection.clone() };
        let Some(entry) = ctx.backend.collection(&ns)? else {
            return Err(CommandError::new(
                NAMESPACE_NOT_FOUND,
                format!("table '{}' not found", name.namespace()),
            ));
        };
        let schema = ctx.backend.sql_schema(entry.id);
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
        tables.push(SqlTable { name, schema, sample, documents });
    }
    let session = args::lsid(ctx.cmd)?.map(|l| l.to_be_bytes().to_vec());
    let parameters = match ctx.cmd.get("parameters") {
        None => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        Some(_) => return Err(CommandError::new(TYPE_MISMATCH, "parameters must be an array")),
    };
    let job = SqlJob {
        text,
        database: ctx.db.to_owned(),
        session,
        parameters,
        tables,
        now_micros: i64::try_from(ctx.backend.wall_ms()).unwrap_or(i64::MAX).saturating_mul(1_000),
        seed: ctx.backend.random(),
        params,
    };
    let answer = ctx.backend.sql_run(job)?;
    reply(ctx, answer)
}

/// The cursor of `answer`, with its first batch and its columns.
fn reply<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    answer: SqlAnswer,
) -> Result<Document, CommandError> {
    let first = match ctx.cmd.get("batchSize") {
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
    };
    let mut rows = VecDeque::from(answer.rows);
    let batch: Vec<Value> = rows.drain(..first.min(rows.len())).map(Value::Document).collect();
    let ns = format!("{}.{CURSOR_COLLECTION}", ctx.db);
    let exhausted = rows.is_empty();
    let state = super::query::QueryCursor {
        source: super::query::Source::Done,
        buffered: rows,
        skip: 0,
        left: None,
        tail: None,
        read_mark: ctx.backend.read_mark(),
        stream: None,
        origin: None,
        held: 0,
        return_key: false,
    };
    let id = super::query::keep(ctx, &ns, state, exhausted, false)?;
    let columns: Vec<Value> = answer
        .columns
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
    let statements = Analysed::parse_all(&job.text).map_err(|e| command_error(&e))?;
    let [statement] = statements.as_slice() else {
        return Err(CommandError::new(BAD_VALUE, "the sql command runs one statement"));
    };
    let mut catalog = StatementCatalog::new(job.database.clone());
    let mut tables = BTreeMap::new();
    for table in job.tables {
        let schema = table_schema(&table).map_err(|e| command_error(&e))?;
        let source =
            CollectionSource::new(table.name.clone(), Rc::clone(&schema), TableKind::Collection);
        catalog = catalog.with_source(table.name.clone(), Rc::new(source));
        tables.insert(table.name, (schema, table.documents));
    }
    let start = || Vars::new(Vec::new()).map_err(|e| CommandError::new(BAD_VALUE, e.to_string()));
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
    let batches = match answer {
        Answer::Plan(plan) => {
            let plan = runner
                .optimize(plan, catalog.config(), job.now_micros)
                .map_err(|e| command_error(&e))?;
            let database = job.database.as_str();
            let physical =
                create_physical_plan(&plan, &|t: &TableReference| runner.ranges(t, database))
                    .map_err(|e| command_error(&e))?;
            let rows = usize::try_from(job.params.batch_rows).ok().filter(|&r| r > 0);
            let rows = rows.unwrap_or(REACTOR_BATCH_ROWS);
            let mut scans = Scans { database, tables: &tables, rows };
            let limit = usize::try_from(job.params.statement_memory_bytes).unwrap_or(usize::MAX);
            let env = StatementEnv::new(
                job.now_micros,
                job.seed,
                teseladb_columns::account::MemoryAccount::new(usize::MAX),
            )
            .with_batch_rows(rows)
            .with_operator_memory_limit(limit);
            runner.run_plan(physical, &mut scans, Rc::new(env)).map_err(|e| command_error(&e))?
        }
        Answer::Rows(batch) => vec![batch],
        Answer::Set | Answer::Accepted(_) | Answer::Cleaned => Vec::new(),
    };
    answer_of(&batches)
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
                .documents
                .iter()
                .take(table.sample)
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

/// The scans of a statement: each decodes the documents of its table into batches of the columns it reads.
struct Scans<'a> {
    database: &'a str,
    tables: &'a BTreeMap<TableName, (SchemaRef, Vec<Vec<u8>>)>,
    rows: usize,
}

impl ScanFactory for Scans<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>, SqlError> {
        let name = table_of(&spec.table, self.database)?;
        let (schema, documents) = self
            .tables
            .get(&name)
            .ok_or_else(|| SqlError::Plan(format!("table '{}' not found", name.namespace())))?;
        let mut decoder = BatchDecoder::new(Rc::clone(schema), spec.projection.as_deref());
        let mut batches = Vec::new();
        for chunk in documents.chunks(self.rows.max(1)) {
            for document in chunk {
                decoder.push_row(document).map_err(|e| SqlError::Execution(e.to_string()))?;
            }
            let batch = decoder.finish().map_err(|e| SqlError::Execution(e.to_string()))?;
            batches.push(RecordBatch::try_new(Rc::clone(&spec.schema), batch.columns().to_vec())?);
        }
        Ok(Box::new(BatchSource::new(Rc::clone(&spec.schema), batches)))
    }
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

/// The columns and the rows of `batches`; a name that repeats gets `_2`, `_3`… (`contracts/sql-command.md`).
fn answer_of(batches: &[Batch]) -> Result<SqlAnswer, CommandError> {
    let Some(first) = batches.first() else { return Ok(SqlAnswer::default()) };
    let schema: &Schema = &first.schema();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut columns = Vec::with_capacity(schema.fields().len());
    for field in schema.fields() {
        let n = seen.entry(field.name().as_str()).or_insert(0);
        *n += 1;
        let name = if *n == 1 { field.name().clone() } else { format!("{}_{n}", field.name()) };
        columns.push((name, field.data_type().to_string()));
    }
    let mut rows = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let mut document = Document::new();
            for (i, (name, _)) in columns.iter().enumerate() {
                document.push(name.as_str(), value_at(batch.column(i).as_ref(), row)?);
            }
            rows.push(document);
        }
    }
    Ok(SqlAnswer { columns, rows })
}

/// The BSON value of row `row` of `array` (`contracts/sql-command.md`, types of the result).
fn value_at(array: &dyn Array, row: usize) -> Result<Value, CommandError> {
    if array.is_null(row) {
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
    CommandError::new(code, text)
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
