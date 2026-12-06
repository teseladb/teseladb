//! 026 T317 (FR-069, FR-082, FR-084): an `autoEmbed` index of a model of level 2 embeds on the inference threads of
//! the leader of each range and replicates its vectors by the derived writes.
//!
//! - The bridge to the threads: a job of the queue of indexing gives each text its vector or why it has none, and the
//!   caller waits without running the model; a full queue of indexing gives the texts back to stay pending, a full
//!   queue of queries and a deadline no thread meets answer `EmbeddingInferenceUnavailable`.
//! - On a node: the documents of the index get their vectors from the derived writes, and a text the encoder fails
//!   with twice leaves its document without a vector, counted in `$listSearchIndexes`.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/graph_model.rs"]
mod graph_model;
/// The writer of the graph format of the importer's tests.
#[cfg(target_os = "linux")]
#[path = "../../teseladb-embed/src/import/tests/onnx.rs"]
#[allow(dead_code)]
mod onnx;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::sync::mpsc;
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::input::Role;
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::job::Embedding;
#[cfg(target_os = "linux")]
use teseladb_embed::weights::model_file::ModelFile;
#[cfg(target_os = "linux")]
use teseladb_server::embed_infer::{self, InferAsk, InferError};
#[cfg(target_os = "linux")]
use teseladb_server::embed_prepare::{self, ModelBytes};
#[cfg(target_os = "linux")]
use teseladb_server::inference_pool::{
    InferencePool, PoolOpts, QueueKind, Submission, set_node_pool,
};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node_versions::inference;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::commands::embedding_models::{
    LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, MODELS_DB,
};
#[cfg(target_os = "linux")]
use teseladb_wire::error::EMBEDDING_INFERENCE_UNAVAILABLE;

#[cfg(target_os = "linux")]
use common::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "the_threads_embed_the_texts_and_a_full_queue_or_a_late_job_is_answered",
                the_threads_embed_the_texts_and_a_full_queue_or_a_late_job_is_answered,
            ),
            (
                "an_index_of_level_two_gets_its_vectors_and_a_failing_text_none",
                an_index_of_level_two_gets_its_vectors_and_a_failing_text_none,
            ),
        ],
        &[("two", |a| config(a, 2))],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the nodes.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The model of the cases.
#[cfg(target_os = "linux")]
const MODEL: &str = "acme/graph";
/// Bytes of each portion of a load.
#[cfg(target_os = "linux")]
const PORTION: usize = 1024;
/// How long a node or a job may take.
#[cfg(target_os = "linux")]
const SETTLE: Duration = Duration::from_secs(60);

/// A node with one core and `threads` inference threads.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs, threads: u32) -> NodeConfig {
    let mut i = inference(&[], MEMORY);
    i.inference_threads = threads;
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        inference: i,
        inference_pool: PoolOpts { threads: threads as usize, ..PoolOpts::default() },
        ..common::config(a.join.clone())
    }
}

/// What a job of `queue` asks for `MODEL`'s file `sha256`, waiting `wait` at most.
#[cfg(target_os = "linux")]
fn ask(queue: QueueKind, sha256: [u8; 32], wait: Duration) -> InferAsk<'static> {
    InferAsk {
        queue,
        tenant: 1,
        model: MODEL,
        sha256,
        role: Role::Document,
        dimensions: None,
        deadline: Instant::now() + wait,
    }
}

