//! The tables a statement names over the catalogue of the cluster (025 FR-018, FR-019, contracts/schema-catalog.md).
//!
//! Each collection and each view of a database is the table `database.collection`; a name without a database uses
//! the session's. A statement that names a collection with no schema record proposes one, wrapped so that two
//! statements at once leave a single record: its identifier comes from the collection and from the version it
//! expects to find. A sampled schema is taken again when a statement names a column it lacks, once a minute at most
//! for each collection.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Schema};
use teseladb_meta::catalog::{Catalog, Namespace, SqlSchemaRecord, SqlSchemaSource};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result as PlanResult, SqlError, TableReference};
use teseladb_sqlplan::expr::logical_plan::builder::table_source;
use teseladb_sqlplan::expr::planner::{ContextProvider, ExprPlanner};
use teseladb_sqlplan::expr::registry::{FunctionRegistry, MemoryFunctionRegistry};
use teseladb_sqlplan::expr::{AggregateUDF, HigherOrderUDF, ScalarUDF, TableSource, WindowUDF};

use teseladb_sqlfn::scalar::vector::VectorTypePlanner;
use teseladb_sqlplan::expr::planner::TypePlanner;

use crate::schema::{SchemaError, Source, SqlSchema, VECTOR_KEYWORD};
use crate::table_chunks::{CHUNKS, OneModel, PassageModel, PassageModels};
use crate::table_search::{ID_COLUMN, SearchCall, SearchFunction, TableSearcher};
use crate::types::{DATE_ZONE, vector_dimensions};

thread_local! {
    /// The types the node adds to SQL's (026 FR-050): `VECTOR(n)` and `VECTOR`.
    static TYPES: Rc<dyn TypePlanner> = Rc::new(VectorTypePlanner);
}

/// The planner of the types the node adds to SQL's, one per thread.
pub fn type_planner() -> Rc<dyn TypePlanner> {
    TYPES.with(Rc::clone)
}

/// The least time between two samples of one collection, in milliseconds.
pub const RESAMPLE_INTERVAL_MS: u64 = 60_000;

/// The schema of the BI protocol's catalogue, whose tables are also found without it.
const PG_CATALOG_SCHEMA: &str = "pg_catalog";

/// A table: a collection or a view of a database.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableName {
    /// The database.
    pub database: String,
    /// The collection or the view.
    pub collection: String,
}

impl TableName {
    /// The table `database.collection`.
    pub fn new(database: impl Into<String>, collection: impl Into<String>) -> Self {
        Self { database: database.into(), collection: collection.into() }
    }

    /// The table a name of one or two parts stands for, with the session's database when it has one part. Names
    /// keep their case. A name of more parts is no table.
    pub fn resolve(parts: &[&str], session_database: &str) -> Option<Self> {
        match parts {
            [collection] => Some(Self::new(session_database, *collection)),
            [database, collection] => Some(Self::new(*database, *collection)),
            _ => None,
        }
    }

    /// The namespace of the table, `database.collection`.
    pub fn namespace(&self) -> String {
        format!("{}.{}", self.database, self.collection)
    }
}

/// The identifier of the proposal of a schema record: the same for every statement that expects to find the same
/// version of the same collection, so that the catalogue applies it once.
pub fn proposal_id(collection_id: &str, expected_version: u64) -> String {
    // The same on every node: a digest of the two, never a hasher seeded at random.
    let mut input = Vec::with_capacity(collection_id.len() + 9);
    input.extend_from_slice(collection_id.as_bytes());
    input.push(0);
    input.extend_from_slice(&expected_version.to_be_bytes());
    let digest = teseladb_hash::sha256(&input);
    let short: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("setSqlSchema-{short}")
}

/// Whether a statement that names a column a sampled schema lacks takes the sample again: when the schema was never
/// sampled or its sample is a minute old. Times are in milliseconds.
pub fn should_resample(sampled_at: Option<u64>, now: u64, missing_column: bool) -> bool {
    missing_column && sampled_at.is_none_or(|at| now.saturating_sub(at) >= RESAMPLE_INTERVAL_MS)
}

/// What the catalogue of the cluster says of a table.
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    /// The collection has a schema record: the table is read with it.
    Found {
        /// The collection's identifier.
        collection: u32,
        /// The schema.
        schema: SqlSchema,
        /// The record's version.
        version: u64,
    },
    /// The collection has no schema: the statement proposes one at `expected_version` and takes its read mark after
    /// it applies. The validator's schema when the collection has one; otherwise the statement takes a sample.
    Missing {
        /// The collection's identifier.
        collection: u32,
        /// The version the proposal expects to find.
        expected_version: u64,
        /// The schema of the collection's validator, if it has a `$jsonSchema`.
        validator: Option<SqlSchema>,
    },
    /// No collection or view has the name: `NamespaceNotFound` (26).
    NotFound,
}

