//! 026 T345 (FR-065, FR-095): the learned sparse vector of a `search` index on running nodes.
//!
//! A sparse model of the catalog, of level 2, expands the text of each version on the inference threads of the
//! leader of its range; its terms with their weights go to the log as derived writes, and every replica's segments
//! keep them as impacts. The `sparse` operator of `$search` tokenizes the query with the model's tokenizer and takes
//! each token's weight from the model file's table, without running the model: a document scores the sum of the
//! query weights times its impacts, and the result fuses with a vector search in `$rankFusion`.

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
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "linux")]
use std::time::Duration;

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
        &[(
            "a_sparse_field_scores_by_the_query_weights_on_every_replica",
            a_sparse_field_scores_by_the_query_weights_on_every_replica,
        )],
        &[("sparse", config)],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the nodes.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The sparse model of the cases.
#[cfg(target_os = "linux")]
const MODEL: &str = "acme/sparse";
/// Bytes of each portion of a load.
#[cfg(target_os = "linux")]
const PORTION: usize = 1024;
/// The search index with the sparse field.
#[cfg(target_os = "linux")]
const SEARCH: &str = "s";
/// The vector index the sparse search fuses with.
#[cfg(target_os = "linux")]
const VECTORS: &str = "vs";
/// The sparse field, whose terms come from the text of `t`.
#[cfg(target_os = "linux")]
const TERMS: &str = "terms";
/// The query of the sparse searches.
#[cfg(target_os = "linux")]
const QUERY: &str = "gato negro";
/// The constant of the reciprocal rank of `$rankFusion`.
#[cfg(target_os = "linux")]
const RANK_CONSTANT: f64 = 60.0;
/// The start and end tokens the encoder puts around a document's text.
#[cfg(target_os = "linux")]
const SPECIAL: [u32; 2] = [graph_model::CLS, graph_model::SEP];

/// A node with one core and two inference threads.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs) -> NodeConfig {
    let mut i = inference(&[], MEMORY);
    i.inference_threads = 2;
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        inference: i,
        inference_pool: PoolOpts { threads: 2, ..PoolOpts::default() },
        join_deadline: Duration::from_secs(30),
        ..common::config(a.join.clone())
    }
}

/// The token ids of the words of `text` in the test models' vocabulary.
#[cfg(target_os = "linux")]
fn ids(text: &str) -> Vec<u32> {
    let vocabulary = [
        ("hola", 4),
        ("mundo", 5),
        ("gato", 7),
        ("negro", 8),
        ("perro", 9),
        ("come", 10),
        ("raton", 11),
    ];
    text.split_whitespace()
        .map(|w| vocabulary.iter().find(|(v, _)| *v == w).map(|(_, id)| *id).expect("a known word"))
        .collect()
}

/// The terms the sparse model gives a document's text: the largest `log(1 + ReLU(logit))` of each term over its
/// tokens and the start and end tokens, those above 0.
#[cfg(target_os = "linux")]
fn document_terms(text: &str) -> BTreeMap<u32, f32> {
    let tokens: Vec<u32> =
        SPECIAL[..1].iter().copied().chain(ids(text)).chain([SPECIAL[1]]).collect();
    (0..graph_model::SPARSE_TERMS)
        .filter_map(|term| {
            let w = tokens
                .iter()
                .map(|&t| graph_model::sparse_logit(t, term).max(0.0).ln_1p())
                .fold(0.0f32, f32::max);
            (w > 0.0).then_some((term, w))
        })
        .collect()
}

/// The score of `text` for the sparse query `query`: each distinct token of the query once, its weight in the
/// table times the document's weight of its term.
#[cfg(target_os = "linux")]
fn expected_score(text: &str, query: &str) -> Option<f32> {
    let terms = document_terms(text);
    let distinct: BTreeSet<u32> = ids(query).into_iter().collect();
    let found: Vec<f32> = distinct
        .iter()
        .filter_map(|t| terms.get(t).map(|w| graph_model::sparse_query_weight(*t) * w))
        .collect();
    (!found.is_empty()).then(|| found.iter().sum())
}

