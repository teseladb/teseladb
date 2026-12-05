//! 026 T094 and the level-1 path end to end (FR-028, FR-031, FR-032, FR-038, FR-039) on a node in a process of its
//! own: a small static model written by the model file's writer is loaded with `loadEmbeddingModel`; an `autoEmbed`
//! index created over a collection that already has documents goes through the states of 011 FR-008 while the
//! builder embeds them at a mark, shows its embedding in `$listSearchIndexes`, and `$vectorSearch` with a text finds
//! the documents in the order of their vectors, also in a Matryoshka dimension. A write after the build is embedded as
//! it is applied, and after a restart the node builds the index again from its copy of the model.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, batch, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_embed::executor as ex;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::commands::embedding_models::{
    LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, MODELS_DB,
};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "an_auto_embed_index_is_built_over_the_collection_and_found_by_text",
            an_auto_embed_index_is_built_over_the_collection_and_found_by_text,
        )],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
const MODEL: &str = "acme/static-small";
/// The memory of models of the node.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// Bytes of each portion of the load.
#[cfg(target_os = "linux")]
const PORTION: usize = 512;
/// How long the model takes to be `READY` and an index to be built.
#[cfg(target_os = "linux")]
const SETTLE: Duration = Duration::from_secs(60);
/// Documents of the collection besides the four of [`TEXTS`], so that the build takes several windows.
#[cfg(target_os = "linux")]
const FILLER: i32 = 3000;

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

/// The rows of the test model: `[UNK]` (zeros), `gato`, `negro`, `perro`, `blanco`.
#[cfg(target_os = "linux")]
const ROWS: [[i8; 4]; 5] = [[0, 0, 0, 0], [3, 4, 0, 0], [0, 0, 0, 5], [0, 0, 6, 0], [1, 0, 0, 0]];

