//! 026 T312 (FR-014, FR-118, FR-120, FR-121, SC-022): the load of a model of the executor `graph` against nodes in
//! processes of their own, with a small model the importer writes from a graph of the format.
//!
//! - The node checks the whole file and prepares it out of the reactors: the check and the preparation refuse to run
//!   on a reactor's thread, so a model that gets to `READY` was checked and prepared in the pool of blocking calls.
//! - A file that does not pass the check is refused with its reason before its catalog entry exists, and so is a model
//!   that takes more than the bound of its descriptor once prepared.
//! - The memory a model declares is checked against every node before the first portion is taken.
//! - One prepared model per process, which eight inference threads share without a copy of the weights; its memory is
//!   locked and counted in `--embed-model-memory-bytes`, and `/metrics` gives its time of preparation and its bytes.
//! - A node whose operator set is earlier than the model's keeps the model from `READY` and is refused when it joins,
//!   and a node that joins prepares the model before it announces its copy.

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
use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::graph_model::{GraphModel, graph_weights};
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::input::{Role, TextTokenizer, WithSpecialTokens};
#[cfg(target_os = "linux")]
use teseladb_embed::encoder::job::{EmbedRequest, Embedding, Encoder, TextOutput, ThreadMemory};
#[cfg(target_os = "linux")]
use teseladb_embed::executor::{self, GRAPH_NAME, GRAPH_OPERATOR_SET};
#[cfg(target_os = "linux")]
use teseladb_embed::tokenizer::stream::Scratch;
#[cfg(target_os = "linux")]
use teseladb_embed::weights::descriptor::{Descriptor, ParamValue};
#[cfg(target_os = "linux")]
use teseladb_embed::weights::model_file::ModelFile;
#[cfg(target_os = "linux")]
use teseladb_embed::weights::model_writer::{TensorData, write_model};
#[cfg(target_os = "linux")]
use teseladb_infer::exec::{
    Budget, KernelContext, KernelDef, KernelError, KernelInfo, KernelRegistry, NoDeadline,
    NotCancelled, OpKernel, Sequential,
};
#[cfg(target_os = "linux")]
use teseladb_infer::tensor::{TensorError, TensorShape};
#[cfg(target_os = "linux")]
use teseladb_meta::embedding_models::NodeInference;
#[cfg(target_os = "linux")]
use teseladb_server::admin_http::{Method, request};
#[cfg(target_os = "linux")]
use teseladb_server::embed_prepare::{self, ModelBytes, NodeCpu};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node_versions::inference;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, spawn_self, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::commands::embedding_models::{
    LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, MODELS_DB, WEIGHTS_COLL,
};
#[cfg(target_os = "linux")]
use teseladb_wire::error::EMBEDDING_MODEL_REJECTED;

#[cfg(target_os = "linux")]
use common::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_graph_model_is_checked_and_prepared_off_the_reactors",
                a_graph_model_is_checked_and_prepared_off_the_reactors,
            ),
            (
                "the_declared_memory_is_checked_on_every_node_before_the_first_portion",
                the_declared_memory_is_checked_on_every_node_before_the_first_portion,
            ),
            (
                "an_earlier_operator_set_keeps_the_model_from_ready_and_the_node_out",
                an_earlier_operator_set_keeps_the_model_from_ready_and_the_node_out,
            ),
            (
                "a_joining_node_prepares_the_model_before_it_announces_it",
                a_joining_node_prepares_the_model_before_it_announces_it,
            ),
            (
                "one_prepared_model_serves_eight_inference_threads",
                one_prepared_model_serves_eight_inference_threads,
            ),
            (
                "the_packed_weights_of_a_prepared_model_are_locked_and_counted",
                the_packed_weights_of_a_prepared_model_are_locked_and_counted,
            ),
            (
                "the_second_level_cache_the_node_read_reaches_the_kernels",
                the_second_level_cache_the_node_read_reaches_the_kernels,
            ),
        ],
        &[
            ("one", |a| config(a, MEMORY)),
            ("small", |a| config(a, SMALL_MEMORY)),
            ("older", |a| older(config(a, MEMORY))),
        ],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the nodes.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The memory of models of a node the graph model does not fit in.
