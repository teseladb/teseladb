//! 026 T319 (FR-083, FR-085): embedding on another node. A node tagged `workload=inference` embeds for the leaders of
//! other nodes: the leader sends it the texts and proposes the vectors itself, and the coordinator of a query sends it
//! the query's text. Without any node to embed them, the pending versions stay in their queue and are embedded once a
//! node with inference threads joins.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
/// The cases of the frames `InferRequest` and `InferResponse` and of the choice of a node, without processes.
#[cfg(target_os = "linux")]
#[path = "embed_remote/frames.rs"]
mod frames;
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
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_embed::weights::model_file::ModelFile;
#[cfg(target_os = "linux")]
use teseladb_server::inference_pool::PoolOpts;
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
use common::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "the_leader_sends_its_texts_to_an_inference_node_and_proposes_the_vectors",
                the_leader_sends_its_texts_to_an_inference_node_and_proposes_the_vectors,
            ),
            (
                "without_a_node_to_embed_them_the_pending_versions_wait_in_their_queue",
                without_a_node_to_embed_them_the_pending_versions_wait_in_their_queue,
            ),
            (
                "no_infer_frame_passes_four_mib_with_its_header",
                frames::no_infer_frame_passes_four_mib_with_its_header,
            ),
            (
                "a_batch_whose_vectors_do_not_fit_one_answer_goes_in_several_requests",
                frames::a_batch_whose_vectors_do_not_fit_one_answer_goes_in_several_requests,
            ),
            (
                "a_text_that_does_not_fit_alone_is_embedded_on_the_leaders_threads",
                frames::a_text_that_does_not_fit_alone_is_embedded_on_the_leaders_threads,
            ),
            (
                "an_oversized_infer_frame_received_closes_the_connection",
                frames::an_oversized_infer_frame_received_closes_the_connection,
            ),
            (
                "a_node_without_the_model_refuses_the_request",
                frames::a_node_without_the_model_refuses_the_request,
            ),
            (
                "a_slow_node_gives_way_to_another_node_or_to_the_leaders_threads",
                frames::a_slow_node_gives_way_to_another_node_or_to_the_leaders_threads,
            ),
        ],
        &[("lead", |a| config(a, 0, false)), ("infer", |a| config(a, 2, true))],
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
/// How long the pending versions are watched without a node to embed them.
#[cfg(target_os = "linux")]
const WAITING: Duration = Duration::from_secs(3);

/// A node with one core, `threads` inference threads and, when `inference`, the tag `workload=inference`.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs, threads: u32, inference_tag: bool) -> NodeConfig {
    let mut i = inference(&[], MEMORY);
    i.inference_threads = threads;
    let tags = match inference_tag {
        true => vec![("workload".to_owned(), "inference".to_owned())],
        false => Vec::new(),
    };
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        inference: i,
        inference_pool: PoolOpts { threads: threads as usize, ..PoolOpts::default() },
        tags,
        ..common::config(a.join.clone())
    }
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
        // A node that has just joined is live before its inference reaches Group 0 (`SetNodeInference` follows the
        // join): until then the load counts no memory of models on it and refuses the first portion, which leaves
        // nothing behind, so the first portion goes again.
        let r = match at {
            0 => common::until("the first portion taken", || {
                let r = c.run(MODELS_DB, portion.clone());
                let unannounced = !common::ok(&r)
                    && matches!(r.get("errmsg"), Some(Value::String(m)) if m.contains("has 0 left"));
                (!unannounced).then_some(r)
            }),
            _ => c.run(MODELS_DB, portion),
        };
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

/// Inserts `docs` into `db.c`.
#[cfg(target_os = "linux")]
fn insert(c: &mut Client, docs: &[(i32, &str)]) {
    let docs: Vec<Value> = docs
        .iter()
        .map(|(id, t)| Value::Document(Document::new().with("_id", *id).with("t", *t)))
        .collect();
    let r = c.run("db", Document::new().with("insert", "c").with("documents", Value::Array(docs)));
    assert!(common::ok(&r), "{r:?}");
}

