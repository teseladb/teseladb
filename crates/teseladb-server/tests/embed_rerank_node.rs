//! 026 T325 and T327 (FR-086, FR-087, FR-088, `contracts/rerank.md`) on a node: a cross encoder imported with its
//! tokenizer inside its model file (`contracts/model-catalog.md`, «Tensores de cada ejecutor») scores with the
//! tokenizer the node reads from that file.
//!
//! - `$rerank` gives the documents in the order of the model's score, each with its score in `{$meta: "score"}`.
//! - `rerank()` of the SQL gives the same score for each row, and refuses a model the catalog does not have.
//!
//! The ids each pair should get are written by hand from the vocabulary of the test tokenizer, so that the node's
//! reading of the file is checked against the tokenizer the import read, not against itself.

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
/// The static model of the level-1 tests: a `READY` model of the catalog that is not a cross encoder.
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;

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
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::commands::embedding_models::{
    LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, MODELS_DB,
};

#[cfg(target_os = "linux")]
use teseladb_wire::error::{EMBEDDING_MODEL_KIND_MISMATCH, EMBEDDING_MODEL_NOT_FOUND};

#[cfg(target_os = "linux")]
use common::Client;
#[cfg(target_os = "linux")]
use graph_model::{CLS, SEP};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "rerank_scores_with_the_tokenizer_of_the_model_file",
                rerank_scores_with_the_tokenizer_of_the_model_file,
            ),
            (
                "sql_rerank_scores_each_row_with_the_cross_encoder",
                sql_rerank_scores_each_row_with_the_cross_encoder,
            ),
            (
                "rerank_checks_its_model_before_reading_documents",
                rerank_checks_its_model_before_reading_documents,
            ),
        ],
        &[("two", |a| config(a, 2))],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the node.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The cross encoder of the tests.
#[cfg(target_os = "linux")]
const MODEL: &str = "acme/cross";
/// Bytes of each portion of a load.
#[cfg(target_os = "linux")]
const PORTION: usize = 4096;
/// How long a node may take to settle.
#[cfg(target_os = "linux")]
const SETTLE: Duration = Duration::from_secs(60);
/// The query of the tests: `hola mundo`.
#[cfg(target_os = "linux")]
const QUERY: &str = "Hola mundo";
/// The ids of the query.
#[cfg(target_os = "linux")]
const QUERY_IDS: [u32; 2] = [4, 5];
/// The texts of the documents, by `_id`, with the ids the tokenizer gives each.
#[cfg(target_os = "linux")]
const TEXTS: [(i32, &str, &[u32]); 4] = [
    (1, "Gatos negro", &[7, 6, 8]),
    (2, "perro", &[9]),
    (3, "come raton", &[10, 11]),
    (4, "ratones", &[11, 12]),
];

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
    let end = Instant::now() + SETTLE;
    loop {
        let r = c.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
        let ready = matches!(r.get("models"), Some(Value::Array(ms)) if ms.iter().any(|m| matches!(m,
            Value::Document(d) if d.get("state") == Some(&Value::from("READY")))));
        if ready {
            return;
        }
        assert!(Instant::now() < end, "the model READY: {r:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A node with the cross encoder `READY` and the documents of [`TEXTS`] in `db.c`.
#[cfg(target_os = "linux")]
fn setup() -> (NodeProc, Client) {
    let node = start_self("two", &[], None, &[]);
    assert!(node.wait_ready(common::READY));
    let mut c = Client::new(&node);
    load(&mut c, &graph_model::cross_file(MODEL));
    let docs: Vec<Value> = TEXTS
        .iter()
        .map(|(id, t, _)| Value::Document(Document::new().with("_id", *id).with("t", *t)))
        .collect();
    let r = c.run("db", Document::new().with("insert", "c").with("documents", Value::Array(docs)));
    assert!(common::ok(&r), "{r:?}");
    (node, c)
}

/// The score of the text of `ids` against the query, as the pair `[CLS] query [SEP] text [SEP]`.
#[cfg(target_os = "linux")]
fn expected(ids: &[u32]) -> f64 {
    let mut pair = vec![CLS];
    pair.extend(QUERY_IDS);
    pair.push(SEP);
    pair.extend(ids);
    pair.push(SEP);
    graph_model::cross_score(&pair)
}

#[cfg(target_os = "linux")]
fn close(got: f64, want: f64) -> bool {
    (got - want).abs() <= 1e-4 * want.abs().max(1.0)
}

#[cfg(target_os = "linux")]
fn number(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Double(d)) => *d,
        other => panic!("not a score: {other:?}"),
    }
}

