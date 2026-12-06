//! What the tests of 026's level-1 indexes on running nodes share: a small static model written by the model file's
//! writer and loaded with `loadEmbeddingModel`, an `autoEmbed` index of `vectorSearch` over field `t` of `db.c`, its
//! listing, `$vectorSearch` with a text, and the embedding counters of `/metrics`. A file declares it with
//! `#[path = "common/embed.rs"] mod embed;` beside `common/mod.rs`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::time::Duration;

use teseladb_bson::{Document, Value};
use teseladb_embed::executor as ex;
use teseladb_server::admin_http::{Method, request};
use teseladb_server::procs::NodeProc;
use teseladb_wire::commands::embedding_models::{
    LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, MODELS_DB,
};

use crate::common::{Client, batch, ok};

pub const MODEL: &str = "acme/static-small";
/// The memory of models of a node.
pub const MEMORY: u64 = 64 * 1024 * 1024;
/// Bytes of each portion of the load.
const PORTION: usize = 512;
/// How long the model takes to be `READY` and an index to be built.
pub const SETTLE: Duration = Duration::from_secs(60);

/// The rows of the test model: `[UNK]` (zeros), `gato`, `negro`, `perro`, `blanco`.
pub const ROWS: [[i8; 4]; 5] =
    [[0, 0, 0, 0], [3, 4, 0, 0], [0, 0, 0, 5], [0, 0, 6, 0], [1, 0, 0, 0]];

/// The texts of the documents 1 to 5: the first four have vectors, the fifth has no token the model knows.
pub const TEXTS: [&str; 5] = ["gato negro", "perro blanco", "gato", "perro", "xyz"];

/// The model file: WordPiece over the pieces of [`ROWS`], four dimensions and a Matryoshka dimension of two.
pub fn static_file() -> Vec<u8> {
    static_file_of(MODEL, &ROWS)
}

/// [`static_file`] of model `name` with the rows `rows` for `[UNK]`, `gato`, `negro`, `perro` and `blanco`.
pub fn static_file_of(name: &str, rows: &[[i8; 4]; 5]) -> Vec<u8> {
    use teseladb_embed::tokenizer::added::encode;
    use teseladb_embed::tokenizer::normalize::BertNormalizer;
    use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
    use teseladb_embed::tokenizer::vocab::build;
    use teseladb_embed::weights::descriptor::{
        Descriptor, Kind, Level, ParamValue, Parameter, Pooling,
    };
    use teseladb_embed::weights::format::DType;
    use teseladb_embed::weights::model_writer::{TensorData, write_model};
    let settings = TokenizerSettings::WordPiece {
        common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
        normalizer: BertNormalizer::BERT,
        continuation_prefix: "##",
        max_word_chars: 100,
    };
    let d = Descriptor {
        name,
        version: 1,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: ex::STATIC_NAME,
        architecture: [Parameter { key: ex::PARAM_SCALE, value: ParamValue::Float(1.0) }]
            .into_iter()
            .chain(settings.parameters())
            .collect(),
        dimensions: 4,
        matryoshka_dimensions: vec![2],
        tokenizer: settings.kind(),
        tokenizer_version: 1,
        max_tokens: 64,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license: "MIT",
        origin: "test origin at revision 0",
    };
    let keys: [(&[u8], u32); 5] =
        [(b"[UNK]", 0), (b"gato", 1), (b"negro", 2), (b"perro", 3), (b"blanco", 4)];
    let vocab = build(&keys).unwrap();
    let rows: Vec<u8> = rows.iter().flatten().map(|&v| v as u8).collect();
    let added = encode(&[]);
    let tensors = [
        TensorData { name: ex::TENSOR_EMBEDDINGS, dtype: DType::I8, shape: &[5, 4], bytes: &rows },
        TensorData {
            name: ex::TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &[5],
            bytes: &[1; 5],
        },
        TensorData {
            name: ex::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[vocab.len() as u64],
            bytes: &vocab,
        },
        TensorData {
            name: ex::TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &[added.len() as u64],
            bytes: &added,
        },
    ];
    write_model(&d, &[], &tensors).unwrap()
}

