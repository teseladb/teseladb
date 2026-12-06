//! 026 T083 (FR-014, FR-015): `loadEmbeddingModel`, `listEmbeddingModels` and `dropEmbeddingModel` of
//! `contracts/options-metrics.md` against nodes in processes of their own. A model file goes by portions with its
//! offset, the SHA-256 and the length of the whole file; a repeated portion changes nothing and an interrupted load
//! goes on from the `nextOffset` of the answer; the last portion checks the whole file. The weights live in a system
//! collection, and each node keeps its own copy in its data directory under the file's SHA-256, made again from the
//! collection when it is missing or damaged; a model is `READY` only once every node has its whole copy. A drop of a
//! model an index pins is refused; that case runs in the tests of `teseladb-wire` (`embedding_models.rs`), with the
//! catalog's pins set by hand.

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
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_embed::executor;
#[cfg(target_os = "linux")]
use teseladb_embed::tokenizer::normalize::BertNormalizer;
#[cfg(target_os = "linux")]
use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
#[cfg(target_os = "linux")]
use teseladb_embed::tokenizer::vocab::build;
#[cfg(target_os = "linux")]
use teseladb_embed::weights::descriptor::{
    Descriptor, Kind, Level, ParamValue, Parameter, Pooling, TokenizerKind,
};
#[cfg(target_os = "linux")]
use teseladb_embed::weights::format::DType;
#[cfg(target_os = "linux")]
use teseladb_embed::weights::model_writer::{TensorData, write_model};
#[cfg(target_os = "linux")]
use teseladb_meta::embedding_models::{ListedModel, ModelEntry, NodeInference};
#[cfg(target_os = "linux")]
use teseladb_server::embed_models::{COPIES_DIR, copy_path};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node_versions::inference;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::commands::embedding_models::{
    DROP_EMBEDDING_MODEL, LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, LOADS_COLL, MODELS_DB,
    WEIGHTS_COLL,
};
#[cfg(target_os = "linux")]
use teseladb_wire::error::{
    BAD_VALUE, EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_REJECTED, ILLEGAL_OPERATION,
};

#[cfg(target_os = "linux")]
use common::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_model_goes_by_portions_resumes_and_is_checked_whole",
                a_model_goes_by_portions_resumes_and_is_checked_whole,
            ),
            ("a_load_without_portions_is_swept", a_load_without_portions_is_swept),
            (
                "each_node_must_run_the_executor_and_fit_the_memory",
                each_node_must_run_the_executor_and_fit_the_memory,
            ),
            (
                "a_graph_model_needs_its_executor_on_every_node",
                a_graph_model_needs_its_executor_on_every_node,
            ),
            (
                "a_static_model_with_a_tokenizer_the_node_does_not_run_is_refused",
                a_static_model_with_a_tokenizer_the_node_does_not_run_is_refused,
            ),
            (
                "a_model_is_ready_once_every_node_has_its_whole_copy",
                a_model_is_ready_once_every_node_has_its_whole_copy,
            ),
            (
                "a_custom_model_enters_with_its_declared_licence_and_the_limits",
                a_custom_model_enters_with_its_declared_licence_and_the_limits,
            ),
        ],
        &[
            ("one", |a| node(a, listed_inference(MEMORY))),
            ("builtin", |a| NodeConfig {
                builtin_models: vec![builtin()],
                ..node(a, listed_inference(MEMORY))
            }),
            ("swept", |a| NodeConfig {
                embed_load_abandon: Duration::from_secs(1),
                ..node(a, listed_inference(MEMORY))
            }),
            ("small", |a| node(a, listed_inference(SMALL_MEMORY))),
            ("no_graph", |a| {
                let mut i = listed_inference(MEMORY);
                i.executors.remove(executor::GRAPH_NAME);
                node(a, i)
            }),
        ],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the nodes, as `--embed-model-memory-bytes` gives it.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The memory of models of a node that does not take a static file of a few KiB.
