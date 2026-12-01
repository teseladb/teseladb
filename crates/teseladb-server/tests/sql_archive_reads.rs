//! 025 FR-064, FR-067, T152-T154, T240: a SQL statement over a collection whose windows were released to the cold
//! tier reads, beside each range, the files its mark takes: its counts, bounds, groups and rows equal those of the
//! MQL reads of the same collection at the same moment, with documents written again locally over released ones,
//! deletes and documents that stay local; on one node and on every node of a cluster of three.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{
    Client, READY, batch, config, ok, until, wait_sql_ready, wait_sql_ready_all,
    wait_sql_ready_with,
};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::archive_job::ArchiveConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "sql_over_released_windows_reads_what_the_mql_reads_read",
                sql_over_released_windows_reads_what_the_mql_reads_read,
            ),
            (
                "every_node_of_a_cluster_reads_the_released_windows_as_the_mql_reads_do",
                every_node_of_a_cluster_reads_the_released_windows_as_the_mql_reads_do,
            ),
        ],
        &[("archived", archived_config)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
const JAN_2020: i64 = 1_577_836_800_000;
#[cfg(target_os = "linux")]
const DAY: i64 = 86_400_000;
/// Documents dated in 2020, released; and documents without the rule's field, which stay local.
#[cfg(target_os = "linux")]
const RELEASED: i32 = 300;
#[cfg(target_os = "linux")]
const LOCAL: i32 = 40;

/// A node process whose cold tier is the folder `--param store=<path>`, with a pass every 100 ms.
#[cfg(target_os = "linux")]
fn archived_config(a: &teseladb_server::procs::NodeArgs) -> NodeConfig {
    let store = a.param("store").expect("store=");
    let mut cfg = config(a.join.clone());
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(ArchiveConfig {
            url: format!("file://{store}"),
            every: Duration::from_millis(100),
            ..ArchiveConfig::default()
        });
    }
    cfg
}

/// The folder of a cold tier, removed when the test ends.
#[cfg(target_os = "linux")]
struct Store(std::path::PathBuf);