/// What the catalogue of the cluster says of table `name`.
pub fn look_up(catalog: &Catalog, name: &TableName) -> Result<Lookup, SchemaError> {
    let namespace = Namespace { db: name.database.clone(), coll: name.collection.clone() };
    let Some(entry) = catalog.get(&namespace) else {
        return Ok(Lookup::NotFound);
    };
    let record = catalog.sql_schema(entry.id);
    if let Some((version, Some(schema))) = record.map(|r| (r.version, r.schema.as_ref())) {
        return Ok(Lookup::Found {
            collection: entry.id,
            schema: schema_of(schema, version)?,
            version,
        });
    }
    Ok(Lookup::Missing {
        collection: entry.id,
        expected_version: record.map_or(0, |r| r.version),
        validator: validator_schema(&entry.options)?,
    })
}

/// The schema of the `$jsonSchema` of a collection's validator, from its options.
pub fn validator_schema(options: &[u8]) -> Result<Option<SqlSchema>, SchemaError> {
    let bad = |_| SchemaError::BadValue("the options of the collection are not BSON".to_owned());
    let options = Document::from_stored(options.to_vec()).map_err(bad)?;
    let Some(Value::Document(validator)) = options.get("validator") else {
        return Ok(None);
    };
    let Some(Value::Document(json_schema)) = validator.get("$jsonSchema") else {
        return Ok(None);
    };
    SqlSchema::from_json_schema(json_schema, Source::Validator).map(Some)
}

/// The schema of a collection with a validator, from its options and `sampled`, a sample of its documents (F015):
/// each property the `$jsonSchema` gives a `bsonType` has the validator's type; `_id` and every other field have the
/// sample's, as in a collection without a validator. With `additionalProperties: false` the validator allows no other
/// field, so only `_id` and the properties it names without a type come from the sample. The schema keeps the
/// validator as its source and the sample's mark. `None` without a `$jsonSchema`.
pub fn validator_with_sample(
    options: &[u8],
    sampled: &SqlSchema,
) -> Result<Option<SqlSchema>, SchemaError> {
    let Some(validator) = validator_schema(options)? else { return Ok(None) };
    let bad = |_| SchemaError::BadValue("the options of the collection are not BSON".to_owned());
    let options = Document::from_stored(options.to_vec()).map_err(bad)?;
    let json_schema = match options.get("validator") {
        Some(Value::Document(v)) => v.get("$jsonSchema").and_then(Value::as_document).cloned(),
        _ => None,
    }
    .unwrap_or_else(Document::new);
    let properties = json_schema.get("properties").and_then(Value::as_document);
    let typed = |name: &str| {
        properties
            .and_then(|p| p.get(name))
            .and_then(Value::as_document)
            .is_some_and(|p| p.get("bsonType").is_some())
    };
    let named = |name: &str| properties.is_some_and(|p| p.get(name).is_some());
    let closed = matches!(json_schema.get("additionalProperties"), Some(Value::Boolean(false)));
    let from_sample = sampled.columns.iter().filter(|column| {
        let name = column.name();
        !typed(name) && (!closed || name == crate::schema::ID_COLUMN || named(name))
    });
    let mut columns = validator.columns;
    columns.extend(from_sample.cloned());
    Ok(Some(SqlSchema { columns, sampled_at: sampled.sampled_at, ..validator }))
}

fn source_of(source: SqlSchemaSource) -> Source {
    match source {
        SqlSchemaSource::Declared => Source::Declared,
        SqlSchemaSource::Validator => Source::Validator,
        SqlSchemaSource::Sampled => Source::Sampled,
    }
}

/// The schema a record of the catalogue keeps, at `version`.
pub fn schema_of(record: &SqlSchemaRecord, version: u64) -> Result<SqlSchema, SchemaError> {
    let bad = |_| SchemaError::BadValue("the schema record is not BSON".to_owned());
    let json_schema = Document::from_stored(record.json_schema.clone()).map_err(bad)?;
    let schema = SqlSchema::from_json_schema(&json_schema, source_of(record.source))?;
    Ok(SqlSchema { version, sampled_at: record.sampled_at, ..schema })
}

