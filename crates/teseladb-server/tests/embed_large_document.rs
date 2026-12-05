//! 026 T138 (FR-024, FR-028, SC-008) on a node in a process of its own: a document of 16 MiB whose field an
//! `autoEmbed` index cuts with `chunking` is indexed with the memory of the embedding jobs within
//! `--embed-job-memory-bytes` and the segments in memory within the node's part for them, both read from the node's
//! own `/metrics` while it indexes; once indexed, the segments count the document.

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
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, ok, until};
#[cfg(target_os = "linux")]
use embed::{MEMORY, MODEL, insert, load, static_file};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::admin_http::{Method, request};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_document_of_16_mib_is_indexed_within_the_memory_of_the_jobs_and_the_segments",
            a_document_of_16_mib_is_indexed_within_the_memory_of_the_jobs_and_the_segments,
        )],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// The node's memory: its part for the segments in memory is a tenth of it (012 FR-013), about 100 MiB, past the
/// document stored with its passages and well short of the default.
#[cfg(target_os = "linux")]
const NODE_MEMORY: u64 = 1 << 30;

/// Bytes of the document's text: 16 MiB less room for the rest of the document.
#[cfg(target_os = "linux")]
const TEXT_BYTES: usize = (16 << 20) - 4096;

/// Pause between two reads of `/metrics`.
#[cfg(target_os = "linux")]
const POLL: Duration = Duration::from_millis(20);

/// How long the document may take to be indexed: the chunker reads its 3 million tokens.
#[cfg(target_os = "linux")]
const INDEXED: Duration = Duration::from_secs(180);

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        memory_limit: Some(NODE_MEMORY),
        inference: teseladb_server::node_versions::inference(&[], MEMORY),
        ..common::config(a.join.clone())
    }
}

/// The node's `/metrics`.
#[cfg(target_os = "linux")]
fn metrics(n: &NodeProc) -> String {
    metrics_at(&n.admin_addr().expect("an administration port").to_string())
}

/// The `/metrics` of the administration port at `at`.
#[cfg(target_os = "linux")]
fn metrics_at(at: &str) -> String {
    let (code, body) = request(at, Method::Get, "/metrics", b"").expect("/metrics");
    assert_eq!(code, 200);
    String::from_utf8(body).expect("text")
}

/// The sum of the series of `name` in `text` whose labels contain `label`.
#[cfg(target_os = "linux")]
fn sum(text: &str, name: &str, label: &str) -> u64 {
    text.lines()
        .filter(|l| l.split([' ', '{']).next() == Some(name) && l.contains(label))
        .filter_map(|l| l.rsplit_once(' ')?.1.parse::<u64>().ok())
        .sum()
}

/// An `autoEmbed` index over `t` cut in `fixed` passages of 64 tokens, the test model's longest input.
#[cfg(target_os = "linux")]
fn create_chunked(c: &mut Client) {
    let chunking =
        Document::new().with("strategy", "fixed").with("maxTokens", 64).with("overlapTokens", 0);
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", 4)
        .with("chunking", chunking);
    let def = Document::new().with("fields", Value::Array(vec![Value::Document(field)]));
    let spec =
        Document::new().with("name", "ix").with("type", "vectorSearch").with("definition", def);
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert!(ok(&r), "{r:?}");
}

/// The `_id`s `$vectorSearch` with text «gato» finds, without the documents' text.
#[cfg(target_os = "linux")]
fn found_ids(c: &mut Client) -> Vec<Value> {
    let spec = Document::new()
        .with("index", "ix")
        .with("path", "t")
        .with("query", Document::new().with("text", "gato"))
        .with("numCandidates", 10)
        .with("limit", 10);
    let pipeline = vec![
        Value::Document(Document::new().with("$vectorSearch", spec)),
        Value::Document(Document::new().with("$project", Document::new().with("_id", 1))),
    ];
    let r = c.run(
        "db",
        Document::new()
            .with("aggregate", "c")
            .with("pipeline", Value::Array(pipeline))
            .with("cursor", Document::new())
            .with("maxTimeMS", 60_000),
    );
    assert!(ok(&r), "{r:?}");
    common::batch(&r, "firstBatch")
        .into_iter()
        .filter_map(|d| match d {
            Value::Document(d) => d.get("_id").cloned(),
            _ => None,
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn a_document_of_16_mib_is_indexed_within_the_memory_of_the_jobs_and_the_segments() {
    let d = common::DataDir::new("embed-large-document");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    assert!(ok(&c.run("db", Document::new().with("create", "c"))));
    create_chunked(&mut c);
    until("the index READY", || embed::index_ready(&mut c, "ix").then_some(()));
    // The limits: `--embed-job-memory-bytes` for each job, one job a core at most, and the cores' parts for the
    // segments.
    let at_start = metrics(&n);
    let segments_limit = sum(&at_start, "teseladb_memory_part_bytes", "part=\"search_segments\"");
    assert!(segments_limit > 0, "{at_start}");
    let jobs_limit = teseladb_server::cli::EmbedOpts::default().job_memory_bytes;
    let text = "gato negro perro blanco ".repeat(TEXT_BYTES / 24);
    insert(&mut c, vec![Document::new().with("_id", 1).with("t", text.as_str())]);
    drop(text);
    // A query brings the index up to date, embedding the document in its command; meanwhile another thread reads
    // `/metrics` every few milliseconds and keeps the most each counter showed.
    let at = n.admin_addr().expect("an administration port").to_string();
    let done = Arc::new(AtomicBool::new(false));
    let watcher = {
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let (mut jobs, mut segments) = (0, 0);
            while !done.load(Ordering::Relaxed) {
                let m = metrics_at(&at);
                jobs = jobs.max(sum(&m, "teseladb_embed_jobs_bytes", ""));
                segments = segments.max(sum(&m, "teseladb_search_segment_bytes", ""));
                std::thread::sleep(POLL);
            }
            (jobs, segments)
        })
    };
    let end = Instant::now() + INDEXED;
    while found_ids(&mut c) != [Value::Int32(1)] {
        assert!(Instant::now() < end, "not indexed: {:#?}", shown(&metrics(&n)));
        std::thread::sleep(POLL);
    }
    done.store(true, Ordering::Relaxed);
    let (most_jobs, most_segments) = watcher.join().expect("the watcher");
    assert!(most_jobs > 0, "no job was seen");
    assert!(most_jobs <= jobs_limit, "the jobs held {most_jobs} bytes, past {jobs_limit}");
    assert!(
        most_segments <= segments_limit,
        "the segments held {most_segments} bytes, past {segments_limit}"
    );
    // The segments count the document they hold, and its passages.
    let m = metrics(&n);
    assert!(sum(&m, "teseladb_embed_passages_indexed", "index=\"ix\"") > 0, "{:#?}", shown(&m));
    let segments = sum(&m, "teseladb_search_segment_bytes", "");
    assert!(segments >= TEXT_BYTES as u64, "the segments count {segments} bytes");
    assert!(segments <= segments_limit);
}

/// The lines of the embedding and search series of `/metrics` text `m`, without the histograms' buckets.
#[cfg(target_os = "linux")]
fn shown(m: &str) -> Vec<&str> {
    m.lines()
        .filter(|l| l.starts_with("teseladb_embed_") || l.starts_with("teseladb_search_"))
        .filter(|l| !l.contains("_bucket{"))
        .collect()
}