#[cfg(target_os = "linux")]
fn the_threads_embed_the_texts_and_a_full_queue_or_a_late_job_is_answered() {
    let file = graph_model::graph_file(MODEL);
    let sha: [u8; 32] = file[file.len() - 32..].try_into().unwrap();
    let cpu = teseladb_infer_ops::cpu::detected_cpu();
    let _prepared = embed_prepare::prepare(ModelBytes::Heap(file), cpu).expect("prepared");
    // Without threads the node cannot embed a model of level 2.
    set_node_pool(None);
    let none = embed_infer::embed(&ask(QueueKind::Query, sha, SETTLE), vec!["gato".into()]);
    let Err(InferError::Unavailable(e)) = none else { panic!("no threads: {none:?}") };
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE, "{e:?}");

    let opts = PoolOpts { threads: 1, queue_jobs: 1, ..PoolOpts::default() };
    let pool = InferencePool::start(&opts, None).expect("threads");
    set_node_pool(Some(Arc::clone(&pool)));
    let texts = vec!["gato negro".to_owned(), graph_model::BROKEN_WORD.to_owned(), "perro".into()];
    let out = embed_infer::embed(&ask(QueueKind::Indexing, sha, SETTLE), texts).expect("embedded");
    assert_eq!(out.len(), 3);
    for i in [0, 2] {
        let Ok(Embedding::Dense(v)) = &out[i].result else { panic!("text {i}: {:?}", out[i]) };
        assert_eq!(v.len(), graph_model::WIDTH as usize);
        assert!(v.iter().all(|x| x.is_finite()));
    }
    assert!(out[1].result.is_err(), "the encoder fails with the broken word: {:?}", out[1]);
    assert_eq!(pool.jobs(MODEL, QueueKind::Indexing), 1, "one job on the threads");

    // The thread busy and each queue full.
    let (started, on) = mpsc::channel();
    let (open, gate) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    let held = move |queue| {
        let (started, gate) = (started.clone(), Arc::clone(&gate));
        Submission {
            queue,
            tenant: 1,
            model: MODEL.to_owned(),
            job: Box::new(move |_| {
                let _ = started.send(());
                let _ = gate.lock().unwrap().recv();
                Ok(())
            }),
        }
    };
    assert!(pool.submit(held(QueueKind::Indexing)).is_ok());
    on.recv_timeout(SETTLE).expect("the thread is busy");
    // The queue of queries has room: a job no thread takes before its deadline is answered at the deadline.
    let began = Instant::now();
    let late = embed_infer::embed(
        &ask(QueueKind::Query, sha, Duration::from_millis(200)),
        vec!["gato".into()],
    );
    let Err(InferError::Unavailable(e)) = late else { panic!("past its deadline: {late:?}") };
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE, "{e:?}");
    assert!(began.elapsed() < Duration::from_secs(5), "answered at its deadline");
    assert!(pool.submit(held(QueueKind::Indexing)).is_ok(), "the queue of indexing full");
    let full = embed_infer::embed(&ask(QueueKind::Indexing, sha, SETTLE), vec!["gato".into()]);
    assert_eq!(full, Err(InferError::QueueFull), "the texts stay pending");
    // The late job still holds the only place of the queue of queries: a query past the bound is answered at once.
    assert_eq!(pool.queue_depth(QueueKind::Query), 1, "the queue of queries full");
    let refused = embed_infer::embed(&ask(QueueKind::Query, sha, SETTLE), vec!["gato".into()]);
    let Err(InferError::Unavailable(e)) = refused else { panic!("queries full: {refused:?}") };
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE, "{e:?}");
    for _ in 0..2 {
        let _ = open.send(());
    }
    // The late job, abandoned, stops before it runs the model and wakes nobody.
    let end = Instant::now() + SETTLE;
    while pool.queue_depth(QueueKind::Query) > 0 || pool.busy_threads() > 0 {
        assert!(Instant::now() < end, "the threads did not go quiet");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(pool.failed(MODEL, teseladb_server::inference_pool::JobFailure::Budget), 1);
    set_node_pool(None);
}

/// Sends the model file by portions and waits until it is `READY`.
#[cfg(target_os = "linux")]
fn load(c: &mut Client, file: &[u8]) {
    let parsed = ModelFile::parse(file).expect("a model file");
    let memory = parsed
        .descriptor()
        .parameter(teseladb_embed::executor::PARAM_MEMORY_BYTES)
        .and_then(teseladb_embed::weights::descriptor::ParamValue::as_uint)
        .expect("declared");
    let sha = file[file.len() - 32..].to_vec();
    let mut at = 0;
    while at < file.len() {
        let end = (at + PORTION).min(file.len());
        let portion = Document::new()
            .with(LOAD_EMBEDDING_MODEL, MODEL)
            .with("offset", Value::Int64(at as i64))
            .with("totalBytes", Value::Int64(file.len() as i64))
            .with("sha256", Value::Binary { subtype: 0, bytes: sha.clone() })
            .with("memoryBytes", Value::Int64(memory as i64))
            .with("data", Value::Binary { subtype: 0, bytes: file[at..end].to_vec() });
        let r = c.run(MODELS_DB, portion);
        assert!(common::ok(&r), "{r:?}");
        at = end;
    }
    common::until("the model READY", || {
        let r = c.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
        let ready = matches!(r.get("models"), Some(Value::Array(ms)) if ms.iter().any(|m| matches!(m,
            Value::Document(d) if d.get("state") == Some(&Value::from("READY")))));
        ready.then_some(())
    });
}