/// The record the catalogue keeps of a schema: its columns written as a `jsonSchema` with `bsonType`.
pub fn record_of(schema: &SqlSchema) -> Result<SqlSchemaRecord, SchemaError> {
    let mut properties = Document::new();
    for column in &schema.columns {
        properties.insert(column.name(), property_of(column.data_type())?);
    }
    let json_schema = Document::new().with("bsonType", "object").with("properties", properties);
    let bytes = json_schema.to_bytes().map_err(|e| SchemaError::BadValue(e.to_string()))?;
    let source = match schema.source {
        Source::Declared => SqlSchemaSource::Declared,
        Source::Validator => SqlSchemaSource::Validator,
        Source::Sampled => SqlSchemaSource::Sampled,
    };
    Ok(SqlSchemaRecord { source, json_schema: bytes, sampled_at: schema.sampled_at })
}

/// The property of a `jsonSchema` that gives a column of this type.
fn property_of(data_type: &DataType) -> Result<Document, SchemaError> {
    let named = |name: &str| Ok(Document::new().with("bsonType", name));
    match data_type {
        DataType::Int64 => named("long"),
        DataType::Float64 => named("double"),
        DataType::Utf8 => named("string"),
        DataType::Boolean => named("bool"),
        DataType::Timestamp(_, Some(zone)) if zone.as_ref() == DATE_ZONE => named("date"),
        DataType::FixedSizeBinary(12) => named("objectId"),
        DataType::Binary => named("binData"),
        DataType::Decimal128(_, scale) => {
            Ok(Document::new().with("bsonType", "decimal").with("scale", i32::from(*scale)))
        }
        DataType::Struct(fields) => {
            let mut properties = Document::new();
            for field in fields.iter() {
                properties.insert(field.name(), property_of(field.data_type())?);
            }
            Ok(Document::new().with("bsonType", "object").with("properties", properties))
        }
        // 026 FR-050: a vector as `sqlSetSchema` declares it, `vector: n` or `vector: true` on a binData.
        vector if vector_dimensions(vector).is_some() => {
            let dimensions = match vector_dimensions(vector).flatten() {
                Some(n) => Value::Int32(n),
                None => Value::Boolean(true),
            };
            Ok(Document::new().with("bsonType", "binData").with(VECTOR_KEYWORD, dimensions))
        }
        DataType::List(element) => Ok(Document::new()
            .with("bsonType", "array")
            .with("items", property_of(element.data_type())?)),
        other => Err(SchemaError::BadValue(format!("{other} is not a type of the table of types"))),
    }
}

/// The functions of the node, made once for each thread that plans: the rules of the plan tell a function by its
/// identity, so every statement of a thread sees the same ones.
struct Functions {
    scalars: BTreeMap<String, Rc<ScalarUDF>>,
    /// The functions over lambdas: `array_transform`, `array_filter`, `array_any_match`, `array_first`.
    higher_order: BTreeMap<String, Rc<HigherOrderUDF>>,
    aggregates: BTreeMap<String, Rc<AggregateUDF>>,
    windows: BTreeMap<String, Rc<WindowUDF>>,
    planners: Vec<Rc<dyn ExprPlanner>>,
}

/// Each function under its name and its other names, in lower case.
fn by_name<T>(functions: Vec<Rc<T>>, names: impl Fn(&T) -> Vec<String>) -> BTreeMap<String, Rc<T>> {
    let mut map = BTreeMap::new();
    for function in functions {
        for name in names(&function) {
            map.insert(name.to_lowercase(), Rc::clone(&function));
        }
    }
    map
}