#[cfg(target_os = "linux")]
const SMALL_MEMORY: u64 = 64;
/// The bound of memory of the model that takes more once prepared.
#[cfg(target_os = "linux")]
const TIGHT_BOUND: u64 = 64;
/// The name of the test model.
#[cfg(target_os = "linux")]
const MODEL: &str = "acme/graph";
/// Bytes of each portion of a load.
#[cfg(target_os = "linux")]
const PORTION: usize = 1024;
/// How long a node takes to make its copy, prepare it and announce it.
#[cfg(target_os = "linux")]
const SETTLE: Duration = Duration::from_secs(60);
/// The file in a node's data directory that makes the recipe `one` announce the operator set before the binary's.
#[cfg(target_os = "linux")]
const OLDER_FLAG: &str = "announce-older-operator-set";
/// The memory of one inference thread of the in-process test.
#[cfg(target_os = "linux")]
const THREAD_BYTES: usize = 16 << 20;
/// The inference threads that share one prepared model.
#[cfg(target_os = "linux")]
const THREADS: usize = 8;

/// A node with one core, its data directory and `memory` bytes of memory of models; with [`OLDER_FLAG`] in the
/// directory it announces the operator set before the binary's.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs, memory: u64) -> NodeConfig {
    let cfg = NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference: inference(&[], memory),
        ..common::config(a.join.clone())
    };
    match &a.dir {
        Some(d) if d.join(OLDER_FLAG).exists() => older(cfg),
        _ => cfg,
    }
}

/// `cfg` announcing the executor `graph` with the operator set before the binary's.
#[cfg(target_os = "linux")]
fn older(cfg: NodeConfig) -> NodeConfig {
    let mut i: NodeInference = cfg.inference.clone();
    i.executors.insert(GRAPH_NAME.to_owned(), GRAPH_OPERATOR_SET - 1);
    NodeConfig { inference: i, ..cfg }
}

/// The same tokens as the node's encoder reads them.
#[cfg(target_os = "linux")]
struct Bytes;

#[cfg(target_os = "linux")]
impl TextTokenizer for Bytes {
    fn encode(&self, text: &str, max_tokens: usize, _: &mut Scratch, out: &mut Vec<u32>) -> bool {
        out.extend(text.bytes().take(max_tokens).map(|b| 4 + u32::from(b) % 90));
        text.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[], &[])
    }
}

/// `file` written again with the parameter `key` of its descriptor set to `value`.
#[cfg(target_os = "linux")]
fn with_parameter(file: &[u8], key: &str, value: ParamValue<'static>) -> Vec<u8> {
    let m = ModelFile::parse(file).expect("a model file");
    let mut d: Descriptor<'_> = m.descriptor().clone();
    for p in &mut d.architecture {
        if p.key == key {
            p.value = value;
        }
    }
    let tensors: Vec<TensorData<'_>> = m
        .tensors()
        .iter()
        .map(|t| TensorData {
            name: t.name(),
            dtype: t.dtype(),
            shape: t.shape().dims(),
            bytes: t.bytes(),
        })
        .collect();
    write_model(&d, m.graph(), &tensors).expect("the file written again")
}

/// The SHA-256 of a model file: its closing digest.
#[cfg(target_os = "linux")]
fn sha(file: &[u8]) -> [u8; 32] {
    file[file.len() - 32..].try_into().unwrap()
}

/// The memory the descriptor of `file` declares.
#[cfg(target_os = "linux")]
fn declared(file: &[u8]) -> u64 {
    let m = ModelFile::parse(file).unwrap();
    m.descriptor().parameter(executor::PARAM_MEMORY_BYTES).and_then(ParamValue::as_uint).unwrap()
}

/// Sends `file` by portions under `name`, and gives back the last answer or the first refusal.
#[cfg(target_os = "linux")]
fn load(c: &mut Client, name: &str, file: &[u8]) -> Document {
    let mut at = 0;
    loop {
        let end = (at + PORTION).min(file.len());
        let portion = Document::new()
            .with(LOAD_EMBEDDING_MODEL, name)
            .with("offset", Value::Int64(at as i64))
            .with("totalBytes", Value::Int64(file.len() as i64))
            .with("sha256", Value::Binary { subtype: 0, bytes: sha(file).to_vec() })
            .with("memoryBytes", Value::Int64(declared(file) as i64))
            .with("data", Value::Binary { subtype: 0, bytes: file[at..end].to_vec() });
        let r = c.run(MODELS_DB, portion);
        if !common::ok(&r) || end >= file.len() {
            return r;
        }
        at = end;
    }
}

