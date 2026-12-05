//! `embed` scenario (026 T077, FR-112, `contracts/embed-measures.md`): the speed of a level-1 model on a node of one
//! core, against the reference's measure of the same model and corpus.
//!
//! A node of one core in a process of its own (recipe [`RECIPE`]) loads the model of `--model-file` with
//! `loadEmbeddingModel` (without it, the node's default model, which it must carry), takes the texts of the speed
//! corpus (`--corpus`, a JSON line per text with its `text`, `--records` of them at most) and embeds them by building an
//! `autoEmbed` index over them, [`REPETITIONS`] times: each repetition is the wall time from the index's creation to
//! `READY`, without the load of the model, and the peak resident memory of the node's process after it. The tokens are
//! those of the texts with the tokenizer of the model file; with the node's default model, whose file the scenario does
//! not hold, those the node counted for the index (`teseladb_embed_tokens_total`).
//!
//! Then `$vectorSearch` over the index: for each of [`QUERIES`] queries (the first [`QUERY_WORDS`] words of a text of
//! the corpus), with its text in `query`, first with the node's cache of embedded queries cold (the first time the
//! text is asked) and then warm (asked again), and with the same vector in `queryVector`, which `embed()` gives in SQL,
//! asked twice the same way; p50, p99 and p99.9 of each. `queryVector` does not go over an `autoEmbed` field (026
//! FR-038), so the texts' vectors in `document` mode, which `embed()` also gives, are copied first to a collection
//! with a `vector` index of the same dimensions and similarity, and `queryVector` searches that one.
//!
//! `--measure <file>` writes the measure file `teseladb-runs/embed_record.py` publishes (kind `embed-speed`): the model
//! and its revision from the origin the catalog lists (`<model> at revision <revision>`), the corpus from the name of
//! its file, and `binary` from the version of the node and `TESELADB_COMMIT`.

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_server::client_listener::ClientConfig;
use teseladb_server::node::NodeConfig;
use teseladb_server::procs::{NodeArgs, NodeProc};
use teseladb_types::Histogram;
use teseladb_wire::commands::embedding_models::{
    LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, MODELS_DB,
};

use super::DataDir;
use crate::cli::Args;
use crate::client::{Client, check, debug, doc, text};
use crate::report::Report;

/// The recipe of the node: one core, `--param models=<bytes>` of memory of models.
pub const RECIPE: &str = "embed";
const DB: &str = "bench";
const COLLECTION: &str = "embed";
const INDEX: &str = "embed";
const FIELD: &str = "t";
/// The collection of the texts' vectors, its `vector` index and its field.
const VECTORS: &str = "embed_vectors";
const VECTORS_INDEX: &str = "embed_vectors";
const VECTOR_FIELD: &str = "v";
/// The similarity of both indexes.
const SIMILARITY: &str = "dotProduct";
/// Repetitions of the embedding of the corpus.
pub const REPETITIONS: usize = 3;
/// Queries of `$vectorSearch`, at most.
pub const QUERIES: usize = 200;
/// Words of a query.
pub const QUERY_WORDS: usize = 8;
const CANDIDATES: i32 = 100;
const LIMIT: i32 = 10;
/// Documents per `insert`.
const BATCH: usize = 500;
/// Bytes of a portion of the model's file.
const PORTION: usize = 4 << 20;
/// The memory of models of the node.
pub const MODEL_MEMORY: u64 = 2 << 30;
/// Longest wait for the node, the model and each build.
const READY: Duration = Duration::from_secs(3_600);
/// Longest wait for the node to publish the tokens of the index.
const COUNTED: Duration = Duration::from_secs(60);
/// How often a build is looked at: the error of its time.
const POLL: Duration = Duration::from_millis(5);
/// The variable that names the commit of the binary, for the measure's `binary`.
pub const COMMIT_VAR: &str = "TESELADB_COMMIT";
/// The counter of the tokens the node embedded for an index.
const TOKENS: &str = "teseladb_embed_tokens_total";
/// What separates the model from its revision in the origin the catalog lists.
const AT_REVISION: &str = " at revision ";

