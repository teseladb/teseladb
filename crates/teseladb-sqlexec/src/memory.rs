//! A statement from its text to its rows over tables held in memory: parsed, planned, analysed, optimized, made
//! physical and driven to its end with the reference driver, as one shard runs it.
//!
//! The tests of the operators and the simulator use it (025 FR-088): the simulator compares the rows of a statement
//! with those of its equivalent aggregation at the same mark. The node's catalogue reads its collections instead;
//! the functions and the planners of expressions registered here are the node's.

use std::rc::Rc;
use teseladb_columns::hash_table::HashMap;

use teseladb_columns::datatypes::{DataType, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError, TableReference};
use teseladb_sqlplan::expr::logical_plan::builder::table_source;
use teseladb_sqlplan::expr::logical_plan::vector_search::VectorIndex;
use teseladb_sqlplan::expr::planner::{ContextProvider, ExprPlanner, TypePlanner};
use teseladb_sqlplan::expr::{
    AggregateUDF, Expr, HigherOrderUDF, LogicalPlan, ScalarUDF, TableProviderFilterPushDown,
    TableSource, WindowUDF,
};
use teseladb_sqlplan::optimizer::evaluator::set_physical_expr_creator;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerConfig, OptimizerContext};
use teseladb_sqlplan::sql::planner::SqlToRel;

use crate::budget::Budget;
use crate::driver::{Driver, StepStats};
use crate::operator::{Batch, FunctionEnv, Operator, StatementEnv};
use crate::physical_expr::{conjunction_opt, create_physical_expr};
use crate::physical_planner::{PhysicalPlan, ScanFactory, ScanSpec, create_physical_plan};
use crate::source::BatchSource;
use crate::stage::RangeInfo;
use crate::vector_search::nearest;

/// The tables of a statement, their rows and the functions of the node.
pub struct MemoryCatalogue {
    tables: HashMap<String, (SchemaRef, Vec<Batch>, Vec<RangeInfo>)>,
    scalars: HashMap<String, Rc<ScalarUDF>>,
    higher_order: HashMap<String, Rc<HigherOrderUDF>>,
    aggregates: HashMap<String, Rc<AggregateUDF>>,
    windows: HashMap<String, Rc<WindowUDF>>,
    planners: Vec<Rc<dyn ExprPlanner>>,
    options: ConfigOptions,
    /// The vector indexes of each table (026 FR-053).
    vectors: HashMap<String, Vec<VectorIndex>>,
}

/// A table that describes its vector indexes, and is read as the filters its scan is given say.
struct IndexedSource {
    schema: SchemaRef,
    indexes: Vec<VectorIndex>,
}

impl TableSource for IndexedSource {
    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> Result<Vec<TableProviderFilterPushDown>> {
        Ok(vec![TableProviderFilterPushDown::Exact; filters.len()])
    }

    fn vector_indexes(&self) -> &[VectorIndex] {
        &self.indexes
    }
}

impl std::fmt::Debug for MemoryCatalogue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut tables: Vec<&String> = self.tables.keys().collect();
        tables.sort();
        f.debug_struct("MemoryCatalogue").field("tables", &tables).finish()
    }
}

/// The planners of expressions of the node, in the original's order: `count(*)`, field access, operators of lists,
/// dates, strings, aggregates and windows; after the operators of lists, the distance operators of vectors (026
/// FR-052).
fn expr_planners() -> Vec<Rc<dyn ExprPlanner>> {
    use teseladb_sqlfn::scalar::{core, datetime, nested, unicode, vector};
    vec![
        Rc::new(core::planner::CoreFunctionPlanner::default()),
        Rc::new(nested::planner::NestedFunctionPlanner),
        Rc::new(vector::planner::VectorOperatorPlanner),
        Rc::new(nested::planner::FieldAccessPlanner),
        Rc::new(datetime::planner::DatetimeFunctionPlanner),
        Rc::new(unicode::planner::UnicodeFunctionPlanner),
        Rc::new(teseladb_sqlfn::aggregate::planner::AggregateFunctionPlanner),
        Rc::new(teseladb_sqlfn::window::planner::WindowFunctionPlanner),
    ]
}

/// Each function of `functions` under its name and its aliases.
fn by_name<F>(
    functions: impl IntoIterator<Item = Rc<F>>,
    names: impl Fn(&F) -> Vec<String>,
) -> HashMap<String, Rc<F>> {
    let mut out = <HashMap<_, _>>::default();
    for function in functions {
        for name in names(&function) {
            out.insert(name, Rc::clone(&function));
        }
    }
    out
}

