//! 011 FR-012 (finding F008 of the functional tests) on a node in a process of its own: a `search` index, a
//! `vectorSearch` index of vectors and an `autoEmbed` index, `READY` and changed afterwards, are still `READY` after the
//! node restarts, killed or stopped, and their queries answer from the first one, with the writes after their files.
//! Before, the node served nothing until its builder had built each index again: the indexes listed `PENDING` or
//! `BUILDING` and refused their queries with code 8 «while in state INITIAL_SYNC» for seconds.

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
use common::{Client, batch, ok};
#[cfg(target_os = "linux")]
use embed::{MEMORY, create, index_ready, listing, load, settle, static_file, status};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            ("indexes_answer_at_once_after_the_node_is_killed", || answer_after_restart(true)),
            ("indexes_answer_at_once_after_the_node_is_stopped", || answer_after_restart(false)),
        ],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference: teseladb_server::node_versions::inference(&[], MEMORY),
        ..common::config(a.join.clone())
    }
}

/// Documents of the collection before the indexes: enough that building them again takes the builder a while.
#[cfg(target_os = "linux")]
const DOCS: i32 = 5_000;
/// Documents changed after the indexes are `READY`: fewer than the changes after which an index writes its file again,
/// so that the files are behind the log when the node stops.
#[cfg(target_os = "linux")]
const CHANGED: i32 = 900;
/// The identifier of the document written after the indexes are `READY`, which every index finds after the restart.
#[cfg(target_os = "linux")]
const LATE: i32 = 1_000_000;
/// The indexes of the test, each with the query that finds [`LATE`] first.
#[cfg(target_os = "linux")]
const INDEXES: [&str; 3] = ["text", "vec", "whole"];
/// How long the indexes have to answer after the node's restart: the node's start and its first catch-up from the log.
#[cfg(target_os = "linux")]
const ANSWER_WITHIN: Duration = Duration::from_secs(60);

/// A document of the collection: a text the model has words for, and a vector of four dimensions.
#[cfg(target_os = "linux")]
fn document(id: i32, text: &str, vector: [f64; 4]) -> Document {
    let v = Value::Array(vector.iter().map(|x| Value::Double(*x)).collect());
    Document::new().with("_id", id).with("t", text).with("v", v)
}

/// Runs `cmd` on `db` and checks that it succeeded.
#[cfg(target_os = "linux")]
fn run_ok(c: &mut Client, cmd: Document) {
    let r = c.run("db", cmd);
    assert!(ok(&r), "{r:?}");
}

/// Creates the `search` index `text` on `t` and the `vectorSearch` index `vec` on `v`.
#[cfg(target_os = "linux")]
fn create_text_and_vector(c: &mut Client) {
    let mappings = Document::new()
        .with("dynamic", false)
        .with("fields", Document::new().with("t", Document::new().with("type", "string")));
    let text = Document::new()
        .with("name", "text")
        .with("type", "search")
        .with("definition", Document::new().with("mappings", mappings));
    let field = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 4)
        .with("similarity", "euclidean");
    let vec = Document::new().with("name", "vec").with("type", "vectorSearch").with(
        "definition",
        Document::new().with("fields", Value::Array(vec![Value::Document(field)])),
    );
    let indexes = Value::Array(vec![Value::Document(text), Value::Document(vec)]);
    run_ok(c, Document::new().with("createSearchIndexes", "c").with("indexes", indexes));
}

/// The query of index `name` that finds [`LATE`] first.
#[cfg(target_os = "linux")]
fn query(c: &mut Client, name: &str) -> Document {
    let stage = match name {
        "text" => {
            let text = Document::new().with("query", "ornitorrinco").with("path", "t");
            Document::new()
                .with("$search", Document::new().with("index", "text").with("text", text))
        }
        "vec" => {
            let near =
                Value::Array([90.0, 90.0, 90.0, 90.0].iter().map(|x| Value::Double(*x)).collect());
            let spec = Document::new()
                .with("index", "vec")
                .with("path", "v")
                .with("queryVector", near)
                .with("numCandidates", 20)
                .with("limit", 1);
            Document::new().with("$vectorSearch", spec)
        }
        _ => {
            let spec = Document::new()
                .with("index", name)
                .with("path", "t")
                .with("query", Document::new().with("text", "blanco"))
                .with("numCandidates", 100)
                .with("limit", 10);
            Document::new().with("$vectorSearch", spec)
        }
    };
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(vec![Value::Document(stage)]))
        .with("cursor", Document::new())
        .with("maxTimeMS", 30_000);
    c.run("db", cmd)
}

