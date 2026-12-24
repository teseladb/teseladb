//! What the reads over the partitions of a collection cost the node while another client writes,
//! counted and not timed (005 FR-044): the counters of the node say which path each read took, and
//! they do not depend on the machine. A find by an index reads its documents as point reads, an
//! aggregation keeps its fold, and the views of the ranges serve their one mark.
//!
//! Version 0.3.0 gave these commands one mark, which is right (F004 of the 026 tester), and
//! served it by the slow paths: under a steady flow of writes the views had no closed mark in
//! common, the command read at the clock through the cores as a transaction does, its
//! aggregations left their folds and each document it fetched was a scan of its own. The
//! one-node load did a third of the operations of the version before it, and every functional
//! test passed (002, series s31).
#![cfg(target_os = "linux")]

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use teseladb_io::engine::disk::DiskPlace;

use common::{Client, DataDir, READY, batch, config, ok, until};
use teseladb_bson::{Document, Value};
use teseladb_server::admin_http::{Method, request};
use teseladb_server::node::{Node, NodeConfig, lock_dir};

const DB: &str = "app";
const COLL: &str = "w";
/// The documents of the collection: `c` is one of [`OWNERS`] values and `n` counts within it.
const DOCUMENTS: i32 = 2_000;
const OWNERS: i32 = 8;
/// The values of `g`, which no index has.
const GROUPS: i32 = 16;
/// The documents a find by the index returns.
const FOUND: i32 = 40;
/// The rounds of the reader: a find by the index, an aggregation by it and one that scans.
const ROUNDS: i32 = 150;
/// The scans of the LSM a read command opens at most, the writer's among them: a scan of the
/// index or of a part in each partition and their pieces. With a scan for each document a find
/// alone opened more than [`FOUND`].
const SCANS_PER_COMMAND: f64 = 24.0;

const SCANS: &str = "teseladb_lsm_scans_total";
const LEFT_FOLDS: &str = "teseladb_pushed_fallbacks_total{work=\"fold\"}";
const MARKS_ON_VIEWS: &str = "teseladb_command_marks_total{served=\"views\"}";
const MARKS_ON_CORES: &str = "teseladb_command_marks_total{served=\"cores\"}";
/// The reads the cores served at a mark as a transaction's, one request for each range and part.
const READS_AS_A_TRANSACTION: &str = "teseladb_core_reads_total{kind=\"txn\"}";
/// The reads that waited in their range for the node's wall clock to reach their mark.
const CLOCK_WAITS: &str = "teseladb_stage_seconds_count{stage=\"read_clock_wait\"}";
/// The rounds of the reader between two collections another client makes.
const NEW_EVERY: i32 = 10;
/// The documents of each of those collections.
const NEW_DOCUMENTS: i32 = 5;
/// The counters that say which path a read took.
const PATHS: [&str; 6] = [
    "teseladb_command_marks_total",
    "teseladb_pushed_",
    "teseladb_reads_outside_",
    "teseladb_scattered_",
    "teseladb_core_reads_total",
    "teseladb_lsm_scans_total",
];

/// The value of the sample `name`, with its labels, in `text`.
fn sample(text: &str, name: &str) -> Option<f64> {
    text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
}

/// The node's metrics now.
fn metrics(at: &str) -> String {
    until("the node's metrics", || {
        let (status, body) = request(at, Method::Get, "/metrics", b"").unwrap();
        (status == 200).then(|| String::from_utf8(body).unwrap())
    })
}

fn document(i: i32) -> Document {
    Document::new()
        .with("_id", i)
        .with("c", i % OWNERS)
        .with("n", i / OWNERS)
        .with("g", i % GROUPS)
        .with("v", 0)
}

/// `$inc` of `v` on document `i`.
fn rewrite(i: i32) -> Document {
    let q = Document::new().with("_id", i);
    let u = Document::new().with("$inc", Document::new().with("v", 1));
    Document::new()
        .with("update", COLL)
        .with("updates", vec![Document::new().with("q", q).with("u", u).into()])
}

/// The filter of the documents of owner `c` whose `n` is in `[from, from + FOUND)`.
fn of_owner(c: i32, from: i32) -> Document {
    let n = Document::new().with("$gte", from).with("$lt", from + FOUND);
    Document::new().with("c", c).with("n", n)
}

fn aggregate(pipeline: Vec<Document>) -> Document {
    let stages: Vec<Value> = pipeline.into_iter().map(Value::from).collect();
    Document::new().with("aggregate", COLL).with("pipeline", stages).with("cursor", Document::new())
}