/// The embedding `$listSearchIndexes` shows of index `ae`.
#[cfg(target_os = "linux")]
fn embedding(c: &mut Client) -> Option<Document> {
    let stage = Document::new().with("$listSearchIndexes", Document::new().with("name", "ae"));
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(vec![Value::Document(stage)]))
        .with("cursor", Document::new());
    let r = c.run("db", cmd);
    let Some(Value::Document(cursor)) = r.get("cursor") else { return None };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { return None };
    match batch.first() {
        Some(Value::Document(d)) => match d.get("embedding") {
            Some(Value::Document(e)) => Some(e.clone()),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn number(d: &Document, field: &str) -> i64 {
    match d.get(field) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        _ => -1,
    }
}

#[cfg(target_os = "linux")]
fn an_index_of_level_two_gets_its_vectors_and_a_failing_text_none() {
    let node = start_self("two", &[], None, &[]);
    assert!(node.wait_ready(common::READY));
    let mut c = Client::new(&node);
    load(&mut c, &graph_model::graph_file(MODEL));
    let docs: Vec<Value> = [(1, "gato negro"), (2, "perro"), (3, graph_model::BROKEN_WORD)]
        .iter()
        .map(|(id, t)| Value::Document(Document::new().with("_id", *id).with("t", *t)))
        .collect();
    let r = c.run("db", Document::new().with("insert", "c").with("documents", Value::Array(docs)));
    assert!(common::ok(&r), "{r:?}");
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", MODEL)
        .with("modality", "text");
    let def = Document::new().with("fields", Value::Array(vec![Value::Document(field)]));
    let spec =
        Document::new().with("name", "ae").with("type", "vectorSearch").with("definition", def);
    let create = Document::new()
        .with("createSearchIndexes", "c")
        .with("indexes", Value::Array(vec![Value::Document(spec)]));
    let r = c.run("db", create);
    assert!(common::ok(&r), "{r:?}");
    // Every version embedded by the leader's threads and its order applied; the broken one without a vector.
    let end = Instant::now() + SETTLE;
    loop {
        let shown = embedding(&mut c);
        let done = shown.as_ref().is_some_and(|e| {
            let failed = matches!(e.get("lastError"), Some(Value::String(m)) if m.contains("not a finite number"));
            number(e, "failedDocuments") == 1 && failed
        });
        if done {
            break;
        }
        assert!(Instant::now() < end, "the documents embedded: {shown:?}");
        std::thread::sleep(Duration::from_millis(200));
    }

    // 026 T318 (FR-085): the text of a query embeds on the coordinator's threads; the document whose text is the
    // query's has the same vector and comes first, and the broken one, without a vector, never comes.
    let ids = common::until("the query by its text", || search(&mut c, "gato negro"));
    assert_eq!(ids.first(), Some(&1), "{ids:?}");
    assert!(!ids.contains(&3), "{ids:?}");
    assert_eq!(
        search(&mut c, "gato negro"),
        Some(ids),
        "the same query again, from the core's cache"
    );
    // `embed()` with the model of level 2, on the same threads.
    let sql = format!("SELECT embed('{MODEL}', 'gato negro') AS v");
    let r = c.run("db", Document::new().with("sql", sql).with("maxTimeMS", 30_000));
    assert!(common::ok(&r), "{r:?}");
    node.stop();
}

/// The `_id`s `$vectorSearch` gives for `text` on index `ae`; `None` while it refuses the query.
#[cfg(target_os = "linux")]
fn search(c: &mut Client, text: &str) -> Option<Vec<i32>> {
    let stage = Document::new().with(
        "$vectorSearch",
        Document::new()
            .with("index", "ae")
            .with("path", "t")
            .with("query", text)
            .with("numCandidates", 10)
            .with("limit", 3),
    );
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(vec![Value::Document(stage)]))
        .with("cursor", Document::new());
    let r = c.run("db", cmd);
    if !common::ok(&r) {
        return None;
    }
    let Some(Value::Document(cursor)) = r.get("cursor") else { return None };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { return None };
    let ids: Vec<i32> = batch
        .iter()
        .filter_map(|d| match d {
            Value::Document(d) => match d.get("_id") {
                Some(Value::Int32(id)) => Some(*id),
                _ => None,
            },
            _ => None,
        })
        .collect();
    (!ids.is_empty()).then_some(ids)
}