/// The `_id`s of `texts` with their expected scores for `query`, best first.
#[cfg(target_os = "linux")]
fn expected(texts: &BTreeMap<i32, &str>, query: &str) -> Vec<(i32, f32)> {
    let mut out: Vec<(i32, f32)> =
        texts.iter().filter_map(|(id, t)| expected_score(t, query).map(|s| (*id, s))).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    out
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

/// The documents of collection `c` with their text and vector.
#[cfg(target_os = "linux")]
fn document(id: i32, text: &str, v: [f64; 2]) -> Value {
    let v = Value::Array(v.iter().map(|x| Value::Double(*x)).collect());
    Value::Document(Document::new().with("_id", id).with("t", text).with("v", v))
}

#[cfg(target_os = "linux")]
fn create_indexes(c: &mut Client) {
    let sparse = Document::new()
        .with("type", "autoEmbedSparse")
        .with("model", MODEL)
        .with("sourceField", "t");
    let fields =
        Document::new().with("t", Document::new().with("type", "string")).with(TERMS, sparse);
    let def = Document::new()
        .with("mappings", Document::new().with("dynamic", false).with("fields", fields));
    let search = Document::new().with("name", SEARCH).with("definition", def);
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 2)
        .with("similarity", "cosine");
    let vdef = Document::new().with("fields", Value::Array(vec![Value::Document(vector)]));
    let vectors =
        Document::new().with("name", VECTORS).with("type", "vectorSearch").with("definition", vdef);
    let create = Document::new()
        .with("createSearchIndexes", "c")
        .with("indexes", Value::Array(vec![Value::Document(search), Value::Document(vectors)]));
    let r = c.run("db", create);
    assert!(common::ok(&r), "{r:?}");
}

/// The batch of `pipeline` on collection `c`; `None` while the command fails.
#[cfg(target_os = "linux")]
fn aggregate(c: &mut Client, pipeline: Vec<Document>) -> Option<Vec<Document>> {
    let cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(pipeline.into_iter().map(Value::Document).collect()))
        .with("cursor", Document::new())
        .with("maxTimeMS", 30_000);
    let r = c.run("db", cmd);
    if !common::ok(&r) {
        return None;
    }
    let Some(Value::Document(cursor)) = r.get("cursor") else { return None };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { return None };
    Some(
        batch
            .iter()
            .filter_map(|d| match d {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            })
            .collect(),
    )
}

#[cfg(target_os = "linux")]
fn id_of(d: &Document) -> i32 {
    match d.get("_id") {
        Some(Value::Int32(id)) => *id,
        other => panic!("an _id: {other:?}"),
    }
}

/// The sparse stage of `query` on the sparse field.
#[cfg(target_os = "linux")]
fn sparse_stage(query: &str) -> Document {
    let sparse = Document::new().with("path", TERMS).with("query", query);
    Document::new().with("$search", Document::new().with("index", SEARCH).with("sparse", sparse))
}

/// The `_id`s and scores of the sparse search of `query`; `None` while it fails.
#[cfg(target_os = "linux")]
fn sparse_search(c: &mut Client, query: &str) -> Option<Vec<(i32, f32)>> {
    let score =
        Document::new().with("s", Document::new().with("$meta", "searchScore")).with("_id", 1);
    let found = aggregate(c, vec![sparse_stage(query), Document::new().with("$project", score)])?;
    Some(
        found
            .iter()
            .map(|d| match d.get("s") {
                Some(Value::Double(s)) => (id_of(d), *s as f32),
                other => panic!("a score: {other:?}"),
            })
            .collect(),
    )
}

/// Whether `got` are the `_id`s of `want` in its order, each score within a float's rounding.
#[cfg(target_os = "linux")]
fn same_ranking(got: &[(i32, f32)], want: &[(i32, f32)]) -> bool {
    got.len() == want.len()
        && got
            .iter()
            .zip(want)
            .all(|(g, w)| g.0 == w.0 && (g.1 - w.1).abs() <= 1e-4 * w.1.abs().max(1.0))
}

/// Waits until the sparse search of [`QUERY`] on `c` ranks `texts` as the model and the table say.
#[cfg(target_os = "linux")]
fn ranks(c: &mut Client, texts: &BTreeMap<i32, &str>, node: &str) {
    let want = expected(texts, QUERY);
    assert!(!want.is_empty());
    let mut last = None;
    let what = format!("the sparse ranking on {node}, expected {want:?}");
    common::until(&what, || {
        let got = sparse_search(c, QUERY);
        let done = got.as_ref().is_some_and(|g| same_ranking(g, &want));
        last = got;
        done.then_some(())
    });
    assert!(last.is_some());
}

/// The `_id`s of the vector search of `[1, 0]` over every document, best first.
#[cfg(target_os = "linux")]
fn vector_stage() -> Document {
    let query = Value::Array(vec![Value::Double(1.0), Value::Double(0.0)]);
    Document::new().with(
        "$vectorSearch",
        Document::new()
            .with("index", VECTORS)
            .with("path", "v")
            .with("queryVector", query)
            .with("numCandidates", 10)
            .with("limit", 10),
    )
}

