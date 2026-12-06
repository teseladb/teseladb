//! 026 T104 (FR-042, SC-005, 011 SC-003) on a node in a process of its own, with an `autoEmbed` index of level 1:
//!
//! - 10,000 times, a document written is found right after by `$vectorSearch` with text: the search waits until the
//!   index embedded everything acknowledged before it. The wait of each search is recorded; its p99 is a measurement
//!   (under 10 ms, SC-005), asserted only when the measuring campaign sets `TESELADB_MEASURE=1`.
//! - A search whose `maxTimeMS` runs out while the index is behind its read fails with the error of a search index
//!   behind its read (011 FR-010): `MaxTimeMSExpired`. The test holds the indexer back with a failpoint the node
//!   answers only with `enableTestCommands`, so that each search waits for it, and checks that error every time.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, ok, until};
#[cfg(target_os = "linux")]
use embed::{MEMORY, create, ids, index_ready, load, search, static_file};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::client_listener::ClientConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::error::MAX_TIME_MS_EXPIRED;
#[cfg(target_os = "linux")]
use teseladb_wire::failpoint::{CONFIGURE_FAIL_POINT, HOLD_SEARCH_INDEXER};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_written_document_is_found_by_the_search_right_after",
                a_written_document_is_found_by_the_search_right_after,
            ),
            (
                "a_search_behind_its_read_past_max_time_fails_as_expired",
                a_search_behind_its_read_past_max_time_fails_as_expired,
            ),
        ],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// Trials of writing a document and searching it (SC-005).
#[cfg(target_os = "linux")]
const TRIALS: i32 = 10_000;
/// The p99 of the wait SC-005 asks for.
#[cfg(target_os = "linux")]
const P99_LIMIT: Duration = Duration::from_millis(10);
/// The variable that makes the measuring campaign assert the p99.
#[cfg(target_os = "linux")]
const MEASURE: &str = "TESELADB_MEASURE";
/// Searches made while the indexer is held back: each one fails as expired.
#[cfg(target_os = "linux")]
const HELD_TRIALS: i32 = 50;
/// The `maxTimeMS` of a search while the indexer is held back.
#[cfg(target_os = "linux")]
const HELD_MAX_TIME_MS: i32 = 20;

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    let mut base = common::config(a.join.clone());
    // `configureFailPoint` answers: the second test holds the search indexer back with it.
    let client = base.client.take().map(|c| ClientConfig { test_commands: true, ..c });
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference: teseladb_server::node_versions::inference(&[], MEMORY),
        client,
        ..base
    }
}

/// Turns the failpoint that holds the node's search indexer back on (`alwaysOn`) or off.
#[cfg(target_os = "linux")]
fn hold_indexer(c: &mut Client, mode: &str) {
    let r = c.run(
        "admin",
        Document::new().with(CONFIGURE_FAIL_POINT, HOLD_SEARCH_INDEXER).with("mode", mode),
    );
    assert!(ok(&r), "{r:?}");
}

/// A node with the static model and an empty `autoEmbed` index `ix` over `t` of `db.c`, `READY`.
#[cfg(target_os = "linux")]
fn setup(name: &str) -> (common::DataDir, teseladb_server::procs::NodeProc, Client) {
    let d = common::DataDir::new(name);
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    let r = c.run("db", Document::new().with("create", "c"));
    assert!(ok(&r), "{r:?}");
    create(&mut c, "ix", 4);
    until("the index READY", || index_ready(&mut c, "ix").then_some(()));
    (d, n, c)
}

/// The value at the 99th percentile of `waits`.
#[cfg(target_os = "linux")]
fn p99(waits: &mut [Duration]) -> Duration {
    waits.sort_unstable();
    let at = (waits.len() * 99).div_ceil(100).saturating_sub(1);
    waits[at]
}

#[cfg(target_os = "linux")]
fn a_written_document_is_found_by_the_search_right_after() {
    let (_d, n, mut c) = setup("embed-ryw");
    let mut waits = Vec::with_capacity(TRIALS as usize);
    for i in 0..TRIALS {
        let doc = Document::new().with("_id", i).with("t", "gato");
        let r = c.run(
            "db",
            Document::new()
                .with("insert", "c")
                .with("documents", Value::Array(vec![Value::Document(doc)])),
        );
        assert_eq!(r.get("n"), Some(&Value::Int32(1)), "{r:?}");
        let start = Instant::now();
        let r = search(&mut c, "ix", "gato");
        waits.push(start.elapsed());
        assert!(ok(&r), "trial {i}: {r:?}");
        assert_eq!(ids(&r), vec![i], "trial {i}: the document written right before");
        let delete = Document::new().with("q", Document::new().with("_id", i)).with("limit", 1);
        let r = c.run(
            "db",
            Document::new()
                .with("delete", "c")
                .with("deletes", Value::Array(vec![Value::Document(delete)])),
        );
        assert_eq!(r.get("n"), Some(&Value::Int32(1)), "{r:?}");
    }
    let p99 = p99(&mut waits);
    eprintln!("read your writes: p99 of the search after a write {p99:?} over {TRIALS} trials");
    if std::env::var(MEASURE).is_ok_and(|v| v == "1") {
        assert!(p99 < P99_LIMIT, "p99 {p99:?} past {P99_LIMIT:?} (SC-005)");
    }
    assert!(n.stop().success());
}

/// What `$vectorSearch` with text «gato» over `ix` answers with `max_time_ms`, up to `limit` documents.
#[cfg(target_os = "linux")]
fn search_within(c: &mut Client, max_time_ms: i32, limit: i32) -> Document {
    let spec = Document::new()
        .with("index", "ix")
        .with("path", "t")
        .with("query", Document::new().with("text", "gato"))
        .with("numCandidates", limit)
        .with("limit", limit);
    c.run(
        "db",
        Document::new()
            .with("aggregate", "c")
            .with(
                "pipeline",
                Value::Array(vec![Value::Document(Document::new().with("$vectorSearch", spec))]),
            )
            .with("cursor", Document::new())
            .with("maxTimeMS", max_time_ms),
    )
}

#[cfg(target_os = "linux")]
fn a_search_behind_its_read_past_max_time_fails_as_expired() {
    let (_d, n, mut c) = setup("embed-ryw-behind");
    // With the indexer held back, every search after a write waits for it past its `maxTimeMS`: it fails each time
    // with the error of a search index behind its read.
    hold_indexer(&mut c, "alwaysOn");
    for i in 0..HELD_TRIALS {
        let doc = Document::new().with("_id", i).with("t", "gato");
        let r = c.run(
            "db",
            Document::new()
                .with("insert", "c")
                .with("documents", Value::Array(vec![Value::Document(doc)])),
        );
        assert_eq!(r.get("n"), Some(&Value::Int32(1)), "{r:?}");
        let r = search_within(&mut c, HELD_MAX_TIME_MS, 1);
        assert!(!ok(&r), "trial {i}: answered while the indexer is held back: {r:?}");
        assert_eq!(
            r.get("code"),
            Some(&Value::Int32(MAX_TIME_MS_EXPIRED.code)),
            "trial {i}: {r:?}"
        );
    }
    // Let go, the indexer catches up and the search finds every document written.
    hold_indexer(&mut c, "off");
    let r = search_within(&mut c, 20_000, HELD_TRIALS * 2);
    assert!(ok(&r), "{r:?}");
    assert_eq!(ids(&r).len(), HELD_TRIALS as usize, "{r:?}");
    assert!(n.stop().success());
}