#[cfg(target_os = "linux")]
fn rerank_scores_with_the_tokenizer_of_the_model_file() {
    let (node, mut c) = setup();
    let stage = Document::new().with(
        "$rerank",
        Document::new()
            .with("query", Document::new().with("text", QUERY))
            .with("path", "t")
            .with("numDocsToRerank", 10)
            .with("model", MODEL),
    );
    let project = Document::new().with(
        "$project",
        Document::new().with("_id", 1).with("s", Document::new().with("$meta", "score")),
    );
    let pipeline = Value::Array(vec![Value::Document(stage), Value::Document(project)]);
    let r = c.run(
        "db",
        Document::new()
            .with("aggregate", "c")
            .with("pipeline", pipeline)
            .with("cursor", Document::new())
            .with("maxTimeMS", 60_000),
    );
    assert!(common::ok(&r), "{r:?}");
    let got: Vec<(i32, f64)> = common::batch(&r, "firstBatch")
        .iter()
        .map(|d| match d {
            Value::Document(d) => match d.get("_id") {
                Some(Value::Int32(id)) => (*id, number(d.get("s"))),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect();
    // Highest score first; two equal scores keep the order the documents came in.
    let mut want: Vec<(i32, f64)> = TEXTS.iter().map(|(id, _, ids)| (*id, expected(ids))).collect();
    want.sort_by(|a, b| b.1.total_cmp(&a.1));
    assert_eq!(got.len(), want.len(), "{r:?}");
    for ((gid, gs), (wid, ws)) in got.iter().zip(&want) {
        assert_eq!(gid, wid, "{got:?} against {want:?}");
        assert!(close(*gs, *ws), "{gid}: {gs} against {ws}");
    }
    node.stop();
}

/// The reply of `sql` over database `db`.
#[cfg(target_os = "linux")]
fn run_sql(c: &mut Client, sql: &str) -> Document {
    let cmd = Document::new().with("sql", sql).with("batchSize", 1000).with("maxTimeMS", 60_000);
    c.run("db", cmd)
}

#[cfg(target_os = "linux")]
fn sql_rerank_scores_each_row_with_the_cross_encoder() {
    let (node, mut c) = setup();
    assert!(node.wait_sql_ready(common::READY), "the SQL gates of the node never opened");
    let sql = format!("SELECT _id, rerank('{MODEL}', '{QUERY}', t) AS s FROM c ORDER BY _id");
    let r = run_sql(&mut c, &sql);
    assert!(common::ok(&r), "{r:?}");
    let rows = common::batch(&r, "firstBatch");
    assert_eq!(rows.len(), TEXTS.len(), "{r:?}");
    for (row, (id, _, ids)) in rows.iter().zip(TEXTS) {
        let Value::Document(row) = row else { panic!("{row:?}") };
        // The SQL reads the `_id` of the documents as a BIGINT.
        assert_eq!(row.get("_id"), Some(&Value::Int64(i64::from(id))), "{r:?}");
        let s = number(row.get("s"));
        assert!(close(s, expected(ids)), "{id}: {s} against {}", expected(ids));
    }
    // A constant text gives the same score.
    let r = run_sql(&mut c, &format!("SELECT rerank('{MODEL}', '{QUERY}', 'perro') AS s"));
    assert!(common::ok(&r), "{r:?}");
    let first = common::batch(&r, "firstBatch");
    let Some(Value::Document(row)) = first.first() else { panic!("{r:?}") };
    assert!(close(number(row.get("s")), expected(&[9])), "{r:?}");
    // A model neither the catalog nor a provider of the tenant has.
    let r = run_sql(&mut c, "SELECT rerank('acme/none', 'hola', 'perro') AS s");
    assert_eq!(r.get("code"), Some(&Value::Int32(EMBEDDING_MODEL_NOT_FOUND.code)), "{r:?}");
    // F003: a `READY` model of the catalog that is not a cross encoder. The binary of the tests carries no table of the
    // default model, so its alias names no model here: the unit tests of `embed_rerank` resolve the alias.
    embed::load(&mut c, &embed::static_file());
    let other = embed::MODEL;
    let r = run_sql(&mut c, &format!("SELECT rerank('{other}', 'hola', 'perro') AS s"));
    assert_eq!(r.get("code"), Some(&Value::Int32(EMBEDDING_MODEL_KIND_MISMATCH.code)), "{r:?}");
    // The model is checked when the statement is planned: a statement over no row refuses it too.
    for (model, code) in
        [(other, EMBEDDING_MODEL_KIND_MISMATCH), ("acme/none", EMBEDDING_MODEL_NOT_FOUND)]
    {
        let sql = format!("SELECT rerank('{model}', 'hola', t) AS s FROM c WHERE _id < 0");
        let r = run_sql(&mut c, &sql);
        assert_eq!(r.get("code"), Some(&Value::Int32(code.code)), "{model}: {r:?}");
    }
    node.stop();
}

/// F003: `$rerank` checks its model when the pipeline is planned, before it reads any document: a static model of the
/// catalog (not a cross encoder) and a model the tenant does not have are refused also when no document has text in
/// `path`, or when no document reaches the stage.
#[cfg(target_os = "linux")]
fn rerank_checks_its_model_before_reading_documents() {
    let (node, mut c) = setup();
    embed::load(&mut c, &embed::static_file());
    let other = embed::MODEL;
    let cases = [
        (other, "none", EMBEDDING_MODEL_KIND_MISMATCH),
        (other, "t", EMBEDDING_MODEL_KIND_MISMATCH),
        ("acme/none", "none", EMBEDDING_MODEL_NOT_FOUND),
    ];
    for (model, path, code) in cases {
        for first in [Document::new(), Document::new().with("_id", -1)] {
            let stage = Document::new().with(
                "$rerank",
                Document::new()
                    .with("query", Document::new().with("text", QUERY))
                    .with("path", path)
                    .with("numDocsToRerank", 10)
                    .with("model", model),
            );
            let matched = Document::new().with("$match", first.clone());
            let pipeline = Value::Array(vec![Value::Document(matched), Value::Document(stage)]);
            let r = c.run(
                "db",
                Document::new()
                    .with("aggregate", "c")
                    .with("pipeline", pipeline)
                    .with("cursor", Document::new())
                    .with("maxTimeMS", 60_000),
            );
            let shown = format!("{model} over {path} after {first:?}: {r:?}");
            assert_eq!(r.get("code"), Some(&Value::Int32(code.code)), "{shown}");
        }
    }
    node.stop();
}