/// The `_id`s of the first batch of `r`.
#[cfg(target_os = "linux")]
fn ids(r: &Document) -> Vec<i32> {
    let ids = batch(r, "firstBatch").into_iter().map(|d| match d {
        Value::Document(d) => match d.get("_id") {
            Some(Value::Int32(id)) => *id,
            other => panic!("_id: {other:?}"),
        },
        other => panic!("{other:?}"),
    });
    ids.collect()
}

/// Whether `r` is the answer of a node that has just started and does not answer yet: it has not read its catalog or
/// does not hold its authorization lease (007 FR-001, DV-098).
#[cfg(target_os = "linux")]
fn starting(r: &Document) -> bool {
    r.get("code") == Some(&Value::Int32(teseladb_wire::error::NOT_PRIMARY_OR_SECONDARY.code))
}

/// After a restart of `n`: until every index has answered its query, each listing is `READY` and no query is
/// refused; each answer holds [`LATE`].
#[cfg(target_os = "linux")]
fn every_index_answers(n: &NodeProc) {
    let mut c = Client::new(n);
    let end = Instant::now() + ANSWER_WITHIN;
    let mut waiting: Vec<&str> = INDEXES.to_vec();
    while !waiting.is_empty() {
        assert!(Instant::now() < end, "no answer from {waiting:?} after the restart");
        for name in INDEXES {
            if let Some(l) = listing(&mut c, name) {
                assert_eq!(status(&l), "READY", "{name} after the restart: {l:?}");
            }
        }
        let mut still = Vec::new();
        for name in waiting {
            let r = query(&mut c, name);
            if starting(&r) {
                still.push(name);
                continue;
            }
            assert!(ok(&r), "{name} refused a query after the restart: {r:?}");
            assert!(ids(&r).contains(&LATE), "{name} without the write after its file: {r:?}");
        }
        waiting = still;
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// F008: the three indexes `READY`, changed afterwards, answer at once after the node restarts, killed with `SIGKILL`
/// when `kill`, or stopped.
#[cfg(target_os = "linux")]
fn answer_after_restart(kill: bool) {
    let d = common::DataDir::new(if kill { "search-restart-kill" } else { "search-restart-stop" });
    let mut n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    for chunk in (1..=DOCS).collect::<Vec<_>>().chunks(1_000) {
        let docs = chunk.iter().map(|&i| {
            let text = if i % 2 == 0 { "gato negro" } else { "perro blanco" };
            let v = [f64::from(i % 7), 1.0, f64::from(i % 3) - 1.0, 0.5];
            Value::Document(document(i, text, v))
        });
        run_ok(
            &mut c,
            Document::new().with("insert", "c").with("documents", Value::Array(docs.collect())),
        );
    }
    create_text_and_vector(&mut c);
    create(&mut c, "whole", 4);
    settle("the three indexes READY", || INDEXES.iter().all(|name| index_ready(&mut c, name)));
    // Writes after the build: the indexes hold them, their files do not.
    let updates = (1..=CHANGED).map(|i| {
        let set = Document::new().with("$set", Document::new().with("t", "perro"));
        Value::Document(Document::new().with("q", Document::new().with("_id", i)).with("u", set))
    });
    run_ok(
        &mut c,
        Document::new().with("update", "c").with("updates", Value::Array(updates.collect())),
    );
    // «blanco» alone: of the model's words, the only text whose vector is that of «blanco».
    let late = document(LATE, "ornitorrinco blanco", [100.0, 100.0, 100.0, 100.0]);
    run_ok(
        &mut c,
        Document::new()
            .with("insert", "c")
            .with("documents", Value::Array(vec![Value::Document(late)])),
    );
    for name in INDEXES {
        let r = query(&mut c, name);
        assert!(ok(&r) && ids(&r).contains(&LATE), "{name} before the restart: {r:?}");
    }
    if kill {
        n.kill();
    } else {
        n.terminate();
    }
    n.restart().unwrap();
    assert!(n.wait_ready(common::READY));
    every_index_answers(&n);
    assert!(n.stop().success());
}