#[cfg(target_os = "linux")]
impl Store {
    fn new(name: &str) -> Store {
        let dir = std::env::temp_dir()
            .join(format!("teseladb-sql-archive-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Store(dir)
    }
}

#[cfg(target_os = "linux")]
impl Drop for Store {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// [`RELEASED`] documents dated in 2020 (`v` from -150, `g` one of five groups, `s` a double with both zeros), and
/// [`LOCAL`] without the rule's field.
#[cfg(target_os = "linux")]
fn seed(c: &mut Client) {
    let doc = |i: i32, dated: bool| {
        let mut d = Document::new()
            .with("_id", i)
            .with("v", i - 150)
            .with("g", format!("g{}", i % 5))
            .with(
                "s",
                match i % 7 {
                    0 => -0.0,
                    1 => 0.0,
                    _ => f64::from(i) / 4.0,
                },
            );
        if dated {
            d.push("t", Value::DateTime(JAN_2020 + i64::from(i) * DAY / 10));
        }
        Value::Document(d)
    };
    let docs: Vec<Value> = (0..RELEASED)
        .map(|i| doc(i, true))
        .chain((RELEASED..RELEASED + LOCAL).map(|i| doc(i, false)))
        .collect();
    for part in docs.chunks(100) {
        let insert = Document::new().with("insert", "events").with("documents", part.to_vec());
        let r = c.run("app", insert);
        assert!(ok(&r), "{r:?}");
    }
}

/// The rule: documents older than 30 days are written to the files and released.
#[cfg(target_os = "linux")]
fn rule(c: &mut Client) {
    let archive = Document::new()
        .with("field", "t")
        .with("afterSeconds", 30_i64 * 86_400)
        .with("release", true);
    until("the rule", || {
        let r = c
            .run("app", Document::new().with("collMod", "events").with("archive", archive.clone()));
        ok(&r).then_some(())
    });
}

#[cfg(target_os = "linux")]
fn int(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        Some(Value::Double(d)) => *d as i64,
        other => panic!("not an integer: {other:?}"),
    }
}

/// Waits until the archive holds [`RELEASED`] rows and the range released them: a delete of the released document
/// `_id` 2 is no longer refused by the cut (it finds nothing).
#[cfg(target_os = "linux")]
fn released(c: &mut Client) {
    until("the archive of the window", || {
        let r = c.run("app", Document::new().with("collStats", "events"));
        let rows = match r.get("archive") {
            Some(Value::Document(d)) => d.get("rows").map(|v| int(Some(v))).unwrap_or(0),
            _ => 0,
        };
        (rows == i64::from(RELEASED)).then_some(())
    });
    let delete = Document::new().with("q", Document::new().with("_id", 2)).with("limit", 1_i32);
    until("the release of the window", || {
        let r = c.run(
            "app",
            Document::new()
                .with("delete", "events")
                .with("deletes", vec![Value::Document(delete.clone())]),
        );
        let refused = match r.get("writeErrors") {
            Some(Value::Array(e)) => {
                matches!(e.first(), Some(Value::Document(d)) if d.get("code") == Some(&Value::Int32(20)))
            }
            _ => false,
        };
        (!refused).then_some(())
    });
}

/// Writes over the released window: `_id` 7 and 8 written again with a date of now (above the cut), then `_id` 8
/// deleted (the file's row shows again, as the MQL reads show it), a local document deleted and one inserted.
#[cfg(target_os = "linux")]
fn write_over(c: &mut Client) {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    let now = i64::try_from(since.as_millis()).unwrap();
    let again = |id: i32, v: i32| {
        Value::Document(
            Document::new()
                .with("_id", id)
                .with("v", v)
                .with("g", "again")
                .with("s", -5.5)
                .with("t", Value::DateTime(now)),
        )
    };
    let r = c.run(
        "app",
        Document::new()
            .with("insert", "events")
            .with("documents", vec![again(7, 9_000), again(8, -9_000)]),
    );
    assert!(ok(&r) && r.get("writeErrors").is_none(), "{r:?}");
    for id in [8, RELEASED + 1] {
        let delete =
            Document::new().with("q", Document::new().with("_id", id)).with("limit", 1_i32);
        let r = c.run(
            "app",
            Document::new().with("delete", "events").with("deletes", vec![Value::Document(delete)]),
        );
        assert!(ok(&r), "{r:?}");
    }
    let fresh = Document::new().with("_id", 10_000).with("v", 1).with("g", "g1").with("s", 0.5);
    let r = c.run(
        "app",
        Document::new().with("insert", "events").with("documents", vec![Value::Document(fresh)]),
    );
    assert!(ok(&r), "{r:?}");
}

/// The rows of `sql`.
#[cfg(target_os = "linux")]
fn sql(c: &mut Client, sql: &str) -> Vec<Document> {
    let r = c.run("app", Document::new().with("sql", sql).with("batchSize", 100_000));
    assert!(ok(&r), "{sql}: {r:?}");
    batch(&r, "firstBatch")
        .into_iter()
        .map(|v| match v {
            Value::Document(d) => d,
            other => panic!("{sql}: a row {other:?}"),
        })
        .collect()
}

/// The documents of an aggregation of `pipeline` over the collection.
#[cfg(target_os = "linux")]
fn aggregate(c: &mut Client, pipeline: Vec<Document>) -> Vec<Document> {
    let stages: Vec<Value> = pipeline.into_iter().map(Value::Document).collect();
    let cmd = Document::new()
        .with("aggregate", "events")
        .with("pipeline", stages)
        .with("cursor", Document::new().with("batchSize", 100_000_i32));
    let r = c.run("app", cmd);
    assert!(ok(&r), "{r:?}");
    batch(&r, "firstBatch")
        .into_iter()
        .map(|v| match v {
            Value::Document(d) => d,
            other => panic!("a document {other:?}"),
        })
        .collect()
}

/// The bits of a double, `None` for NULL.
#[cfg(target_os = "linux")]
fn bits(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::Double(d)) => Some(d.to_bits()),
        Some(Value::Null) | None => None,
        other => panic!("not a double: {other:?}"),
    }
}