impl Functions {
    fn new() -> Self {
        use teseladb_sqlfn::{aggregate, scalar, window};
        let mut scalars = scalar::all_default_functions();
        scalars.extend(scalar::nested::all_default_nested_functions());
        let all_names = |name: &str, aliases: &[String]| {
            std::iter::once(name.to_owned()).chain(aliases.iter().cloned()).collect::<Vec<_>>()
        };
        // The planners in the order of the original's session: the first that plans an expression wins.
        let planners: Vec<Rc<dyn ExprPlanner>> = vec![
            Rc::new(scalar::core::planner::CoreFunctionPlanner::default()),
            Rc::new(scalar::nested::planner::NestedFunctionPlanner),
            // `<->`, `<=>` and `<#>` between vectors (026 FR-052).
            Rc::new(scalar::vector::planner::VectorOperatorPlanner),
            Rc::new(scalar::nested::planner::FieldAccessPlanner),
            Rc::new(scalar::datetime::planner::DatetimeFunctionPlanner),
            Rc::new(scalar::unicode::planner::UnicodeFunctionPlanner),
            Rc::new(aggregate::planner::AggregateFunctionPlanner),
            Rc::new(window::planner::WindowFunctionPlanner),
        ];
        // The functions the BI protocol's syntax becomes (`#>>`, a document cast to text, `_pg_expandarray`): any
        // statement may use them, not only those that read the catalogue.
        scalars.extend(crate::introspection::values::functions());
        Self {
            scalars: by_name(scalars, |f| all_names(f.name(), f.aliases())),
            higher_order: by_name(scalar::nested::all_default_higher_order_functions(), |f| {
                all_names(f.name(), f.aliases())
            }),
            aggregates: by_name(aggregate::all_default_aggregate_functions(), |f| {
                all_names(f.name(), f.aliases())
            }),
            windows: by_name(window::all_default_window_functions(), |f| {
                all_names(f.name(), f.aliases())
            }),
            planners,
        }
    }
}

thread_local! {
    static FUNCTIONS: Rc<Functions> = Rc::new(Functions::new());
    static REGISTRY: Rc<dyn FunctionRegistry> = FUNCTIONS.with(|f| registry_of(f));
}

/// The node's functions as the optimizer's rules ask for them
/// (`OptimizerContext::with_function_registry`): `DISTINCT ON` and the two phases of a single distinct `count` need
/// them. One per thread, made at its first statement.
pub fn function_registry() -> Rc<dyn FunctionRegistry> {
    REGISTRY.with(Rc::clone)
}

fn registry_of(functions: &Functions) -> Rc<dyn FunctionRegistry> {
    let mut registry = MemoryFunctionRegistry::new();
    // Registering in memory cannot fail; the names are those of the planner, lower case.
    for f in functions.scalars.values() {
        let _ = registry.register_udf(Rc::clone(f));
    }
    for f in functions.higher_order.values() {
        let _ = registry.register_higher_order_function(Rc::clone(f));
    }
    for f in functions.aggregates.values() {
        let _ = registry.register_udaf(Rc::clone(f));
    }
    for f in functions.windows.values() {
        let _ = registry.register_udwf(Rc::clone(f));
    }
    Rc::new(registry)
}

/// What the planner of one statement sees: the tables the statement names, resolved before planning, and the
/// functions of the node. Names keep their case; a name without a database uses the session's.
pub struct StatementCatalog {
    database: String,
    tables: BTreeMap<TableName, Rc<dyn TableSource>>,
    functions: Rc<Functions>,
    /// Functions of this statement only, such as those of the introspection, whose values are the session's.
    statement_functions: BTreeMap<String, Rc<ScalarUDF>>,
    options: ConfigOptions,
    /// What runs the search functions of the statement on its node, and the searches it ran (026 FR-054, FR-055).
    searches: Option<std::cell::RefCell<Searches>>,
    /// The models whose tokens `chunks()` counts, the node's (026 FR-057).
    passage_models: Option<std::cell::RefCell<Box<dyn PassageModels>>>,
}

/// The searcher of a statement and the rows of the calls it searched: a statement planned more than once (for the
/// types of its parameters, then for its rows) searches each call once.
struct Searches {
    searcher: Box<dyn TableSearcher>,
    done: Vec<(SearchCall, Vec<Document>)>,
}

impl Searches {
    /// The rows of `call` over a table of `database`.
    fn rows(&mut self, database: &str, call: &SearchCall) -> PlanResult<Vec<Document>> {
        if let Some((_, rows)) = self.done.iter().find(|(done, _)| done == call) {
            return Ok(rows.clone());
        }
        let rows = self.searcher.search(database, call)?;
        self.done.push((call.clone(), rows.clone()));
        Ok(rows)
    }
}

impl StatementCatalog {
    /// Adds a function of this statement only; it hides a function of the node with its name.
    pub fn with_function(mut self, function: Rc<ScalarUDF>) -> Self {
        self.statement_functions.insert(function.name().to_lowercase(), function);
        self
    }

    /// The catalogue of a statement of a session whose default database is `database`, still without tables.
    pub fn new(database: impl Into<String>) -> Self {
        Self {
            database: database.into(),
            tables: BTreeMap::new(),
            functions: FUNCTIONS.with(Rc::clone),
            statement_functions: BTreeMap::new(),
            options: ConfigOptions::default(),
            searches: None,
            passage_models: None,
        }
    }

