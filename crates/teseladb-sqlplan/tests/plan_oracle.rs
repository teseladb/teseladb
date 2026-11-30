//! The planner, the analyzer and the optimizer answer every query of `data/plan_oracle.tsv` as the original does:
//! the same optimized plan, written as text, or the same error (025 FR-009, T043).
//!
//! The answers were taken from the original (the version pinned in `scripts/sql-import.txt`, with the
//! normalization of identifiers off, as the node always plans, FR-018) by a program that runs its test scripts in
//! scope, the statements of the compat corpus and statements written to reach the planner's code. Each line is one
//! of:
//!
//! - `unit <name>`: a new script starts; its tables are forgotten;
//! - `table <name> <constraints> (<field> <type> <nullable>)*`: a table the next queries see (`-` without
//!   constraints, else `P<columns>` for a primary key and `U<columns>` for a unique key, joined by `;`);
//! - `drop <name>`: a table the next queries no longer see;
//! - `query <sql> <answer> <text> [<reason>]`: `OK` with the plan, or `ERR` with the error, as the original gives
//!   them; `OWN-OK` or `OWN-ERR` with the node's own answer and the reason it differs on purpose;
//! - `display <with schema> <graphviz> <pg-json>`: the other texts of the plan of the query before, as the original
//!   writes them (the statements of our own and the compat corpus).
//!
//! Every plan the node makes is also checked against what holds without the original: a copy is equal and orders
//! as equal, and each node built again from its expressions and inputs is the same node.
//!
//! Fields are separated by tabs; `\\`, `\n`, `\t` and `\r` stand for those characters, and `${name:X}` for the
//! constant `X` of `teseladb-names` (the name of the function that casts by a type's name). Both sides fold the time
//! functions with the statement time 2026-01-01T00:00:00Z, and the tables take every filter as a hint they do not
//! apply (the original's tables in memory), so the plan keeps them.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;
use std::str::FromStr;

use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::time::{DateTime, Utc};
use teseladb_sqlfn::{aggregate, scalar, window};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::tree_node::{TreeNode, TreeNodeRecursion};
use teseladb_sqlplan::common::{Constraint, Constraints, Result, SqlError, TableReference};
use teseladb_sqlplan::expr::planner::{ContextProvider, ExprPlanner};
use teseladb_sqlplan::expr::registry::{FunctionRegistry, MemoryFunctionRegistry};
use teseladb_sqlplan::expr::{
    AggregateUDF, Expr, HigherOrderUDF, LogicalPlan, ScalarUDF, TableProviderFilterPushDown,
    TableSource, WindowUDF,
};
use teseladb_sqlplan::optimizer::evaluator::set_physical_expr_creator;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerConfig, OptimizerContext};
use teseladb_sqlplan::sql::planner::SqlToRel;

const ORACLE: &str = include_str!("data/plan_oracle.tsv");

/// 2026-01-01T00:00:00Z, the statement time of the oracle.
const STATEMENT_TIME: i64 = 1_767_225_600;

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t").replace('\r', "\\r")
}

/// The unit of the compat corpus, whose tables are the original's tables over files: they take a filter as a
/// hint (`Inexact`), so the plan keeps it and the scan lists it as `partial_filters`.
const FILE_TABLES_UNIT: &str = "compat-queries";

/// A table of the oracle: its schema and its keys; the tables of the scripts apply no filter (the default answer
/// of a table, as the original's tables in memory), those of the compat corpus take each filter as a hint.
struct Table {
    schema: SchemaRef,
    constraints: Constraints,
    hints: bool,
}

impl TableSource for Table {
    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn constraints(&self) -> Option<&Constraints> {
        Some(&self.constraints)
    }

    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> Result<Vec<TableProviderFilterPushDown>> {
        let answer = if self.hints {
            TableProviderFilterPushDown::Inexact
        } else {
            TableProviderFilterPushDown::Unsupported
        };
        Ok(vec![answer; filters.len()])
    }
}

/// The table of a `table` line, or `None` when a column has a type the node does not have (`Float16`): the
/// queries over it then answer that the table does not exist, each line saying so as its own answer.
fn table_of(fields: &[&str], constraints: &str, hints: bool) -> Option<Rc<dyn TableSource>> {
    let fields = fields
        .chunks(3)
        .map(|f| {
            let data_type = DataType::from_str(&unescape(f[1])).ok()?;
            Some(Field::new(unescape(f[0]), data_type, f[2] == "true"))
        })
        .collect::<Option<Vec<Field>>>()?;
    let constraints = constraints
        .split(';')
        .filter(|c| *c != "-")
        .map(|c| {
            let columns = c[1..].split(',').map(|i| i.parse().expect("a column")).collect();
            if c.starts_with('P') {
                Constraint::PrimaryKey(columns)
            } else {
                Constraint::Unique(columns)
            }
        })
        .collect();
    Some(Rc::new(Table {
        schema: Rc::new(Schema::new(fields)),
        constraints: Constraints::new_unverified(constraints),
        hints,
    }))
}