#[cfg(target_os = "linux")]
fn a_sparse_field_scores_by_the_query_weights_on_every_replica() {
    let n1 = start_self("sparse", &[], None, &[]);
    assert!(n1.wait_ready(common::READY));
    let seed = [n1.peer_addr().to_string()];
    let n2 = start_self("sparse", &seed, None, &[]);
    assert!(n2.wait_ready(common::READY));
    let n3 = start_self("sparse", &seed, None, &[]);
    assert!(n3.wait_ready(common::READY));
    let mut c1 = Client::new(&n1);
    load(&mut c1, &graph_model::sparse_file(MODEL));
    let mut texts: BTreeMap<i32, &str> = BTreeMap::from([
        (1, "gato negro"),
        (2, "perro"),
        (3, "gato come raton"),
        (4, "hola mundo"),
    ]);
    let vectors = [(1, [1.0, 0.0]), (2, [0.6, 0.8]), (3, [0.0, 1.0]), (4, [0.8, 0.6])];
    let docs: Vec<Value> = vectors.iter().map(|(id, v)| document(*id, texts[id], *v)).collect();
    let r = c1.run("db", Document::new().with("insert", "c").with("documents", Value::Array(docs)));
    assert!(common::ok(&r), "{r:?}");
    create_indexes(&mut c1);
    ranks(&mut c1, &texts, "the first node");

    // An update: its new version gets its own terms, and those of the old one are gone.
    let set = Document::new().with("$set", Document::new().with("t", "hola negro"));
    let update = Document::new().with("q", Document::new().with("_id", 4)).with("u", set);
    let r = c1.run(
        "db",
        Document::new().with("update", "c").with("updates", Value::Array(vec![update.into()])),
    );
    assert!(common::ok(&r), "{r:?}");
    texts.insert(4, "hola negro");
    ranks(&mut c1, &texts, "the first node after the update");

    // Every replica scores the same terms.
    let mut c2 = Client::new(&n2);
    let mut c3 = Client::new(&n3);
    ranks(&mut c2, &texts, "the second node");
    ranks(&mut c3, &texts, "the third node");

    // `$rankFusion` of the sparse search with the vector search: each document by the sum of its reciprocal ranks.
    let sparse_order: Vec<i32> = expected(&texts, QUERY).iter().map(|(id, _)| *id).collect();
    let cosine = |v: [f64; 2]| v[0] / (v[0] * v[0] + v[1] * v[1]).sqrt();
    let mut vector_order: Vec<(i32, f64)> =
        vectors.iter().map(|(id, v)| (*id, cosine(*v))).collect();
    vector_order.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut fused: BTreeMap<i32, f64> = BTreeMap::new();
    let ranked = sparse_order
        .iter()
        .copied()
        .enumerate()
        .chain(vector_order.iter().map(|(id, _)| *id).enumerate());
    for (rank, id) in ranked {
        *fused.entry(id).or_default() += 1.0 / (RANK_CONSTANT + rank as f64 + 1.0);
    }
    let mut want: Vec<(i32, f64)> = fused.into_iter().collect();
    want.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let want: Vec<i32> = want.into_iter().map(|(id, _)| id).collect();
    let pipelines = Document::new()
        .with("sp", Value::Array(vec![Value::Document(sparse_stage(QUERY))]))
        .with("vs", Value::Array(vec![Value::Document(vector_stage())]));
    let fusion = Document::new().with(
        "$rankFusion",
        Document::new().with("input", Document::new().with("pipelines", pipelines)),
    );
    let got = common::until("the fused search", || aggregate(&mut c1, vec![fusion.clone()]));
    let got: Vec<i32> = got.iter().map(id_of).collect();
    assert_eq!(got, want, "the fused ranking");

    // With the first node gone, the leaders of the other replicas expand the next version on their own threads.
    assert!(n1.stop().success());
    let set = Document::new().with("$set", Document::new().with("t", "negro"));
    let update = Document::new().with("q", Document::new().with("_id", 2)).with("u", set);
    let cmd =
        Document::new().with("update", "c").with("updates", Value::Array(vec![update.into()]));
    common::until("the update without the first node", || {
        common::ok(&c2.run("db", cmd.clone())).then_some(())
    });
    texts.insert(2, "negro");
    ranks(&mut c2, &texts, "the second node without the first");
    ranks(&mut c3, &texts, "the third node without the first");
    assert!(n2.stop().success());
    assert!(n3.stop().success());
}