    /// Embeds the texts of `embed()` and scores the pairs of `rerank()` with the models of `embedder`, the node's,
    /// which both functions share (026 FR-056, FR-087).
    pub fn with_embedder(self, embedder: Box<dyn crate::embed::SqlEmbedder>) -> Self {
        let shared: crate::embed::SharedEmbedder = Rc::new(std::cell::RefCell::new(embedder));
        let rerank = crate::rerank::rerank_function(Rc::clone(&shared));
        self.with_function(Rc::new(crate::embed::embed_function_shared(shared)))
            .with_function(Rc::new(rerank))
    }

    /// Counts the tokens of `chunks()` with `model` alone; a call that names a model is refused (026 FR-057).
    pub fn with_passage_model(self, model: Box<dyn PassageModel>) -> Self {
        self.with_passage_models(Box::new(OneModel(model)))
    }

    /// Counts the tokens of `chunks()` with the model each call names, or the default one, from `models`, the
    /// node's (026 FR-057).
    pub fn with_passage_models(mut self, models: Box<dyn PassageModels>) -> Self {
        self.passage_models = Some(std::cell::RefCell::new(models));
        self
    }

    /// The table of a call of `chunks()` with `args` (026 FR-057): its arguments read as constants and checked, then
    /// its passages, counted with the node's model.
    fn chunks_source(
        &self,
        args: &[teseladb_sqlplan::expr::Expr],
    ) -> PlanResult<Rc<dyn TableSource>> {
        let values = args
            .iter()
            .map(|arg| crate::table_search::constant(arg, crate::table_chunks::SIGNATURE))
            .collect::<PlanResult<Vec<_>>>()?;
        let call = crate::table_chunks::chunks_call(&values)?;
        let models = self.passage_models.as_ref().ok_or_else(|| {
            SqlError::Plan(format!(
                "{CHUNKS} counts the tokens of a node's model, and this statement runs without one"
            ))
        })?;
        let mut models = models.borrow_mut();
        let model = models.model(call.model.as_deref())?;
        crate::table_chunks::chunks_source(&call, model)
    }

    /// Runs the search functions of the statement with `searcher`, the node's (026 FR-054, FR-055).
    pub fn with_searcher(mut self, searcher: Box<dyn TableSearcher>) -> Self {
        self.searches = Some(std::cell::RefCell::new(Searches { searcher, done: Vec::new() }));
        self
    }

    /// The table of the call of search function `function` with `args` (026 FR-054, FR-055): its arguments read as
    /// constants and checked, then its rows, searched once by the node's searcher.
    fn search_source(
        &self,
        function: SearchFunction,
        args: &[teseladb_sqlplan::expr::Expr],
    ) -> PlanResult<Rc<dyn TableSource>> {
        let values = args
            .iter()
            .map(|arg| crate::table_search::constant_of(function, arg))
            .collect::<PlanResult<Vec<_>>>()?;
        let call = crate::table_search::search_call(function, &values)?;
        let searches = self.searches.as_ref().ok_or_else(|| {
            SqlError::Plan(format!(
                "{} searches the indexes of a node, and this statement runs without one",
                function.name()
            ))
        })?;
        let rows = searches.borrow_mut().rows(&self.database, &call)?;
        crate::table_search::rows_source(function, &rows, self.id_type(&call.table, &rows))
    }

    /// The type of `_id` of the rows `rows` of a search over `table`: that of the table's `_id` when the statement
    /// names the table, so the rows join it, or the one the rows give.
    fn id_type(&self, table: &str, rows: &[Document]) -> DataType {
        let named =
            self.tables.get(&TableName::new(self.database.as_str(), table)).and_then(|source| {
                source.schema().field_with_name(ID_COLUMN).ok().map(|f| f.data_type().clone())
            });
        named.unwrap_or_else(|| {
            let sampled = crate::infer::sample_schema(rows).table_schema();
            sampled
                .field_with_name(ID_COLUMN)
                .map_or(DataType::Utf8, |field| field.data_type().clone())
        })
    }

    /// Adds a table that only knows its schema, for plans that are not run.
    pub fn with_table(self, name: TableName, schema: &Schema) -> Self {
        self.with_source(name, table_source(schema))
    }

    /// Adds a table read by `source`.
    pub fn with_source(mut self, name: TableName, source: Rc<dyn TableSource>) -> Self {
        self.tables.insert(name, source);
        self
    }

    /// The options the statement is planned and optimized with.
    pub fn config(&self) -> &ConfigOptions {
        &self.options
    }