/// Creates index `ae` of the level-2 model over `db.c`, retried until a node with inference threads is known.
#[cfg(target_os = "linux")]
fn create(c: &mut Client) {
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
    common::until("the index of level 2 created", || {
        common::ok(&c.run("db", create.clone())).then_some(())
    });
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
        .with("cursor", Document::new())
        .with("maxTimeMS", 5_000);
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

/// `failedDocuments` and `lagDocuments` of index `ae` as `$listSearchIndexes` shows them.
#[cfg(target_os = "linux")]
fn progress(c: &mut Client) -> Option<(i64, i64)> {
    let stage = Document::new().with("$listSearchIndexes", Document::new().with("name", "ae"));
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(vec![Value::Document(stage)]))
        .with("cursor", Document::new());
    let r = c.run("db", cmd);
    let Some(Value::Document(cursor)) = r.get("cursor") else { return None };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { return None };
    let Some(Value::Document(d)) = batch.first() else { return None };
    let Some(Value::Document(e)) = d.get("embedding") else { return None };
    let n = |f: &str| match e.get(f) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        _ => -1,
    };
    Some((n("failedDocuments"), n("lagDocuments")))
}

#[cfg(target_os = "linux")]
fn the_leader_sends_its_texts_to_an_inference_node_and_proposes_the_vectors() {
    // The leader of every range runs no inference threads; the other node is tagged `workload=inference`.
    let lead = start_self("lead", &[], None, &[]);
    assert!(lead.wait_ready(common::READY));
    let infer = start_self("infer", &[lead.peer_addr().to_string()], None, &[]);
    assert!(infer.wait_ready(common::READY));
    let mut c = Client::new(&lead);
    load(&mut c, &graph_model::graph_file(MODEL));
    insert(&mut c, &[(1, "gato negro"), (2, "perro"), (3, graph_model::BROKEN_WORD)]);
    create(&mut c);
    // The inference node embedded the leader's texts, the leader proposed them, and the coordinator of the query, also
    // without threads, had its text embedded there.
    let ids = common::until("the query by its text", || search(&mut c, "gato negro"));
    assert_eq!(ids.first(), Some(&1), "{ids:?}");
    assert!(!ids.contains(&3), "the broken text has no vector: {ids:?}");
    common::until("the broken text counted", || {
        progress(&mut c).filter(|(failed, _)| *failed == 1).map(drop)
    });
    infer.stop();
    lead.stop();
}

#[cfg(target_os = "linux")]
fn without_a_node_to_embed_them_the_pending_versions_wait_in_their_queue() {
    let lead = start_self("lead", &[], None, &[]);
    assert!(lead.wait_ready(common::READY));
    // A second voter without threads keeps the quorum of Group 0 while the inference node is away.
    let voter = start_self("lead", &[lead.peer_addr().to_string()], None, &[]);
    assert!(voter.wait_ready(common::READY));
    let first = start_self("infer", &[lead.peer_addr().to_string()], None, &[]);
    assert!(first.wait_ready(common::READY));
    let mut c = Client::new(&lead);
    load(&mut c, &graph_model::graph_file(MODEL));
    let r = c.run("db", Document::new().with("create", "c"));
    assert!(common::ok(&r), "{r:?}");
    create(&mut c);
    // The only node that embeds goes; the versions written then wait, none of them left without a vector.
    first.stop();
    insert(&mut c, &[(1, "gato negro"), (2, "perro")]);
    let end = Instant::now() + WAITING;
    while Instant::now() < end {
        if let Some((failed, _)) = progress(&mut c) {
            assert_eq!(failed, 0, "no version left without a vector while it waits");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // A node with inference threads joins: the versions that waited are embedded.
    let second = start_self("infer", &[lead.peer_addr().to_string()], None, &[]);
    assert!(second.wait_ready(common::READY));
    let ids = common::until("the versions that waited", || {
        search(&mut c, "gato negro").filter(|ids| ids.len() == 2)
    });
    assert_eq!(ids.first(), Some(&1), "{ids:?}");
    second.stop();
    voter.stop();
    lead.stop();
}