/// Every statement's answer over SQL equals the MQL read's, on the node `c` talks to.
#[cfg(target_os = "linux")]
fn sql_equals_mql(c: &mut Client) {
    // The rows: every `_id`, each once.
    let rows = sql(c, "SELECT _id FROM events ORDER BY _id");
    let sql_ids: Vec<i64> = rows.iter().map(|r| int(r.get("_id"))).collect();
    let sort = Document::new().with("$sort", Document::new().with("_id", 1_i32));
    let project = Document::new().with("$project", Document::new().with("_id", 1_i32));
    let mql_ids: Vec<i64> =
        aggregate(c, vec![sort, project]).iter().map(|d| int(d.get("_id"))).collect();
    assert_eq!(sql_ids, mql_ids, "the rows");
    assert_eq!(
        sql_ids.len(),
        (RELEASED + LOCAL) as usize,
        "{} - 1 deleted + 1 inserted",
        RELEASED + LOCAL
    );

    // The count, the bounds of an integer and of a double, and a count with a filter.
    let all = Document::new().with(
        "$group",
        Document::new()
            .with("_id", Value::Null)
            .with("n", Document::new().with("$sum", 1_i32))
            .with("lo", Document::new().with("$min", "$v"))
            .with("hi", Document::new().with("$max", "$v"))
            .with("slo", Document::new().with("$min", "$s"))
            .with("shi", Document::new().with("$max", "$s")),
    );
    let mql = aggregate(c, vec![all]).remove(0);
    let count = sql(c, "SELECT count(*) AS n FROM events").remove(0);
    assert_eq!(int(count.get("n")), int(mql.get("n")), "count(*)");
    let bounds = sql(c, "SELECT min(v) AS lo, max(v) AS hi FROM events").remove(0);
    assert_eq!(int(bounds.get("lo")), int(mql.get("lo")), "min(v)");
    assert_eq!(int(bounds.get("hi")), int(mql.get("hi")), "max(v)");
    assert_eq!((int(bounds.get("hi"))), 9_000, "the document written again over a released one");
    let doubles = sql(c, "SELECT min(s) AS lo, max(s) AS hi FROM events").remove(0);
    assert_eq!(bits(doubles.get("lo")), bits(mql.get("slo")), "min(s)");
    assert_eq!(bits(doubles.get("hi")), bits(mql.get("shi")), "max(s)");
    let filtered = sql(c, "SELECT count(*) AS n FROM events WHERE v >= 100").remove(0);
    let r = c.run(
        "app",
        Document::new()
            .with("count", "events")
            .with("query", Document::new().with("v", Document::new().with("$gte", 100_i32))),
    );
    assert_eq!(int(filtered.get("n")), int(r.get("n")), "count with a filter");

    // The groups.
    let groups =
        sql(c, "SELECT g, count(*) AS n, sum(v) AS total FROM events GROUP BY g ORDER BY g");
    let by_g = Document::new().with(
        "$group",
        Document::new()
            .with("_id", "$g")
            .with("n", Document::new().with("$sum", 1_i32))
            .with("total", Document::new().with("$sum", "$v")),
    );
    let sort = Document::new().with("$sort", Document::new().with("_id", 1_i32));
    let mql: Vec<(String, i64, i64)> = aggregate(c, vec![by_g, sort])
        .iter()
        .map(|d| {
            let g = match d.get("_id") {
                Some(Value::String(g)) => g.clone(),
                other => panic!("{other:?}"),
            };
            (g, int(d.get("n")), int(d.get("total")))
        })
        .collect();
    let got: Vec<(String, i64, i64)> = groups
        .iter()
        .map(|d| {
            let g = match d.get("g") {
                Some(Value::String(g)) => g.clone(),
                other => panic!("{other:?}"),
            };
            (g, int(d.get("n")), int(d.get("total")))
        })
        .collect();
    assert_eq!(got, mql, "GROUP BY");
}