#[cfg(target_os = "linux")]
fn list(c: &mut Client) -> Document {
    let r = c.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
    assert!(common::ok(&r), "{r:?}");
    r
}

#[cfg(target_os = "linux")]
fn array(d: &Document, field: &str) -> Vec<Document> {
    match d.get(field) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            })
            .collect(),
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

#[cfg(target_os = "linux")]
fn int(d: &Document, field: &str) -> i64 {
    match d.get(field) {
        Some(Value::Int64(v)) => *v,
        Some(Value::Int32(v)) => i64::from(*v),
        other => panic!("{field}: {other:?} in {d:?}"),
    }
}

/// The entry of model `name` in the list, if it is there.
#[cfg(target_os = "linux")]
fn model(c: &mut Client, name: &str) -> Option<Document> {
    array(&list(c), "models").into_iter().find(|m| m.get("name") == Some(&Value::from(name)))
}

#[cfg(target_os = "linux")]
fn state(c: &mut Client) -> Option<String> {
    model(c, MODEL).and_then(|m| match m.get("state") {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    })
}

#[cfg(target_os = "linux")]
fn missing_on(c: &mut Client) -> Vec<i64> {
    let m = model(c, MODEL).expect("the model");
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

/// The memory of models node `id` announces it has left.
#[cfg(target_os = "linux")]
fn free_memory(c: &mut Client, id: u64) -> Option<i64> {
    array(&list(c), "nodes")
        .into_iter()
        .find(|n| int(n, "nodeId") == id as i64)
        .map(|n| int(&n, "freeModelMemoryBytes"))
}

#[cfg(target_os = "linux")]
fn refused(r: &Document, words: &str) {
    assert!(!common::ok(r), "accepted: {r:?}");
    assert_eq!(r.get("code"), Some(&Value::Int32(EMBEDDING_MODEL_REJECTED.code)), "{r:?}");
    let msg = match r.get("errmsg") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("errmsg: {other:?}"),
    };
    assert!(msg.contains(words), "`{words}` in {msg}");
}

#[cfg(target_os = "linux")]
fn settle(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + SETTLE;
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The value of the series `name` of model [`MODEL`] in node `n`'s `/metrics`, if it is there.
#[cfg(target_os = "linux")]
fn model_series(n: &NodeProc, name: &str) -> Option<f64> {
    let text = metrics(n);
    let start = format!("{name}{{model=\"{MODEL}\"}} ");
    text.lines().find_map(|l| l.strip_prefix(&start)?.parse::<f64>().ok())
}

/// The value of the series `name`, without labels, in node `n`'s `/metrics`.
#[cfg(target_os = "linux")]
fn series(n: &NodeProc, name: &str) -> Option<f64> {
    let start = format!("{name} ");
    metrics(n).lines().find_map(|l| l.strip_prefix(&start)?.parse::<f64>().ok())
}

#[cfg(target_os = "linux")]
fn metrics(n: &NodeProc) -> String {
    let at = n.admin_addr().expect("an administration port").to_string();
    let (code, body) = request(&at, Method::Get, "/metrics", b"").expect("/metrics");
    assert_eq!(code, 200);
    String::from_utf8(body).expect("text")
}

/// The bytes the process `pid` keeps locked in memory (`VmLck` of `/proc/<pid>/status`).
#[cfg(target_os = "linux")]
fn locked_bytes(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).expect("the status");
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmLck:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .map_or(0, |kib| kib * 1024)
}

#[cfg(target_os = "linux")]
fn data_dir(name: &str) -> common::DataDir {
    common::DataDir::new(&format!("embed-graph-{name}"))
}

