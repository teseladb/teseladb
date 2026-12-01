//! A statement over a collection spread over cores and nodes (025 FR-039, FR-044, FR-046): its scans run as leaf
//! fragments on the cores and nodes of the collection's ranges, which send their rows to the statement's
//! coordinator, and the statement gives the rows it gives on one core.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, ClientPort, READY, batch, config, docs, ok};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};
#[cfg(target_os = "linux")]
use teseladb_server::procs::start_self;

#[cfg(target_os = "linux")]
const DB: &str = "spread";
#[cfg(target_os = "linux")]
const ROWS: i32 = 3000;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_statement_over_a_collection_spread_over_four_cores_runs_on_them_and_gives_the_rows_of_one_core",
                a_statement_over_a_collection_spread_over_four_cores_runs_on_them_and_gives_the_rows_of_one_core,
            ),
            (
                "a_statement_over_a_three_node_cluster_gives_the_same_rows_on_every_node",
                a_statement_over_a_three_node_cluster_gives_the_same_rows_on_every_node,
            ),
            (
                "the_partial_aggregation_runs_in_the_fragments_and_only_their_states_cross",
                the_partial_aggregation_runs_in_the_fragments_and_only_their_states_cross,
            ),
            (
                "a_write_committed_after_the_statements_mark_is_seen_by_no_fragment",
                a_write_committed_after_the_statements_mark_is_seen_by_no_fragment,
            ),
            (
                "keyed_stages_run_on_the_cores_of_the_ranges_and_give_the_rows_of_one_core",
                keyed_stages_run_on_the_cores_of_the_ranges_and_give_the_rows_of_one_core,
            ),
            (
                "keyed_stages_hold_their_memory_within_the_limits_of_their_node",
                keyed_stages_hold_their_memory_within_the_limits_of_their_node,
            ),
            (
                "keyed_stages_fed_by_keyed_stages_run_on_the_cores_and_only_the_top_rows_reach_the_coordinator",
                keyed_stages_fed_by_keyed_stages_run_on_the_cores_and_only_the_top_rows_reach_the_coordinator,
            ),
            (
                "a_node_that_runs_a_stage_falls_mid_statement_and_the_cut_opened_again_gives_the_rows_of_one_core",
                a_node_that_runs_a_stage_falls_mid_statement_and_the_cut_opened_again_gives_the_rows_of_one_core,
            ),
            (
                "a_read_at_a_mark_the_views_applied_is_served_by_them_with_the_rows_of_that_mark",
                a_read_at_a_mark_the_views_applied_is_served_by_them_with_the_rows_of_that_mark,
            ),
            (
                "a_secondary_statement_reads_the_followers_at_a_mark_the_leaders_closed",
                a_secondary_statement_reads_the_followers_at_a_mark_the_leaders_closed,
            ),
            (
                "a_statement_over_idle_ranges_reads_at_their_closed_mark_and_the_views_serve_it",
                a_statement_over_idle_ranges_reads_at_their_closed_mark_and_the_views_serve_it,
            ),
            (
                "explain_of_a_spread_statement_shows_its_leaf_fragments_by_range_and_node_and_its_keyed_stages",
                explain_of_a_spread_statement_shows_its_leaf_fragments_by_range_and_node_and_its_keyed_stages,
            ),
            (
                "explain_analyze_of_a_spread_statement_counts_its_stages_where_they_run_and_its_rows_add_up",
                explain_analyze_of_a_spread_statement_counts_its_stages_where_they_run_and_its_rows_add_up,
            ),
            (
                "the_counters_of_a_fragment_that_ends_without_them_are_left_out",
                the_counters_of_a_fragment_that_ends_without_them_are_left_out,
            ),
            (
                "a_linearizable_statement_with_a_secondary_preference_sees_the_write_confirmed_before_it",
                a_linearizable_statement_with_a_secondary_preference_sees_the_write_confirmed_before_it,
            ),
            (
                "a_causal_statement_on_followers_reads_at_its_after_cluster_time_without_waiting_for_the_clock",
                a_causal_statement_on_followers_reads_at_its_after_cluster_time_without_waiting_for_the_clock,
            ),
            (
                "a_time_series_gives_its_measurements_not_its_buckets",
                a_time_series_gives_its_measurements_not_its_buckets,
            ),
        ],
        &[
            ("node", |a| config(a.join.clone())),
            // A node whose partitions that feed another stage wait `holdFeedingMs` before they end (test seam).
            ("held", |a| {
                let hold = a.param("holdFeedingMs").and_then(|ms| ms.parse().ok()).unwrap_or(0);
                teseladb_server::sql_stage::hold_feeding_partitions(Duration::from_millis(hold));
                config(a.join.clone())
            }),
        ],
    );
}

/// The statements and the rows one core gives for `docs(0..ROWS)` (`_id` = i, `v` = 10 i).
#[cfg(target_os = "linux")]
fn statements() -> Vec<(&'static str, Vec<Document>)> {
    let ids = |range: std::ops::Range<i64>| -> Vec<Document> {
        range.map(|i| Document::new().with("_id", Value::Int64(i))).collect()
    };
    let total: i64 = (0..i64::from(ROWS)).map(|i| i * 10).sum();
    let sevens = (0..i64::from(ROWS)).filter(|i| i % 7 == 3).count();
    vec![
        (
            "SELECT count(*) AS n, sum(v) AS s FROM events",
            vec![
                Document::new()
                    .with("n", Value::Int64(i64::from(ROWS)))
                    .with("s", Value::Int64(total)),
            ],
        ),
        ("SELECT _id FROM events WHERE v >= 29000 ORDER BY _id", ids(2900..3000)),
        (
            "SELECT count(*) AS n FROM events WHERE _id % 7 = 3",
            vec![Document::new().with("n", Value::Int64(sevens as i64))],
        ),
        (
            "SELECT a._id FROM events AS a JOIN events AS b ON a._id = b._id + 1 WHERE a._id < 4 ORDER BY a._id",
            ids(1..4),
        ),
        (
            "SELECT _id % 3 AS g, count(*) AS n FROM events GROUP BY _id % 3 ORDER BY g",
            (0..3)
                .map(|g| {
                    Document::new()
                        .with("g", Value::Int64(g))
                        .with("n", Value::Int64(i64::from(ROWS) / 3))
                })
                .collect(),
        ),
        (
            "SELECT _id FROM events ORDER BY v DESC LIMIT 3",
            vec![2999, 2998, 2997]
                .into_iter()
                .map(|i| Document::new().with("_id", Value::Int64(i)))
                .collect(),
        ),
        (MANY_GROUPS, many_groups()),
        (
            "SELECT count(*) AS n FROM events AS a JOIN events AS b ON a._id = b._id",
            vec![Document::new().with("n", Value::Int64(i64::from(ROWS)))],
        ),
    ]
}