impl Default for MemoryCatalogue {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryCatalogue {
    /// A catalogue with no tables and every function of the node.
    pub fn new() -> Self {
        let scalars = by_name(
            teseladb_sqlfn::scalar::all_default_functions()
                .into_iter()
                .chain(teseladb_sqlfn::scalar::nested::all_default_nested_functions()),
            |function: &ScalarUDF| {
                std::iter::once(function.name().to_owned())
                    .chain(function.aliases().iter().cloned())
                    .collect()
            },
        );
        let higher_order = by_name(
            teseladb_sqlfn::scalar::nested::all_default_higher_order_functions(),
            |function: &HigherOrderUDF| {
                std::iter::once(function.name().to_owned())
                    .chain(function.aliases().iter().cloned())
                    .collect()
            },
        );
        let aggregates = by_name(
            teseladb_sqlfn::aggregate::all_default_aggregate_functions(),
            |function: &AggregateUDF| {
                std::iter::once(function.name().to_owned())
                    .chain(function.aliases().iter().cloned())
                    .collect()
            },
        );
        let windows = by_name(
            teseladb_sqlfn::window::all_default_window_functions(),
            |function: &WindowUDF| {
                std::iter::once(function.name().to_owned())
                    .chain(function.aliases().iter().cloned())
                    .collect()
            },
        );
        Self {
            tables: <HashMap<_, _>>::default(),
            scalars,
            higher_order,
            aggregates,
            windows,
            planners: expr_planners(),
            options: ConfigOptions::default(),
            vectors: <HashMap<_, _>>::default(),
        }
    }

    /// The same catalogue with the vector index `index` on table `table` (026 FR-053).
    pub fn with_vector_index(mut self, table: &str, index: VectorIndex) -> Self {
        self.vectors.entry(table.to_owned()).or_default().push(index);
        self
    }

    /// The same catalogue planning and optimizing with `options`, as a session's variables give them.
    pub fn with_options(mut self, options: ConfigOptions) -> Self {
        self.options = options;
        self
    }

    /// The same catalogue with the table `name` of `schema` and `batches`, spread over `ranges`.
    pub fn with_table(
        mut self,
        name: &str,
        schema: SchemaRef,
        batches: Vec<Batch>,
        ranges: Vec<RangeInfo>,
    ) -> Self {
        self.tables.insert(name.to_owned(), (schema, batches, ranges));
        self
    }

    /// The optimized logical plan of `sql`, outside a statement: `now()` stays unfolded and `random()` draws from the
    /// seed zero.
    pub fn optimized(&self, sql: &str) -> Result<LogicalPlan> {
        self.optimized_in(sql, None)
    }

    /// The optimized logical plan of `sql` in the statement of `functions` (FR-040), as the node plans it: the
    /// simplifier folds `now()` and the other clock functions into the statement's instant, the zone is the
    /// statement's, and `random()` and `uuid()` draw from the statement's seed, so the same seed gives the same rows.
    pub fn optimized_in(&self, sql: &str, functions: Option<&FunctionEnv>) -> Result<LogicalPlan> {
        set_physical_expr_creator(Some(create_physical_expr));
        let statement = Parser::parse_sql(&Dialect, sql)?
            .into_iter()
            .next()
            .ok_or_else(|| SqlError::Plan("no statement".into()))?;
        // The catalogue's options, with the original's optimizer default of filtering null join keys.
        let mut optimizing = self.options.clone();
        optimizing.optimizer.filter_null_join_keys = true;
        let mut config = OptimizerContext::new_with_config_options(Rc::new(optimizing))
            .with_skip_failing_rules(false);
        let plan = match functions {
            Some(functions) => {
                config = config.with_query_execution_start_time(functions.instant());
                let mut options = self.options.clone();
                functions.configure(&mut options)?;
                let seeded = functions
                    .seeded_functions()
                    .into_iter()
                    .map(|function| (function.name().to_owned(), function))
                    .collect();
                let scope = StatementScope { catalogue: self, seeded, options };
                SqlToRel::new(&scope).sql_statement_to_plan(statement)?
            }
            None => SqlToRel::new(self).sql_statement_to_plan(statement)?,
        };
        let plan = Analyzer::new().execute_and_check(plan, &config.options(), |_, _| {})?;
        Optimizer::new().optimize(plan, &config, |_, _| {})
    }

    /// The physical plan of `sql`, outside a statement.
    pub fn physical(&self, sql: &str) -> Result<PhysicalPlan> {
        self.physical_in(sql, None)
    }

