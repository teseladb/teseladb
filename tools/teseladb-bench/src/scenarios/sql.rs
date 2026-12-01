//! `sql` scenario (025 FR-087, plan.md «Presupuestos»): analysing and planning a `SELECT` with a filter and a
//! grouping, from its text to the optimized logical plan, with the targets of 200 µs at p50 and 1 ms at p99.

use std::hint::black_box;
use std::rc::Rc;
use std::time::Instant;

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sql::catalog::{StatementCatalog, TableName};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::Result as PlanResult;
use teseladb_sqlplan::expr::LogicalPlan;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerConfig, OptimizerContext};
use teseladb_sqlplan::sql::planner::SqlToRel;
use teseladb_types::Histogram;

use super::{keep_going, warm_up};
use crate::cli::Args;
use crate::report::Report;

/// The statement of the planning budget: a filter and a grouping over one table.
pub(crate) const FILTER_GROUP: &str = "SELECT region, count(*), sum(amount) FROM orders \
     WHERE amount > 10 AND status = 'paid' GROUP BY region ORDER BY region";
/// plan.md: analysing and planning that statement, p50.
const PLAN_P50_NS: f64 = 200_000.0;
/// plan.md: analysing and planning that statement, p99.
const PLAN_P99_NS: f64 = 1_000_000.0;
/// At least this many timed plans, however short the duration.
const MIN_PLANS: u64 = 200;

/// plan.md: the first statement of a node (its group, queues and buffers) costs at most this
/// over the next ones.
const FIRST_EXTRA_NS: f64 = 5_000_000.0;
/// Statements timed after the first one, against which it is measured.
const NEXT_STATEMENTS: usize = 50;
const DB: &str = "bench";
const TABLE: &str = "sqlfirst";

/// `sql-first`: on a node of its own that never ran a statement, the first `sql` statement's time
/// over the median of the next ones (plan.md: 5 ms at most), with those next ones' latency.
pub fn run_first(_args: &Args) -> Result<Report, String> {
    use teseladb_bson::Value;

    use crate::client::{Client, Target, check, doc};

    let target = Target::local(1, 2)?;
    let mut c = Client::connect(target.addr()?)?;
    // A node that just started answers 115 until its gates of the SQL open: outside the timing.
    c.wait_sql_ready()?;
    let rows: Vec<Value> = (0..1_000_i64)
        .map(|i| {
            Value::Document(doc(vec![
                ("_id", Value::Int64(i)),
                ("region", Value::String(format!("r{}", i % 7))),
                ("amount", Value::Int64(i % 101)),
            ]))
        })
        .collect();
    let insert =
        doc(vec![("insert", Value::String(TABLE.into())), ("documents", Value::Array(rows))]);
    check(&c.command(DB, insert)?)?;
    let statement = format!("SELECT region, count(*), sum(amount) FROM {TABLE} GROUP BY region");
    let mut once = || -> Result<u64, String> {
        let t0 = Instant::now();
        check(&c.command(DB, doc(vec![("sql", Value::String(statement.clone()))]))?)?;
        Ok(t0.elapsed().as_nanos() as u64)
    };
    let first = once()?;
    let mut next = Histogram::new();
    for _ in 0..NEXT_STATEMENTS {
        next.record(once()?);
    }
    let extra = first.saturating_sub(next.percentile(50.0));
    let mut report = Report::new("sql-first");
    report.push(
        "sql.first_statement_extra",
        "ns",
        extra as f64,
        Some(crate::report::Target::AtMost(FIRST_EXTRA_NS)),
    );
    report.latency("sql.next_statement", &next, None, None);
    Ok(report)
}

/// The catalogue the statement is planned against: `shop.orders` with the columns it names.
fn catalog() -> StatementCatalog {
    let schema = Schema::new(vec![
        Field::new("region", DataType::Utf8, true),
        Field::new("status", DataType::Utf8, true),
        Field::new("amount", DataType::Int64, true),
    ]);
    StatementCatalog::new("shop").with_table(TableName::new("shop", "orders"), &schema)
}

/// Analyses `sql` and plans it to its optimized logical plan, as a shard does for each statement.
pub(crate) fn plan(catalog: &StatementCatalog, sql: &str) -> PlanResult<LogicalPlan> {
    let statement = Parser::parse_sql(&Dialect, sql)?.remove(0);
    let plan = SqlToRel::new(catalog).sql_statement_to_plan(statement)?;
    let context = OptimizerContext::new_with_config_options(Rc::new(catalog.config().clone()));
    let plan = Analyzer::new().execute_and_check(plan, &context.options(), |_, _| {})?;
    Optimizer::new().optimize(plan, &context, |_, _| {})
}

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    teseladb_sql::planning::prepare_thread();
    let catalog = catalog();
    let text = |e: teseladb_sqlplan::common::SqlError| e.to_string();
    warm_up(args.warmup, || plan(&catalog, FILTER_GROUP).map(|_| ())).map_err(text)?;
    // Each plan is one sample: the budget is on the tail of a single statement.
    let mut planned = Histogram::new();
    let start = Instant::now();
    let mut done = 0;
    while keep_going(done, MIN_PLANS, start.elapsed() >= args.duration) {
        let t0 = Instant::now();
        black_box(plan(&catalog, black_box(FILTER_GROUP)).map_err(text)?);
        planned.record(t0.elapsed().as_nanos() as u64);
        done += 1;
    }
    let mut report = Report::new("sql");
    report.latency("sql.plan_filter_group", &planned, Some(PLAN_P50_NS), Some(PLAN_P99_NS));
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_statement_of_the_budget_plans_to_a_filtered_grouping() {
        teseladb_sql::planning::prepare_thread();
        let text = plan(&catalog(), FILTER_GROUP).unwrap().display_indent().to_string();
        assert!(text.contains("Aggregate: groupBy=[[orders.region]]"), "{text}");
        // The filter reaches the table, whose source takes it whole.
        assert!(text.contains("full_filters=[orders.amount > Int64(10)"), "{text}");
    }

    #[test]
    fn a_short_run_reports_the_planning_latency_against_its_budget() {
        let args = Args {
            scenario: "sql".into(),
            duration: std::time::Duration::from_millis(20),
            warmup: std::time::Duration::ZERO,
            ..Args::default()
        };
        let r = super::super::run(&args).unwrap();
        for name in ["sql.plan_filter_group.p50", "sql.plan_filter_group.p99"] {
            let metric = r.metrics.iter().find(|m| m.name == name);
            assert!(metric.is_some_and(|m| m.target.is_some()), "{name}");
        }
    }
}