#[cfg(target_os = "linux")]
fn sql_over_released_windows_reads_what_the_mql_reads_read() {
    let store = Store::new("one");
    // On files: the statement's threads read the column blocks their cache lacks from the node's files (T240), which
    // a node whose disks are in memory has none of. The bounds of the blocks pinned, as a measurement run pins them
    // (FR-059), so that `min` and `max` are answered from them too.
    let data = Store::new("one-data");
    let mut cfg: NodeConfig = NodeConfig { data_dir: Some(data.0.clone()), ..config(Vec::new()) };
    cfg.lsm = cfg.lsm.with_column_pieces_from(Some("bounds"));
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(ArchiveConfig {
            url: format!("file://{}", store.0.display()),
            every: Duration::from_millis(100),
            // Row groups of 50 rows: the file of the 300 released documents has six, of which only the one of
            // `_id` 7, once written again, holds a local key (T240).
            layout: teseladb_sql::archive::file::FileLayout { row_group_rows: 50, page_rows: 10 },
            ..ArchiveConfig::default()
        });
    }
    let lock = teseladb_server::node::lock_dir(&data.0).expect("locks the directory");
    let node = Node::start(cfg, DiskPlace::Files(data.0.clone()), Some(lock)).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    seed(&mut c);
    rule(&mut c);
    released(&mut c);

    // `count(*)`, `min` and `max` take the row groups that hold no local key from their statistics. Before any
    // document is written again over a released one, the local documents are the new ones, which no file holds.
    let (_, answered_before, _) = teseladb_server::sql_released::archive_row_groups();
    let counted = sql(&mut c, "SELECT count(*) AS n FROM events").remove(0);
    let r = c.run("app", Document::new().with("count", "events"));
    assert_eq!(int(counted.get("n")), int(r.get("n")), "count(*) as the MQL count");
    let (_, answered_after, _) = teseladb_server::sql_released::archive_row_groups();
    assert!(
        answered_after > answered_before,
        "no row group answered from its statistics; refused by reason: {:?}",
        teseladb_server::sql_released::statistics_refused()
    );

    // Written again over released documents: a row group that holds one of them is read (the local document wins),
    // and the answers stay the MQL reads'. The few released documents may sit in one row group, so nothing more is
    // asked of the statistics here.
    write_over(&mut c);
    let (read_before, _, _) = teseladb_server::sql_released::archive_row_groups();
    sql_equals_mql(&mut c);
    let (read_after, _, _) = teseladb_server::sql_released::archive_row_groups();
    assert!(read_after > read_before, "the fragments read row groups of the files");

    // FR-067: a filter no file's manifest bounds can meet opens no file; the answer is still the MQL read's (the
    // local documents only), and EXPLAIN ANALYZE counts the files left out.
    let (read_before, _, _) = teseladb_server::sql_released::archive_row_groups();
    let pruned_before = teseladb_server::sql_released::archive_files_pruned();
    let none = sql(&mut c, "SELECT count(*) AS n FROM events WHERE v >= 5000").remove(0);
    let r = c.run(
        "app",
        Document::new()
            .with("count", "events")
            .with("query", Document::new().with("v", Document::new().with("$gte", 5000_i32))),
    );
    assert_eq!(int(none.get("n")), int(r.get("n")), "count with a filter no file meets");
    assert_eq!(int(none.get("n")), 1, "the document written again over a released one, v = 9000");
    let (read_after, _, _) = teseladb_server::sql_released::archive_row_groups();
    let pruned_after = teseladb_server::sql_released::archive_files_pruned();
    // On failure: the files the collection's manifest names, with their bounds, and how many the statement pruned.
    let manifest = c.run("app", Document::new().with("collStats", "events"));
    assert_eq!(
        read_after,
        read_before,
        "no row group of a file read; files pruned {} (before {pruned_before}); the collection's archive {:?}",
        pruned_after,
        manifest.get("archive")
    );
    assert!(pruned_after > pruned_before);
    let r = c.run(
        "app",
        Document::new()
            .with("sql", "EXPLAIN ANALYZE SELECT count(*) FROM events WHERE v >= 5000")
            .with("batchSize", 100),
    );
    assert!(ok(&r), "{r:?}");
    let text = format!("{:?}", batch(&r, "firstBatch"));
    assert!(text.contains("pruned files="), "{text}");

    // T240: once compacted into column blocks, the local part of a count is answered from them, without its copies
    // of released documents, beside the files' row groups, in this regular collection whose keys start with the
    // bucket of their `_id` (the local keys and the files' interleave). Each row group without a local key between
    // its least and greatest key is answered from its statistics; the one holding `_id` 7, written again over a
    // released document, is read without the file's row of 7. The answers stay the MQL reads'.
    let compact = Document::new().with("compact", "events").with("force", true);
    assert!(ok(&c.run("app", compact)));
    let local_before = teseladb_server::sql_released::local_parts_from_blocks();
    let (read_before, answered_before, _) = teseladb_server::sql_released::archive_row_groups();
    sql_equals_mql(&mut c);
    // The views close above what they applied once a statement asks (FR-023): a count read before they did is read
    // from the range, so the count is asked again, its answer still the MQL count's, for at most 10 s.
    for _ in 0..100 {
        if teseladb_server::sql_released::local_parts_from_blocks() > local_before {
            break;
        }
        let counted = sql(&mut c, "SELECT count(*) AS n FROM events").remove(0);
        let r = c.run("app", Document::new().with("count", "events"));
        assert_eq!(int(counted.get("n")), int(r.get("n")), "count(*) as the MQL count");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        teseladb_server::sql_released::local_parts_from_blocks() > local_before,
        "no local part answered from its blocks; local parts read by reason: {:?}; statistics refused by \
         reason: {:?}",
        teseladb_server::sql_released::local_parts_refused(),
        teseladb_server::sql_released::statistics_refused()
    );
    let (read_after, answered_after, _) = teseladb_server::sql_released::archive_row_groups();
    assert!(
        answered_after > answered_before,
        "no row group answered beside the blocks; statistics refused by reason: {:?}",
        teseladb_server::sql_released::statistics_refused()
    );
    assert!(read_after > read_before, "the row group of `_id` 7 was not read");

    // EXPLAIN shows the archive part of the leaves.
    let r = c.run(
        "app",
        Document::new().with("sql", "EXPLAIN SELECT count(*) FROM events").with("batchSize", 100),
    );
    assert!(ok(&r), "{r:?}");
    let text = format!("{:?}", batch(&r, "firstBatch"));
    assert!(text.contains("archive: each fragment reads its range"), "{text}");
    node.stop();
}