    /// The physical plan of `sql` in the statement of `functions`.
    pub fn physical_in(&self, sql: &str, functions: Option<&FunctionEnv>) -> Result<PhysicalPlan> {
        let plan = self.optimized_in(sql, functions)?;
        create_physical_plan(&plan, &|table: &TableReference| {
            self.tables.get(table.table()).map(|(_, _, ranges)| ranges.clone()).unwrap_or_default()
        })
    }

    /// The rows of `sql` in `env`, with steps of `units` units or no limit, and what the steps did.
    pub fn run_in(
        &self,
        sql: &str,
        units: Option<u64>,
        env: &StatementEnv,
    ) -> Result<(Vec<Batch>, StepStats)> {
        let plan = self.physical_in(sql, Some(&env.functions))?;
        let mut root = plan.instantiate(&mut Scans(self))?;
        let mut driver = match units {
            Some(units) => Driver::with_units(env, units),
            None => Driver::new(env, Budget::unlimited),
        };
        let out = driver.run(&mut root)?;
        Ok((out, driver.stats))
    }
}

/// The scans of a catalogue: each gives the batches of its table, with the columns the scan reads.
pub struct Scans<'a>(pub &'a MemoryCatalogue);

impl ScanFactory for Scans<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        let (_, batches, _) = self
            .0
            .tables
            .get(spec.table.table())
            .ok_or_else(|| SqlError::Plan(format!("no table {}", spec.table)))?;
        let batches = batches
            .iter()
            .map(|batch| match &spec.projection {
                // A scan may read no column (`count(*)`): the batch keeps its rows by their count.
                Some(columns) => Ok(RecordBatch::try_new_with_options(
                    Rc::clone(&spec.schema),
                    columns.iter().map(|&c| Rc::clone(batch.column(c))).collect(),
                    &RecordBatchOptions::new().with_row_count(Some(batch.num_rows())),
                )?),
                None => Ok(RecordBatch::try_new_with_options(
                    Rc::clone(&spec.schema),
                    batch.columns().to_vec(),
                    &RecordBatchOptions::new().with_row_count(Some(batch.num_rows())),
                )?),
            })
            .collect::<Result<Vec<_>>>()?;
        // A scan that searches a vector index reads, in memory, the rows an exact search finds.
        let batches = match &spec.vector {
            Some(search) => {
                let prefilter = conjunction_opt(search.prefilter.iter().cloned());
                nearest(&batches, &spec.schema, prefilter.as_ref(), &search.distance, search.k)?
            }
            None => batches,
        };
        Ok(Box::new(BatchSource::new(Rc::clone(&spec.schema), batches)))
    }
}

impl ContextProvider for MemoryCatalogue {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        let (schema, _, _) = self
            .tables
            .get(name.table())
            .ok_or_else(|| SqlError::Plan(format!("table '{name}' not found")))?;
        Ok(match self.vectors.get(name.table()) {
            Some(indexes) => {
                Rc::new(IndexedSource { schema: Rc::clone(schema), indexes: indexes.clone() })
            }
            None => table_source(schema.as_ref()),
        })
    }

    fn get_function_meta(&self, name: &str) -> Option<Rc<ScalarUDF>> {
        self.scalars.get(name).cloned()
    }

    fn get_higher_order_meta(&self, name: &str) -> Option<Rc<HigherOrderUDF>> {
        self.higher_order.get(name).cloned()
    }

    fn get_aggregate_meta(&self, name: &str) -> Option<Rc<AggregateUDF>> {
        self.aggregates.get(name).cloned()
    }

    fn get_window_meta(&self, name: &str) -> Option<Rc<WindowUDF>> {
        self.windows.get(name).cloned()
    }

    fn get_expr_planners(&self) -> &[Rc<dyn ExprPlanner>] {
        &self.planners
    }

    fn get_type_planner(&self) -> Option<Rc<dyn TypePlanner>> {
        Some(Rc::new(teseladb_sqlfn::scalar::vector::VectorTypePlanner))
    }

    fn get_variable_type(&self, _variable_names: &[String]) -> Option<DataType> {
        None
    }

    fn options(&self) -> &ConfigOptions {
        &self.options
    }

    fn udf_names(&self) -> Vec<String> {
        self.scalars.keys().cloned().collect()
    }

    fn higher_order_function_names(&self) -> Vec<String> {
        self.higher_order.keys().cloned().collect()
    }

    fn udaf_names(&self) -> Vec<String> {
        self.aggregates.keys().cloned().collect()
    }

    fn udwf_names(&self) -> Vec<String> {
        self.windows.keys().cloned().collect()
    }
}

