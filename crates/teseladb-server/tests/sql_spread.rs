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
        &[("node", |a| config(a.join.clone()))],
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

/// FR-043, FR-047, T224: the partial aggregation runs in the fragments, so what crosses into the coordinator are the
/// states of the groups of each fragment, not the rows.
#[cfg(target_os = "linux")]
fn the_partial_aggregation_runs_in_the_fragments_and_only_their_states_cross() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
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
}

#[cfg(target_os = "linux")]
fn a_statement_over_a_collection_spread_over_four_cores_runs_on_them_and_gives_the_rows_of_one_core()
 {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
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
    load(&first);
    // The statement's mark trails the clock by the leaders' lag: the load is under it after the lag.
    let lag = Duration::from_millis(teseladb_server::sql::replica::REPLICA_LAG_MS + 500);
    std::thread::sleep(lag);
    let mut c = Client::new(&first);
    let secondary = Document::new().with("mode", "secondary");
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
    assert!(others.into_iter().chain([first]).map(|p| p.stop()).all(|s| s.success()));
}

/// FR-023: every fragment of a statement reads its range at the statement's one mark, chosen by its coordinator
/// before any fragment runs: a document written after it, before the fragments read, is in no fragment's rows.
#[cfg(target_os = "linux")]
fn a_write_committed_after_the_statements_mark_is_seen_by_no_fragment() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    load(&node);
    let port = node.client_port();
    teseladb_server::sql_host::hold_fragments();
    let counted = std::thread::spawn(move || {
        rows(&mut Client::new(&port), "SELECT count(*) AS n FROM events")
    });
    // The statement chose its mark and sent its fragments, which wait here before they read.
    let end = Instant::now() + READY;
    while teseladb_server::sql_host::fragments_held() == 0 {
        assert!(Instant::now() < end, "no fragment of the statement came");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "events").with("documents", docs(ROWS..ROWS + 1));
    let r = c.run(DB, insert);
    assert!(ok(&r), "{r:?}");
    teseladb_server::sql_host::release_fragments();
    let got = counted.join().expect("the statement's thread");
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
    load(&node);
    let mut c = Client::new(&node);
    let insert = Document::new().with("insert", "events").with("documents", docs(ROWS..ROWS + 1));
    assert!(ok(&c.run(DB, insert)));
    let sql =
        Document::new().with("sql", "SELECT count(*) AS n FROM events").with("batchSize", 100_000);
    let want = vec![Value::Document(Document::new().with("n", Value::Int64(i64::from(ROWS) + 1)))];
    let end = Instant::now() + READY;
    loop {
        let (marks, reads) = (
            teseladb_server::sql::mark::closed_marks_taken(),
            teseladb_server::backend::view_reads_at_mark(),
        );
        let r = c.run(DB, sql.clone());
        assert!(ok(&r), "{r:?}");
        assert_eq!(batch(&r, "firstBatch"), want, "the last answered write is seen");
        // The views close above what they applied once the ranges are idle: until then the clock and the cores.
        if teseladb_server::sql::mark::closed_marks_taken() > marks
            && teseladb_server::backend::view_reads_at_mark() > reads
        {
            break;
        }
        assert!(Instant::now() < end, "no statement read at the closed mark through the views");
        std::thread::sleep(Duration::from_millis(50));
    }
    node.stop();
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
