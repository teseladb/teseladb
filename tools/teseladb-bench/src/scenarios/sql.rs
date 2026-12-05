//! `sql` scenario (025 FR-087, plan.md «Presupuestos»): analysing and planning a `SELECT` with a filter and a
//! grouping, from its text to the optimized logical plan, with the targets of 200 µs at p50 and 1 ms at p99.
//! `sql-first` (025) times the first statement of a node, and `vector-sql` (026 T163, SC-009) the top-k of a statement
//! through a vector index against the exact order, with its recall against `$vectorSearch`'s.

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

/// The node recipe of `vector-sql` without `--target`: [`VECTOR_SQL_CORES`] cores, so that the table has a range on
/// each, its ports on the loopback, its files in `--dir`.
pub const VECTOR_SQL_RECIPE: &str = "vector-sql";
/// The cores of that node.
const VECTOR_SQL_CORES: u16 = 2;
/// The session whose statements search the index (`vector_index_scan` on, by default).
const INDEXED_SESSION: u64 = 1;
/// The session whose statements order every row exactly (`SET vector_index_scan = off`).
const EXACT_SESSION: u64 = 2;
/// Longest wait for the node of the recipe to serve.
const NODE_READY: std::time::Duration = std::time::Duration::from_secs(600);

/// The configuration of the node of [`VECTOR_SQL_RECIPE`].
///
/// # Errors
///
/// None today: the signature of every recipe.
pub fn vector_sql_node(
    a: &teseladb_server::procs::NodeArgs,
) -> Result<teseladb_server::node::NodeConfig, String> {
    use teseladb_server::client_listener::ClientConfig;
    use teseladb_server::node::NodeConfig;

    let loopback = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
    Ok(NodeConfig {
        cores: Some(VECTOR_SQL_CORES),
        client: Some(ClientConfig { addrs: vec![loopback], ..ClientConfig::new(Vec::new()) }),
        admin_listen: Some(loopback),
        data_dir: a.dir.clone(),
        ..NodeConfig::default()
    })
}

/// The statement of `vector-sql`: the `LIMIT` rows nearest to `q` by the cosine distance, the index's similarity.
fn nearest_statement(q: &[f64]) -> String {
    let parts: Vec<String> = q.iter().map(f64::to_string).collect();
    format!(
        "SELECT _id FROM {} ORDER BY vec_cosine_distance(v, CAST('[{}]' AS VECTOR({}))) LIMIT {}",
        super::vector::COLLECTION,
        parts.join(", "),
        super::vector::DIMENSIONS,
        super::vector::LIMIT
    )
}

/// The reply of `sql` in session `session`.
fn sql_in(c: &mut crate::client::Client, sql: &str, session: u64) -> Result<Vec<u8>, String> {
    use teseladb_bson::Value;

    use crate::client::{check, doc};

    let reply = c.command(
        super::vector::DB,
        doc(vec![("sql", Value::String(sql.to_owned())), ("lsid", super::txn::lsid(session))]),
    )?;
    check(&reply)?;
    Ok(reply)
}

/// What `vector-sql` measured.
#[derive(Default)]
struct VectorSql {
    indexed: Histogram,
    exact: Histogram,
    /// Sums over the queries: the recall@k of the statement through the index and of `$vectorSearch` against the
    /// exact order, and the share of the exact order the corpus's own exact neighbours hold.
    recall: f64,
    search_recall: f64,
    agreement: f64,
    queries: u64,
}

/// One query of `vector-sql`: the statement through the index and by the exact order, timed, and `$vectorSearch`.
fn vector_sql_query(
    c: &mut crate::client::Client,
    corpus: &[Vec<f64>],
    q: &[f64],
    m: &mut VectorSql,
) -> Result<(), String> {
    use super::search::ids;
    use super::vector::{exact, query, recall};

    let sql = nearest_statement(q);
    let asked = Instant::now();
    let indexed = ids(&sql_in(c, &sql, INDEXED_SESSION)?)?;
    m.indexed.record(asked.elapsed().as_nanos() as u64);
    let asked = Instant::now();
    let ordered = ids(&sql_in(c, &sql, EXACT_SESSION)?)?;
    m.exact.record(asked.elapsed().as_nanos() as u64);
    if ordered.len() != super::vector::LIMIT.min(corpus.len()) {
        return Err(format!("the exact order gave {} rows: {ordered:?}", ordered.len()));
    }
    m.recall += recall(&indexed, &ordered);
    m.search_recall += recall(&query(c, q)?, &ordered);
    m.agreement += recall(&ordered, &exact(corpus, q));
    m.queries += 1;
    Ok(())
}