/// Waits up to [`SETTLE`] until `f` holds.
pub fn settle(what: &str, mut f: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + SETTLE;
    while !f() {
        assert!(std::time::Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether [`MODEL`] is `READY` in the listing of `c`'s node.
pub fn model_ready(c: &mut Client) -> bool {
    model_ready_of(c, MODEL)
}

/// Whether model `name` is `READY` in the listing of `c`'s node.
pub fn model_ready_of(c: &mut Client, name: &str) -> bool {
    let r = c.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
    let Some(Value::Array(models)) = r.get("models") else { return false };
    models.iter().any(|m| {
        matches!(m, Value::Document(d) if d.get("name") == Some(&Value::from(name))
            && d.get("state") == Some(&Value::from("READY")))
    })
}

/// Loads `file` by portions and waits until the model is `READY`.
pub fn load(c: &mut Client, file: &[u8]) {
    load_of(c, MODEL, file);
}

/// [`load`] of model `name`.
pub fn load_of(c: &mut Client, name: &str, file: &[u8]) {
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
        let r = c.run(MODELS_DB, portion);
        assert!(ok(&r), "{r:?}");
        at = end;
    }
    settle("the model READY", || model_ready_of(c, name));
}

/// An `autoEmbed` index named `name` over `t` of [`MODEL`], of `dims` dimensions.
pub fn create(c: &mut Client, name: &str, dims: i32) {
    create_with(c, name, Some(dims));
}

/// An `autoEmbed` index named `name` over `t` of [`MODEL`], of `dims` dimensions or, without them, of the model's.
pub fn create_with(c: &mut Client, name: &str, dims: Option<i32>) {
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", MODEL)
        .with("modality", "text");
    let field = match dims {
        Some(d) => field.with("numDimensions", d),
        None => field,
    };
    let def = Document::new().with("fields", Value::Array(vec![Value::Document(field)]));
    let spec =
        Document::new().with("name", name).with("type", "vectorSearch").with("definition", def);
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert!(ok(&r), "{r:?}");
}

/// The listing of index `name`.
pub fn listed(c: &mut Client, name: &str) -> Document {
    listing(c, name).expect("the index is listed")
}

/// The listing of index `name`, if the node lists it: a node that has just started may not have read its catalog yet,
/// nor hold its authorization lease, without which it answers `NotPrimaryOrSecondary` (007 FR-001, DV-098).
pub fn listing(c: &mut Client, name: &str) -> Option<Document> {
    let r = c.run("db", Document::new().with("listSearchIndexes", "c"));
    let recovering = teseladb_wire::error::NOT_PRIMARY_OR_SECONDARY.code;
    if r.get("code") == Some(&Value::Int32(recovering)) {
        return None;
    }
    assert!(ok(&r), "{r:?}");
    batch(&r, "firstBatch").into_iter().find_map(|i| match i {
        Value::Document(d) if d.get("name") == Some(&Value::from(name)) => Some(d),
        _ => None,
    })
}

/// Whether the node of `c` lists index `name` as `READY`.
pub fn index_ready(c: &mut Client, name: &str) -> bool {
    listing(c, name).is_some_and(|l| status(&l) == "READY")
}

pub fn status(d: &Document) -> String {
    match d.get("status") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("status: {other:?}"),
    }
}

pub fn long(d: &Document, field: &str) -> i64 {
    match d.get(field) {
        Some(Value::Int64(v)) => *v,
        Some(Value::Int32(v)) => i64::from(*v),
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

/// The `embedding` document of the listing `l`, if any.
pub fn embedding(l: &Document) -> Option<Document> {
    match l.get("embedding") {
        Some(Value::Document(e)) => Some(e.clone()),
        _ => None,
    }
}

/// What `$vectorSearch` with text `q` over index `name` answers.
pub fn search(c: &mut Client, name: &str, q: &str) -> Document {
    let spec = Document::new()
        .with("index", name)
        .with("path", "t")
        .with("query", Document::new().with("text", q))
        .with("numCandidates", 100)
        .with("limit", 10);
    c.run(
        "db",
        Document::new()
            .with("aggregate", "c")
            .with(
                "pipeline",
                Value::Array(vec![Value::Document(Document::new().with("$vectorSearch", spec))]),
            )
            .with("cursor", Document::new())
            .with("maxTimeMS", 20_000),
    )
}

/// The `_id`s `$vectorSearch` with text `q` gives over index `name`.
pub fn found(c: &mut Client, name: &str, q: &str) -> Vec<i32> {
    let r = search(c, name, q);
    assert!(ok(&r), "{r:?}");
    ids(&r)
}

/// The `_id`s of the first batch of `r`.
pub fn ids(r: &Document) -> Vec<i32> {
    batch(r, "firstBatch")
        .iter()
        .map(|d| match d {
            Value::Document(d) => match d.get("_id") {
                Some(Value::Int32(id)) => *id,
                other => panic!("_id: {other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect()
}

/// The first two of `ids`, in increasing order: two documents of the same score come in either order.
pub fn top_two(ids: &[i32]) -> [i32; 2] {
    let mut two = [ids[0], ids[1]];
    two.sort_unstable();
    two
}

pub fn insert(c: &mut Client, docs: Vec<Document>) {
    let n = docs.len();
    let docs = Value::Array(docs.into_iter().map(Value::Document).collect());
    let r = c.run("db", Document::new().with("insert", "c").with("documents", docs));
    assert_eq!(r.get("n"), Some(&Value::Int32(i32::try_from(n).unwrap())), "{r:?}");
}

/// The documents 1 to 5 of [`TEXTS`].
pub fn texts() -> Vec<Document> {
    let texts = TEXTS.iter().enumerate();
    texts.map(|(i, t)| Document::new().with("_id", i as i32 + 1).with("t", *t)).collect()
}

/// The passages node `n` embedded for index `name` since it started, from `/metrics`
/// (`teseladb_embed_passages_total`, 026 FR-045): 0 when the node has not embedded for it.
pub fn passages_embedded(n: &NodeProc, name: &str) -> u64 {
    let at = n.admin_addr().expect("an administration port").to_string();
    let (code, body) = request(&at, Method::Get, "/metrics", b"").expect("/metrics");
    assert_eq!(code, 200);
    let text = String::from_utf8(body).expect("text");
    let label = format!("index=\"{name}\"");
    text.lines()
        .filter(|l| l.starts_with("teseladb_embed_passages_total{") && l.contains(&label))
        .filter_map(|l| l.rsplit_once(' ')?.1.parse::<u64>().ok())
        .sum()
}
