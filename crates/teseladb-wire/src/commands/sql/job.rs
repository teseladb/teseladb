//! A job of the `sql` command run in the thread that calls it: analysed, planned over its tables, optimized, made
//! physical and driven ([`run_job`]) or opened for a cursor ([`open_job`]); what `SHOW` and `EXPLAIN` answer, and the
//! scans the physical planner asks for.

use super::answer::answer_of;
use super::*;
use teseladb_sql::catalog::TIME_ZONE_OPTION;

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
        let source = Rc::new(
            CollectionSource::new(table.name.clone(), schema, TableKind::Collection)
                .with_vector_indexes(table.vector_indexes),
        );
        catalog = catalog.with_source(table.name.clone(), Rc::clone(&source) as _);
        tables.insert(table.name, (source, table.data));
    }
    if let Some(searcher) = job.searcher {
        catalog = catalog.with_searcher(searcher);
    }
    if let Some(passages) = job.passages {
        catalog = catalog.with_passage_models(passages);
    }
    if let Some(embedder) = job.embedder {
        catalog = catalog.with_embedder(embedder);
    }
    let reader: Rc<RefCell<dyn scan::TableRead>> = Rc::new(RefCell::new(job.reader));
    let start = || Vars::new(Vec::new()).map_err(|e| CommandError::new(BAD_VALUE, e.to_string()));
    let mut catalogue = BTreeMap::new();
    if let Some(visible) = &job.introspection {
        // `pg_settings` and the functions show the variables of the statement's session, as `SET` left them (FR-072,
        // FR-077); a statement without a session has the defaults.
        let vars = match &job.session {
            Some(lsid) => session_vars(lsid, start()?),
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
    // The statement's answer and the time zone of its session, which its optimization and its execution keep, so
    // that a constant folded while planning and the same value computed while running are the same instant.
    // The session's variables after the statement also give the planner's options it is optimized with: the search
    // of vector indexes (026 FR-053).
    let mut config = catalog.config().clone();
    let run = |session: &mut Session, config: &mut ConfigOptions| {
        let answer = session.run(statement, &catalog, &job.parameters);
        let options = session.vars().planner_options(config);
        (answer, session.vars().time_zone().to_owned(), options)
    };
    let (answer, time_zone, options) = match job.session {
        Some(lsid) => {
            // The session is taken out of the shard's sessions while the statement runs: planning it may give the
            // core back (`embed()` reads its models from Group 0), and the commands that run meanwhile read and run
            // the other sessions of the shard (probador F001).
            let key = SessionKey::Logical(lsid);
            let vars = start()?;
            let mut session =
                SESSIONS.with_borrow_mut(|s| s.take(key.clone(), || vars)).ok_or_else(|| {
                    CommandError::new(
                        crate::error::CONFLICTING_OPERATION_IN_PROGRESS,
                        "a statement of this session is running",
                    )
                })?;
            let ran = run(&mut session, &mut config);
            SESSIONS.with_borrow_mut(|s| s.put_back(key, session));
            ran
        }
        None => run(&mut Session::new(start()?), &mut config),
    };
    let answer = answer.map_err(|e| command_error(&e))?;
    options.map_err(|e| command_error(&e))?;
    config.set(TIME_ZONE_OPTION, &time_zone).map_err(|e| command_error(&e))?;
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
            let plan =
                runner.optimize(plan, &config, job.now_micros).map_err(|e| command_error(&e))?;
            let database = job.database.as_str();
            let physical =
                create_physical_plan(&plan, &|t: &TableReference| runner.ranges(t, database));
            // An `EXPLAIN` of a statement without a physical plan answers its logical plan and the error, as the
            // original's does; the statement, `EXPLAIN ANALYZE` and the `explain` command fail with it.
            let physical = match (physical, &explaining) {
                (Ok(physical), _) => physical,
                (Err(error), Some(Explaining::Rows { analyze: false, .. })) => {
                    return Ok(Opened::Answer(unplanned(&plan, &error)));
                }
                (Err(error), _) => return Err(command_error(&error)),
            };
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
            let memory = runner.memory();
            let limit = job.params.operator_memory_limit(&memory);
            let env = StatementEnv::new(job.now_micros, job.seed, memory)
                .with_batch_rows(rows)
                .with_client_batch_rows(usize::try_from(job.params.batch_rows).ok())
                .with_operator_memory_limit(limit)
                .with_time_zone(&time_zone);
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

/// The rows of an `EXPLAIN` whose statement has no physical plan: its logical plan and the error of the physical
/// planning (`physical_plan_error`).
fn unplanned(logical: &LogicalPlan, error: &SqlError) -> SqlAnswer {
    explain_rows(vec![
        ("logical_plan", logical.display_indent().to_string()),
        ("physical_plan_error", error.to_string()),
    ])
}

/// The answer of an `EXPLAIN`: a row `plan_type`, `plan` for each plan.
fn explain_rows(rows: Vec<(&str, String)>) -> SqlAnswer {
    let rows = rows
        .into_iter()
        .map(|(kind, plan)| Document::new().with("plan_type", kind).with("plan", plan))
        .collect();
    let columns = ["plan_type", "plan"].map(|name| (name.to_owned(), DataType::Utf8.to_string()));
    SqlAnswer { columns: columns.to_vec(), rows, explained: None }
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
    Ok(explain_rows(rows))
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
    Ok(Rc::new(schema.with_vector_dimensions(&table.vectors).table_schema()))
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