/// An aggregation with many groups: its final half is a keyed stage (T225).
#[cfg(target_os = "linux")]
const MANY_GROUPS: &str =
    "SELECT _id % 100 AS g, count(*) AS n, sum(v) AS s FROM events GROUP BY _id % 100 ORDER BY g";

/// The rows of [`MANY_GROUPS`] for `docs(0..ROWS)`: group g holds g, g + 100, ... (30 numbers), `v` = 10 i.
#[cfg(target_os = "linux")]
fn many_groups() -> Vec<Document> {
    (0..100_i64)
        .map(|g| {
            let members: Vec<i64> = (0..i64::from(ROWS)).filter(|i| i % 100 == g).collect();
            Document::new()
                .with("g", Value::Int64(g))
                .with("n", Value::Int64(members.len() as i64))
                .with("s", Value::Int64(members.iter().map(|i| i * 10).sum()))
        })
        .collect()
}

/// T225: the final half of an aggregation with groups and a hash join run on the cores of the collection's ranges,
/// each partition over the keys that hash to it, and the statement gives the rows of one core.
#[cfg(target_os = "linux")]
fn keyed_stages_run_on_the_cores_of_the_ranges_and_give_the_rows_of_one_core() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let mut c = Client::new(&node);
    let keyed = teseladb_server::sql_dist::keyed_stages();
    let (stages, _) = teseladb_server::sql_stage::stages_run();
    assert_eq!(rows(&mut c, MANY_GROUPS), Ok(many_groups()));
    let sql = "SELECT count(*) AS n FROM events AS a JOIN events AS b ON a._id = b._id";
    let want = vec![Document::new().with("n", Value::Int64(i64::from(ROWS)))];
    assert_eq!(rows(&mut c, sql), Ok(want));
    assert!(
        teseladb_server::sql_dist::keyed_stages() >= keyed + 2,
        "the aggregation and the join were not spread by key"
    );
    let (after, cores) = teseladb_server::sql_stage::stages_run();
    assert!(after >= stages + 4, "{} partitions ran", after - stages);
    assert!(cores.count_ones() >= 2, "the partitions ran on the cores {cores:#b} only");
    assert_eq!(teseladb_server::sql::metrics::running(), 0);
    node.stop();
}

/// The shape of TPC-H Q3 over `events` (line items: `_id % 600` names its order), `orders` (600, `c = _id % 50` its
/// customer) and `customers` (50, `k = _id`): the five customers with `k < 25` of most revenue.
#[cfg(target_os = "linux")]
const TOP_CUSTOMERS: &str = "SELECT o.c AS cust, sum(e.v) AS revenue FROM customers AS u \
     JOIN orders AS o ON o.c = u._id JOIN events AS e ON e._id % 600 = o._id \
     WHERE u.k < 25 GROUP BY o.c ORDER BY revenue DESC, cust LIMIT 5";

/// Loads `orders` and `customers` for [`TOP_CUSTOMERS`].
#[cfg(target_os = "linux")]
fn load_orders(node: &impl ClientPort) {
    let mut c = Client::new(node);
    type Table = (&'static str, i32, fn(i32) -> Document);
    let tables: [Table; 2] = [
        ("orders", 600, |o| Document::new().with("_id", o).with("c", o % 50)),
        ("customers", 50, |u| Document::new().with("_id", u).with("k", u)),
    ];
    for (name, count, row) in tables {
        let r = c.run(DB, Document::new().with("create", name));
        assert!(ok(&r), "{r:?}");
        let documents = Value::Array((0..count).map(|i| Value::Document(row(i))).collect());
        let r = c.run(DB, Document::new().with("insert", name).with("documents", documents));
        assert!(ok(&r), "{r:?}");
    }
}

/// The rows of [`TOP_CUSTOMERS`]: customer c (< 25) has the orders o with o % 50 = c, each the line items e with
/// e % 600 = o, worth 10 e.
#[cfg(target_os = "linux")]
fn top_customers() -> Vec<Document> {
    let mut revenue: Vec<(i64, i64)> = (0..25_i64)
        .map(|c| {
            let sum = (0..i64::from(ROWS)).filter(|e| (e % 600) % 50 == c).map(|e| e * 10).sum();
            (c, sum)
        })
        .collect();
    revenue.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    revenue
        .into_iter()
        .take(5)
        .map(|(c, sum)| {
            Document::new().with("cust", Value::Int64(c)).with("revenue", Value::Int64(sum))
        })
        .collect()
}

/// 025 FR-043, FR-048, FR-049, SC-007: a join over a join and the aggregation over it run as keyed stages fed by
/// keyed stages on the cores of the ranges, with the rows of one core, and only each partition's top rows reach the
/// coordinator. Before, only the first join ran on the cores and the coordinator joined, aggregated and sorted every
/// row of the line items on its one core.
#[cfg(target_os = "linux")]
fn keyed_stages_fed_by_keyed_stages_run_on_the_cores_and_only_the_top_rows_reach_the_coordinator() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    load_orders(&node);
    let mut c = Client::new(&node);
    // The node publishes that every node reads chained stages once it applied its own versions.
    let (keyed, crossed) = common::until("stages fed by stages", || {
        let keyed = teseladb_server::sql_dist::keyed_stages();
        let gathered = teseladb_server::sql_dist::rows_gathered();
        assert_eq!(rows(&mut c, TOP_CUSTOMERS), Ok(top_customers()));
        let opened = teseladb_server::sql_dist::keyed_stages() - keyed;
        let crossed = teseladb_server::sql_dist::rows_gathered() - gathered;
        (opened >= 3).then_some((opened, crossed))
    });
    assert!(keyed >= 3, "two joins and the aggregation by customer: {keyed} keyed stages");
    // At most five rows of each of at most four partitions: their top-k.
    assert!(crossed <= 5 * 4, "{crossed} rows reached the coordinator");
    // `EXPLAIN` shows the same cut: partitioned stages fed by partitioned stages, the coordinator gathering one.
    let r = explain(&mut c, TOP_CUSTOMERS, "queryPlanner");
    let partitioned = stages_running(&r, "partitioned");
    assert!(partitioned.len() >= 3, "{r:?}");
    let last = as_doc(values(&r, "stages").last().expect("a stage"));
    assert_eq!(last.get("runs"), Some(&Value::from("coordinator")), "{r:?}");
    let explained = rows(&mut c, &format!("EXPLAIN {TOP_CUSTOMERS}")).expect("explained");
    let physical = explained
        .iter()
        .find(|row| row.get("plan_type") == Some(&Value::from("physical_plan")))
        .and_then(|row| match row.get("plan") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        })
        .expect("the physical plan");
    assert!(physical.contains("partition: node"), "{physical}");
    assert_eq!(teseladb_server::sql::metrics::running(), 0);
    node.stop();
}