/// `vector-sql` (026 T163, SC-009): over `--records` vectors of 768 dimensions (a million for SC-009) with the cosine
/// `vectorSearch` index of `vector-search`, the top 10 of `ORDER BY vec_cosine_distance(…) LIMIT 10` through the index
/// and by the exact order of every row (`vector_index_scan = off`), each timed, the recall@10 of the first against the
/// second, and that of `$vectorSearch` with the same 100 candidates. SC-009 asks the index to be faster than the exact
/// order with the recall of `$vectorSearch`. Against `--target`, or a node of [`VECTOR_SQL_CORES`] cores of its own.
pub fn run_vector(args: &Args) -> Result<Report, String> {
    use teseladb_bson::Value;

    use super::vector::{DIMENSIONS, SEED, index, load, query, vector};
    use crate::client::{Client, Target, doc};
    use crate::report::Target as Goal;

    let (node, addr) = match args.target.as_deref() {
        Some(target) => (None, Target::open(Some(target))?.addr()?),
        None => {
            let dir = super::DataDir::new(args.data.as_deref(), VECTOR_SQL_RECIPE)?;
            let node = crate::nodes::start(
                VECTOR_SQL_RECIPE,
                &[],
                Some(&dir.path),
                &[],
                NODE_READY,
                "the node of vector-sql did not start",
            )?;
            let addr =
                node.client_addrs().first().copied().ok_or("a node without a client port")?;
            (Some((node, dir)), addr)
        }
    };
    let measured = (|| -> Result<VectorSql, String> {
        let mut c = Client::connect(addr)?;
        c.wait_sql_ready()?;
        let collection = super::vector::COLLECTION;
        let _ = c.command(super::vector::DB, doc(vec![("drop", Value::String(collection.into()))]));
        let corpus: Vec<Vec<f64>> = (0..args.records).map(|i| vector(SEED, i)).collect();
        load(&mut c, &corpus)?;
        index(&mut c)?;
        sql_in(&mut c, "SET vector_index_scan = off", EXACT_SESSION)?;
        let mut n = 0u64;
        super::warm_up(args.warmup, || {
            n += 1;
            let q = vector(SEED.rotate_left(17), n);
            query(&mut c, &q)?;
            sql_in(&mut c, &nearest_statement(&q), INDEXED_SESSION).map(drop)
        })?;
        let mut m = VectorSql::default();
        let start = Instant::now();
        while keep_going(m.queries, MIN_VECTOR_QUERIES, start.elapsed() >= args.duration) {
            n += 1;
            vector_sql_query(&mut c, &corpus, &vector(SEED.rotate_left(17), n), &mut m)?;
        }
        Ok(m)
    })();
    if let Some((node, _dir)) = node {
        node.stop();
    }
    let m = measured?;
    let queries = m.queries as f64;
    let (recall, search_recall) = (m.recall / queries, m.search_recall / queries);
    let mut report = Report::new("vector-sql");
    report.latency("vector_sql.index", &m.indexed, None, None);
    report.latency("vector_sql.exact", &m.exact, None, None);
    let speedup = m.exact.percentile(50.0) as f64 / m.indexed.percentile(50.0).max(1) as f64;
    report.push("vector_sql.exact_over_index_p50", "ratio", speedup, Some(Goal::AtLeast(1.0)));
    report.push("vector_sql.recall@10", "ratio", recall, None);
    report.push("vector_sql.vector_search_recall@10", "ratio", search_recall, None);
    report.push(
        "vector_sql.recall_over_vector_search",
        "ratio",
        recall - search_recall,
        Some(Goal::AtLeast(0.0)),
    );
    report.push("vector_sql.exact_agreement", "ratio", m.agreement / queries, None);
    report.notes.push(format!(
        "{} vectors of {DIMENSIONS} dimensions, cosine, LIMIT {} with {} candidates (vector_candidates 0, ten \
         times k) and $vectorSearch numCandidates {}; recall against the exact order of the same statement; \
         exact_agreement is the share of the exact neighbours computed by the bench in Float64 the exact order \
         gives; target {}",
        args.records,
        super::vector::LIMIT,
        super::vector::LIMIT * 10,
        super::vector::CANDIDATES,
        args.target.as_deref().unwrap_or("a node of two cores")
    ));
    Ok(report)
}

/// Queries of `vector-sql` measured at least, whatever the duration.
const MIN_VECTOR_QUERIES: u64 = 20;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_vector_statement_orders_by_the_cosine_distance_to_its_constant_with_the_limit() {
        let sql = nearest_statement(&[0.5, -1.0]);
        assert_eq!(
            sql,
            "SELECT _id FROM vectors ORDER BY vec_cosine_distance(v, CAST('[0.5, -1]' AS VECTOR(768))) LIMIT 10"
        );
    }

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
