//! A statement from its text to its rows, as the node runs it on one shard: parsed, planned, analysed, optimized,
//! made physical and driven to its end over tables held in memory, with the tables of the operator queries of the
//! corpus (025 FR-016) at a small scale and an oracle that computes their answers row by row.
#![allow(dead_code)]

pub mod tables;

use std::collections::HashMap;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, Schema, SchemaRef};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, StepStats};
use teseladb_sqlexec::operator::{Batch, Operator, StatementEnv};
use teseladb_sqlexec::physical_expr::create_physical_expr;
use teseladb_sqlexec::physical_planner::{
    PhysicalPlan, ScanFactory, ScanSpec, create_physical_plan,
};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError, TableReference};
use teseladb_sqlplan::expr::logical_plan::builder::table_source;
use teseladb_sqlplan::expr::planner::{ContextProvider, ExprPlanner};
use teseladb_sqlplan::expr::{
    AggregateUDF, HigherOrderUDF, LogicalPlan, ScalarUDF, TableSource, WindowUDF,
};
use teseladb_sqlplan::optimizer::evaluator::set_physical_expr_creator;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerConfig, OptimizerContext};
use teseladb_sqlplan::sql::planner::SqlToRel;

/// The tables of a statement, their rows and the functions of the node.
pub struct Catalogue {
    tables: HashMap<String, (SchemaRef, Vec<Batch>, Vec<RangeInfo>)>,
    scalars: HashMap<String, Rc<ScalarUDF>>,
    higher: HashMap<String, Rc<HigherOrderUDF>>,
    aggregates: HashMap<String, Rc<AggregateUDF>>,
    windows: HashMap<String, Rc<WindowUDF>>,
    planners: Vec<Rc<dyn ExprPlanner>>,
    options: ConfigOptions,
}

/// The planners of expressions of the node, in the original's order: `count(*)`, field access, operators of lists,
/// dates, strings, aggregates and windows.
fn expr_planners() -> Vec<Rc<dyn ExprPlanner>> {
    use teseladb_sqlfn::scalar::{core, datetime, nested, unicode};
    vec![
        Rc::new(core::planner::CoreFunctionPlanner::default()),
        Rc::new(nested::planner::NestedFunctionPlanner),
        Rc::new(nested::planner::FieldAccessPlanner),
        Rc::new(datetime::planner::DatetimeFunctionPlanner),
        Rc::new(unicode::planner::UnicodeFunctionPlanner),
        Rc::new(teseladb_sqlfn::aggregate::planner::AggregateFunctionPlanner),
        Rc::new(teseladb_sqlfn::window::planner::WindowFunctionPlanner),
    ]
}

impl Catalogue {
    /// A catalogue with no tables and every function of the node.
    pub fn new() -> Self {
        let mut scalars = HashMap::new();
        for function in teseladb_sqlfn::scalar::all_default_functions()
            .into_iter()
            .chain(teseladb_sqlfn::scalar::nested::all_default_nested_functions())
        {
            for name in std::iter::once(function.name())
                .chain(function.aliases().iter().map(String::as_str))
            {
                scalars.insert(name.to_owned(), Rc::clone(&function));
            }
        }
        let higher = teseladb_sqlfn::scalar::nested::all_default_higher_order_functions()
            .into_iter()
            .map(|function| (function.name().to_owned(), function))
            .collect();
        let mut aggregates = HashMap::new();
        for function in teseladb_sqlfn::aggregate::all_default_aggregate_functions() {
            for name in std::iter::once(function.name())
                .chain(function.aliases().iter().map(String::as_str))
            {
                aggregates.insert(name.to_owned(), Rc::clone(&function));
            }
        }
        let mut windows = HashMap::new();
        for function in teseladb_sqlfn::window::all_default_window_functions() {
            for name in std::iter::once(function.name())
                .chain(function.aliases().iter().map(String::as_str))
            {
                windows.insert(name.to_owned(), Rc::clone(&function));
            }
        }
        Self {
            tables: HashMap::new(),
            scalars,
            higher,
            aggregates,
            windows,
            planners: expr_planners(),
            options: ConfigOptions::default(),
        }
    }

    /// The same catalogue with the table `name` of `batches`, spread over `ranges`.
    pub fn with_table(mut self, name: &str, batches: Vec<Batch>, ranges: Vec<RangeInfo>) -> Self {
        let schema = batches.first().map(RecordBatch::schema).expect("a table has a batch");
        self.tables.insert(name.to_owned(), (schema, batches, ranges));
        self
    }

    /// The catalogue of the four tables of the operator queries.
    pub fn operators() -> Self {
        let mut catalogue = Self::new();
        for (name, batches) in tables::all() {
            let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
            let ranges = (0..3)
                .map(|i| RangeInfo { id: i + 1, node: i as u32, rows: rows as u64 / 3 })
                .collect();
            catalogue = catalogue.with_table(name, batches, ranges);
        }
        catalogue
    }