/// How long the partitions of the `held` nodes that feed another stage wait before they end: long enough to lose
/// their node in the middle of the statement.
#[cfg(target_os = "linux")]
const HOLD_MS: &str = "holdFeedingMs=15000";

/// `serverStatus.sql.<field>` of the node `c` talks to.
#[cfg(target_os = "linux")]
fn sql_status(c: &mut Client, field: &str) -> i64 {
    let r = c.run("admin", Document::new().with("serverStatus", 1_i32));
    let Some(Value::Document(sql)) = r.get("sql") else { panic!("no sql in {r:?}") };
    match sql.get(field) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("sql.{field} is {other:?}"),
    }
}

/// 025 FR-055 (as amended for lane STG): a node that runs a partition of a keyed stage feeding another falls in the
/// middle of a statement, before any row of the cut reached the coordinator; the coordinator opens the whole cut
/// again on the partitions left and the statement gives the rows of one core. Three node processes; the two that may
/// be lost hold their feeding partitions before they end (`sql_stage::hold_feeding_partitions`), so the statement is
/// still running when the test kills the one that holds one.
#[cfg(target_os = "linux")]
fn a_node_that_runs_a_stage_falls_mid_statement_and_the_cut_opened_again_gives_the_rows_of_one_core()
 {
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY), "the first node did not start");
    let seed = vec![first.peer_addr().to_string()];
    let mut others: Vec<_> = (0..2)
        .map(|_| {
            let p = start_self("held", &seed, None, &[HOLD_MS]);
            assert!(p.wait_ready(READY), "a node did not join");
            p
        })
        .collect();
    // Every node recorded its versions: the SQL gates of the cluster are open on each.
    common::wait_sql_ready(&first);
    common::wait_sql_ready_all(&others);
    load(&first);
    load_orders(&first);
    // Every collection answers on the coordinator first, through statements without stages that feed others.
    let mut c = Client::new(&first);
    for (table, count) in [("events", i64::from(ROWS)), ("orders", 600), ("customers", 50)] {
        let sql = format!("SELECT count(*) AS n FROM {table}");
        let want = vec![Document::new().with("n", Value::Int64(count))];
        common::until(&format!("{table} on every node"), || {
            (rows(&mut c, &sql).as_ref() == Ok(&want)).then_some(())
        });
    }
    let reopened = sql_status(&mut c, "cutsReopened");
    // The statement runs and some held node holds a partition that feeds the next stage: the cut cannot end before
    // it. Only a stage that feeds another is held, and the cut is the one of the statement's start: the ranges still
    // move between cores and nodes a while after the load, so a statement whose feeding partitions all ran on the
    // first node gave its rows without any hold, and the test runs it again once a feeding stage spans two nodes.
    let mut attempts = 0;
    let (statement, held) = loop {
        wait_feeding_spread(&mut c, TOP_CUSTOMERS);
        let before: Vec<i64> = others
            .iter()
            .map(|node| sql_status(&mut Client::new(node), "partitionsHeld"))
            .collect();
        let port = first.client_port();
        let statement = std::thread::spawn(move || rows(&mut Client::new(&port), TOP_CUSTOMERS));
        let held = held_while(&statement, || {
            others
                .iter()
                .zip(&before)
                .position(|(node, was)| sql_status(&mut Client::new(node), "partitionsHeld") > *was)
        });
        if let Some(held) = held {
            break (statement, held);
        }
        let got = statement.join().expect("the statement's thread");
        assert_eq!(got, Ok(top_customers()), "a statement without a node lost");
        attempts += 1;
        assert!(
            attempts < HOLD_ATTEMPTS,
            "{attempts} statements ended without a held node holding a feeding partition"
        );
    };
    assert!(!statement.is_finished(), "the statement ended while a partition was held");
    others[held].kill();
    let got = statement.join().expect("the statement's thread");
    assert_eq!(got, Ok(top_customers()), "the cut opened again gives the rows of one core");
    assert!(
        sql_status(&mut c, "cutsReopened") > reopened,
        "the coordinator opened the cut again instead of failing the statement"
    );
    let rest = others.into_iter().enumerate().filter(|&(index, _)| index != held);
    for (_, node) in rest {
        assert!(node.stop().success());
    }
    assert!(first.stop().success());
}

/// FR-034, FR-038: the partitions of a keyed stage count their memory in the account of their node's statements, with
/// its `internalQueryMaxMemoryUsageBytesPerOperation`: a hash join whose build side is over it ends with 146. Before,
/// a partition had an account without limit, so the join gave its rows whatever the node's limits said.
#[cfg(target_os = "linux")]
fn keyed_stages_hold_their_memory_within_the_limits_of_their_node() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let mut c = Client::new(&node);
    let sql = "SELECT count(*) AS n FROM events AS a JOIN events AS b ON a._id = b._id";
    let want = vec![Document::new().with("n", Value::Int64(i64::from(ROWS)))];
    assert_eq!(rows(&mut c, sql), Ok(want), "within the default limits");
    let keyed = teseladb_server::sql_dist::keyed_stages();
    let low = Document::new()
        .with("setParameter", 1)
        .with("internalQueryMaxMemoryUsageBytesPerOperation", 1_024_i64);
    assert!(ok(&c.run("admin", low)));
    let refused = rows(&mut c, sql).expect_err("a build side over 1 KiB");
    assert_eq!(refused.get("code"), Some(&Value::Int32(146)), "{refused:?}");
    assert!(teseladb_server::sql_dist::keyed_stages() > keyed, "the join ran in keyed stages");
    node.stop();
}

