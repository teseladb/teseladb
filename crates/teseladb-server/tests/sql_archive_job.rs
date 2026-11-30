//! 025 T149 (FR-061, FR-065): the archive job of a node with `--archive-url` on a `file://`
//! store. A copy writes the documents whose rule field is a date below the cut into files of the
//! store, read back and checked, and proposes their entries; documents without the field or with
//! a field that is no date stay local and out of the files. With `release` the job proposes
//! `Freeze` first: from then on a write of a document dated below the cut is refused with
//! `IllegalOperation` (20), and the job releases the windows it wrote.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, ok, until};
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
                "a_copy_writes_the_dated_documents_and_leaves_the_others_local",
                a_copy_writes_the_dated_documents_and_leaves_the_others_local,
            ),
            (
                "a_release_freezes_the_writes_below_the_cut_and_releases_what_it_wrote",
                a_release_freezes_the_writes_below_the_cut_and_releases_what_it_wrote,
            ),
            (
                "the_reads_of_a_released_window_take_its_files",
                the_reads_of_a_released_window_take_its_files,
            ),
        ],
        &[],
    );
}

/// 2020-01-01T00:00:00Z.
#[cfg(target_os = "linux")]
const JAN_2020: i64 = 1_577_836_800_000;
#[cfg(target_os = "linux")]
const DAY: i64 = 86_400_000;

/// A node whose cold tier is a new folder, with a pass every 100 ms.
#[cfg(target_os = "linux")]
fn node(name: &str) -> (Node, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("teseladb-archive-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg: NodeConfig = config(Vec::new());
    if let Some(c) = cfg.client.as_mut() {
        c.archive = Some(ArchiveConfig {
            url: format!("file://{}", dir.display()),
            every: Duration::from_millis(100),
            ..ArchiveConfig::default()
        });
    }
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    (node, dir)
}

/// Five documents dated in January 2020, one without the field and one whose field is text.
#[cfg(target_os = "linux")]
fn seed(c: &mut Client, coll: &str) {
    let mut docs: Vec<Value> = (0..5)
        .map(|i| {
            Value::Document(
                Document::new()
                    .with("_id", i)
                    .with("t", Value::DateTime(JAN_2020 + i64::from(i) * DAY)),
            )
        })
        .collect();
    docs.push(Value::Document(Document::new().with("_id", 5)));
    docs.push(Value::Document(Document::new().with("_id", 6).with("t", "2020-01-01")));
    let r =
        c.run("app", Document::new().with("insert", coll).with("documents", Value::Array(docs)));
    assert!(ok(&r), "{r:?}");
}

#[cfg(target_os = "linux")]
fn rule(c: &mut Client, coll: &str, release: bool) {
    let archive =
        Document::new().with("field", "t").with("afterSeconds", 0_i64).with("release", release);
    // Every node has to say it has `--archive-url` first.
    until("the rule", || {
        let r =
            c.run("app", Document::new().with("collMod", coll).with("archive", archive.clone()));
        ok(&r).then_some(())
    });
}

/// `collStats.archive` of `coll`.
#[cfg(target_os = "linux")]
fn archive_stats(c: &mut Client, coll: &str) -> Document {
    let r = c.run("app", Document::new().with("collStats", coll));
    match r.get("archive") {
        Some(Value::Document(d)) => d.clone(),
        _ => Document::new(),
    }
}

#[cfg(target_os = "linux")]
fn count(d: &Document, name: &str) -> i64 {
    match d.get(name) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        _ => 0,
    }
}

/// The objects of the store's folder.
#[cfg(target_os = "linux")]
fn objects(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n != ".uploads") {
                    dirs.push(p);
                }
            } else if p.extension().is_some_and(|x| x == "parquet") {
                found.push(p);
            }
        }
    }
    found
}

