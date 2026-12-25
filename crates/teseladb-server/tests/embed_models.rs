//! 026 T083 (FR-014, FR-015): the routes of the models of the administration port against nodes in processes of their own.
//! A model file goes by portions with its offset, the SHA-256 and the length of the whole file; a repeated portion changes
//! nothing and an interrupted load goes on from the `nextOffset` of the answer; the last portion checks the whole file. The
//! cluster keeps the weights, and each node its own copy in its data directory under the file's SHA-256, made again when it is
//! missing or damaged; a model is `READY` only once every node has its whole copy.

#[cfg(target_os = "linux")]
#[path = "common/admin.rs"]
mod admin;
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
use std::time::Duration;

#[cfg(target_os = "linux")]
use admin::{Admin, PORTION, array, int, missing_on, ok, portion, refused, settle, sha, text};
#[cfg(target_os = "linux")]
use teseladb_bson::Value;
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
/// Rows of the table of the test models: a file of a few KiB.
#[cfg(target_os = "linux")]
const ROWS: u64 = 512;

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

/// The graph model file of `name` ([`graph_model::graph_file`]) written again with a descriptor that gives
/// `max_tokens`, for the limits checked before the graph.
#[cfg(target_os = "linux")]
fn graph_file_with(name: &str, max_tokens: u32) -> Vec<u8> {
    let file = graph_model::graph_file(name);
    let model = teseladb_embed::weights::model_file::ModelFile::parse(&file).unwrap();
    let descriptor = Descriptor { max_tokens, ..model.descriptor().clone() };
    let shapes: Vec<Vec<u64>> = model.tensors().iter().map(|t| t.shape().dims().to_vec()).collect();
    let tensors: Vec<TensorData<'_>> = model
        .tensors()
        .iter()
        .zip(&shapes)
        .map(|(t, shape)| TensorData { name: t.name(), dtype: t.dtype(), shape, bytes: t.bytes() })
        .collect();
    write_model(&descriptor, model.graph(), &tensors).unwrap()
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
    let c = Admin::of(n.admin_addr());
    let file = static_file(LISTED, "Apache-2.0", 0);
    // A model of the list with another SHA-256 than the one the nodes carry: refused at its first portion.
    let other = static_file(LISTED, "Apache-2.0", 9);
    let r = c.load_portion(&portion(LISTED, &other, sha(&other), 0, PORTION));
    refused(&r, "SHA-256");
    // A file over the limit of 4 GiB.
    let mut huge = portion(LISTED, &file, sha(&file), 0, PORTION);
    huge.insert("totalBytes", Value::Int64(5 << 30));
    refused(&c.load_portion(&huge), "limit");
    // Half of it, then the list shows the load with what it received.
    let mut r = c.load_portion(&portion(LISTED, &file, sha(&file), 0, PORTION));
    assert!(ok(&r), "{r:?}");
    r = c.load_portion(&portion(LISTED, &file, sha(&file), PORTION, PORTION));
    assert_eq!(int(&r, "nextOffset"), 2 * PORTION as i64, "{r:?}");
    let l = array(&c.list(), "loads");
    assert_eq!(l.len(), 1, "{l:?}");
    assert_eq!(text(&l[0], "name"), LISTED);
    assert_eq!(int(&l[0], "receivedBytes"), 2 * PORTION as i64);
    assert_eq!(int(&l[0], "totalBytes"), file.len() as i64);
    // A repeated portion changes nothing.
    r = c.load_portion(&portion(LISTED, &file, sha(&file), PORTION, PORTION));
    assert_eq!(int(&r, "nextOffset"), 2 * PORTION as i64, "{r:?}");
    assert_eq!(int(&array(&c.list(), "loads")[0], "receivedBytes"), 2 * PORTION as i64);
    // An interrupted load starts again at 0 and the answer says where it goes on.
    r = c.load_portion(&portion(LISTED, &file, sha(&file), 0, PORTION));
    let next = usize::try_from(int(&r, "nextOffset")).unwrap();
    assert_eq!(next, 2 * PORTION);
    r = c.send_from(LISTED, &file, sha(&file), next);
    assert!(ok(&r), "{r:?}");
    assert_eq!(int(&r, "nextOffset"), file.len() as i64);
    assert_eq!(text(&r, "state"), "REGISTERING");
    assert!(array(&c.list(), "loads").is_empty(), "the load has its entry");
    settle("the model READY", || {
        c.model(LISTED).is_some_and(|m| m.get("state") == Some(&Value::from("READY")))
    });
    let m = c.model(LISTED).unwrap();
    assert_eq!(int(&m, "memoryBytes"), file.len() as i64, "a static model declares its file");
    assert!(missing_on(&m).is_empty());
    assert_eq!(text(&m, "source"), "loaded");
    assert_eq!(text(&m, "sha256"), hex(&sha(&file)));
    assert_eq!(int(&m, "level"), 1);
    assert_eq!(std::fs::read(copy_of(&d.0, &file)).unwrap(), file, "the node's copy");
    assert!(d.0.join(COPIES_DIR).is_dir());
    // A portion after the end changes nothing either.
    r = c.load_portion(&portion(LISTED, &file, sha(&file), 0, PORTION));
    assert_eq!(int(&r, "nextOffset"), file.len() as i64, "{r:?}");
    // A model of the user's: a name taken by another file is refused, a file without a licence is refused at the end
    // (FR-091: the licence is the one whoever loads it declares), and a file whose SHA-256 is not the declared one too.
    let own = static_file("acme/one", "MIT", 1);
    assert!(ok(&c.send("acme/one", &own)));
    let taken = static_file("acme/one", "MIT", 2);
    refused(&c.load_portion(&portion("acme/one", &taken, sha(&taken), 0, PORTION)), "name");
    let closed = static_file("acme/closed", "", 3);
    refused(&c.send("acme/closed", &closed), "licen");
    let wrong = static_file("acme/wrong", "MIT", 4);
    refused(&c.send_from("acme/wrong", &wrong, [7; 32], 0), "SHA-256");
    assert!(array(&c.list(), "loads").is_empty(), "a refused file leaves no load");
    let m = c.model(BUILTIN).expect("the built-in model");
    assert_eq!(int(&m, "memoryBytes"), 0, "a built-in model is in the binary");
    // Drops: a model of the user's leaves with its copy, an unknown name and a built-in model are refused.
    settle("acme/one READY", || {
        c.model("acme/one").is_some_and(|m| m.get("state") == Some(&Value::from("READY")))
    });
    let r = c.drop_model("acme/one");
    assert!(ok(&r), "{r:?}");
    settle("acme/one out of the catalog", || c.model("acme/one").is_none());
    settle("its copy deleted", || !copy_of(&d.0, &own).exists());
    refused(&c.drop_model("acme/none"), "acme/none");
    refused(&c.drop_model(BUILTIN), "built-in");
    n.stop();
}