/// FR-043, FR-047, T224: the partial aggregation runs in the fragments, so what crosses into the coordinator are the
/// states of the groups of each fragment, not the rows.
#[cfg(target_os = "linux")]
fn the_partial_aggregation_runs_in_the_fragments_and_only_their_states_cross() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let mut c = Client::new(&node);
    let (fragments, _) = teseladb_server::sql_host::fragments_run();
    let before = teseladb_server::sql_dist::rows_gathered();
    let got = rows(&mut c, "SELECT count(*) AS n, sum(v) AS s FROM events");
    let total: i64 = (0..i64::from(ROWS)).map(|i| i * 10).sum();
    let want =
        Document::new().with("n", Value::Int64(i64::from(ROWS))).with("s", Value::Int64(total));
    assert_eq!(got, Ok(vec![want]));
    let (after, _) = teseladb_server::sql_host::fragments_run();
    let crossed = teseladb_server::sql_dist::rows_gathered() - before;
    assert!(after > fragments, "no fragment ran");
    // One state row per fragment.
    assert!(
        crossed <= after - fragments,
        "{crossed} rows crossed for {} fragments",
        after - fragments
    );
    let before = teseladb_server::sql_dist::rows_gathered();
    let got = rows(&mut c, "SELECT _id FROM events ORDER BY v DESC LIMIT 3");
    assert_eq!(got.map(|r| r.len()), Ok(3));
    let crossed = teseladb_server::sql_dist::rows_gathered() - before;
    assert!(crossed <= 3 * 4, "{crossed} rows crossed for a top 3");
    node.stop();
}

/// The rows `sql` gives through `c`, or its error.
#[cfg(target_os = "linux")]
fn rows(c: &mut Client, sql: &str) -> Result<Vec<Document>, Document> {
    let r = c.run(DB, Document::new().with("sql", sql).with("batchSize", 100_000));
    if !ok(&r) {
        return Err(r);
    }
    Ok(batch(&r, "firstBatch")
        .into_iter()
        .map(|row| match row {
            Value::Document(d) => d,
            other => panic!("a row that is not a document: {other:?}"),
        })
        .collect())
}