#[cfg(target_os = "linux")]
fn a_graph_model_is_checked_and_prepared_off_the_reactors() {
    let d = data_dir("one");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    let file = graph_model::graph_file(MODEL);
    // A file whose descriptor names an output the graph does not have fails the check of its interface, and leaves
    // neither an entry nor a load.
    let wrong = with_parameter(&file, executor::PARAM_OUTPUT, ParamValue::Text("no_such_output"));
    refused(&load(&mut c, MODEL, &wrong), "no_such_output");
    assert!(model(&mut c, MODEL).is_none(), "a refused file has no entry");
    assert!(array(&list(&mut c), "loads").is_empty(), "nor a load");
    // A model whose descriptor bounds its memory below what it takes once prepared.
    let tight = with_parameter(&file, executor::PARAM_MEMORY_BYTES, ParamValue::UInt(TIGHT_BOUND));
    refused(&load(&mut c, MODEL, &tight), &format!("bounds it to {TIGHT_BOUND}"));
    assert!(model(&mut c, MODEL).is_none());
    // The model itself: checked and prepared out of the reactors (both refuse to run on one), then READY.
    let r = load(&mut c, MODEL, &file);
    assert!(common::ok(&r), "{r:?}");
    settle("the model READY", || state(&mut c).as_deref() == Some("READY"));
    let m = model(&mut c, MODEL).unwrap();
    assert_eq!(int(&m, "memoryBytes"), declared(&file) as i64, "a graph model declares its bound");
    // Its time of preparation and its bytes, within the bound, counted in the memory of models.
    let seconds =
        model_series(&n, "teseladb_embed_model_prepare_seconds").expect("prepare seconds");
    assert!(seconds >= 0.0);
    let prepared = model_series(&n, "teseladb_embed_model_prepared_bytes").expect("prepared bytes");
    assert!(prepared > 0.0 && prepared <= declared(&file) as f64, "{prepared}");
    let free = free_memory(&mut c, n.node_id().0).expect("the node's memory of models");
    assert_eq!(
        free,
        MEMORY as i64 - prepared as i64,
        "the prepared model counts in the memory of models"
    );
    assert_eq!(series(&n, "teseladb_embed_model_bytes"), Some(prepared));
    // The copy the prepared model reads is locked.
    assert!(locked_bytes(n.pid()) >= file.len() as u64, "the copy is locked");
    n.stop();
}

#[cfg(target_os = "linux")]
fn the_declared_memory_is_checked_on_every_node_before_the_first_portion() {
    let one = start_self("one", &[], None, &[]);
    assert!(one.wait_ready(common::READY));
    let small = start_self("small", &[one.peer_addr().to_string()], None, &[]);
    assert!(small.wait_ready(common::READY));
    let mut c = Client::new(&one);
    settle("both nodes announced", || array(&list(&mut c), "nodes").len() == 2);
    let file = graph_model::graph_file(MODEL);
    assert!(declared(&file) > SMALL_MEMORY);
    refused(&load(&mut c, MODEL, &file), "memory");
    let r = c.run(MODELS_DB, Document::new().with("count", WEIGHTS_COLL));
    assert_eq!(int(&r, "n"), 0, "the first portion was not taken");
    assert!(model(&mut c, MODEL).is_none());
    small.stop();
    one.stop();
}

#[cfg(target_os = "linux")]
fn an_earlier_operator_set_keeps_the_model_from_ready_and_the_node_out() {
    let (d1, d2, d3) = (data_dir("set1"), data_dir("set2"), data_dir("set3"));
    let n1 = start_self("one", &[], Some(&d1.0), &[]);
    assert!(n1.wait_ready(common::READY));
    let seed = [n1.peer_addr().to_string()];
    let n3 = start_self("one", &seed, Some(&d3.0), &[]);
    assert!(n3.wait_ready(common::READY));
    let mut n2 = start_self("one", &seed, Some(&d2.0), &[]);
    assert!(n2.wait_ready(common::READY));
    let mut c = Client::new(&n1);
    settle("three nodes announced", || array(&list(&mut c), "nodes").len() == 3);
    // One node goes down, two keep Group 0's majority, and the model enters while it is away.
    n2.terminate();
    let file = graph_model::graph_file(MODEL);
    let r = load(&mut c, MODEL, &file);
    assert!(common::ok(&r), "{r:?}");
    assert_eq!(state(&mut c).as_deref(), Some("REGISTERING"));
    // It comes back announcing the operator set before the model's: the model does not reach READY.
    std::fs::write(d2.0.join(OLDER_FLAG), b"").unwrap();
    n2.restart().unwrap();
    assert!(n2.wait_ready(common::READY));
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        state(&mut c).as_deref(),
        Some("REGISTERING"),
        "a node runs an earlier operator set"
    );
    // With this binary's operator set it does.
    n2.terminate();
    std::fs::remove_file(d2.0.join(OLDER_FLAG)).unwrap();
    n2.restart().unwrap();
    assert!(n2.wait_ready(common::READY));
    settle("the model READY", || state(&mut c).as_deref() == Some("READY"));
    // A node of the earlier operator set does not join a cluster whose loaded model needs the later one.
    let began = Instant::now();
    let e = match spawn_self("older", &seed, None, &[]) {
        Ok(n) => {
            n.stop();
            panic!("the node of the earlier operator set joined");
        }
        Err(e) => e.to_string(),
    };
    assert!(began.elapsed() < Duration::from_secs(20), "it asked again: {e}");
    let wanted = format!("the executor {GRAPH_NAME} with operator set {GRAPH_OPERATOR_SET}");
    assert!(e.contains(&wanted), "{e}");
    n2.stop();
    n3.stop();
    n1.stop();
}