#[cfg(target_os = "linux")]
const SMALL_MEMORY: u64 = 1024;
/// Bytes of each portion the tests send: several portions per file.
#[cfg(target_os = "linux")]
const PORTION: usize = 256;
/// Rows of the table of the test models: a file of a few KiB.
#[cfg(target_os = "linux")]
const ROWS: u64 = 512;
/// How long a node takes to make a copy and announce it.
#[cfg(target_os = "linux")]
const SETTLE: Duration = Duration::from_secs(60);

#[cfg(target_os = "linux")]
const LISTED: &str = teseladb_names::MODEL_STATIC_EN_1;
#[cfg(target_os = "linux")]
const BUILTIN: &str = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs, inference: NodeInference) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference,
        ..common::config(a.join.clone())
    }
}

/// A static model file named `name` with `license`; `salt` changes its weights and so its SHA-256.
#[cfg(target_os = "linux")]
fn static_file(name: &str, license: &str, salt: u8) -> Vec<u8> {
    static_file_with(name, license, salt, (TokenizerKind::WordPiece, 1))
}

/// [`static_file`] whose descriptor names `tokenizer` with its version.
#[cfg(target_os = "linux")]
fn static_file_with(
    name: &str,
    license: &str,
    salt: u8,
    tokenizer: (TokenizerKind, u32),
) -> Vec<u8> {
    let descriptor = Descriptor {
        name,
        version: 1,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: executor::STATIC_NAME,
        architecture: [Parameter { key: executor::PARAM_SCALE, value: ParamValue::Float(0.5) }]
            .into_iter()
            .chain(wordpiece_settings().parameters())
            .collect(),
        dimensions: 4,
        matryoshka_dimensions: vec![],
        tokenizer: tokenizer.0,
        tokenizer_version: tokenizer.1,
        max_tokens: 512,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license,
        origin: "test origin at revision 0",
    };
    let rows = usize::try_from(ROWS).unwrap();
    let embeddings: Vec<u8> = (0..rows * 4).map(|i| (i as u8).wrapping_add(salt)).collect();
    let weights = vec![1u8; rows];
    let vocab = build(&PIECES).unwrap();
    let tensors = [
        TensorData {
            name: executor::TENSOR_EMBEDDINGS,
            dtype: DType::I8,
            shape: &[ROWS, 4],
            bytes: &embeddings,
        },
        TensorData {
            name: executor::TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &[ROWS],
            bytes: &weights,
        },
        TensorData {
            name: executor::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[vocab.len() as u64],
            bytes: &vocab,
        },
        TensorData {
            name: executor::TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &[0],
            bytes: &[],
        },
    ];
    write_model(&descriptor, &[], &tensors).unwrap()
}

/// The pieces of the test models' vocabulary, each a row of the table.
#[cfg(target_os = "linux")]
const PIECES: [(&[u8], u32); 3] = [(b"[UNK]", 0), (b"gato", 1), (b"negro", 2)];

/// The settings of the BERT tokenizers of the list, with the first row as the unknown token.
#[cfg(target_os = "linux")]
fn wordpiece_settings() -> TokenizerSettings<'static> {
    TokenizerSettings::WordPiece {
        common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
        normalizer: BertNormalizer::BERT,
        continuation_prefix: "##",
        max_word_chars: 100,
    }
}