#[cfg(target_os = "linux")]
fn load(node: &impl ClientPort) {
    let mut c = Client::new(node);
    let r = c.run(DB, Document::new().with("create", "events"));
    assert!(ok(&r), "{r:?}");
    for from in (0..ROWS).step_by(500) {
        let insert =
            Document::new().with("insert", "events").with("documents", docs(from..from + 500));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
    wait_spread(&mut c, MANY_GROUPS, |cores| cores.len() >= 2);
}

/// Waits until the cut of `sql` has a keyed stage whose partitions (`cores`, each `{node, core}`) pass `spread`.
/// A collection's ranges are cut by partition and moved over the node's cores a moment after its load ("a range asks
/// to be cut", "a range leaves this core" in the node's log), not as it is created: a statement right after the load
/// reads one range on one core, its fragments run there and no keyed stage opens (no two cores hold its ranges).
#[cfg(target_os = "linux")]
fn wait_spread(c: &mut Client, sql: &str, spread: impl Fn(&[Value]) -> bool) {
    common::until("the collection's ranges spread over the cores", || {
        let r = explain(c, sql, "queryPlanner");
        stages_running(&r, "partitioned")
            .iter()
            .any(|stage| spread(values(stage, "cores")))
            .then_some(())
    });
}

/// The statements the node-loss case runs, at most, before one holds a feeding partition on a node it may lose.
#[cfg(target_os = "linux")]
const HOLD_ATTEMPTS: usize = 5;

/// Waits until `EXPLAIN` of `sql` shows a partitioned stage that feeds another partitioned stage (its number is the
/// `from` of one of that stage's inputs) with partitions on two nodes or more: the stages held by
/// `sql_stage::hold_feeding_partitions` are those, never the one that gives its rows to the coordinator.
#[cfg(target_os = "linux")]
fn wait_feeding_spread(c: &mut Client, sql: &str) {
    common::until("a stage that feeds another spread over two nodes", || {
        let r = explain(c, sql, "queryPlanner");
        let stages = stages_running(&r, "partitioned");
        let feeds = |stage: &Document| {
            let number = stage.get("stage");
            stages.iter().any(|next| {
                values(next, "inputs").iter().any(|input| as_doc(input).get("from") == number)
            })
        };
        stages
            .iter()
            .any(|stage| feeds(stage) && nodes_of(values(stage, "cores")) >= 2)
            .then_some(())
    });
}

/// What `held` finds while `statement` runs, asked again once it ended; `None` when it ended without.
#[cfg(target_os = "linux")]
fn held_while<T>(
    statement: &std::thread::JoinHandle<T>,
    mut held: impl FnMut() -> Option<usize>,
) -> Option<usize> {
    let deadline = Instant::now() + READY;
    loop {
        // Read before asking: a hold seen after the statement ended is still a hold of that statement.
        let ended = statement.is_finished();
        if let Some(index) = held() {
            return Some(index);
        }
        if ended {
            return None;
        }
        assert!(Instant::now() < deadline, "the statement neither ended nor held a partition");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The distinct nodes among the partitions `cores` (each `{node, core}`) of an `EXPLAIN` stage.
#[cfg(target_os = "linux")]
fn nodes_of(cores: &[Value]) -> usize {
    cores
        .iter()
        .filter_map(|core| as_doc(core).get("node").cloned())
        .map(|node| format!("{node:?}"))
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

#[cfg(target_os = "linux")]
fn a_statement_over_a_collection_spread_over_four_cores_runs_on_them_and_gives_the_rows_of_one_core()
 {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let (before, _) = teseladb_server::sql_host::fragments_run();
    let mut c = Client::new(&node);
    for (sql, want) in statements() {
        assert_eq!(rows(&mut c, sql), Ok(want), "{sql}");
    }
    let (after, cores) = teseladb_server::sql_host::fragments_run();
    assert!(after > before, "no fragment ran: {before} then {after}");
    assert!(cores.count_ones() >= 2, "the fragments ran on the cores {cores:#b} only");
    // Once answered, no statement holds a place or waits.
    assert_eq!(teseladb_server::sql::metrics::running(), 0);
    node.stop();
}

#[cfg(target_os = "linux")]
fn a_statement_over_a_three_node_cluster_gives_the_same_rows_on_every_node() {
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY), "the first node did not start");
    let seed = vec![first.peer_addr().to_string()];
    let others: Vec<_> = (0..2)
        .map(|_| {
            let p = start_self("node", &seed, None, &[]);
            assert!(p.wait_ready(READY), "a node did not join");
            p
        })
        .collect();
    // Every node recorded its versions: the SQL gates of the cluster are open on each.
    common::wait_sql_ready(&first);
    common::wait_sql_ready_all(&others);
    load(&first);
    for node in std::iter::once(&first).chain(&others) {
        let mut c = Client::new(node);
        for (sql, want) in statements() {
            // A node that joined late may not know the collection for a moment.
            let end = Instant::now() + READY;
            let got = loop {
                let got = rows(&mut c, sql);
                if got.as_ref() == Ok(&want) || Instant::now() >= end {
                    break got;
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            assert_eq!(got, Ok(want), "{sql} on {:?}", node.client_port());
        }
    }
    assert!(others.into_iter().chain([first]).map(|p| p.stop()).all(|s| s.success()));
}

/// T074b (FR-023, 007 FR-012): a statement with `readPreference` `secondary` places its fragments on followers, which
/// read their replicas at one mark the leaders closed: once that mark is past the load, the rows are those of one
/// core.
#[cfg(target_os = "linux")]
fn a_secondary_statement_reads_the_followers_at_a_mark_the_leaders_closed() {
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY), "the first node did not start");
    let seed = vec![first.peer_addr().to_string()];
    let others: Vec<_> = (0..2)
        .map(|_| {
            let p = start_self("node", &seed, None, &[]);
            assert!(p.wait_ready(READY), "a node did not join");
            p
        })
        .collect();
    // Every node recorded its versions: the SQL gates of the cluster are open on each.
    common::wait_sql_ready(&first);
    common::wait_sql_ready_all(&others);
    load(&first);
    // The statement's mark trails the clock by the leaders' lag: the load is under it after the lag.
    let lag = Duration::from_millis(teseladb_server::sql::replica::REPLICA_LAG_MS + 500);
    std::thread::sleep(lag);
    let mut c = Client::new(&first);
    let secondary = Document::new().with("mode", "secondary");
    // The nodes have two reactors each: the fragments hand their pieces to the node's queue (FR-045).
    let away = |nodes: &[&teseladb_server::procs::NodeProc]| {
        nodes.iter().fold((0, 0), |(replicas, leaders), node| {
            let (r, l) = pieces_away(&mut Client::new(*node));
            (replicas + r, leaders + l)
        })
    };
    let nodes: Vec<&teseladb_server::procs::NodeProc> =
        others.iter().chain(std::iter::once(&first)).collect();
    let before = away(&nodes);
    for (sql, want) in statements() {
        // The ranges get their followers and the followers their closed marks a moment after the cluster forms.
        let end = Instant::now() + READY + lag;
        let got = loop {
            let r = c.run(
                DB,
                Document::new()
                    .with("sql", sql)
                    .with("batchSize", 100_000)
                    .with("$readPreference", secondary.clone()),
            );
            let got: Result<Vec<Value>, Document> =
                if ok(&r) { Ok(batch(&r, "firstBatch")) } else { Err(r) };
            let want: Vec<Value> = want.iter().cloned().map(Value::Document).collect();
            if got.as_ref() == Ok(&want) || Instant::now() >= end {
                break got.map(|rows| rows == want);
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        assert_eq!(got, Ok(true), "{sql}: the rows of the load");
    }
    // Every piece read away read a follower's replica, as the pieces their fragments read themselves: none read the
    // leaders, which `secondary` never reads (T074b).
    let after = away(&nodes);
    assert!(after.0 > before.0, "pieces were read away on the replicas: {before:?} -> {after:?}");
    assert_eq!(after.1, before.1, "no piece read away read the leaders");
    assert!(others.into_iter().chain([first]).map(|p| p.stop()).all(|s| s.success()));
}

/// `serverStatus.sql.piecesAway` of the node `c` talks to: the pieces it read away from their fragments on its
/// replicas and on the leaders.
#[cfg(target_os = "linux")]
fn pieces_away(c: &mut Client) -> (i64, i64) {
    let r = c.run("admin", Document::new().with("serverStatus", 1));
    let Some(Value::Document(sql)) = r.get("sql") else { panic!("no sql in {r:?}") };
    let Some(Value::Document(away)) = sql.get("piecesAway") else { panic!("{sql:?}") };
    let field = |name: &str| match away.get(name) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("piecesAway.{name} is {other:?}"),
    };
    (field("replicas"), field("leaders"))
}

/// FR-023: every fragment of a statement reads its range at the statement's one mark, chosen by its coordinator
/// before any fragment runs: a document written after it, before the fragments read, is in no fragment's rows.
#[cfg(target_os = "linux")]
fn a_write_committed_after_the_statements_mark_is_seen_by_no_fragment() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let port = node.client_port();
    // Let go on every way out: a statement left waiting for held fragments kept the node's stop waiting.
    let held = common::HeldFragments::hold();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(rows(&mut Client::new(&port), "SELECT count(*) AS n FROM events"));
    });
    // The statement chose its mark and sent its fragments, which wait here before they read.
    let end = Instant::now() + READY;
    while teseladb_server::sql_host::fragments_held() == 0 {
        assert!(Instant::now() < end, "no fragment of the statement came within {READY:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "events").with("documents", docs(ROWS..ROWS + 1));
    let r = c.run(DB, insert);
    assert!(ok(&r), "{r:?}");
    drop(held);
    let waited = READY + READY;
    let got = rx
        .recv_timeout(waited)
        .unwrap_or_else(|e| panic!("the held statement gave no answer within {waited:?}: {e}"));
    assert_eq!(got, Ok(vec![Document::new().with("n", Value::Int64(i64::from(ROWS)))]));
    // A statement after the write sees it.
    let after = rows(&mut c, "SELECT count(*) AS n FROM events");
    assert_eq!(after, Ok(vec![Document::new().with("n", Value::Int64(i64::from(ROWS) + 1))]));
    node.stop();
}

/// FR-023, lane B10 task 3: a fragment reads its range at the statement's mark from the range's
/// view, on its own thread, when the view applied that mark; the rows are those of the mark.
#[cfg(target_os = "linux")]
fn a_read_at_a_mark_the_views_applied_is_served_by_them_with_the_rows_of_that_mark() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "events").with("documents", docs(ROWS..ROWS + 1));
    let r = c.run(DB, insert);
    assert!(ok(&r), "{r:?}");
    let then = r.get("operationTime").cloned().expect("the insert's operation time");
    // A write after the mark: the statement does not see it.
    let later =
        Document::new().with("insert", "events").with("documents", docs(ROWS + 1..ROWS + 2));
    assert!(ok(&c.run(DB, later)));
    let concern = Document::new().with("level", "snapshot").with("atClusterTime", then);
    let sql = Document::new()
        .with("sql", "SELECT count(*) AS n FROM events")
        .with("readConcern", concern)
        .with("batchSize", 100_000);
    let want = vec![Value::Document(Document::new().with("n", Value::Int64(i64::from(ROWS) + 1)))];
    let end = Instant::now() + READY;
    loop {
        let before = teseladb_server::backend::view_reads_at_mark();
        let r = c.run(DB, sql.clone());
        assert!(ok(&r), "{r:?}");
        assert_eq!(batch(&r, "firstBatch"), want, "the rows of the mark");
        // The views publish what they applied a moment after the write: until then the cores.
        if teseladb_server::backend::view_reads_at_mark() > before {
            break;
        }
        assert!(Instant::now() < end, "no view served a read at the statement's mark");
        std::thread::sleep(Duration::from_millis(50));
    }
    node.stop();
}