#[cfg(target_os = "linux")]
fn a_joining_node_prepares_the_model_before_it_announces_it() {
    let (d1, d2) = (data_dir("join1"), data_dir("join2"));
    let n1 = start_self("one", &[], Some(&d1.0), &[]);
    assert!(n1.wait_ready(common::READY));
    let mut c = Client::new(&n1);
    let file = graph_model::graph_file(MODEL);
    assert!(common::ok(&load(&mut c, MODEL, &file)));
    settle("the model READY", || state(&mut c).as_deref() == Some("READY"));
    let n2 = start_self("one", &[n1.peer_addr().to_string()], Some(&d2.0), &[]);
    assert!(n2.wait_ready(common::READY));
    let id2 = n2.node_id().0 as i64;
    settle("the new node announced", || array(&list(&mut c), "nodes").len() == 2);
    // From the moment it announces its copy, the node has the model prepared.
    settle("the copy of the new node", || !missing_on(&mut c).contains(&id2));
    let prepared = model_series(&n2, "teseladb_embed_model_prepared_bytes");
    assert!(prepared.is_some_and(|b| b > 0.0), "announced before it was prepared: {prepared:?}");
    assert!(Path::new(&d2.0).join(teseladb_server::embed_models::COPIES_DIR).is_dir());
    n2.stop();
    n1.stop();
}

/// The texts of a job.
#[cfg(target_os = "linux")]
const TEXTS: [&str; 3] = ["gato negro", "perro", "un texto algo más largo que los otros"];

#[cfg(target_os = "linux")]
fn embed_texts(prepared: &embed_prepare::PreparedGraph) -> Vec<TextOutput> {
    let tokenizer = WithSpecialTokens { tokenizer: Bytes, before: vec![1], after: vec![2] };
    let request = EmbedRequest { texts: &TEXTS, role: Role::Document, dimensions: None };
    prepared.with_model(|m| {
        let mut thread = ThreadMemory::new(THREAD_BYTES);
        let mut budget = Budget::new(&NoDeadline, &NotCancelled);
        let out =
            Encoder::new(m, &tokenizer, &Sequential, 0).run(&mut thread, &request, &mut budget);
        assert!(thread.arena().is_idle(), "the job gives its memory back");
        out.expect("the job")
    })
}

/// The cases that prepare a model in this process run one at a time: the memory the process locks is theirs.
#[cfg(target_os = "linux")]
static PREPARING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// In this process: the model is prepared once, and eight threads run jobs on that one copy.
#[cfg(target_os = "linux")]
fn one_prepared_model_serves_eight_inference_threads() {
    let _alone = PREPARING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = graph_model::graph_file(MODEL);
    let cpu = teseladb_infer_ops::cpu::detected_cpu();
    let first = embed_prepare::prepare(ModelBytes::Heap(file.clone()), cpu).expect("prepared");
    let again = embed_prepare::prepare(ModelBytes::Heap(file.clone()), cpu).expect("prepared");
    assert!(Arc::ptr_eq(&first, &again), "one prepared model per process");
    let found = embed_prepare::prepared(&sha(&file)).expect("found by its SHA-256");
    assert!(Arc::ptr_eq(&first, &found));
    assert!(first.prepared_bytes() > 0 && first.prepared_bytes() <= declared(&file));
    let alone = embed_texts(&first);
    assert!(alone.iter().all(|t| t.result.is_ok()), "{alone:?}");
    let threads: Vec<_> = (0..THREADS)
        .map(|_| {
            let shared = Arc::clone(&first);
            std::thread::spawn(move || embed_texts(&shared))
        })
        .collect();
    for t in threads {
        assert_eq!(
            t.join().expect("an inference thread"),
            alone,
            "the same vectors on every thread"
        );
    }
    assert_eq!(Arc::strong_count(&first), 3, "no thread kept a copy");
    drop((first, again, found));
    assert!(embed_prepare::prepared(&sha(&file)).is_none(), "gone with its last holder");
}