/// A model file of the executor `graph` whose descriptor gives `max_tokens`, for the limits checked before the graph.
#[cfg(target_os = "linux")]
fn graph_file_with(name: &str, max_tokens: u32) -> Vec<u8> {
    let descriptor = Descriptor {
        name,
        version: 1,
        level: Level::Encoder,
        kind: Kind::Embedding,
        executor: executor::GRAPH_NAME,
        architecture: vec![
            Parameter { key: executor::PARAM_INPUT_IDS, value: ParamValue::Text("input_ids") },
            Parameter {
                key: executor::PARAM_ATTENTION_MASK,
                value: ParamValue::Text("attention_mask"),
            },
            Parameter { key: executor::PARAM_OUTPUT, value: ParamValue::Text("last_hidden_state") },
            Parameter { key: executor::PARAM_PADDING_TOKEN, value: ParamValue::UInt(0) },
            Parameter {
                key: executor::PARAM_OPERATOR_SET,
                value: ParamValue::UInt(u64::from(executor::GRAPH_OPERATOR_SET)),
            },
            Parameter { key: executor::PARAM_MEMORY_BYTES, value: ParamValue::UInt(GRAPH_MEMORY) },
        ],
        dimensions: 2,
        matryoshka_dimensions: vec![],
        tokenizer: TokenizerKind::WordPiece,
        tokenizer_version: 1,
        max_tokens,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license: "Apache-2.0",
        origin: "test origin at revision 0",
    };
    let weight: Vec<u8> = [1.0f32, -2.0, 0.5, 4.0].iter().flat_map(|f| f.to_le_bytes()).collect();
    let tensors = [
        TensorData {
            name: executor::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[4],
            bytes: b"wxyz",
        },
        TensorData { name: "graph/0", dtype: DType::F32, shape: &[2, 2], bytes: &weight },
    ];
    write_model(&descriptor, b"an opaque graph section", &tensors).unwrap()
}

/// The SHA-256 of a model file: its closing digest, the one the catalog keeps.
#[cfg(target_os = "linux")]
fn sha(file: &[u8]) -> [u8; 32] {
    file[file.len() - 32..].try_into().unwrap()
}

#[cfg(target_os = "linux")]
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// What a node announces: the loadable row of the closed list with the SHA-256 of the test file, the built-in row
/// and `memory` bytes of memory of models.
#[cfg(target_os = "linux")]
fn listed_inference(memory: u64) -> NodeInference {
    let rows = [
        ListedModel {
            name: LISTED.to_owned(),
            version: 1,
            sha256: sha(&static_file(LISTED, "Apache-2.0", 0)),
            builtin: false,
        },
        ListedModel { name: BUILTIN.to_owned(), version: 1, sha256: BUILTIN_SHA, builtin: true },
    ];
    inference(&rows, memory)
}

#[cfg(target_os = "linux")]
const BUILTIN_SHA: [u8; 32] = [0x5C; 32];