/// FR-023, closed marks of the views (lane B10's finding): a statement without a mark of its own over ranges this
/// node leads, once they are idle, reads at the lowest closed mark of their views, which serve its pieces; it sees
/// the last write its client had the answer of.
#[cfg(target_os = "linux")]
fn a_statement_over_idle_ranges_reads_at_their_closed_mark_and_the_views_serve_it() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "events").with("documents", docs(ROWS..ROWS + 1));
    assert!(ok(&c.run(DB, insert)));
    let sql =
        Document::new().with("sql", "SELECT count(*) AS n FROM events").with("batchSize", 100_000);
    let want = vec![Value::Document(Document::new().with("n", Value::Int64(i64::from(ROWS) + 1)))];
    // What the views served at a statement's mark: parts of its scans, and counts of whole ranges (a count(*) at the
    // closed mark is answered from each view's counts, `RangeView::count_at`, without reading a document).
    let served = || {
        teseladb_server::backend::view_reads_at_mark()
            + teseladb_server::backend::ranges_counted_at_mark()
    };
    let end = Instant::now() + READY;
    loop {
        let (marks, before) = (teseladb_server::sql::mark::closed_marks_taken(), served());
        let r = c.run(DB, sql.clone());
        assert!(ok(&r), "{r:?}");
        assert_eq!(batch(&r, "firstBatch"), want, "the last answered write is seen");
        // The views close above what they applied once the ranges are idle: until then the clock and the cores.
        if teseladb_server::sql::mark::closed_marks_taken() > marks && served() > before {
            break;
        }
        assert!(Instant::now() < end, "no statement read at the closed mark through the views");
        std::thread::sleep(Duration::from_millis(50));
    }
    // A statement that reads a column: its parts at the closed mark are read from the views' blocks.
    let sum =
        Document::new().with("sql", "SELECT sum(v) AS s FROM events").with("batchSize", 100_000);
    let rows = i64::from(ROWS);
    let want =
        vec![Value::Document(Document::new().with("s", Value::Int64(10 * rows * (rows + 1) / 2)))];
    let end = Instant::now() + READY;
    loop {
        let (marks, reads) = (
            teseladb_server::sql::mark::closed_marks_taken(),
            teseladb_server::backend::view_reads_at_mark(),
        );
        let r = c.run(DB, sum.clone());
        assert!(ok(&r), "{r:?}");
        assert_eq!(batch(&r, "firstBatch"), want, "the sum of every written value");
        if teseladb_server::sql::mark::closed_marks_taken() > marks
            && teseladb_server::backend::view_reads_at_mark() > reads
        {
            break;
        }
        assert!(Instant::now() < end, "no column read at the closed mark through the views");
        std::thread::sleep(Duration::from_millis(50));
    }
    node.stop();
}

/// The answer of the `explain` command over `sql` with `verbosity`.
#[cfg(target_os = "linux")]
fn explain(c: &mut Client, sql: &str, verbosity: &str) -> Document {
    let cmd = Document::new()
        .with("explain", Value::Document(Document::new().with("sql", sql)))
        .with("verbosity", verbosity);
    let r = c.run(DB, cmd);
    assert!(ok(&r), "{sql}: {r:?}");
    r
}

#[cfg(target_os = "linux")]
fn values<'a>(d: &'a Document, key: &str) -> &'a [Value] {
    match d.get(key) {
        Some(Value::Array(values)) => values,
        other => panic!("{key}: an array expected, got {other:?} in {d:?}"),
    }
}

#[cfg(target_os = "linux")]
fn as_doc(v: &Value) -> &Document {
    match v {
        Value::Document(d) => d,
        other => panic!("a document expected, got {other:?}"),
    }
}

#[cfg(target_os = "linux")]
fn int(d: &Document, key: &str) -> i64 {
    match d.get(key) {
        Some(Value::Int64(n)) => *n,
        other => panic!("{key}: an int64 expected, got {other:?} in {d:?}"),
    }
}

/// The stages of an `explain` answer that run as `runs`.
#[cfg(target_os = "linux")]
fn stages_running<'a>(r: &'a Document, runs: &str) -> Vec<&'a Document> {
    values(r, "stages")
        .iter()
        .map(as_doc)
        .filter(|stage| stage.get("runs") == Some(&Value::String(runs.to_owned())))
        .collect()
}

/// `key` of operator `index` of `stage` (`None`: its last).
#[cfg(target_os = "linux")]
fn operator_count(stage: &Document, index: Option<usize>, key: &str) -> i64 {
    let operators = values(stage, "operators");
    let operator = match index {
        Some(index) => &operators[index],
        None => operators.last().expect("an operator"),
    };
    int(as_doc(operator), key)
}