/// In this process: the memory of the prepared model outside the copy (the weights its kernels packed and the
/// constants it copied) is locked as the copy's pages are, and it is within the bytes that count in
/// `--embed-model-memory-bytes`; it is unlocked when the model goes.
#[cfg(target_os = "linux")]
fn the_packed_weights_of_a_prepared_model_are_locked_and_counted() {
    let _alone = PREPARING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = graph_model::graph_file("acme/locked");
    let cpu = teseladb_infer_ops::cpu::detected_cpu();
    let before = locked_bytes(std::process::id());
    let prepared = embed_prepare::prepare(ModelBytes::Heap(file), cpu).expect("prepared");
    let heap = prepared.heap_bytes();
    assert!(heap > 0, "the product packs its weight");
    assert!(heap <= prepared.prepared_bytes(), "counted in the memory of models");
    assert!(prepared.heap_locked(), "the packed weights are locked");
    let locked = locked_bytes(std::process::id());
    assert!(locked >= before + heap, "{locked} locked bytes, {before} before and {heap} packed");
    drop(prepared);
    assert_eq!(locked_bytes(std::process::id()), before, "unlocked with the model");
}

/// The second-level cache the node of the in-process test says it read at the start.
#[cfg(target_os = "linux")]
const L2_BYTES: usize = 3 << 20;
/// The width of the vectors of the test models.
#[cfg(target_os = "linux")]
const WIDTH: usize = graph_model::WIDTH as usize;

/// Stands for any kernel that sizes its work to the second-level cache, in place of `Gather`: each value of its output
/// is the size the job gave it.
#[cfg(target_os = "linux")]
struct CacheProbe;

#[cfg(target_os = "linux")]
impl OpKernel for CacheProbe {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let mut dims = ctx.required_input(1)?.shape().dims().to_vec();
        dims.push(WIDTH);
        let shape =
            TensorShape::new(&dims).map_err(|e| KernelError::Tensor(TensorError::from(e)))?;
        let size = ctx.l2_cache_size() as f32;
        ctx.required_output(0, shape)?.as_mut_slice::<f32>()?.fill(size);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn create_probe(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    Ok(Box::new(CacheProbe))
}

/// In this process: the node's second-level cache, read at the start, goes with every job of its encoders to the
/// kernels (`Job::l2_cache_size`).
#[cfg(target_os = "linux")]
fn the_second_level_cache_the_node_read_reaches_the_kernels() {
    assert!(embed_prepare::set_node_cpu(NodeCpu { l2_cache_size: L2_BYTES, ..NodeCpu::read() }));
    let file = graph_model::gather_file(MODEL);
    let parsed = ModelFile::parse(&file).expect("a model file");
    let weights = graph_weights(&parsed).expect("its weights");
    let mut probe = KernelRegistry::new();
    probe
        .register(KernelDef::builder("Gather").since_version(13).build(), create_probe)
        .expect("registered");
    let model =
        GraphModel::load(&parsed, &weights, &probe, embed_prepare::node_cpu()).expect("loaded");
    let tokenizer = WithSpecialTokens { tokenizer: Bytes, before: vec![1], after: vec![2] };
    let request = EmbedRequest { texts: &TEXTS, role: Role::Query, dimensions: None };
    let mut thread = ThreadMemory::new(THREAD_BYTES);
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    let out = embed_prepare::encoder(&model, &tokenizer, &Sequential)
        .run(&mut thread, &request, &mut budget)
        .expect("the job");
    for t in out {
        assert_eq!(
            t.result,
            Ok(Embedding::Dense(vec![L2_BYTES as f32; WIDTH])),
            "the kernels got the size"
        );
    }
}