/// A node of four cores on files with [`COLL`] made, filled and indexed, and a client of it.
fn node_with_the_collection(name: &str) -> (DataDir, Node, Client) {
    let dir = DataDir::new(name);
    let cfg = NodeConfig {
        cores: Some(4),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        data_dir: Some(dir.0.clone()),
        ..config(Vec::new())
    };
    // On files, as a node of the product: the views read the blocks their cache lacks from them.
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let n = Node::start(cfg, DiskPlace::Files(dir.0.clone()), Some(lock)).unwrap();
    assert!(n.wait_ready(READY));
    let mut c = Client::new(&n);
    // Created before its first insert: its documents are spread over partitions (D-186).
    assert!(ok(&c.run(DB, Document::new().with("create", COLL))));
    let docs: Vec<Value> = (0..DOCUMENTS).map(|i| document(i).into()).collect();
    assert!(ok(&c.run(DB, Document::new().with("insert", COLL).with("documents", docs))));
    let index =
        Document::new().with("key", Document::new().with("c", 1).with("n", 1)).with("name", "c_n");
    let create = Document::new().with("createIndexes", COLL).with("indexes", vec![index.into()]);
    assert!(ok(&c.run(DB, create)));
    (dir, n, c)
}

/// A client that rewrites the documents of [`COLL`] until `stop`, and how many times it did.
fn writer(n: &Node, stop: &Arc<AtomicBool>) -> std::thread::JoinHandle<i32> {
    let mut writer = Client::new(n);
    let stop = Arc::clone(stop);
    std::thread::spawn(move || {
        let mut written = 0i32;
        while !stop.load(Ordering::Relaxed) {
            assert!(ok(&writer.run(DB, rewrite(written % DOCUMENTS))));
            written += 1;
        }
        written
    })
}

/// How much the sample `name` grew from `before` to `after`; a sample the node has not given yet
/// counts nothing.
fn grown(before: &str, after: &str, name: &str) -> f64 {
    sample(after, name).unwrap_or(0.0) - sample(before, name).unwrap_or(0.0)
}

/// Which paths the reads took between two readings of the metrics, for whoever reads a failure:
/// every counter of theirs that moved.
fn paths_taken(before: &str, after: &str) -> String {
    let moved: Vec<String> = after
        .lines()
        .filter(|l| PATHS.iter().any(|p| l.starts_with(p)))
        .filter_map(|l| {
            let (name, is) = l.rsplit_once(' ')?;
            let moved = is.trim().parse::<f64>().ok()? - sample(before, name).unwrap_or(0.0);
            (moved.abs() > f64::EPSILON).then(|| format!("{name} +{moved}"))
        })
        .collect();
    moved.join("\n")
}

#[test]
fn the_reads_over_partitions_keep_their_fast_paths_while_another_client_writes() {
    let (_dir, n, mut c) = node_with_the_collection("partitioned-reads-cost");
    let stop = Arc::new(AtomicBool::new(false));
    let writing = writer(&n, &stop);
    let at = n.admin_addr().unwrap().to_string();
    let before = metrics(&at);
    for round in 0..ROUNDS {
        let (owner, from) = (round % OWNERS, (round * 7) % (DOCUMENTS / OWNERS - FOUND));
        let found =
            c.run(DB, Document::new().with("find", COLL).with("filter", of_owner(owner, from)));
        assert_eq!(batch(&found, "firstBatch").len(), FOUND as usize, "round {round}: {found:?}");
        let sum = Document::new().with("_id", "$c").with("v", Document::new().with("$sum", "$v"));
        let by_index = aggregate(vec![
            Document::new().with("$match", of_owner(owner, from)),
            Document::new().with("$group", sum),
        ]);
        assert_eq!(batch(&c.run(DB, by_index), "firstBatch").len(), 1, "round {round}");
        let count = Document::new().with("_id", "$c").with("n", Document::new().with("$sum", 1));
        let by_scan = aggregate(vec![
            Document::new().with("$match", Document::new().with("g", round % GROUPS)),
            Document::new().with("$group", count),
        ]);
        assert!(!batch(&c.run(DB, by_scan), "firstBatch").is_empty(), "round {round}");
    }
    let after = metrics(&at);
    stop.store(true, Ordering::Relaxed);
    let written = writing.join().expect("the writer");
    assert!(written >= ROUNDS, "the writer wrote {written} times");

    let grew = |name: &str| -> f64 {
        let (was, is) = (sample(&before, name), sample(&after, name));
        is.unwrap_or_else(|| panic!("the node does not count {name}")) - was.unwrap_or(0.0)
    };
    let paths = paths_taken(&before, &after);
    let commands = f64::from(3 * ROUNDS);
    // No aggregation left its fold for the documents and the pipeline on the command's thread.
    assert!(
        grew(LEFT_FOLDS).abs() < f64::EPSILON,
        "{} aggregations left their fold\n{paths}",
        grew(LEFT_FOLDS)
    );
    // A document is a point read on the view of its range, not a scan of its own.
    let scans = grew(SCANS) / commands;
    assert!(
        scans <= SCANS_PER_COMMAND,
        "{scans:.1} scans of the LSM for each read command\n{paths}"
    );
    // The views of its ranges serve the one mark of a command; the core of a range serves it only
    // when its view lacks a write, and as a scan or a fold at the mark, not as a transaction's
    // reads, one request for each range and part.
    let (views, cores) = (grew(MARKS_ON_VIEWS), grew(MARKS_ON_CORES));
    assert!(views + cores >= commands, "{views} and {cores} marks for {commands} commands");
    assert!(
        cores * 5.0 <= views + cores,
        "the views served the marks of {views} of {} commands\n{paths}",
        views + cores
    );
    let as_transactions = grew(READS_AS_A_TRANSACTION);
    assert!(
        as_transactions * 10.0 <= commands,
        "{as_transactions} reads through the cores as a transaction's for {commands} commands\n{paths}"
    );
}