/// The model file: WordPiece over the pieces of [`ROWS`], four dimensions and a Matryoshka dimension of two.
#[cfg(target_os = "linux")]
fn static_file() -> Vec<u8> {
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
        name: MODEL,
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
    let rows: Vec<u8> = ROWS.iter().flatten().map(|&v| v as u8).collect();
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

/// Loads `file` by portions and waits until the model is `READY`.
#[cfg(target_os = "linux")]
fn load(c: &mut Client, file: &[u8]) {
    let sha = file[file.len() - 32..].to_vec();
    let mut at = 0;
    while at < file.len() {
        let end = (at + PORTION).min(file.len());
        let portion = Document::new()
            .with(LOAD_EMBEDDING_MODEL, MODEL)
            .with("offset", Value::Int64(at as i64))
            .with("totalBytes", Value::Int64(file.len() as i64))
            .with("sha256", Value::Binary { subtype: 0, bytes: sha.clone() })
            .with("memoryBytes", Value::Int64(file.len() as i64))
            .with("data", Value::Binary { subtype: 0, bytes: file[at..end].to_vec() });
        let r = c.run(MODELS_DB, portion);
        assert!(ok(&r), "{r:?}");
        at = end;
    }
    settle("the model READY", || {
        let r = c.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
        let Some(Value::Array(models)) = r.get("models") else { return false };
        models.iter().any(|m| {
            matches!(m, Value::Document(d) if d.get("name") == Some(&Value::from(MODEL))
                && d.get("state") == Some(&Value::from("READY")))
        })
    });
}

#[cfg(target_os = "linux")]
fn settle(what: &str, mut f: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + SETTLE;
    while !f() {
        assert!(std::time::Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The texts of the documents 1 to 5: the first four have vectors, the fifth has no token the model knows.
#[cfg(target_os = "linux")]
const TEXTS: [&str; 5] = ["gato negro", "perro blanco", "gato", "perro", "xyz"];

/// An `autoEmbed` index named `name` over `t` of [`MODEL`], of `dims` dimensions.
#[cfg(target_os = "linux")]
fn create(c: &mut Client, name: &str, dims: i32) {
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("path", "t")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", dims);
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
#[cfg(target_os = "linux")]
fn listed(c: &mut Client, name: &str) -> Document {
    let r = c.run("db", Document::new().with("listSearchIndexes", "c"));
    assert!(ok(&r), "{r:?}");
    batch(&r, "firstBatch")
        .into_iter()
        .find_map(|i| match i {
            Value::Document(d) if d.get("name") == Some(&Value::from(name)) => Some(d),
            _ => None,
        })
        .expect("the index is listed")
}

#[cfg(target_os = "linux")]
fn status(d: &Document) -> String {
    match d.get("status") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("status: {other:?}"),
    }
}

#[cfg(target_os = "linux")]
fn long(d: &Document, field: &str) -> i64 {
    match d.get(field) {
        Some(Value::Int64(v)) => *v,
        Some(Value::Int32(v)) => i64::from(*v),
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

/// The `_id`s `$vectorSearch` with text `q` gives over index `name`.
#[cfg(target_os = "linux")]
fn found(c: &mut Client, name: &str, q: &str) -> Vec<i32> {
    let spec = Document::new()
        .with("index", name)
        .with("path", "t")
        .with("query", Document::new().with("text", q))
        .with("numCandidates", 100)
        .with("limit", 10);
    let r = c.run(
        "db",
        Document::new()
            .with("aggregate", "c")
            .with(
                "pipeline",
                Value::Array(vec![Value::Document(Document::new().with("$vectorSearch", spec))]),
            )
            .with("cursor", Document::new())
            .with("maxTimeMS", 20_000),
    );
    assert!(ok(&r), "{r:?}");
    batch(&r, "firstBatch")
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
#[cfg(target_os = "linux")]
fn top_two(ids: &[i32]) -> [i32; 2] {
    let mut two = [ids[0], ids[1]];
    two.sort_unstable();
    two
}

#[cfg(target_os = "linux")]
fn insert(c: &mut Client, docs: Vec<Document>) {
    let n = docs.len();
    let docs = Value::Array(docs.into_iter().map(Value::Document).collect());
    let r = c.run("db", Document::new().with("insert", "c").with("documents", docs));
    assert_eq!(r.get("n"), Some(&Value::Int32(i32::try_from(n).unwrap())), "{r:?}");
}

#[cfg(target_os = "linux")]
fn an_auto_embed_index_is_built_over_the_collection_and_found_by_text() {
    let d = common::DataDir::new("embed-build");
    let mut n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    // The collection has its documents before the index exists.
    let texts = TEXTS.iter().enumerate();
    insert(
        &mut c,
        texts.map(|(i, t)| Document::new().with("_id", i as i32 + 1).with("t", *t)).collect(),
    );
    for chunk in (100..100 + FILLER).collect::<Vec<_>>().chunks(500) {
        insert(
            &mut c,
            chunk.iter().map(|&i| Document::new().with("_id", i).with("t", 7)).collect(),
        );
    }
    create(&mut c, "whole", 4);
    // 011 FR-008: PENDING or BUILDING (not queryable) until the builder has embedded the collection, then READY.
    let mut seen = Vec::new();
    let ready = until("the index READY", || {
        let l = listed(&mut c, "whole");
        let s = status(&l);
        if seen.last() != Some(&s) {
            seen.push(s.clone());
        }
        if s != "READY" {
            assert_eq!(l.get("queryable"), Some(&Value::Boolean(false)), "{l:?}");
        }
        (s == "READY").then_some(l)
    });
    let order = ["PENDING", "BUILDING", "READY"];
    let ranks: Vec<usize> =
        seen.iter().map(|s| order.iter().position(|o| o == s).expect("a state of 011")).collect();
    assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
    // Its embedding in the listing: the model, and the document whose text gives no vector.
    let Some(Value::Document(e)) = ready.get("embedding") else { panic!("{ready:?}") };
    assert_eq!(e.get("model"), Some(&Value::from(MODEL)), "{e:?}");
    assert_eq!(e.get("level"), Some(&Value::Int32(1)), "{e:?}");
    assert_eq!(long(e, "failedDocuments"), 1, "{e:?}");
    assert!(
        long(e, "lagDocuments") >= i64::from(FILLER),
        "the build applied the collection: {e:?}"
    );
    // By the cosine of the normalized sums (dotProduct over unit vectors): «gato» is [0.6, 0.8, 0, 0].
    assert_eq!(found(&mut c, "whole", "gato"), [3, 1, 2, 4]);
    // «perro» is [0, 0, 1, 0]: «gato negro» and «gato» both score 0 against it.
    let perro = found(&mut c, "whole", "Perro");
    assert_eq!((&perro[..2], top_two(&perro[2..])), (&[4, 2][..], [1, 3]), "{perro:?}");
    // A Matryoshka index: the first two components normalized again. «gato» and «gato negro» are the same vector
    // there, and «perro» has none.
    create(&mut c, "short", 2);
    until("the short index READY", || (status(&listed(&mut c, "short")) == "READY").then_some(()));
    let short = found(&mut c, "short", "gato");
    assert_eq!(short.len(), 3, "{short:?}");
    assert_eq!((top_two(&short), short[2]), ([1, 3], 2));
    // A write after the build is embedded as it is applied, and read by the next query.
    insert(&mut c, vec![Document::new().with("_id", 6).with("t", "gato gato")]);
    // «gato gato» has the vector of «gato»: the two share the first place.
    assert_eq!(top_two(&found(&mut c, "whole", "gato")), [3, 6]);
    // 026 FR-057: `chunks()` in SQL counts with the tokenizer of the model it names (40 tokens in windows of 16); the
    // default model has no table in this binary yet (T061), and a name the catalog lacks is not found.
    let sql = |c: &mut Client, model: &str| {
        let q =
            format!("SELECT count(*) AS n FROM chunks(repeat('gato ', 40), 'fixed', 16, 0{model})");
        c.run("db", Document::new().with("sql", q).with("maxTimeMS", 20_000))
    };
    let r = sql(&mut c, &format!(", '{MODEL}'"));
    let row = batch(&r, "firstBatch");
    let Some(Value::Document(row)) = row.first() else { panic!("{r:?}") };
    assert_eq!(long(row, "n"), 3, "{r:?}");
    let code = |r: &Document| r.get("code").cloned();
    let r = sql(&mut c, "");
    let not_ready = teseladb_wire::error::EMBEDDING_MODEL_NOT_READY.code;
    assert_eq!(code(&r), Some(Value::Int32(not_ready)), "{r:?}");
    let r = sql(&mut c, ", 'acme/none'");
    let not_found = teseladb_wire::error::EMBEDDING_MODEL_NOT_FOUND.code;
    assert_eq!(code(&r), Some(Value::Int32(not_found)), "{r:?}");
    // After a restart the node makes its copy of the model again from the data directory and builds the index again.
    n.terminate();
    n.restart().unwrap();
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    until("the index READY again", || (status(&listed(&mut c, "whole")) == "READY").then_some(()));
    let again = found(&mut c, "whole", "gato");
    assert_eq!((top_two(&again), &again[2..]), ([3, 6], &[1, 2, 4][..]));
    assert!(n.stop().success());
}