/// The configuration of the node of [`RECIPE`]: one core, the clients' and administration ports on the loopback,
/// `--param models=<bytes>` of memory of models, its files in `--dir`.
///
/// # Errors
///
/// A parameter missing or not a number of bytes.
pub fn node_config(a: &NodeArgs) -> Result<NodeConfig, String> {
    let memory: u64 = crate::nodes::param(a, "models")?
        .parse()
        .map_err(|_| "recipe embed: models is a number of bytes".to_owned())?;
    let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
    Ok(NodeConfig {
        cores: Some(1),
        client: Some(ClientConfig { addrs: vec![loopback], ..ClientConfig::new(Vec::new()) }),
        admin_listen: Some(loopback),
        inference: teseladb_server::node_versions::inference(&[], memory),
        data_dir: a.dir.clone(),
        ..NodeConfig::default()
    })
}

/// The texts of a corpus of JSON lines, each with its `text`, `limit` of them at most.
///
/// # Errors
///
/// A line that is not an object with a `text`.
pub fn corpus_texts(content: &str, limit: usize) -> Result<Vec<String>, String> {
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(limit)
        .enumerate()
        .map(|(i, line)| {
            let v = teseladb_json::parse(line.as_bytes())
                .map_err(|e| format!("line {}: {e}", i + 1))?;
            v.get("text")
                .and_then(teseladb_json::Value::as_str)
                .map(str::to_owned)
                .ok_or(format!("line {} has no text", i + 1))
        })
        .collect()
}

/// The queries of the scenario: the first [`QUERY_WORDS`] words of the texts, each once, [`QUERIES`] at most.
pub fn queries_of(texts: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in texts {
        let q = t.split_whitespace().take(QUERY_WORDS).collect::<Vec<_>>().join(" ");
        if !q.is_empty() && !out.contains(&q) {
            out.push(q);
        }
        if out.len() == QUERIES {
            break;
        }
    }
    out
}

/// The model and its revision of `origin` (`<model> at revision <revision>`); the whole origin without a revision.
pub fn model_of_origin(origin: &str) -> (String, String) {
    match origin.split_once(AT_REVISION) {
        Some((model, revision)) => (model.to_owned(), revision.to_owned()),
        None => (origin.to_owned(), String::new()),
    }
}

/// The sum of counter `name` over the lines of a page of metrics that carry `label`.
pub fn counter_sum(page: &str, name: &str, label: &str) -> u64 {
    page.lines()
        .filter(|l| l.starts_with(name) && l[name.len()..].starts_with('{') && l.contains(label))
        .filter_map(|l| l.rsplit_once(' ')?.1.parse::<f64>().ok())
        .map(|v| v as u64)
        .sum()
}

/// The peak resident memory in bytes of `status`, a `/proc/<pid>/status`.
pub fn peak_rss(status: &str) -> Option<u64> {
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib * 1024)
}

/// The latencies of one way of asking.
#[derive(Debug, Default)]
pub struct Latencies {
    /// The first time each query is asked.
    pub cold: Histogram,
    /// The second time.
    pub warm: Histogram,
}

/// One repetition of the embedding of the corpus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Repetition {
    /// Wall time from the index's creation to `READY`.
    pub seconds: f64,
    /// Peak resident memory of the node's process after it.
    pub peak_rss_bytes: u64,
}

/// What the scenario measured.
#[derive(Debug)]
pub struct Measured {
    /// The model and its revision.
    pub model: (String, String),
    /// The corpus.
    pub corpus: String,
    /// Its texts.
    pub texts: usize,
    /// Their tokens.
    pub tokens: u64,
    /// Each repetition.
    pub repetitions: Vec<Repetition>,
    /// `query`.
    pub query: Latencies,
    /// `queryVector`.
    pub query_vector: Latencies,
    /// The node's version.
    pub version: String,
}

fn ms(h: &Histogram, q: f64) -> f64 {
    h.percentile(q) as f64 / 1e6
}