#[cfg(target_os = "linux")]
fn a_load_without_portions_is_swept() {
    let n = start_self("swept", &[], None, &[]);
    assert!(n.wait_ready(common::READY));
    let c = Admin::of(n.admin_addr());
    let file = static_file("acme/slow", "MIT", 5);
    let r = c.load_portion(&portion("acme/slow", &file, sha(&file), 0, PORTION));
    assert!(ok(&r), "{r:?}");
    settle("the load swept", || array(&c.list(), "loads").is_empty());
    let r = c.load_portion(&portion("acme/slow", &file, sha(&file), PORTION, PORTION));
    refused(&r, "offset 0");
    n.stop();
}

#[cfg(target_os = "linux")]
fn each_node_must_run_the_executor_and_fit_the_memory() {
    let one = start_self("one", &[], None, &[]);
    assert!(one.wait_ready(common::READY));
    let small = start_self("small", &[one.peer_addr().to_string()], None, &[]);
    assert!(small.wait_ready(common::READY));
    let c = Admin::of(one.admin_addr());
    settle("both nodes announced", || {
        let r = c.list();
        r.get("nodes").is_some_and(|n| matches!(n, Value::Array(a) if a.len() == 2))
    });
    // The static file does not fit in the memory of models of the second node.
    let file = static_file("acme/big", "MIT", 6);
    refused(&c.load_portion(&portion("acme/big", &file, sha(&file), 0, PORTION)), "memory");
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
    let c = Admin::of(one.admin_addr());
    settle("both nodes announced", || {
        let r = c.list();
        r.get("nodes").is_some_and(|n| matches!(n, Value::Array(a) if a.len() == 2))
    });
    let g = graph_model::graph_file("acme/graph");
    refused(&c.send("acme/graph", &g), "executor");
    assert!(c.model("acme/graph").is_none());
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
    let c = Admin::of(one.admin_addr());
    // A static file with a BPE tokenizer cannot be written at all (the model writer and reader refuse it, with
    // their own tests), so the case that reaches a node is a tokenizer version later than the one it runs.
    let later = teseladb_embed::tokenizer::WORDPIECE_VERSION + 1;
    let name = "acme/later";
    let file = static_file_with(name, "MIT", 9, (TokenizerKind::WordPiece, later));
    refused(&c.send(name, &file), "tokenizer");
    assert!(c.model(name).is_none(), "{name} stays out of the catalog");
    // The node's own version passes (the other tests load WordPiece 1 too).
    let file = static_file_with("acme/own", "MIT", 9, (TokenizerKind::WordPiece, 1));
    assert!(ok(&c.send("acme/own", &file)));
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
    let c = Admin::of(n.admin_addr());
    let own = static_file("acme/licensed", "LicenseRef-Acme", 11);
    let r = c.send("acme/licensed", &own);
    assert!(ok(&r), "{r:?}");
    settle("acme/licensed READY", || {
        c.model("acme/licensed").is_some_and(|m| m.get("state") == Some(&Value::from("READY")))
    });
    let m = c.model("acme/licensed").unwrap();
    assert_eq!(text(&m, "source"), "custom");
    assert_eq!(text(&m, "license"), "LicenseRef-Acme");
    assert_eq!(text(&m, "sha256"), hex(&sha(&own)));
    // Without a licence.
    let bare = static_file("acme/unlicensed", "", 12);
    refused(&c.send("acme/unlicensed", &bare), "licen");
    assert!(c.model("acme/unlicensed").is_none());
    // A name of the prefix that is no row of the closed list.
    let reserved = static_file("teseladb/mine", "MIT", 13);
    refused(&c.send("teseladb/mine", &reserved), "closed list");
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
    refused(&c.send("acme/long", &long), "8193 tokens");
    assert!(c.model("acme/long").is_none());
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
    let c = Admin::of(n1.admin_addr());
    // Each node announced its memory of models before the third goes down.
    settle("three nodes announced", || {
        c.list().get("nodes").is_some_and(|n| matches!(n, Value::Array(a) if a.len() == 3))
    });
    // The third node is down: the model stays REGISTERING and names it in `missingOn`.
    n3.terminate();
    let file = static_file("acme/ready", "MIT", 7);
    let r = c.send("acme/ready", &file);
    assert_eq!(text(&r, "state"), "REGISTERING", "{r:?}");
    settle("the copies of the live nodes", || {
        c.model("acme/ready").is_some_and(|m| missing_on(&m) == [id3])
    });
    std::thread::sleep(Duration::from_secs(2));
    let m = c.model("acme/ready").unwrap();
    assert_eq!(text(&m, "state"), "REGISTERING", "not READY while a node lacks it: {m:?}");
    assert_eq!(missing_on(&m), [id3]);
    // Back, it makes its copy from the system collection and the model is READY.
    n3.restart().unwrap();
    assert!(n3.wait_ready(common::READY));
    settle("READY with every copy", || {
        c.model("acme/ready").is_some_and(|m| {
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
            && c.model("acme/ready").is_some_and(|m| missing_on(&m).is_empty())
    });
    // A model in REGISTERING is dropped too, and leaves once no node has it.
    n3.terminate();
    let pending = static_file("acme/pending", "MIT", 8);
    assert_eq!(text(&c.send("acme/pending", &pending), "state"), "REGISTERING");
    let r = c.drop_model("acme/pending");
    assert!(ok(&r), "{r:?}");
    settle("acme/pending out of the catalog", || c.model("acme/pending").is_none());
    settle("its copies deleted", || {
        [&d1, &d2, &d4].iter().all(|d| !copy_of(&d.0, &pending).exists())
    });
    n4.stop();
    n3.stop();
    n2.stop();
    n1.stop();
}