    /// Whether the session's database has its own table `table` (a collection the user may read), which a name
    /// written without schema means before the catalogue's table of that name ([`ContextProvider::get_table_source`]).
    pub fn shadows_catalogue(&self, table: &str) -> bool {
        self.tables.contains_key(&TableName::new(self.database.as_str(), table))
    }

    /// Whether `name` (a name written without schema carries the session's database, as [`Analysed::tables`]
    /// gives it) is a table of the protocol's catalogue for this statement: one under `pg_catalog` or
    /// `information_schema`, or the catalogue's table of that name when the session's database has no collection of
    /// it.
    ///
    /// [`Analysed::tables`]: crate::statement::Analysed::tables
    pub fn is_catalogue_table(&self, name: &TableName) -> bool {
        if crate::introspection::is_catalog_schema(&name.database) {
            return true;
        }
        name.database == self.database
            && !self.tables.contains_key(name)
            && self
                .tables
                .contains_key(&TableName::new(PG_CATALOG_SCHEMA, name.collection.as_str()))
    }

    /// The session's database: the one of a name written without one.
    pub fn database(&self) -> &str {
        &self.database
    }

    fn name_of(&self, reference: &TableReference) -> TableName {
        let database = reference.schema().unwrap_or(&self.database);
        TableName::new(database, reference.table())
    }
}

/// A [`StatementCatalog`] as one session plans over it: the planner's options carry the session's time zone (FR-077),
/// and a function that reads the options, such as `now()`, whose type is a timestamp in that zone, is the one of
/// these options, as the original's session registers its functions with its options.
pub(crate) struct SessionCatalog<'a> {
    catalog: &'a StatementCatalog,
    options: ConfigOptions,
}

/// The planner's option of the session's time zone.
pub const TIME_ZONE_OPTION: &str = "teseladb.execution.time_zone";

impl<'a> SessionCatalog<'a> {
    /// `catalog` planned in a session whose time zone is `time_zone`, or with the catalogue's own options without one.
    ///
    /// # Errors
    ///
    /// A time zone the planner's option does not take.
    pub(crate) fn new(catalog: &'a StatementCatalog, time_zone: Option<&str>) -> PlanResult<Self> {
        let mut options = catalog.options.clone();
        if let Some(zone) = time_zone {
            options.set(TIME_ZONE_OPTION, zone)?;
        }
        Ok(Self { catalog, options })
    }
}

impl ContextProvider for SessionCatalog<'_> {
    fn get_table_source(&self, name: TableReference) -> PlanResult<Rc<dyn TableSource>> {
        self.catalog.get_table_source(name)
    }

    fn get_table_function_source(
        &self,
        name: &str,
        args: Vec<teseladb_sqlplan::expr::Expr>,
    ) -> PlanResult<Rc<dyn TableSource>> {
        self.catalog.get_table_function_source(name, args)
    }

    fn get_expr_planners(&self) -> &[Rc<dyn ExprPlanner>] {
        self.catalog.get_expr_planners()
    }

    fn get_type_planner(&self) -> Option<Rc<dyn TypePlanner>> {
        self.catalog.get_type_planner()
    }

    fn get_function_meta(&self, name: &str) -> Option<Rc<ScalarUDF>> {
        let function = self.catalog.get_function_meta(name)?;
        Some(match function.inner().with_updated_config(&self.options) {
            Some(updated) => Rc::new(updated),
            None => function,
        })
    }

    fn get_higher_order_meta(&self, name: &str) -> Option<Rc<HigherOrderUDF>> {
        self.catalog.get_higher_order_meta(name)
    }

    fn get_aggregate_meta(&self, name: &str) -> Option<Rc<AggregateUDF>> {
        self.catalog.get_aggregate_meta(name)
    }

    fn get_window_meta(&self, name: &str) -> Option<Rc<WindowUDF>> {
        self.catalog.get_window_meta(name)
    }

    fn get_variable_type(&self, variable_names: &[String]) -> Option<DataType> {
        self.catalog.get_variable_type(variable_names)
    }

    fn options(&self) -> &ConfigOptions {
        &self.options
    }

    fn udf_names(&self) -> Vec<String> {
        self.catalog.udf_names()
    }

    fn higher_order_function_names(&self) -> Vec<String> {
        self.catalog.higher_order_function_names()
    }

    fn udaf_names(&self) -> Vec<String> {
        self.catalog.udaf_names()
    }

    fn udwf_names(&self) -> Vec<String> {
        self.catalog.udwf_names()
    }
}