fn percentiles(h: &Histogram) -> teseladb_json::Value {
    let mut o = teseladb_json::Object::new();
    o.insert("p50_ms", ms(h, 0.5));
    o.insert("p99_ms", ms(h, 0.99));
    o.insert("p999_ms", ms(h, 0.999));
    teseladb_json::Value::Object(o)
}

fn caches(l: &Latencies) -> teseladb_json::Value {
    let mut o = teseladb_json::Object::new();
    o.insert("cold", percentiles(&l.cold));
    o.insert("warm", percentiles(&l.warm));
    teseladb_json::Value::Object(o)
}

/// The measure file of `m` (`contracts/embed-measures.md`, kind `embed-speed`), ended at `when` (ISO 8601 with zone),
/// of the binary `binary`.
pub fn measure_file(m: &Measured, when: &str, binary: &str) -> teseladb_json::Value {
    use teseladb_json::{Object, Value as J};
    let mut o = Object::new();
    o.insert("kind", "embed-speed");
    o.insert("side", "teseladb");
    o.insert("tool", "teseladb-bench");
    o.insert("tool_version", env!("CARGO_PKG_VERSION"));
    o.insert("model", m.model.0.as_str());
    o.insert("model_revision", m.model.1.as_str());
    o.insert("corpus", m.corpus.as_str());
    o.insert("when", when);
    o.insert("binary", binary);
    o.insert("cores", 1u64);
    o.insert("texts", m.texts as u64);
    o.insert("tokens", m.tokens);
    let repetitions = m
        .repetitions
        .iter()
        .map(|r| {
            let mut e = Object::new();
            e.insert("seconds", r.seconds);
            e.insert("peak_rss_bytes", r.peak_rss_bytes);
            J::Object(e)
        })
        .collect::<Vec<_>>();
    o.insert("repetitions", repetitions);
    let mut search = Object::new();
    search.insert("query", caches(&m.query));
    search.insert("queryVector", caches(&m.query_vector));
    o.insert("vector_search", J::Object(search));
    J::Object(o)
}

/// The name of the corpus of file `path`: its name without the extension.
pub fn corpus_name(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The `binary` of the measure: the node's version, the build's profile and the commit `TESELADB_COMMIT` names.
pub fn binary_of(version: &str, commit: Option<&str>) -> String {
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    match commit.filter(|c| !c.is_empty()) {
        Some(c) => format!("{version} {profile} {c}"),
        None => format!("{version} {profile}"),
    }
}

/// The reply of `command` as a document.
fn reply(c: &mut Client, db: &str, command: Document) -> Result<Document, String> {
    let bytes = c.command(db, command)?;
    Ok(Document::from(RawDoc::from_bytes(&bytes).map_err(debug)?))
}

fn ok(d: &Document) -> Result<(), String> {
    match d.get("ok") {
        Some(Value::Double(v)) if *v == 1.0 => Ok(()),
        Some(Value::Int32(1)) => Ok(()),
        _ => Err(format!("{d:?}")),
    }
}

/// Loads `file` as model `name` by portions and waits until it is `READY`; its origin.
fn load(c: &mut Client, name: &str, file: &[u8]) -> Result<Listed, String> {
    if file.len() < 32 {
        return Err("the model file is shorter than its digest".into());
    }
    let sha = file[file.len() - 32..].to_vec();
    let mut at = 0;
    while at < file.len() {
        let end = (at + PORTION).min(file.len());
        let portion = Document::new()
            .with(LOAD_EMBEDDING_MODEL, name)
            .with("offset", Value::Int64(at as i64))
            .with("totalBytes", Value::Int64(file.len() as i64))
            .with("sha256", Value::Binary { subtype: 0, bytes: sha.clone() })
            .with("memoryBytes", Value::Int64(file.len() as i64))
            .with("data", Value::Binary { subtype: 0, bytes: file[at..end].to_vec() });
        ok(&reply(c, MODELS_DB, portion)?)?;
        at = end;
    }
    model_ready(c, name)
}

/// Waits until model `name` is `READY`; its origin.
fn model_ready(c: &mut Client, name: &str) -> Result<Listed, String> {
    let list = Document::new().with(LIST_EMBEDDING_MODELS, 1);
    let found = crate::client::retry(READY, Duration::from_millis(20), || {
        let r = reply(c, MODELS_DB, list.clone())?;
        let Some(Value::Array(models)) = r.get("models") else { return Ok(None) };
        Ok(models.iter().find_map(|m| match m {
            Value::Document(d)
                if d.get("name") == Some(&Value::from(name))
                    && d.get("state") == Some(&Value::from("READY")) =>
            {
                let origin = match d.get("origin") {
                    Some(Value::String(o)) => o.clone(),
                    _ => String::new(),
                };
                let dimensions = match d.get("dimensions") {
                    Some(Value::Int64(n)) => *n,
                    Some(Value::Int32(n)) => i64::from(*n),
                    _ => 0,
                };
                Some(Listed { origin, dimensions })
            }
            _ => None,
        }))
    })?;
    found.map(|(listed, _)| listed).ok_or(format!("model {name} was not READY in time"))
}

/// What the catalog lists of a model: its origin with its revision, and its dimensions.
struct Listed {
    origin: String,
    dimensions: i64,
}

fn insert(c: &mut Client, texts: &[String]) -> Result<(), String> {
    for (n, chunk) in texts.chunks(BATCH).enumerate() {
        let docs = chunk
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let id = (n * BATCH + i) as i64;
                Value::Document(doc(vec![
                    ("_id", Value::Int64(id)),
                    (FIELD, Value::from(t.as_str())),
                ]))
            })
            .collect();
        let insert = doc(vec![
            ("insert", Value::String(COLLECTION.into())),
            ("documents", Value::Array(docs)),
        ]);
        check(&c.command(DB, insert)?)?;
    }
    Ok(())
}