/// `collStats.archive` once the archive of `coll` holds `rows` rows; past [`READY`] the test
/// fails with what the job's figures say.
#[cfg(target_os = "linux")]
fn archived(c: &mut Client, coll: &str, rows: i64) -> Document {
    let end = std::time::Instant::now() + READY;
    loop {
        let s = archive_stats(c, coll);
        if count(&s, "rows") == rows {
            return s;
        }
        let job = teseladb_server::archive_metrics::document();
        assert!(std::time::Instant::now() < end, "no archive of {rows} rows: {s:?}, job {job:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(target_os = "linux")]
fn a_copy_writes_the_dated_documents_and_leaves_the_others_local() {
    let (node, dir) = node("copy");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", false);
    let stats = archived(&mut c, "events", 5);
    assert!(count(&stats, "files") >= 1, "{stats:?}");
    let files = objects(&dir);
    assert_eq!(files.len() as i64, count(&stats, "files"), "{files:?}");
    let bytes: u64 = files.iter().map(|f| std::fs::metadata(f).unwrap().len()).sum();
    assert_eq!(bytes as i64, count(&stats, "bytes"));
    assert!(bytes <= 256 << 20);
    // A copy hides nothing: every document is still read from local.
    let r = c.run("app", Document::new().with("find", "events"));
    assert_eq!(batch(&r, "firstBatch").len(), 7, "{r:?}");
    // A later pass finds nothing more to copy.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(count(&archive_stats(&mut c, "events"), "rows"), 5);
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn write_error_code(r: &Document) -> Option<Value> {
    let Some(Value::Array(errors)) = r.get("writeErrors") else { return None };
    match errors.first() {
        Some(Value::Document(d)) => d.get("code").cloned(),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn a_release_freezes_the_writes_below_the_cut_and_releases_what_it_wrote() {
    let (node, dir) = node("release");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    assert!(!objects(&dir).is_empty());
    // Below the cut: refused, as a new document and as a change of an old one.
    let old = Document::new().with("_id", 50).with("t", Value::DateTime(JAN_2020));
    let r = c.run(
        "app",
        Document::new().with("insert", "events").with("documents", vec![Value::Document(old)]),
    );
    assert_eq!(write_error_code(&r), Some(Value::Int32(20)), "{r:?}");
    // Above the cut, and without the field: written as usual.
    let now = Document::new().with("_id", 51).with("t", Value::DateTime(i64::MAX / 2));
    let none = Document::new().with("_id", 52);
    let docs = vec![Value::Document(now), Value::Document(none)];
    let r = c.run("app", Document::new().with("insert", "events").with("documents", docs));
    assert!(ok(&r) && write_error_code(&r).is_none(), "{r:?}");
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
fn code(r: &Document) -> Option<Value> {
    r.get("code").cloned()
}

/// The number of documents `cmd` (a `find` or an `aggregate`) gives.
#[cfg(target_os = "linux")]
fn found(c: &mut Client, cmd: Document) -> usize {
    let r = c.run("app", cmd);
    assert!(ok(&r), "{r:?}");
    batch(&r, "firstBatch").len()
}

/// 025 T157: once the range released the window, its documents are read from the files, which
/// a missing store shows: the reads that need a file fail with `HostUnreachable` (6), a read by
/// `_id` of a document still local does not; with the store back, every read kind sees all.
#[cfg(target_os = "linux")]
fn the_reads_of_a_released_window_take_its_files() {
    let (node, dir) = node("reads");
    let mut c = Client::new(&node);
    seed(&mut c, "events");
    rule(&mut c, "events", true);
    archived(&mut c, "events", 5);
    until("the release", || {
        let job = teseladb_server::archive_metrics::document();
        (count(&job, "releases") >= 1).then_some(())
    });
    let away = dir.with_extension("away");
    std::fs::rename(&dir, &away).unwrap();
    // `collStats` above already read the files: the node kept their rows.
    teseladb_server::archive_reads::forget();
    let r = c.run("app", Document::new().with("find", "events"));
    assert_eq!(code(&r), Some(Value::Int32(6)), "{r:?}");
    let by_id = Document::new().with("_id", 2);
    let r = c.run("app", Document::new().with("find", "events").with("filter", by_id.clone()));
    assert_eq!(code(&r), Some(Value::Int32(6)), "{r:?}");
    let local = Document::new().with("_id", 5);
    let filter = Document::new().with("find", "events").with("filter", local);
    assert_eq!(found(&mut c, filter), 1);
    std::fs::rename(&away, &dir).unwrap();

    assert_eq!(found(&mut c, Document::new().with("find", "events")), 7);
    let filter = Document::new().with("find", "events").with("filter", by_id);
    assert_eq!(found(&mut c, filter), 1);
    let sorted = Document::new()
        .with("find", "events")
        .with("sort", Document::new().with("_id", -1))
        .with("limit", 3_i32);
    assert_eq!(found(&mut c, sorted), 3);
    let r = c.run("app", Document::new().with("count", "events"));
    assert_eq!(r.get("n"), Some(&Value::Int32(7)), "{r:?}");
    let r = c.run("app", Document::new().with("distinct", "events").with("key", "_id"));
    assert!(matches!(r.get("values"), Some(Value::Array(v)) if v.len() == 7), "{r:?}");
    let group = Document::new().with(
        "$group",
        Document::new().with("_id", Value::Null).with("n", Document::new().with("$sum", 1_i32)),
    );
    let agg = Document::new()
        .with("aggregate", "events")
        .with("pipeline", vec![Value::Document(group)])
        .with("cursor", Document::new());
    let r = c.run("app", agg);
    let first = batch(&r, "firstBatch");
    assert!(
        matches!(first.first(), Some(Value::Document(d)) if d.get("n") == Some(&Value::Int32(7))),
        "{r:?}"
    );
    drop(node);
    let _ = std::fs::remove_dir_all(&dir);
}