impl ContextProvider for StatementCatalog {
    fn get_table_source(&self, name: TableReference) -> PlanResult<Rc<dyn TableSource>> {
        let table = self.name_of(&name);
        // The tools of the BI protocol name the tables of its catalogue without their schema.
        let catalogue = || match name.schema() {
            None => self.tables.get(&TableName::new(PG_CATALOG_SCHEMA, name.table())),
            Some(_) => None,
        };
        self.tables
            .get(&table)
            .or_else(catalogue)
            .cloned()
            .ok_or_else(|| SqlError::Plan(format!("table '{}' not found", table.namespace())))
    }

    fn get_table_function_source(
        &self,
        name: &str,
        args: Vec<teseladb_sqlplan::expr::Expr>,
    ) -> PlanResult<Rc<dyn TableSource>> {
        if let Some(function) = SearchFunction::of(name) {
            return self.search_source(function, &args);
        }
        if name.eq_ignore_ascii_case(CHUNKS) {
            return self.chunks_source(&args);
        }
        // The functions in FROM the node has a list form of are derived tables by then
        // (`crate::introspection::syntax`); the others would give a set of rows.
        Err(SqlError::Plan(format!(
            "the function {name} in FROM gives a set of rows, which the node does not compute; \
             unnest a list instead"
        )))
    }

    fn get_expr_planners(&self) -> &[Rc<dyn ExprPlanner>] {
        &self.functions.planners
    }

    fn get_type_planner(&self) -> Option<Rc<dyn TypePlanner>> {
        Some(type_planner())
    }

    fn get_function_meta(&self, name: &str) -> Option<Rc<ScalarUDF>> {
        // The tools of the BI protocol qualify the functions of its catalogue with its schema.
        let name = name.strip_prefix("pg_catalog.").unwrap_or(name);
        self.statement_functions.get(name).or_else(|| self.functions.scalars.get(name)).cloned()
    }

    fn get_higher_order_meta(&self, name: &str) -> Option<Rc<HigherOrderUDF>> {
        self.functions.higher_order.get(name).cloned()
    }

    fn get_aggregate_meta(&self, name: &str) -> Option<Rc<AggregateUDF>> {
        self.functions.aggregates.get(name).cloned()
    }

    fn get_window_meta(&self, name: &str) -> Option<Rc<WindowUDF>> {
        self.functions.windows.get(name).cloned()
    }

    fn get_variable_type(&self, _variable_names: &[String]) -> Option<DataType> {
        None
    }

    fn options(&self) -> &ConfigOptions {
        &self.options
    }