/// Whether the listing of the collection's search indexes has the index, and its status.
fn index_status(c: &mut Client) -> Result<Option<String>, String> {
    let r = reply(c, DB, doc(vec![("listSearchIndexes", Value::String(COLLECTION.into()))]))?;
    ok(&r)?;
    let Some(Value::Document(cursor)) = r.get("cursor") else { return Ok(None) };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { return Ok(None) };
    Ok(batch.iter().find_map(|i| match i {
        Value::Document(d) if d.get("name") == Some(&Value::from(INDEX)) => match d.get("status") {
            Some(Value::String(s)) => Some(s.clone()),
            _ => Some(String::new()),
        },
        _ => None,
    }))
}

/// Creates the `autoEmbed` index of model `model`, of the model's `dimensions`, and waits until it is `READY`: the
/// time it took.
fn build(c: &mut Client, model: &str, dimensions: i64) -> Result<Duration, String> {
    let field = doc(vec![
        ("type", Value::from("autoEmbed")),
        ("path", Value::from(FIELD)),
        ("model", Value::from(model)),
        ("modality", Value::from("text")),
        ("numDimensions", Value::Int64(dimensions)),
        ("similarity", Value::from(SIMILARITY)),
    ]);
    let spec = doc(vec![
        ("name", Value::from(INDEX)),
        ("type", Value::from("vectorSearch")),
        (
            "definition",
            Value::Document(doc(vec![("fields", Value::Array(vec![Value::Document(field)]))])),
        ),
    ]);
    let create = doc(vec![
        ("createSearchIndexes", Value::String(COLLECTION.into())),
        ("indexes", Value::Array(vec![Value::Document(spec)])),
    ]);
    let start = Instant::now();
    check(&c.command(DB, create)?)?;
    let ready = crate::client::retry(READY, POLL, || {
        Ok((index_status(c)?.as_deref() == Some("READY")).then_some(()))
    })?;
    let took = start.elapsed();
    ready.ok_or("the index was not READY in time")?;
    Ok(took)
}