/// 005 FR-032: a replica that wins a term raises its node's clock to the start of the term's read
/// cache, 250 ms above the wall clock (FR-005), and a new collection brings ranges with their
/// elections. A command's one mark comes from that clock: its reads on the cores of their ranges
/// waited for the wall clock to reach it, 264 of them 194 ms each in a pass of the one-node load
/// (002, series `s32`), and the first reads of each new collection among them. The node's clock
/// reached the mark, so the read is served as one without a mark is.
#[test]
fn the_reads_at_a_command_s_mark_do_not_wait_for_the_wall_clock_after_an_election() {
    let (_dir, n, mut c) = node_with_the_collection("command-mark-clock");
    let stop = Arc::new(AtomicBool::new(false));
    let writing = writer(&n, &stop);
    let at = n.admin_addr().unwrap().to_string();
    let before = metrics(&at);
    let mut maker = Client::new(&n);
    for round in 0..ROUNDS {
        if round % NEW_EVERY == 0 {
            // The first reads of a collection right after its ranges elected their leaders.
            let new = format!("fresh{round}");
            assert!(ok(&maker.run(DB, Document::new().with("create", new.as_str()))));
            let docs: Vec<Value> = (0..NEW_DOCUMENTS).map(|i| document(i).into()).collect();
            let insert = Document::new().with("insert", new.as_str()).with("documents", docs);
            assert!(ok(&maker.run(DB, insert)));
            let found = maker.run(DB, Document::new().with("find", new.as_str()));
            assert_eq!(
                batch(&found, "firstBatch").len(),
                NEW_DOCUMENTS as usize,
                "{new}: {found:?}"
            );
        }
        let (owner, from) = (round % OWNERS, (round * 7) % (DOCUMENTS / OWNERS - FOUND));
        let found =
            c.run(DB, Document::new().with("find", COLL).with("filter", of_owner(owner, from)));
        assert_eq!(batch(&found, "firstBatch").len(), FOUND as usize, "round {round}: {found:?}");
        let count = Document::new().with("_id", "$c").with("n", Document::new().with("$sum", 1));
        let by_scan = aggregate(vec![
            Document::new().with("$match", Document::new().with("g", round % GROUPS)),
            Document::new().with("$group", count),
        ]);
        assert!(!batch(&c.run(DB, by_scan), "firstBatch").is_empty(), "round {round}");
    }
    let after = metrics(&at);
    stop.store(true, Ordering::Relaxed);
    let written = writing.join().expect("the writer");
    assert!(written >= ROUNDS, "the writer wrote {written} times");

    let waited = grown(&before, &after, CLOCK_WAITS);
    assert!(
        waited.abs() < f64::EPSILON,
        "{waited} reads waited for the wall clock to reach a mark their node's clock gave\n{}",
        paths_taken(&before, &after)
    );
}