/// FR-039: `EXPLAIN` of a statement over a collection spread over four cores shows the stages it runs in: its leaf
/// fragments, each with its range and node, its keyed stage with the cores of its partitions, and the coordinator.
/// Before, a node showed the whole plan as one stage at the coordinator.
#[cfg(target_os = "linux")]
fn explain_of_a_spread_statement_shows_its_leaf_fragments_by_range_and_node_and_its_keyed_stages() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let mut c = Client::new(&node);
    let r = explain(&mut c, MANY_GROUPS, "queryPlanner");
    let stages = values(&r, "stages");
    let last = as_doc(stages.last().expect("a stage"));
    assert_eq!(last.get("runs"), Some(&Value::from("coordinator")), "{r:?}");
    let leaves = stages_running(&r, "leaf");
    assert_eq!(leaves.len(), 1, "{r:?}");
    let fragments = values(leaves[0], "fragments");
    assert!(fragments.len() >= 2, "a fragment per range: {r:?}");
    for fragment in fragments {
        let fragment = as_doc(fragment);
        assert!(fragment.get("range").is_some() && fragment.get("node").is_some(), "{r:?}");
    }
    let keyed = stages_running(&r, "partitioned");
    assert_eq!(keyed.len(), 1, "the final aggregation by key: {r:?}");
    let cores = values(keyed[0], "cores");
    assert!(cores.len() >= 2, "{r:?}");
    assert_eq!(int(keyed[0], "partitions"), cores.len() as i64);
    assert!(values(keyed[0], "operators").len() == 1, "{r:?}");
    assert!(values(keyed[0], "operators").iter().all(|op| as_doc(op).get("rows").is_none()));
    // The same stages as the rows of `EXPLAIN`.
    let explained = rows(&mut c, &format!("EXPLAIN {MANY_GROUPS}")).expect("explained");
    let physical = explained
        .iter()
        .find(|row| row.get("plan_type") == Some(&Value::from("physical_plan")))
        .and_then(|row| match row.get("plan") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        })
        .expect("the physical plan");
    assert!(physical.contains("fragment: range"), "{physical}");
    assert!(physical.contains("partition: node"), "{physical}");
    assert!(physical.contains("<- exchange hash"), "{physical}");
    // A statement that runs whole in its leaf: one leaf stage over the ranges, the coordinator gathers.
    let r = explain(&mut c, "SELECT _id FROM events WHERE v >= 29000", "queryPlanner");
    let leaves = stages_running(&r, "leaf");
    assert_eq!(leaves.len(), 1, "{r:?}");
    assert!(values(leaves[0], "fragments").len() >= 2, "{r:?}");
    assert!(stages_running(&r, "partitioned").is_empty(), "{r:?}");
    node.stop();
}

/// FR-039: `EXPLAIN ANALYZE` (`executionStats`) of a spread statement runs it as it runs, and each stage's operators
/// show what their fragments and partitions counted where they ran: the readers read every row of the collection,
/// and what the last stage gives adds up to the result.
#[cfg(target_os = "linux")]
fn explain_analyze_of_a_spread_statement_counts_its_stages_where_they_run_and_its_rows_add_up() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    load(&node);
    let mut c = Client::new(&node);
    let fragments_before = teseladb_server::sql_host::fragments_run().0;
    let sql = "SELECT _id FROM events WHERE v >= 29000";
    let r = explain(&mut c, sql, "executionStats");
    assert!(
        teseladb_server::sql_host::fragments_run().0 > fragments_before,
        "it ran in fragments, not whole at the coordinator"
    );
    let leaves = stages_running(&r, "leaf");
    assert_eq!(leaves.len(), 1, "{r:?}");
    assert_eq!(operator_count(leaves[0], Some(0), "rows"), i64::from(ROWS), "{r:?}");
    assert!(operator_count(leaves[0], Some(0), "steps") > 0, "{r:?}");
    // 2900..3000: its filter runs in the fragments, so their last operator gives the result.
    assert_eq!(operator_count(leaves[0], None, "rows"), 100, "{r:?}");
    assert!(leaves[0].get("memoryPeakBytes").is_some(), "{r:?}");

    let r = explain(&mut c, MANY_GROUPS, "executionStats");
    let leaves = stages_running(&r, "leaf");
    assert_eq!(operator_count(leaves[0], Some(0), "rows"), i64::from(ROWS), "{r:?}");
    let keyed = stages_running(&r, "partitioned");
    assert_eq!(keyed.len(), 1, "{r:?}");
    // One row per group out of the partitions together: the 100 groups of the result.
    assert_eq!(operator_count(keyed[0], Some(0), "rows"), 100, "{r:?}");
    assert!(operator_count(keyed[0], Some(0), "steps") > 0, "{r:?}");
    let coordinator = values(&r, "stages").last().map(as_doc).expect("the coordinator");
    assert_eq!(operator_count(coordinator, None, "rows"), 100, "{r:?}");
    assert_eq!(teseladb_server::sql::metrics::running(), 0);
    node.stop();
}

/// FR-039, `exchange-frames.md`: a fragment of a node that ends without counters (one older than them) adds nothing;
/// the others add up, and each stage keeps the highest peak of memory told.
#[cfg(target_os = "linux")]
fn the_counters_of_a_fragment_that_ends_without_them_are_left_out() {
    use std::collections::BTreeMap;

    use teseladb_server::sql_dist::counters_of;
    use teseladb_sqlexec::counters::RemoteCounters;
    use teseladb_sqlexec::driver::{OperatorStats, PlanStats};
    use teseladb_sqlexec::spread_stages::{LeafStage, SpreadStages};
    use teseladb_sqlexec::stage::RangeInfo;

    let mut stages = SpreadStages::default();
    let range = |id| RangeInfo { id, node: 1, rows: 0 };
    stages.leaf(LeafStage {
        collection: "spread.events".into(),
        ranges: vec![range(1), range(2), range(3)],
        operators: Vec::new(),
        first_fragment: 0,
        exchange: 0,
        statistics: false,
    });
    let told = |rows, peak| RemoteCounters {
        operators: vec![OperatorStats { rows, steps: 2, ..OperatorStats::default() }],
        memory_peak: peak,
    };
    let ends: BTreeMap<u32, Option<RemoteCounters>> = [
        (0, Some(told(7, 512))),
        // An older node: its SqlEnd carries empty counters.
        (1, RemoteCounters::decode(&[])),
        (2, Some(told(5, 128))),
    ]
    .into();
    let counters = counters_of(&stages, &PlanStats::default(), &ends, 64);
    let leaf = counters.get(0, 0).expect("the leaf's reader");
    assert_eq!((leaf.rows, leaf.steps), (12, 4));
    assert_eq!(counters.peak(0), Some(512));
    assert_eq!(counters.peak(stages.coordinator()), Some(64));
}