/// The tables of the script being read and the functions of the node, in the order of the original's session.
struct Catalogue {
    tables: BTreeMap<String, Rc<dyn TableSource>>,
    scalars: BTreeMap<String, Rc<ScalarUDF>>,
    higher_order: BTreeMap<String, Rc<HigherOrderUDF>>,
    aggregates: BTreeMap<String, Rc<AggregateUDF>>,
    windows: BTreeMap<String, Rc<WindowUDF>>,
    planners: Vec<Rc<dyn ExprPlanner>>,
    registry: Rc<dyn FunctionRegistry>,
    options: ConfigOptions,
}

fn by_name<T>(functions: Vec<Rc<T>>, names: impl Fn(&T) -> Vec<String>) -> BTreeMap<String, Rc<T>> {
    let mut map = BTreeMap::new();
    for function in functions {
        for name in names(&function) {
            map.insert(name.to_lowercase(), Rc::clone(&function));
        }
    }
    map
}

fn all_names(name: &str, aliases: &[String]) -> Vec<String> {
    std::iter::once(name.to_owned()).chain(aliases.iter().cloned()).collect()
}

impl Catalogue {
    fn new() -> Self {
        let mut scalars = scalar::all_default_functions();
        scalars.extend(scalar::nested::all_default_nested_functions());
        let planners: Vec<Rc<dyn ExprPlanner>> = vec![
            Rc::new(scalar::core::planner::CoreFunctionPlanner::default()),
            Rc::new(scalar::nested::planner::NestedFunctionPlanner),
            Rc::new(scalar::nested::planner::FieldAccessPlanner),
            Rc::new(scalar::datetime::planner::DatetimeFunctionPlanner),
            Rc::new(scalar::unicode::planner::UnicodeFunctionPlanner),
            Rc::new(aggregate::planner::AggregateFunctionPlanner),
            Rc::new(window::planner::WindowFunctionPlanner),
        ];
        let scalars = by_name(scalars, |f| all_names(f.name(), f.aliases()));
        let higher_order = by_name(scalar::nested::all_default_higher_order_functions(), |f| {
            all_names(f.name(), f.aliases())
        });
        let aggregates = by_name(aggregate::all_default_aggregate_functions(), |f| {
            all_names(f.name(), f.aliases())
        });
        let windows =
            by_name(window::all_default_window_functions(), |f| all_names(f.name(), f.aliases()));
        let mut registry = MemoryFunctionRegistry::new();
        for f in scalars.values() {
            registry.register_udf(Rc::clone(f)).expect("a scalar function");
        }
        for f in higher_order.values() {
            registry.register_higher_order_function(Rc::clone(f)).expect("a function over lambdas");
        }
        for f in aggregates.values() {
            registry.register_udaf(Rc::clone(f)).expect("an aggregate function");
        }
        for f in windows.values() {
            registry.register_udwf(Rc::clone(f)).expect("a window function");
        }
        Self {
            tables: BTreeMap::new(),
            scalars,
            higher_order,
            aggregates,
            windows,
            planners,
            registry: Rc::new(registry),
            options: ConfigOptions::default(),
        }
    }
}