    fn udf_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.functions.scalars.keys().cloned().collect();
        names.extend(self.statement_functions.keys().cloned());
        names
    }

    fn higher_order_function_names(&self) -> Vec<String> {
        self.functions.higher_order.keys().cloned().collect()
    }

    fn udaf_names(&self) -> Vec<String> {
        self.functions.aggregates.keys().cloned().collect()
    }

    fn udwf_names(&self) -> Vec<String> {
        self.functions.windows.keys().cloned().collect()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::TimeUnit;

    use super::*;

    #[test]
    fn a_session_sees_the_functions_of_the_statement_and_of_the_node() {
        let statement_function = crate::introspection::values::functions().remove(0);
        let name = statement_function.name().to_owned();
        let catalog = StatementCatalog::new("shop").with_function(statement_function);
        let session = SessionCatalog::new(&catalog, Some("+02:00")).expect("a time zone");
        assert_eq!(
            session.options().execution.time_zone.as_ref().map(|zone| zone.as_str()),
            Some("+02:00")
        );
        assert_eq!(catalog.config().execution.time_zone, None);
        assert!(SessionCatalog::new(&catalog, Some("08:00")).is_err());
        assert!(session.get_window_meta("row_number").is_some());
        assert!(session.get_window_meta("no_such_window").is_none());
        assert_eq!(session.get_variable_type(&["@x".to_owned()]), None);
        assert!(session.udf_names().contains(&name));
        assert!(session.udf_names().contains(&"abs".to_owned()));
        assert!(session.higher_order_function_names().contains(&"array_transform".to_owned()));
        assert!(session.udaf_names().contains(&"count".to_owned()));
        assert!(session.udwf_names().contains(&"row_number".to_owned()));
        assert!(session.get_function_meta(&format!("pg_catalog.{name}")).is_some());
    }

    #[test]
    fn a_statement_plans_the_distance_operators_of_vectors() {
        let catalog = StatementCatalog::new("shop");
        let planners: Vec<String> =
            catalog.get_expr_planners().iter().map(|planner| format!("{planner:?}")).collect();
        assert!(planners.iter().any(|name| name == "VectorOperatorPlanner"), "{planners:?}");
    }

    #[test]
    fn the_registry_of_the_optimizer_has_every_function_of_the_node() {
        let registry = function_registry();
        assert!(registry.udf("abs").is_ok());
        assert!(registry.udaf("count").is_ok());
        assert!(registry.udwf("row_number").is_ok());
        assert!(registry.higher_order_function("array_transform").is_ok());
        // One registry for each thread.
        assert!(Rc::ptr_eq(&registry, &function_registry()));
    }

    #[test]
    fn options_that_are_not_bson_or_a_validator_without_json_schema_give_no_schema() {
        let error = validator_schema(&[1, 2, 3]).unwrap_err();
        assert!(
            matches!(error, SchemaError::BadValue(ref m) if m.contains("not BSON")),
            "{error:?}"
        );
        let options =
            Document::new().with("validator", Document::new().with("x", 1_i32)).to_bytes().unwrap();
        assert!(validator_schema(&options).unwrap().is_none());
    }

    /// F015: the validator types what it declares; `_id` and the rest come from the sample, and a closed validator
    /// leaves the sample only `_id` and the names it gives no type.
    #[test]
    fn a_validator_takes_the_id_and_the_fields_it_does_not_type_from_the_sample() {
        use teseladb_columns::datatypes::Field;
        let options = |closed: bool| {
            let properties = Document::new()
                .with("num", Document::new().with("bsonType", "int"))
                .with("loose", Document::new());
            let mut json_schema = Document::new().with("properties", properties);
            if closed {
                json_schema.insert("additionalProperties", false);
            }
            let validator = Document::new().with("$jsonSchema", json_schema);
            Document::new().with("validator", validator).to_bytes().unwrap()
        };
        let sampled = SqlSchema {
            sampled_at: Some(7),
            ..SqlSchema::new(
                vec![
                    Field::new("_id", DataType::Utf8, true),
                    Field::new("num", DataType::Utf8, true),
                    Field::new("loose", DataType::Boolean, true),
                    Field::new("body", DataType::Utf8, true),
                ],
                Source::Sampled,
            )
        };
        let names = |schema: &SqlSchema| -> Vec<(String, DataType)> {
            schema.columns.iter().map(|c| (c.name().clone(), c.data_type().clone())).collect()
        };
        let open = validator_with_sample(&options(false), &sampled).unwrap().unwrap();
        assert_eq!(open.source, Source::Validator);
        assert_eq!(open.sampled_at, Some(7));
        assert_eq!(
            names(&open),
            vec![
                ("num".to_owned(), DataType::Int64),
                ("_id".to_owned(), DataType::Utf8),
                ("loose".to_owned(), DataType::Boolean),
                ("body".to_owned(), DataType::Utf8),
            ]
        );
        let closed = validator_with_sample(&options(true), &sampled).unwrap().unwrap();
        assert_eq!(
            names(&closed),
            vec![
                ("num".to_owned(), DataType::Int64),
                ("_id".to_owned(), DataType::Utf8),
                ("loose".to_owned(), DataType::Boolean),
            ]
        );
        let plain = Document::new().to_bytes().unwrap();
        assert!(validator_with_sample(&plain, &sampled).unwrap().is_none());
    }

    #[test]
    fn a_schema_record_that_is_not_bson_is_refused() {
        let record = SqlSchemaRecord {
            source: SqlSchemaSource::Declared,
            json_schema: vec![1, 2, 3],
            sampled_at: None,
        };
        let error = schema_of(&record, 1).unwrap_err();
        assert_eq!(error, SchemaError::BadValue("the schema record is not BSON".to_owned()));
    }

    #[test]
    fn a_timestamp_in_another_zone_has_no_record() {
        let zoned = DataType::Timestamp(TimeUnit::Millisecond, Some("+01:00".into()));
        assert!(matches!(property_of(&zoned), Err(SchemaError::BadValue(_))));
    }

    #[test]
    fn a_table_of_another_database_is_not_the_catalogues() {
        let catalog = StatementCatalog::new("shop")
            .with_table(TableName::new(PG_CATALOG_SCHEMA, "pg_class"), &Schema::empty());
        assert!(catalog.is_catalogue_table(&TableName::new("shop", "pg_class")));
        assert!(!catalog.is_catalogue_table(&TableName::new("other", "pg_class")));
    }
}