    /// The optimized logical plan of `sql`.
    pub fn optimized(&self, sql: &str) -> Result<LogicalPlan> {
        set_physical_expr_creator(Some(create_physical_expr));
        let statement = Parser::parse_sql(&Dialect, sql)?.remove(0);
        let plan = SqlToRel::new(self).sql_statement_to_plan(statement)?;
        let config = OptimizerContext::new().with_skip_failing_rules(false);
        let plan = Analyzer::new().execute_and_check(plan, &config.options(), |_, _| {})?;
        Optimizer::new().optimize(plan, &config, |_, _| {})
    }

    /// The physical plan of `sql`.
    pub fn physical(&self, sql: &str) -> Result<PhysicalPlan> {
        let plan = self.optimized(sql)?;
        create_physical_plan(&plan, &|table: &TableReference| {
            self.tables.get(table.table()).map(|(_, _, ranges)| ranges.clone()).unwrap_or_default()
        })
    }

    /// The rows of `sql` with steps of `units` units, or no limit, and what the steps did.
    pub fn run_with(&self, sql: &str, units: Option<u64>) -> Result<(Vec<Batch>, StepStats)> {
        self.run_in(sql, units, &env())
    }

    /// [`Catalogue::run_with`] in `env`.
    pub fn run_in(
        &self,
        sql: &str,
        units: Option<u64>,
        env: &StatementEnv,
    ) -> Result<(Vec<Batch>, StepStats)> {
        let plan = self.physical(sql)?;
        let mut root = plan.instantiate(&mut Scans(self))?;
        let mut driver = match units {
            Some(units) => Driver::with_units(env, units),
            None => Driver::new(env, Budget::unlimited),
        };
        let out = driver.run(&mut root)?;
        Ok((out, driver.stats))
    }

    /// The rows of `sql`, as text.
    pub fn rows(&self, sql: &str) -> Vec<String> {
        let (batches, _) = self.run_with(sql, Some(97)).unwrap_or_else(|e| panic!("{sql}: {e}"));
        text_rows(&batches)
    }
}

/// The environment of the statements: a large account, batches of 1,024 rows and a fixed seed.
pub fn env() -> StatementEnv {
    StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34))
}

/// The scans of a catalogue: each gives the batches of its table, with the columns the scan reads.
pub struct Scans<'a>(pub &'a Catalogue);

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
                Some(columns) => Ok(RecordBatch::try_new(
                    Rc::clone(&spec.schema),
                    columns.iter().map(|&c| Rc::clone(batch.column(c))).collect(),
                )?),
                None => {
                    Ok(RecordBatch::try_new(Rc::clone(&spec.schema), batch.columns().to_vec())?)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Box::new(BatchSource::new(Rc::clone(&spec.schema), batches)))
    }
}

impl ContextProvider for Catalogue {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        self.tables
            .get(name.table())
            .map(|(schema, _, _)| table_source(schema.as_ref()))
            .ok_or_else(|| SqlError::Plan(format!("table '{name}' not found")))
    }

    fn get_function_meta(&self, name: &str) -> Option<Rc<ScalarUDF>> {
        self.scalars.get(name).cloned()
    }

    fn get_higher_order_meta(&self, name: &str) -> Option<Rc<HigherOrderUDF>> {
        self.higher.get(name).cloned()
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
        self.higher.keys().cloned().collect()
    }

    fn udaf_names(&self) -> Vec<String> {
        self.aggregates.keys().cloned().collect()
    }

    fn udwf_names(&self) -> Vec<String> {
        self.windows.keys().cloned().collect()
    }
}

/// A value as the tests compare it: floats with four decimals, nulls as `NULL`.
pub fn text(value: &ScalarValue) -> String {
    match value {
        _ if value.is_null() => "NULL".to_owned(),
        ScalarValue::Float64(Some(v)) => format!("{v:.4}"),
        ScalarValue::Float32(Some(v)) => format!("{v:.4}"),
        other => other.to_string(),
    }
}

/// Each row of `batches` as its values joined by `|`.
pub fn text_rows(batches: &[Batch]) -> Vec<String> {
    let mut out = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let values: Vec<String> = batch
                .columns()
                .iter()
                .map(|column| {
                    text(&ScalarValue::try_from_array(column.as_ref(), row).expect("a value"))
                })
                .collect();
            out.push(values.join("|"));
        }
    }
    out
}

/// `rows` sorted, for results whose order SQL does not fix.
pub fn sorted(mut rows: Vec<String>) -> Vec<String> {
    rows.sort();
    rows
}

/// The schema of `batches`, for tests that look at the names.
pub fn schema_of(batches: &[Batch]) -> SchemaRef {
    batches.first().map(RecordBatch::schema).unwrap_or_else(|| Rc::new(Schema::empty()))
}

/// Whether a column of `batches` has a null.
pub fn has_null(batches: &[Batch], column: usize) -> bool {
    batches.iter().any(|batch| batch.column(column).null_count() > 0)
}