impl ContextProvider for Catalogue {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        self.tables
            .get(name.table())
            .cloned()
            .ok_or_else(|| SqlError::Plan(format!("table '{name}' not found")))
    }

    fn get_expr_planners(&self) -> &[Rc<dyn ExprPlanner>] {
        &self.planners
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

/// The node's answer to a query: its optimized plan, or its error.
fn answer(catalogue: &Catalogue, sql: &str) -> Result<LogicalPlan> {
    let mut statements = Parser::parse_sql(&Dialect, sql)?;
    let statement = statements.remove(0);
    let plan = SqlToRel::new(catalogue).sql_statement_to_plan(statement)?;
    let start = DateTime::<Utc>::from_timestamp(STATEMENT_TIME, 0).expect("a time");
    let config = OptimizerContext::new_with_config_options(Rc::new(catalogue.options.clone()))
        .with_query_execution_start_time(start)
        .with_function_registry(Rc::clone(&catalogue.registry));
    let plan = Analyzer::new().execute_and_check(plan, &config.options(), |_, _| {})?;
    Optimizer::new().optimize(plan, &config, |_, _| {})
}

/// What holds of every plan the node makes, without the original: a copy is equal to it and orders as equal, and
/// every node built again from its own expressions and inputs is the same node. Returns what does not hold.
fn invariants(plan: &LogicalPlan, previous: Option<&LogicalPlan>) -> Option<String> {
    let copy = plan.clone();
    if copy != *plan {
        return Some("a copy is not equal".to_owned());
    }
    // A plan holding a value without an order (a list of lists, as in the original) does not order at all.
    let order = plan.partial_cmp(&copy);
    if order.is_some_and(|o| o != Ordering::Equal) {
        return Some(format!("a copy orders as {order:?}"));
    }
    if let Some(previous) = previous {
        // Plans of two statements compare without failing; equal only if they are the same plan.
        let order = plan.partial_cmp(previous);
        if order == Some(Ordering::Equal) && plan != previous {
            return Some("two different plans order as equal".to_owned());
        }
    }
    let mut broken = None;
    let walked = plan.apply(|node| {
        let inputs = node.inputs().into_iter().cloned().collect();
        // The same node: its text and its columns (the keys a projection derives may be found anew).
        let same = |rebuilt: &LogicalPlan| {
            rebuilt.display().to_string() == node.display().to_string()
                && rebuilt.schema().fields() == node.schema().fields()
        };
        match node.with_new_exprs(node.expressions(), inputs) {
            Ok(rebuilt) if same(&rebuilt) => {}
            Ok(rebuilt) => broken = Some(format!("rebuilt differs: {}", rebuilt.display())),
            Err(error) => broken = Some(format!("not rebuilt: {error}")),
        }
        Ok(if broken.is_some() { TreeNodeRecursion::Stop } else { TreeNodeRecursion::Continue })
    });
    if let Err(error) = walked {
        return Some(error.to_string());
    }
    broken
}

#[test]
fn every_query_of_the_oracle_is_planned_as_the_original_plans_it() {
    set_physical_expr_creator(Some(teseladb_sqlexec::physical_expr::create_physical_expr));
    let mut catalogue = Catalogue::new();
    let mut differences = Vec::new();
    let mut queries = 0;
    let mut hints = false;
    let mut last: Option<LogicalPlan> = None;
    for (number, line) in teseladb_names::expand_static(ORACLE).lines().enumerate() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields[0] {
            "unit" => {
                catalogue.tables.clear();
                hints = fields[1] == FILE_TABLES_UNIT;
            }
            "table" => {
                let name = unescape(fields[1]);
                match table_of(&fields[3..], fields[2], hints) {
                    Some(table) => catalogue.tables.insert(name, table),
                    None => catalogue.tables.remove(&name),
                };
            }
            "drop" => {
                catalogue.tables.remove(&unescape(fields[1]));
            }
            "query" => {
                queries += 1;
                let (kind, expected) = (fields[2], fields[3]);
                if kind.starts_with("OWN-") {
                    assert!(fields.len() == 5 && !fields[4].is_empty(), "no reason: {line}");
                }
                let sql = unescape(fields[1]);
                let planned =
                    std::panic::catch_unwind(AssertUnwindSafe(|| answer(&catalogue, &sql)));
                let (got_kind, got) = match &planned {
                    Ok(Ok(plan)) => ("OK", escape(&plan.display_indent().to_string())),
                    Ok(Err(error)) => ("ERR", escape(&error.to_string())),
                    Err(_) => ("PANIC", String::new()),
                };
                if kind.trim_start_matches("OWN-") != got_kind || got != expected {
                    differences.push(format!("DIFF\t{}\t{got_kind}\t{got}", number + 1));
                }
                let plan = match planned {
                    Ok(Ok(plan)) => Some(plan),
                    _ => None,
                };
                if let Some(plan) = &plan
                    && let Some(broken) = invariants(plan, last.as_ref())
                {
                    differences.push(format!(
                        "DIFF\t{}\tINVARIANT\t{}",
                        number + 1,
                        escape(&broken)
                    ));
                }
                if plan.is_some() {
                    last = plan;
                }
            }
            "display" => {
                // The other texts of the plan just made: with its schema, as graphviz, as pg-json.
                let Some(plan) = &last else { panic!("display without a plan at {}", number + 1) };
                let got = [
                    escape(&plan.display_indent_schema().to_string()),
                    escape(&plan.display_graphviz().to_string()),
                    escape(&plan.display_pg_json().to_string()),
                ];
                for (i, text) in got.iter().enumerate() {
                    if fields[i + 1] != text {
                        differences.push(format!("DIFF\t{}\tDISPLAY{i}\t{text}", number + 1));
                    }
                }
            }
            other => panic!("unknown line {other:?} at {}", number + 1),
        }
    }
    assert!(queries > 10_000, "the oracle file lost its queries: {queries}");
    assert!(
        differences.is_empty(),
        "{} differences:\n{}",
        differences.len(),
        differences.join("\n")
    );
}