/// The catalogue as one statement sees it: its seeded functions in place of the defaults, and its options.
struct StatementScope<'a> {
    catalogue: &'a MemoryCatalogue,
    seeded: HashMap<String, Rc<ScalarUDF>>,
    options: ConfigOptions,
}

impl ContextProvider for StatementScope<'_> {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        self.catalogue.get_table_source(name)
    }

    fn get_function_meta(&self, name: &str) -> Option<Rc<ScalarUDF>> {
        self.seeded.get(name).cloned().or_else(|| self.catalogue.get_function_meta(name))
    }

    fn get_higher_order_meta(&self, name: &str) -> Option<Rc<HigherOrderUDF>> {
        self.catalogue.get_higher_order_meta(name)
    }

    fn get_aggregate_meta(&self, name: &str) -> Option<Rc<AggregateUDF>> {
        self.catalogue.get_aggregate_meta(name)
    }

    fn get_window_meta(&self, name: &str) -> Option<Rc<WindowUDF>> {
        self.catalogue.get_window_meta(name)
    }

    fn get_expr_planners(&self) -> &[Rc<dyn ExprPlanner>] {
        self.catalogue.get_expr_planners()
    }

    fn get_type_planner(&self) -> Option<Rc<dyn TypePlanner>> {
        self.catalogue.get_type_planner()
    }

    fn get_variable_type(&self, variable_names: &[String]) -> Option<DataType> {
        self.catalogue.get_variable_type(variable_names)
    }

    fn options(&self) -> &ConfigOptions {
        &self.options
    }

    fn udf_names(&self) -> Vec<String> {
        self.catalogue.udf_names()
    }

    fn higher_order_function_names(&self) -> Vec<String> {
        self.catalogue.higher_order_function_names()
    }

    fn udaf_names(&self) -> Vec<String> {
        self.catalogue.udaf_names()
    }

    fn udwf_names(&self) -> Vec<String> {
        self.catalogue.udwf_names()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::datatypes::{Field, Schema};

    use crate::operator::StatementEnv;

    fn env() -> StatementEnv {
        StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 30))
    }

    fn catalogue() -> MemoryCatalogue {
        let schema = Rc::new(Schema::new(vec![Field::new("a", DataType::Int64, true)]));
        MemoryCatalogue::default().with_table("t", Rc::clone(&schema), vec![], vec![]).with_table(
            "b",
            schema,
            vec![],
            vec![],
        )
    }

    /// The error of planning `sql` outside a statement and inside one: both must be the same.
    fn errors(sql: &str) -> [String; 2] {
        let catalogue = catalogue();
        let env = env();
        let outside = catalogue.optimized(sql).expect_err("outside a statement");
        let inside = catalogue.optimized_in(sql, Some(&env.functions)).expect_err("in a statement");
        [outside.to_string(), inside.to_string()]
    }

    #[test]
    fn debug_lists_the_tables_by_name() {
        assert_eq!(format!("{:?}", catalogue()), r#"MemoryCatalogue { tables: ["b", "t"] }"#);
    }

    #[test]
    fn text_without_a_statement_is_a_plan_error() {
        let err = catalogue().optimized("").expect_err("no statement");
        assert!(matches!(&err, SqlError::Plan(text) if text == "no statement"), "{err}");
    }

    #[test]
    fn a_misspelt_function_suggests_the_nearest_scalar_name() {
        for err in errors("SELECT abss(a) FROM t") {
            assert!(err.contains("Did you mean 'abs'?"), "{err}");
        }
    }

    #[test]
    fn a_misspelt_window_function_suggests_the_nearest_window_name() {
        for err in errors("SELECT rownumber() OVER () FROM t") {
            assert!(err.contains("Did you mean 'row_number'?"), "{err}");
        }
    }

    #[test]
    fn a_variable_has_no_type_in_memory() {
        for err in errors("SELECT @x FROM t") {
            assert!(err.contains("has no type information"), "{err}");
        }
    }

    #[test]
    fn a_scan_of_a_table_the_catalogue_lacks_is_a_plan_error() {
        let catalogue = catalogue();
        let spec = ScanSpec {
            table: TableReference::bare("missing"),
            projection: None,
            schema: Rc::new(Schema::empty()),
            filters: vec![],
            fetch: None,
            ranges: vec![],
            vector: None,
        };
        let Err(err) = Scans(&catalogue).scan(&spec) else {
            panic!("a scan of a missing table");
        };
        assert!(matches!(&err, SqlError::Plan(text) if text == "no table missing"), "{err}");
    }
}