#[cfg(target_os = "linux")]
fn every_node_of_a_cluster_reads_the_released_windows_as_the_mql_reads_do() {
    use teseladb_server::procs::start_self;
    let store = Store::new("three");
    let at = format!("store={}", store.0.display());
    let first = start_self("archived", &[], None, &[&at]);
    assert!(first.wait_ready(READY), "the first node did not start");
    let seeds = vec![first.peer_addr().to_string()];
    let others: Vec<_> = (0..2)
        .map(|_| {
            let p = start_self("archived", &seeds, None, &[&at]);
            assert!(p.wait_ready(READY), "a node did not join");
            p
        })
        .collect();
    // Every node recorded its versions: the SQL gates of the cluster are open on each.
    wait_sql_ready(&first);
    wait_sql_ready_all(&others);
    let mut c = Client::new(&first);
    seed(&mut c);
    rule(&mut c);
    released(&mut c);
    write_over(&mut c);
    for node in std::iter::once(&first).chain(&others) {
        // A node learns the catalogue's released entries a moment after the first one.
        std::thread::sleep(Duration::from_millis(200));
        let mut c = Client::new(node);
        sql_equals_mql(&mut c);
    }
    assert!(others.into_iter().chain([first]).map(|p| p.stop()).all(|s| s.success()));
}