/// Drops the index and waits until the listing no longer has it.
fn drop_index(c: &mut Client) -> Result<(), String> {
    let command = doc(vec![
        ("dropSearchIndex", Value::String(COLLECTION.into())),
        ("name", Value::from(INDEX)),
    ]);
    check(&c.command(DB, command)?)?;
    let gone = crate::client::retry(READY, POLL, || Ok(index_status(c)?.is_none().then_some(())))?;
    gone.map(drop).ok_or("the index was still listed".into())
}

/// The page of metrics of the node's administration port.
fn metrics(admin: SocketAddr) -> Result<String, String> {
    let get = teseladb_server::admin_http::Method::Get;
    let (status, body) = teseladb_server::admin_http::request(
        &admin.to_string(),
        get,
        teseladb_server::admin::METRICS,
        b"",
    )
    .map_err(crate::client::context(admin))?;
    if status != 200 {
        return Err(format!("{admin} answered {status} for its metrics"));
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// The tokens of `texts` with the tokenizer of the model file `file` (`contracts/embed-measures.md`, `tokens`).
///
/// # Errors
///
/// A file that is not a static model.
pub fn tokens_of(file: &[u8], texts: &[String]) -> Result<u64, String> {
    use teseladb_embed::tokenizer::stream::{Progress, Scratch};
    let model = teseladb_embed::static_model::file::StaticModelFile::read(file).map_err(debug)?;
    let tokenizer = model.tokenizer(file).map_err(debug)?;
    let mut scratch = Scratch::new();
    let mut total = 0u64;
    for text in texts {
        let mut stream = tokenizer.stream(text, &mut scratch);
        total += loop {
            if let Progress::Done(summary) = stream.step(&tokenizer, usize::MAX, &mut |_| {}) {
                break summary.tokens as u64;
            }
        };
    }
    Ok(total)
}

/// The tokens the node counted for the index, once a query has brought its segments up to date: for the node's
/// default model, whose file the scenario does not hold.
fn counted_by_node(c: &mut Client, admin: SocketAddr, query: &str) -> Result<u64, String> {
    let label = format!("index=\"{INDEX}\"");
    let counted = crate::client::retry(COUNTED, Duration::from_millis(100), || {
        let ask = ("query", Value::Document(doc(vec![("text", Value::from(query))])));
        search(c, BY_TEXT, ask)?;
        Ok(Some(counter_sum(&metrics(admin)?, TOKENS, &label)).filter(|t| *t > 0))
    })?;
    counted.map(|(t, _)| t).ok_or("the node published no token of the index".into())
}

/// The peak resident memory of process `pid`.
fn peak_of(pid: u32) -> Result<u64, String> {
    let path = format!("/proc/{pid}/status");
    let status = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    peak_rss(&status).ok_or(format!("{path} has no VmHWM"))
}

/// Where a `$vectorSearch` searches: a collection, its index and the indexed path.
type Searched = (&'static str, &'static str, &'static str);
/// The texts' `autoEmbed` index, which `query` searches.
const BY_TEXT: Searched = (COLLECTION, INDEX, FIELD);
/// The `vector` index over the same vectors, which `queryVector` searches.
const BY_VECTOR: Searched = (VECTORS, VECTORS_INDEX, VECTOR_FIELD);

/// The `$vectorSearch` of `ask` (`query` with a text or `queryVector`) over `searched`, and how long it took.
fn search(c: &mut Client, searched: Searched, ask: (&str, Value)) -> Result<Duration, String> {
    let (collection, index, path) = searched;
    let stage = doc(vec![
        ("index", Value::from(index)),
        ("path", Value::from(path)),
        ask,
        ("numCandidates", Value::Int32(CANDIDATES)),
        ("limit", Value::Int32(LIMIT)),
    ]);
    let project = doc(vec![("$project", Value::Document(doc(vec![("_id", Value::Int32(1))])))]);
    let aggregate = doc(vec![
        ("aggregate", Value::String(collection.into())),
        (
            "pipeline",
            Value::Array(vec![
                Value::Document(doc(vec![("$vectorSearch", Value::Document(stage))])),
                Value::Document(project),
            ]),
        ),
        ("cursor", Value::Document(Document::new())),
    ]);
    let asked = Instant::now();
    let r = c.command(DB, aggregate)?;
    let took = asked.elapsed();
    check(&r)?;
    // A search that finds nothing measures nothing: the index has no vector.
    if super::search::ids(&r)?.is_empty() {
        let list = doc(vec![("listSearchIndexes", Value::String(collection.into()))]);
        let listed = reply(c, DB, list)?;
        let answer = Document::from(RawDoc::from_bytes(&r).map_err(debug)?);
        return Err(format!(
            "$vectorSearch over {collection}.{index} found nothing: {answer:?}; the index: {listed:?}"
        ));
    }
    Ok(took)
}

/// A text as an SQL literal.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The components of a BSON vector of float32 (subtype 9, dtype `0x27`) as an array of doubles, the form of
/// `queryVector` the node reads.
pub fn components_of(v: &Value) -> Result<Value, String> {
    let Value::Binary { subtype: 9, bytes } = v else { return Err(format!("not a vector: {v:?}")) };
    let Some(([0x27, 0], floats)) = bytes.split_first_chunk::<2>().map(|(h, r)| (*h, r)) else {
        return Err(format!("not a vector of float32: {v:?}"));
    };
    let (whole, rest) = floats.as_chunks::<4>();
    if !rest.is_empty() {
        return Err(format!("a vector of float32 with {} bytes", floats.len()));
    }
    Ok(Value::Array(
        whole.iter().map(|b| Value::Double(f64::from(f32::from_le_bytes(*b)))).collect(),
    ))
}

/// The rows of statement `sql`, or the node's error.
fn rows_of(c: &mut Client, sql: &str) -> Result<Result<Vec<Document>, String>, String> {
    let command = doc(vec![
        ("sql", Value::from(sql)),
        ("batchSize", Value::Int32(i32::try_from(BATCH).unwrap_or(i32::MAX))),
        ("maxTimeMS", Value::Int32(600_000)),
    ]);
    let r = reply(c, DB, command)?;
    if let Err(e) = ok(&r) {
        return Ok(Err(e));
    }
    let Some(Value::Document(cursor)) = r.get("cursor") else { return Err(format!("{r:?}")) };
    let Some(Value::Array(rows)) = cursor.get("firstBatch") else { return Err(format!("{r:?}")) };
    Ok(Ok(rows
        .iter()
        .filter_map(|row| match row {
            Value::Document(d) => Some(d.clone()),
            _ => None,
        })
        .collect()))
}

/// The vector `embed()` gives `query` with `model` in SQL, as an array of doubles.
fn vector_of(c: &mut Client, model: &str, query: &str) -> Result<Value, String> {
    let sql = format!("SELECT embed({}, {}) AS v", literal(model), literal(query));
    let rows = rows_of(c, &sql)?.map_err(|e| format!("embed() of {query:?}: {e}"))?;
    match rows.first().and_then(|row| row.get("v")) {
        Some(v) => components_of(v),
        None => Err(format!("no vector for {query:?}")),
    }
}

/// The `(_id, vector)` rows of the documents of `ids` in `document` mode; a document whose text gives no vector is
/// left out (one statement for each of the batch's documents when the batch's statement fails for one of them).
fn document_vectors(
    c: &mut Client,
    model: &str,
    ids: std::ops::Range<usize>,
) -> Result<Vec<Value>, String> {
    let select = |filter: String| {
        format!(
            "SELECT _id, embed({}, {FIELD}, 'document') AS v FROM {COLLECTION} WHERE {filter}",
            literal(model)
        )
    };
    let whole = rows_of(c, &select(format!("_id >= {} AND _id < {}", ids.start, ids.end)))?;
    let rows = match whole {
        Ok(rows) => rows,
        Err(_) => {
            let mut rows = Vec::new();
            for id in ids {
                rows.extend(rows_of(c, &select(format!("_id = {id}")))?.unwrap_or_default());
            }
            rows
        }
    };
    rows.iter()
        .map(|row| {
            let id = row.get("_id").cloned().ok_or("a row without _id")?;
            let v = components_of(row.get("v").ok_or("a row without its vector")?)?;
            Ok(Value::Document(doc(vec![("_id", id), (VECTOR_FIELD, v)])))
        })
        .collect()
}

/// Copies the vectors of the texts, in `document` mode, to the collection [`VECTORS`] with a `vector` index of their
/// dimensions and the similarity of the texts' index, for the searches with `queryVector`; their dimensions.
fn copy_vectors(c: &mut Client, model: &str, texts: usize) -> Result<usize, String> {
    let mut dimensions = 0;
    for start in (0..texts).step_by(BATCH) {
        let docs = document_vectors(c, model, start..(start + BATCH).min(texts))?;
        if docs.is_empty() {
            continue;
        }
        if dimensions == 0
            && let Some(Value::Document(first)) = docs.first()
            && let Some(Value::Array(v)) = first.get(VECTOR_FIELD)
        {
            dimensions = v.len();
        }
        let insert =
            doc(vec![("insert", Value::String(VECTORS.into())), ("documents", Value::Array(docs))]);
        check(&c.command(DB, insert)?)?;
    }
    if dimensions == 0 {
        return Err("no text of the corpus gives a vector".into());
    }
    let field = doc(vec![
        ("type", Value::from("vector")),
        ("path", Value::from(VECTOR_FIELD)),
        ("numDimensions", Value::Int32(i32::try_from(dimensions).map_err(text)?)),
        ("similarity", Value::from(SIMILARITY)),
    ]);
    let spec = doc(vec![
        ("name", Value::from(VECTORS_INDEX)),
        ("type", Value::from("vectorSearch")),
        (
            "definition",
            Value::Document(doc(vec![("fields", Value::Array(vec![Value::Document(field)]))])),
        ),
    ]);
    let create = doc(vec![
        ("createSearchIndexes", Value::String(VECTORS.into())),
        ("indexes", Value::Array(vec![Value::Document(spec)])),
    ]);
    check(&c.command(DB, create)?)?;
    super::search::wait_ready(c, DB, VECTORS, READY)?;
    Ok(dimensions)
}

/// The node's own version: `gitVersion` of `buildInfo` (its `version` is the one the node announces to drivers).
fn version(c: &mut Client) -> Result<String, String> {
    let r = reply(c, "admin", doc(vec![("buildInfo", Value::Int32(1))]))?;
    match r.get("gitVersion") {
        Some(Value::String(v)) => Ok(v.clone()),
        _ => Ok(String::new()),
    }
}

/// Measures the node `node` with the scenario's arguments.
fn measure(args: &Args, node: &NodeProc) -> Result<Measured, String> {
    let addr = *node.client_addrs().first().ok_or("the node has no clients' port")?;
    let admin = node.admin_addr().ok_or("the node has no administration port")?;
    let mut c = Client::connect(addr)?;
    c.wait_sql_ready()?;
    let model = args.model.clone().unwrap_or_else(|| teseladb_names::MODEL_DEFAULT.to_owned());
    let file = match &args.model_file {
        Some(path) => Some(std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?),
        None => None,
    };
    let listed = match &file {
        Some(file) => load(&mut c, &model, file)?,
        None => model_ready(&mut c, &model)?,
    };
    let corpus = args.corpus.as_deref().ok_or("the scenario embed needs --corpus <file>")?;
    let content =
        std::fs::read_to_string(corpus).map_err(|e| format!("{}: {e}", corpus.display()))?;
    let texts = corpus_texts(&content, usize::try_from(args.records).unwrap_or(usize::MAX))?;
    if texts.is_empty() {
        return Err(format!("{} has no text", corpus.display()));
    }
    insert(&mut c, &texts)?;
    let mut repetitions = Vec::with_capacity(REPETITIONS);
    for n in 0..REPETITIONS {
        if n > 0 {
            drop_index(&mut c)?;
        }
        let took = build(&mut c, &model, listed.dimensions)?;
        repetitions
            .push(Repetition { seconds: took.as_secs_f64(), peak_rss_bytes: peak_of(node.pid())? });
    }
    let queries = queries_of(&texts);
    if queries.is_empty() {
        return Err(format!("no text of {} has a word", corpus.display()));
    }
    let mut query = Latencies::default();
    for q in &queries {
        let ask = || ("query", Value::Document(doc(vec![("text", Value::from(q.as_str()))])));
        query.cold.record(search(&mut c, BY_TEXT, ask())?.as_nanos() as u64);
        query.warm.record(search(&mut c, BY_TEXT, ask())?.as_nanos() as u64);
    }
    // `queryVector` does not go over an `autoEmbed` field (026 FR-038): the same vectors in a `vector` index.
    copy_vectors(&mut c, &model, texts.len())?;
    let mut query_vector = Latencies::default();
    for q in &queries {
        let v = vector_of(&mut c, &model, q)?;
        let ask = || ("queryVector", v.clone());
        query_vector.cold.record(search(&mut c, BY_VECTOR, ask())?.as_nanos() as u64);
        query_vector.warm.record(search(&mut c, BY_VECTOR, ask())?.as_nanos() as u64);
    }
    let counted = match &file {
        Some(file) => tokens_of(file, &texts)?,
        None => counted_by_node(&mut c, admin, &queries[0])?,
    };
    Ok(Measured {
        model: model_of_origin(&listed.origin),
        corpus: corpus_name(corpus),
        texts: texts.len(),
        tokens: counted,
        repetitions,
        query,
        query_vector,
        version: version(&mut c)?,
    })
}

fn spread(values: impl Iterator<Item = f64>) -> f64 {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    if args.target.is_some() {
        return Err("the scenario embed starts its own node of one core: no --target".into());
    }
    let dir = DataDir::new(args.data.as_deref(), "embed")?;
    let params = [format!("models={MODEL_MEMORY}")];
    let node = crate::nodes::start(
        RECIPE,
        &[],
        Some(&dir.path),
        &params,
        READY,
        "the node did not start",
    )?;
    let measured = measure(args, &node);
    node.stop();
    let m = measured?;
    let mut report = Report::new("embed");
    let texts = m.texts as f64;
    report.push(
        "docs_per_s_core",
        "docs/s",
        spread(m.repetitions.iter().map(|r| texts / r.seconds)),
        None,
    );
    let tokens = m.tokens as f64;
    report.push(
        "tokens_per_s",
        "tokens/s",
        spread(m.repetitions.iter().map(|r| tokens / r.seconds)),
        None,
    );
    report.push(
        "peak_rss",
        "bytes",
        m.repetitions.iter().map(|r| r.peak_rss_bytes).max().unwrap_or(0) as f64,
        None,
    );
    report.latency("query.cold", &m.query.cold, None, None);
    report.latency("query.warm", &m.query.warm, None, None);
    report.latency("queryVector.cold", &m.query_vector.cold, None, None);
    report.latency("queryVector.warm", &m.query_vector.warm, None, None);
    report.notes.push(format!(
        "model {} at revision {}, corpus {} ({} texts, {} tokens), {REPETITIONS} repetitions, {} queries",
        m.model.0,
        m.model.1,
        m.corpus,
        m.texts,
        m.tokens,
        m.query.cold.count()
    ));
    if let Some(path) = &args.measure {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(text)?
            .as_millis();
        let when = teseladb_bson::extjson::to_log_time(i64::try_from(now).map_err(text)?)
            .ok_or("the clock is outside the years the measure takes")?;
        let commit = std::env::var(COMMIT_VAR).ok();
        let file = measure_file(&m, &when, &binary_of(&m.version, commit.as_deref()));
        let json = teseladb_json::to_string_pretty(&file).map_err(debug)?;
        std::fs::write(path, json).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(report)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
/// The small static model of the scenario's tests, shared with its short run.
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "../../tests/common/small_model.rs"]
mod tests_model;