#[cfg(target_os = "linux")]
fn builtin() -> ModelEntry {
    use teseladb_meta::embedding_models::{ModelKind, ModelLevel, ModelSource, ModelState};
    ModelEntry {
        name: BUILTIN.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: executor::STATIC_NAME.to_owned(),
        architecture: Vec::new(),
        sha256: BUILTIN_SHA,
        dimensions: 256,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: "MIT".to_owned(),
        origin: "origin@1".to_owned(),
        source: ModelSource::Builtin,
        state: ModelState::Ready,
        pinned_by: std::collections::BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

/// The memory a model file declares: its length with `static`, its descriptor's `memoryBytes` with `graph`, and its
/// length for a file the reader refuses, which the node refuses at its last portion.
#[cfg(target_os = "linux")]
fn declared_memory(file: &[u8]) -> u64 {
    let parsed = teseladb_embed::weights::model_file::ModelFile::parse(file).ok();
    let declared = parsed.as_ref().and_then(|p| {
        p.descriptor().parameter(executor::PARAM_MEMORY_BYTES).and_then(ParamValue::as_uint)
    });
    declared.unwrap_or(file.len() as u64)
}

/// The portion of `file` at `offset`, with what the first one carries.
#[cfg(target_os = "linux")]
fn portion(name: &str, file: &[u8], declared: [u8; 32], offset: usize, len: usize) -> Document {
    let end = (offset + len).min(file.len());
    Document::new()
        .with(LOAD_EMBEDDING_MODEL, name)
        .with("offset", Value::Int64(offset as i64))
        .with("totalBytes", Value::Int64(file.len() as i64))
        .with("sha256", Value::Binary { subtype: 0, bytes: declared.to_vec() })
        .with("memoryBytes", Value::Int64(declared_memory(file) as i64))
        .with("data", Value::Binary { subtype: 0, bytes: file[offset..end].to_vec() })
}

#[cfg(target_os = "linux")]
fn int(d: &Document, field: &str) -> i64 {
    match d.get(field) {
        Some(Value::Int64(v)) => *v,
        Some(Value::Int32(v)) => i64::from(*v),
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

#[cfg(target_os = "linux")]
fn text<'a>(d: &'a Document, field: &str) -> &'a str {
    match d.get(field) {
        Some(Value::String(s)) => s,
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

/// Sends `file` from `from` on, following `nextOffset`, and gives back the last answer.
#[cfg(target_os = "linux")]
fn send_from(c: &mut Client, name: &str, file: &[u8], declared: [u8; 32], from: usize) -> Document {
    let mut at = from;
    loop {
        let r = c.run(MODELS_DB, portion(name, file, declared, at, PORTION));
        if !common::ok(&r) {
            return r;
        }
        let next = usize::try_from(int(&r, "nextOffset")).unwrap();
        if next >= file.len() {
            return r;
        }
        at = next;
    }
}

/// Sends the whole file.
#[cfg(target_os = "linux")]
fn load(c: &mut Client, name: &str, file: &[u8]) -> Document {
    send_from(c, name, file, sha(file), 0)
}

#[cfg(target_os = "linux")]
fn list(c: &mut Client) -> Document {
    let r = c.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
    assert!(common::ok(&r), "{r:?}");
    r
}

/// The entry of model `name` in the list, if it is there.
#[cfg(target_os = "linux")]
fn model(c: &mut Client, name: &str) -> Option<Document> {
    let r = list(c);
    let Some(Value::Array(models)) = r.get("models") else { panic!("no models in {r:?}") };
    models.iter().find_map(|m| match m {
        Value::Document(d) if d.get("name") == Some(&Value::String(name.to_owned())) => {
            Some(d.clone())
        }
        _ => None,
    })
}

/// The loads in progress of the list.
#[cfg(target_os = "linux")]
fn loads(c: &mut Client) -> Vec<Document> {
    let r = list(c);
    let Some(Value::Array(loads)) = r.get("loads") else { panic!("no loads in {r:?}") };
    loads
        .iter()
        .map(|l| match l {
            Value::Document(d) => d.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn missing_on(m: &Document) -> Vec<i64> {
    match m.get("missingOn") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| match v {
                Value::Int64(n) => *n,
                Value::Int32(n) => i64::from(*n),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("missingOn: {other:?}"),
    }
}

#[cfg(target_os = "linux")]
fn refused(r: &Document, code: teseladb_wire::error::Code, words: &str) {
    assert!(!common::ok(r), "accepted: {r:?}");
    assert_eq!(r.get("code"), Some(&Value::Int32(code.code)), "{r:?}");
    let msg = text(r, "errmsg");
    assert!(msg.contains(words), "`{words}` in {msg}");
}

/// Waits until `f` holds, for [`SETTLE`] at most.
#[cfg(target_os = "linux")]
fn settle(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + SETTLE;
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The documents of a system collection of the weights.
#[cfg(target_os = "linux")]
fn count(c: &mut Client, coll: &str) -> i64 {
    let r = c.run(MODELS_DB, Document::new().with("count", coll));
    assert!(common::ok(&r), "{r:?}");
    int(&r, "n")
}

/// A data directory of its own for each node of a test, removed when the test ends.
#[cfg(target_os = "linux")]
fn dir(name: &str) -> common::DataDir {
    common::DataDir::new(&format!("embed-models-{name}"))
}

/// The copy of `file` in the data directory `dir`.
#[cfg(target_os = "linux")]
fn copy_of(dir: &Path, file: &[u8]) -> PathBuf {
    copy_path(dir, &sha(file))
}

#[cfg(target_os = "linux")]
fn a_model_goes_by_portions_resumes_and_is_checked_whole() {
    let d = dir("portions");
    let n = start_self("builtin", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    let file = static_file(LISTED, "Apache-2.0", 0);
    // A model of the list with another SHA-256 than the one the nodes carry: refused at its first portion.
    let other = static_file(LISTED, "Apache-2.0", 9);
    let r = c.run(MODELS_DB, portion(LISTED, &other, sha(&other), 0, PORTION));
    refused(&r, EMBEDDING_MODEL_REJECTED, "SHA-256");
    // A file over the limit of 4 GiB.
    let mut huge = portion(LISTED, &file, sha(&file), 0, PORTION);
    huge.insert("totalBytes", Value::Int64(5 << 30));
    refused(&c.run(MODELS_DB, huge), EMBEDDING_MODEL_REJECTED, "limit");
    // Half of it, then the list shows the load with what it received.
    let mut r = c.run(MODELS_DB, portion(LISTED, &file, sha(&file), 0, PORTION));
    assert!(common::ok(&r), "{r:?}");
    r = c.run(MODELS_DB, portion(LISTED, &file, sha(&file), PORTION, PORTION));
    assert_eq!(int(&r, "nextOffset"), 2 * PORTION as i64, "{r:?}");
    let l = loads(&mut c);
    assert_eq!(l.len(), 1, "{l:?}");
    assert_eq!(text(&l[0], "name"), LISTED);
    assert_eq!(int(&l[0], "receivedBytes"), 2 * PORTION as i64);
    assert_eq!(int(&l[0], "totalBytes"), file.len() as i64);
    // A repeated portion changes nothing.
    r = c.run(MODELS_DB, portion(LISTED, &file, sha(&file), PORTION, PORTION));
    assert_eq!(int(&r, "nextOffset"), 2 * PORTION as i64, "{r:?}");
    assert_eq!(int(&loads(&mut c)[0], "receivedBytes"), 2 * PORTION as i64);
    assert_eq!(count(&mut c, WEIGHTS_COLL), 2, "one document per portion");
    // An interrupted load starts again at 0 and the answer says where it goes on.
    r = c.run(MODELS_DB, portion(LISTED, &file, sha(&file), 0, PORTION));
    let next = usize::try_from(int(&r, "nextOffset")).unwrap();
    assert_eq!(next, 2 * PORTION);
    r = send_from(&mut c, LISTED, &file, sha(&file), next);
    assert!(common::ok(&r), "{r:?}");
    assert_eq!(int(&r, "nextOffset"), file.len() as i64);
    assert_eq!(text(&r, "state"), "REGISTERING");
    assert!(loads(&mut c).is_empty(), "the load has its entry");
    assert_eq!(count(&mut c, LOADS_COLL), 0);
    settle("the model READY", || {
        model(&mut c, LISTED).is_some_and(|m| m.get("state") == Some(&Value::from("READY")))
    });
    let m = model(&mut c, LISTED).unwrap();
    assert_eq!(int(&m, "memoryBytes"), file.len() as i64, "a static model declares its file");
    assert!(missing_on(&m).is_empty());
    assert_eq!(text(&m, "source"), "loaded");
    assert_eq!(text(&m, "sha256"), hex(&sha(&file)));
    assert_eq!(int(&m, "level"), 1);
    assert_eq!(std::fs::read(copy_of(&d.0, &file)).unwrap(), file, "the node's copy");
    assert!(d.0.join(COPIES_DIR).is_dir());
    // A portion after the end changes nothing either.
    r = c.run(MODELS_DB, portion(LISTED, &file, sha(&file), 0, PORTION));
    assert_eq!(int(&r, "nextOffset"), file.len() as i64, "{r:?}");
    // A model of the user's: a name taken by another file is refused, a file without a licence is refused at the end
    // (FR-091: the licence is the one whoever loads it declares), and a file whose SHA-256 is not the declared one too.
    let own = static_file("acme/one", "MIT", 1);
    assert!(common::ok(&load(&mut c, "acme/one", &own)));
    let taken = static_file("acme/one", "MIT", 2);
    refused(
        &c.run(MODELS_DB, portion("acme/one", &taken, sha(&taken), 0, PORTION)),
        EMBEDDING_MODEL_REJECTED,
        "name",
    );
    let closed = static_file("acme/closed", "", 3);
    refused(&load(&mut c, "acme/closed", &closed), EMBEDDING_MODEL_REJECTED, "licen");
    let wrong = static_file("acme/wrong", "MIT", 4);
    refused(
        &send_from(&mut c, "acme/wrong", &wrong, [7; 32], 0),
        EMBEDDING_MODEL_REJECTED,
        "SHA-256",
    );
    assert!(loads(&mut c).is_empty(), "a refused file leaves no load");
    let m = model(&mut c, BUILTIN).expect("the built-in model");
    assert_eq!(int(&m, "memoryBytes"), 0, "a built-in model is in the binary");
    // Drops: a model of the user's leaves with its copy, an unknown name and a built-in model are refused.
    settle("acme/one READY", || {
        model(&mut c, "acme/one").is_some_and(|m| m.get("state") == Some(&Value::from("READY")))
    });
    let r = c.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, "acme/one"));
    assert!(common::ok(&r), "{r:?}");
    settle("acme/one out of the catalog", || model(&mut c, "acme/one").is_none());
    settle("its copy deleted", || !copy_of(&d.0, &own).exists());
    refused(
        &c.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, "acme/none")),
        EMBEDDING_MODEL_NOT_FOUND,
        "acme/none",
    );
    refused(
        &c.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, BUILTIN)),
        ILLEGAL_OPERATION,
        "built-in",
    );
    n.stop();
}

#[cfg(target_os = "linux")]
fn a_load_without_portions_is_swept() {
    let n = start_self("swept", &[], None, &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    let file = static_file("acme/slow", "MIT", 5);
    let r = c.run(MODELS_DB, portion("acme/slow", &file, sha(&file), 0, PORTION));
    assert!(common::ok(&r), "{r:?}");
    settle("the load swept", || loads(&mut c).is_empty());
    assert_eq!(count(&mut c, WEIGHTS_COLL), 0, "its portions go with it");
    let r = c.run(MODELS_DB, portion("acme/slow", &file, sha(&file), PORTION, PORTION));
    refused(&r, BAD_VALUE, "offset 0");
    n.stop();
}

#[cfg(target_os = "linux")]
fn each_node_must_run_the_executor_and_fit_the_memory() {
    let one = start_self("one", &[], None, &[]);
    assert!(one.wait_ready(common::READY));
    let small = start_self("small", &[one.peer_addr().to_string()], None, &[]);
    assert!(small.wait_ready(common::READY));
    let mut c = Client::new(&one);
    settle("both nodes announced", || {
        let r = list(&mut c);
        r.get("nodes").is_some_and(|n| matches!(n, Value::Array(a) if a.len() == 2))
    });
    // The static file does not fit in the memory of models of the second node.
    let file = static_file("acme/big", "MIT", 6);
    refused(
        &c.run(MODELS_DB, portion("acme/big", &file, sha(&file), 0, PORTION)),
        EMBEDDING_MODEL_REJECTED,
        "memory",
    );
    small.stop();
    one.stop();
}

/// A graph model that passes the check is refused while some node does not run the executor `graph`.
#[cfg(target_os = "linux")]
fn a_graph_model_needs_its_executor_on_every_node() {
    let one = start_self("one", &[], None, &[]);
    assert!(one.wait_ready(common::READY));
    let other = start_self("no_graph", &[one.peer_addr().to_string()], None, &[]);
    assert!(other.wait_ready(common::READY));
    let mut c = Client::new(&one);
    settle("both nodes announced", || {
        let r = list(&mut c);
        r.get("nodes").is_some_and(|n| matches!(n, Value::Array(a) if a.len() == 2))
    });
    let g = graph_model::graph_file("acme/graph");
    refused(&load(&mut c, "acme/graph", &g), EMBEDDING_MODEL_REJECTED, "executor");
    assert!(model(&mut c, "acme/graph").is_none());
    other.stop();
    one.stop();
}

/// The last portion of a static model whose tokenizer, or its version, is not among those this node runs
/// (`node_versions::TOKENIZERS`) is refused as a file of an executor the node does not have, and the model does not
/// enter the catalog.
#[cfg(target_os = "linux")]
fn a_static_model_with_a_tokenizer_the_node_does_not_run_is_refused() {
    let one = start_self("one", &[], None, &[]);
    assert!(one.wait_ready(common::READY));
    let mut c = Client::new(&one);
    // A static file with a BPE tokenizer cannot be written at all (the model writer and reader refuse it, with
    // their own tests), so the case that reaches a node is a tokenizer version later than the one it runs.
    let later = teseladb_embed::tokenizer::WORDPIECE_VERSION + 1;
    let name = "acme/later";
    let file = static_file_with(name, "MIT", 9, (TokenizerKind::WordPiece, later));
    refused(&load(&mut c, name, &file), EMBEDDING_MODEL_REJECTED, "tokenizer");
    assert!(model(&mut c, name).is_none(), "{name} stays out of the catalog");
    // The node's own version passes (the other tests load WordPiece 1 too).
    let file = static_file_with("acme/own", "MIT", 9, (TokenizerKind::WordPiece, 1));
    assert!(common::ok(&load(&mut c, "acme/own", &file)));
    one.stop();
}

/// 026 T303 (FR-014, FR-091): a model of the user's own enters the catalog as `custom`, with a name outside the prefix
/// `teseladb/` and the licence whoever loads it declares, kept with its SHA-256; a name of the prefix outside the
/// closed list and a file over the limits of `contracts/encoder.md` are refused. Its indexes pin its SHA-256 and the
/// backup keeps it as any other model's (`embed_backup.rs`, whose model is one of the user's).
#[cfg(target_os = "linux")]
fn a_custom_model_enters_with_its_declared_licence_and_the_limits() {
    let n = start_self("one", &[], None, &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    let own = static_file("acme/licensed", "LicenseRef-Acme", 11);
    let r = load(&mut c, "acme/licensed", &own);
    assert!(common::ok(&r), "{r:?}");
    settle("acme/licensed READY", || {
        model(&mut c, "acme/licensed")
            .is_some_and(|m| m.get("state") == Some(&Value::from("READY")))
    });
    let m = model(&mut c, "acme/licensed").unwrap();
    assert_eq!(text(&m, "source"), "custom");
    assert_eq!(text(&m, "license"), "LicenseRef-Acme");
    assert_eq!(text(&m, "sha256"), hex(&sha(&own)));
    // Without a licence.
    let bare = static_file("acme/unlicensed", "", 12);
    refused(&load(&mut c, "acme/unlicensed", &bare), EMBEDDING_MODEL_REJECTED, "licen");
    assert!(model(&mut c, "acme/unlicensed").is_none());
    // A name of the prefix that is no row of the closed list.
    let reserved = static_file("teseladb/mine", "MIT", 13);
    refused(&load(&mut c, "teseladb/mine", &reserved), EMBEDDING_MODEL_REJECTED, "closed list");
    // Longer than the 8,192 tokens of a model of level 2: the writer refuses such a file, so the length of one it wrote
    // is changed in its descriptor and its closing SHA-256 made again.
    let mut long = graph_file_with("acme/long", executor::GRAPH_MAX_TOKENS - 1);
    let was = (executor::GRAPH_MAX_TOKENS - 1).to_le_bytes();
    let found: Vec<usize> =
        long.windows(4).enumerate().filter(|(_, w)| *w == was).map(|(i, _)| i).collect();
    assert_eq!(found.len(), 1, "the length is written once");
    long[found[0]..found[0] + 4].copy_from_slice(&(executor::GRAPH_MAX_TOKENS + 1).to_le_bytes());
    let body = long.len() - 32;
    let digest = teseladb_hash::sha256(&long[..body]);
    long[body..].copy_from_slice(&digest);
    refused(&load(&mut c, "acme/long", &long), EMBEDDING_MODEL_REJECTED, "8193 tokens");
    assert!(model(&mut c, "acme/long").is_none());
    n.stop();
}

#[cfg(target_os = "linux")]
fn a_model_is_ready_once_every_node_has_its_whole_copy() {
    let (d1, d2, d3, d4) = (dir("r1"), dir("r2"), dir("r3"), dir("r4"));
    let n1 = start_self("one", &[], Some(&d1.0), &[]);
    assert!(n1.wait_ready(common::READY));
    let seed = [n1.peer_addr().to_string()];
    let mut n2 = start_self("one", &seed, Some(&d2.0), &[]);
    assert!(n2.wait_ready(common::READY));
    let mut n3 = start_self("one", &seed, Some(&d3.0), &[]);
    assert!(n3.wait_ready(common::READY));
    let id3 = i64::try_from(n3.node_id().0).unwrap();
    let mut c = Client::new(&n1);
    // Each node announced its memory of models before the third goes down.
    settle("three nodes announced", || {
        list(&mut c).get("nodes").is_some_and(|n| matches!(n, Value::Array(a) if a.len() == 3))
    });
    // The third node is down: the model stays REGISTERING and names it in `missingOn`.
    n3.terminate();
    let file = static_file("acme/ready", "MIT", 7);
    let r = load(&mut c, "acme/ready", &file);
    assert_eq!(text(&r, "state"), "REGISTERING", "{r:?}");
    settle("the copies of the live nodes", || {
        model(&mut c, "acme/ready").is_some_and(|m| missing_on(&m) == [id3])
    });
    std::thread::sleep(Duration::from_secs(2));
    let m = model(&mut c, "acme/ready").unwrap();
    assert_eq!(text(&m, "state"), "REGISTERING", "not READY while a node lacks it: {m:?}");
    assert_eq!(missing_on(&m), [id3]);
    // Back, it makes its copy from the system collection and the model is READY.
    n3.restart().unwrap();
    assert!(n3.wait_ready(common::READY));
    settle("READY with every copy", || {
        model(&mut c, "acme/ready").is_some_and(|m| {
            m.get("state") == Some(&Value::from("READY")) && missing_on(&m).is_empty()
        })
    });
    assert_eq!(std::fs::read(copy_of(&d3.0, &file)).unwrap(), file);
    // A damaged copy and a missing one are made again at the start.
    n3.terminate();
    std::fs::write(copy_of(&d3.0, &file), b"not a model file").unwrap();
    n3.restart().unwrap();
    assert!(n3.wait_ready(common::READY));
    settle("the damaged copy made again", || {
        std::fs::read(copy_of(&d3.0, &file)).is_ok_and(|b| b == file)
    });
    n2.terminate();
    std::fs::remove_file(copy_of(&d2.0, &file)).unwrap();
    n2.restart().unwrap();
    assert!(n2.wait_ready(common::READY));
    settle("the missing copy made again", || {
        std::fs::read(copy_of(&d2.0, &file)).is_ok_and(|b| b == file)
    });
    // A node that joins makes its copy too.
    let n4 = start_self("one", &seed, Some(&d4.0), &[]);
    assert!(n4.wait_ready(common::READY));
    settle("the copy of the new node", || {
        std::fs::read(copy_of(&d4.0, &file)).is_ok_and(|b| b == file)
            && model(&mut c, "acme/ready").is_some_and(|m| missing_on(&m).is_empty())
    });
    // A model in REGISTERING is dropped too, and leaves once no node has it.
    n3.terminate();
    let pending = static_file("acme/pending", "MIT", 8);
    assert_eq!(text(&load(&mut c, "acme/pending", &pending), "state"), "REGISTERING");
    let r = c.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, "acme/pending"));
    assert!(common::ok(&r), "{r:?}");
    settle("acme/pending out of the catalog", || model(&mut c, "acme/pending").is_none());
    settle("its copies deleted", || {
        [&d1, &d2, &d4].iter().all(|d| !copy_of(&d.0, &pending).exists())
    });
    n4.stop();
    n3.stop();
    n2.stop();
    n1.stop();
}