/// A cluster of three node processes, the first one first, with the collection `events` of the load.
#[cfg(target_os = "linux")]
fn three_loaded_nodes() -> Vec<teseladb_server::procs::NodeProc> {
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY), "the first node did not start");
    let seed = vec![first.peer_addr().to_string()];
    let mut nodes = vec![first];
    for _ in 0..2 {
        let p = start_self("node", &seed, None, &[]);
        assert!(p.wait_ready(READY), "a node did not join");
        nodes.push(p);
    }
    // Every node recorded its versions: the SQL gates of the cluster are open on each.
    common::wait_sql_ready_all(&nodes);
    load(&nodes[0]);
    nodes
}

/// The `sql` command of `text` with the read concern `concern` and the read preference of mode `mode`.
#[cfg(target_os = "linux")]
fn on_replicas(text: &str, concern: Document, mode: &str) -> Document {
    Document::new()
        .with("sql", text)
        .with("batchSize", 100_000)
        .with("readConcern", concern)
        .with("$readPreference", Document::new().with("mode", mode))
}

/// FR-081 (lane R8): a `linearizable` statement reads the leaders whatever its read preference, as in the router: a
/// write the majority confirmed just before it is in its rows, which the followers at a mark the leaders closed
/// seconds before would lack.
#[cfg(target_os = "linux")]
fn a_linearizable_statement_with_a_secondary_preference_sees_the_write_confirmed_before_it() {
    let nodes = three_loaded_nodes();
    let mut c = Client::new(&nodes[0]);
    let insert = Document::new()
        .with("insert", "events")
        .with("documents", docs(ROWS..ROWS + 1))
        .with("writeConcern", Document::new().with("w", "majority"));
    let r = c.run(DB, insert);
    assert!(ok(&r), "{r:?}");
    let want = vec![Value::Document(Document::new().with("n", Value::Int64(i64::from(ROWS) + 1)))];
    for mode in ["secondary", "secondaryPreferred", "nearest"] {
        let concern = Document::new().with("level", "linearizable");
        let r = c.run(DB, on_replicas("SELECT count(*) AS n FROM events", concern, mode));
        assert!(ok(&r), "{mode}: {r:?}");
        assert_eq!(batch(&r, "firstBatch"), want, "{mode}: the write confirmed before it");
    }
    assert!(nodes.into_iter().map(|p| p.stop()).all(|s| s.success()));
}

/// FR-023 (lane R8): a statement of a causal session on followers reads at its `afterClusterTime`, or at a later mark
/// the leaders closed, not at the clock now: once the followers closed past the session's last write, it is served
/// at once, with that write, instead of waiting for the leaders' lag on every statement.
#[cfg(target_os = "linux")]
fn a_causal_statement_on_followers_reads_at_its_after_cluster_time_without_waiting_for_the_clock() {
    let nodes = three_loaded_nodes();
    let mut c = Client::new(&nodes[0]);
    let insert = Document::new()
        .with("insert", "events")
        .with("documents", docs(ROWS..ROWS + 1))
        .with("writeConcern", Document::new().with("w", "majority"));
    let r = c.run(DB, insert);
    assert!(ok(&r), "{r:?}");
    let then = r.get("operationTime").cloned().expect("the insert's operation time");
    let lag = Duration::from_millis(teseladb_server::sql::replica::REPLICA_LAG_MS);
    std::thread::sleep(lag + Duration::from_millis(500));
    let concern = Document::new().with("level", "local").with("afterClusterTime", then);
    let sql = on_replicas("SELECT count(*) AS n FROM events", concern, "secondary");
    let want = vec![Value::Document(Document::new().with("n", Value::Int64(i64::from(ROWS) + 1)))];
    // The ranges get their followers and the followers their closed marks a moment after the cluster forms.
    let end = Instant::now() + READY + lag;
    loop {
        let r = c.run(DB, sql.clone());
        if ok(&r) && batch(&r, "firstBatch") == want {
            break;
        }
        assert!(Instant::now() < end, "the followers never served the session's write: {r:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    // Followers that closed past the write serve the next statement well within the leaders' lag.
    let began = Instant::now();
    let r = c.run(DB, sql);
    let took = began.elapsed();
    assert!(ok(&r), "{r:?}");
    assert_eq!(batch(&r, "firstBatch"), want, "the session's write");
    assert!(took < lag, "the statement waited {took:?}, as long as the leaders' lag {lag:?}");
    assert!(nodes.into_iter().map(|p| p.stop()).all(|s| s.success()));
}

/// Lane R8: a time series is read through its measurements, which the command unpacks from its
/// buckets, also on a node whose collections have ranges: no leaf fragment reads its buckets as rows.
#[cfg(target_os = "linux")]
fn a_time_series_gives_its_measurements_not_its_buckets() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let create = Document::new()
        .with("create", "readings")
        .with("timeseries", Document::new().with("timeField", "t"));
    let r = c.run(DB, create);
    assert!(ok(&r), "{r:?}");
    const DAY_MS: i64 = 86_400_000;
    let measurements: Vec<Value> = (0..5_i64)
        .map(|i| {
            Value::Document(
                Document::new()
                    .with("t", Value::DateTime(1_700_000_000_000 + i * 60_000))
                    .with("m", Value::Int64(i)),
            )
        })
        .chain(std::iter::once(Value::Document(
            Document::new()
                .with("t", Value::DateTime(1_700_000_000_000 + 30 * DAY_MS))
                .with("m", Value::Int64(5)),
        )))
        .collect();
    let r = c.run(DB, Document::new().with("insert", "readings").with("documents", measurements));
    assert!(ok(&r), "{r:?}");
    let got = rows(&mut c, "SELECT count(*) AS n, sum(m) AS s FROM readings");
    let want = Document::new().with("n", Value::Int64(6)).with("s", Value::Int64(15));
    assert_eq!(got, Ok(vec![want]), "the six measurements, not their buckets");
    node.stop();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
