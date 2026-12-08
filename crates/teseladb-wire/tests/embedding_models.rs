//! 026 T084 (FR-014, FR-015): `loadEmbeddingModel`, `listEmbeddingModels` and `dropEmbeddingModel` over the in-memory
//! node, whose check of a whole model file is set by hand: the portions and their resumption, the checks of the first
//! and of the last portion, the list with `missingOn`, `memoryBytes` and the loads, the drops (a pinned model among
//! them, which no index can pin through the commands yet) and the sweep of a load left without portions.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::Mem;
use teseladb_bson::{Document, Value};
use teseladb_meta::embedding_models::{
    IndexPin, ListedModel, ModelEntry, ModelKey, ModelKind, ModelLevel, ModelSource, ModelState,
    NodeInference,
};
use teseladb_types::NodeId;
use teseladb_wire::commands::embedding_models::{
    DROP_EMBEDDING_MODEL, LIST_EMBEDDING_MODELS, LOAD_EMBEDDING_MODEL, LOADS_COLL, MODELS_DB,
    WEIGHTS_COLL, sweep,
};
use teseladb_wire::error::{
    BAD_VALUE, Code, EMBEDDING_MODEL_IN_USE, EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_REJECTED,
    ILLEGAL_OPERATION,
};

const LISTED: &str = teseladb_names::MODEL_STATIC_EN_1;
const MEMORY: u64 = 1 << 20;

fn file(salt: u8) -> Vec<u8> {
    (0..100u8).map(|b| b.wrapping_mul(7).wrapping_add(salt)).collect()
}

fn sha(f: &[u8]) -> [u8; 32] {
    teseladb_hash::sha256(f)
}

fn entry(name: &str, f: &[u8], license: &str) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: Vec::new(),
        sha256: sha(f),
        dimensions: 4,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: license.to_owned(),
        origin: "origin@1".to_owned(),
        source: ModelSource::Loaded,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes: f.len() as u64,
        operator_set: 0,
    }
}

/// Two nodes that run `static`, carry the listed row of `listed` and have [`MEMORY`] bytes of memory of models.
fn node(listed: &[u8]) -> Mem {
    let mut m = Mem::new();
    let row =
        ListedModel { name: LISTED.to_owned(), version: 1, sha256: sha(listed), builtin: false };
    let inference = NodeInference {
        listed: vec![row],
        executors: BTreeMap::from([("static".to_owned(), 0)]),
        model_memory_free: MEMORY,
        ..NodeInference::default()
    };
    m.embed_models.live = vec![NodeId(1), NodeId(2)];
    for n in [1, 2] {
        m.embed_models.models.announce(NodeId(n), inference.clone());
    }
    m
}

fn portion(name: &str, f: &[u8], declared: [u8; 32], at: usize, len: usize) -> Document {
    let end = (at + len).min(f.len());
    Document::new()
        .with(LOAD_EMBEDDING_MODEL, name)
        .with("offset", Value::Int64(at as i64))
        .with("totalBytes", Value::Int64(f.len() as i64))
        .with("sha256", Value::Binary { subtype: 0, bytes: declared.to_vec() })
        .with("memoryBytes", Value::Int64(f.len() as i64))
        .with("data", Value::Binary { subtype: 0, bytes: f[at..end].to_vec() })
}

fn int(d: &Document, f: &str) -> i64 {
    match d.get(f) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("{f}: {other:?} in {d:?}"),
    }
}

fn ok(d: &Document) -> bool {
    d.get("ok") == Some(&Value::Double(1.0))
}

fn refused(d: &Document, code: Code, words: &str) {
    assert!(!ok(d), "accepted: {d:?}");
    assert_eq!(d.get("code"), Some(&Value::Int32(code.code)), "{d:?}");
    let Some(Value::String(msg)) = d.get("errmsg") else { panic!("{d:?}") };
    assert!(msg.contains(words), "`{words}` in {msg}");
}

/// Sends the whole file in portions of 30 bytes.
fn load(m: &mut Mem, name: &str, f: &[u8]) -> Document {
    let mut at = 0;
    loop {
        let r = m.run(MODELS_DB, portion(name, f, sha(f), at, 30));
        if !ok(&r) || int(&r, "nextOffset") as usize >= f.len() {
            return r;
        }
        at = int(&r, "nextOffset") as usize;
    }
}

fn list(m: &mut Mem) -> Document {
    let r = m.run(MODELS_DB, Document::new().with(LIST_EMBEDDING_MODELS, 1));
    assert!(ok(&r), "{r:?}");
    r
}

fn array(d: &Document, f: &str) -> Vec<Document> {
    let Some(Value::Array(a)) = d.get(f) else { panic!("{f} in {d:?}") };
    a.iter()
        .map(|v| match v {
            Value::Document(d) => d.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn count(m: &mut Mem, coll: &str) -> i64 {
    let r = m.run(MODELS_DB, common::doc(&[("count", Value::from(coll))]));
    match common::field(&r, "n") {
        Value::Int64(n) => *n,
        Value::Int32(n) => i64::from(*n),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_file_goes_by_portions_resumes_and_registers_when_whole() {
    let f = file(0);
    let mut m = node(&f);
    m.embed_files.insert(sha(&f), Ok(entry(LISTED, &f, "Apache-2.0")));
    let r = m.run(MODELS_DB, portion(LISTED, &f, sha(&f), 0, 30));
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    // A repeated portion and one out of order change nothing; the answer says where the load goes on.
    assert_eq!(int(&m.run(MODELS_DB, portion(LISTED, &f, sha(&f), 0, 30)), "nextOffset"), 30);
    assert_eq!(int(&m.run(MODELS_DB, portion(LISTED, &f, sha(&f), 60, 30)), "nextOffset"), 30);
    let loads = array(&list(&mut m), "loads");
    assert_eq!(loads.len(), 1);
    assert_eq!((int(&loads[0], "receivedBytes"), int(&loads[0], "totalBytes")), (30, 100));
    assert_eq!(count(&mut m, WEIGHTS_COLL), 1);
    let r = load(&mut m, LISTED, &f);
    assert!(ok(&r), "{r:?}");
    assert_eq!(r.get("state"), Some(&Value::from("REGISTERING")));
    assert_eq!(m.embed_copies.get(&sha(&f)), Some(&f), "the node checked its whole copy");
    assert_eq!(count(&mut m, LOADS_COLL), 0, "the load has its entry");
    assert_eq!(count(&mut m, WEIGHTS_COLL), 4, "the weights stay in the system collection");
    let listed = list(&mut m);
    let models = array(&listed, "models");
    assert_eq!(models.len(), 1);
    let e = &models[0];
    assert_eq!(e.get("state"), Some(&Value::from("REGISTERING")));
    assert_eq!(e.get("source"), Some(&Value::from("loaded")));
    assert_eq!(int(e, "memoryBytes"), 100);
    assert_eq!(e.get("missingOn"), Some(&Value::Array(vec![Value::Int64(1), Value::Int64(2)])));
    assert!(array(&listed, "loads").is_empty());
    assert_eq!(array(&listed, "nodes").len(), 2);
    // A portion after the end changes nothing.
    assert_eq!(int(&m.run(MODELS_DB, portion(LISTED, &f, sha(&f), 30, 30)), "nextOffset"), 100);
}

#[test]
fn the_first_portion_checks_the_name_the_size_and_the_memory() {
    let f = file(1);
    let mut m = node(&f);
    let other = file(2);
    refused(
        &m.run(MODELS_DB, portion(LISTED, &other, sha(&other), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "SHA-256",
    );
    refused(
        &m.run(MODELS_DB, portion(teseladb_names::MODEL_ENCODER_EN_1, &f, sha(&f), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "closed list",
    );
    refused(
        &m.run(MODELS_DB, portion("plain", &f, sha(&f), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "<organization>",
    );
    let mut huge = portion("acme/m", &f, sha(&f), 0, 30);
    huge.insert("totalBytes", Value::Int64(5 << 30));
    refused(&m.run(MODELS_DB, huge), EMBEDDING_MODEL_REJECTED, "4 GiB");
    let mut big = portion("acme/m", &f, sha(&f), 0, 30);
    big.insert("memoryBytes", Value::Int64(MEMORY as i64 + 1));
    refused(&m.run(MODELS_DB, big), EMBEDDING_MODEL_REJECTED, "memory of models");
    refused(&m.run(MODELS_DB, portion("acme/m", &f, sha(&f), 30, 30)), BAD_VALUE, "offset 0");
    m.embed_models.models.set_provider_models(0, BTreeSet::from(["acme/m".to_owned()])).unwrap();
    refused(
        &m.run(MODELS_DB, portion("acme/m", &f, sha(&f), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "taken",
    );
    assert_eq!(count(&mut m, LOADS_COLL), 0);
}

/// The fields of a portion, read before anything else, and a portion of a file being loaded under another name.
#[test]
fn a_portion_s_fields_are_checked_with_their_messages() {
    let f = file(3);
    let mut m = node(&f);
    let with = |k: &str, v: Value| {
        let mut p = portion("acme/m", &f, sha(&f), 0, 30);
        p.insert(k, v);
        p
    };
    let without = |k: &str| {
        let p = portion("acme/m", &f, sha(&f), 0, 30);
        p.iter().filter(|(n, _)| *n != k).fold(Document::new(), |d, (n, v)| d.with(n, v.clone()))
    };
    let cases = [
        (with(LOAD_EMBEDDING_MODEL, Value::Int32(1)), "loadEmbeddingModel takes the model's name"),
        (without("offset"), "loadEmbeddingModel needs offset"),
        (with("offset", Value::Int64(-1)), "loadEmbeddingModel.offset must not be negative"),
        (with("sha256", Value::from("x")), "loadEmbeddingModel.sha256 must be binary data"),
        (
            with("sha256", Value::Binary { subtype: 0, bytes: vec![1; 31] }),
            "loadEmbeddingModel.sha256 takes 32 bytes",
        ),
        (
            with("data", Value::Binary { subtype: 0, bytes: vec![0; (4 << 20) + 1] }),
            "a portion of 4194305 bytes, over 4 MiB",
        ),
        (
            with("data", Value::Binary { subtype: 0, bytes: Vec::new() }),
            "a portion has to lie inside the file of 100 bytes",
        ),
    ];
    for (cmd, message) in cases {
        let r = m.run(MODELS_DB, cmd);
        assert_eq!(
            (r.get("code"), r.get("errmsg")),
            (Some(&Value::Int32(BAD_VALUE.code)), Some(&Value::from(message)))
        );
    }
    let r = m.run(MODELS_DB, portion("acme/m", &f, sha(&f), 0, 30));
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    let r = m.run(MODELS_DB, portion("acme/n", &f, sha(&f), 30, 30));
    assert_eq!(
        (r.get("code"), r.get("errmsg")),
        (
            Some(&Value::Int32(BAD_VALUE.code)),
            Some(&Value::from("this file is being loaded as acme/m with 100 bytes"))
        )
    );
}

#[test]
fn the_last_portion_checks_the_whole_file() {
    let f = file(3);
    let mut m = node(&f);
    let cases = [
        (file(4), Err("tensor vocabulary is missing".to_owned()), "vocabulary"),
        // A model of the user's own takes any licence it declares (026 FR-091), but not none.
        (file(5), Ok(entry("acme/m", &file(5), "")), "licence"),
        (file(6), Ok(entry("acme/other", &file(6), "MIT")), "acme/other"),
        (file(7), Ok(ModelEntry { memory_bytes: 1, ..entry("acme/m", &file(7), "MIT") }), "memory"),
        (
            file(8),
            Ok(ModelEntry { executor: "graph".into(), ..entry("acme/m", &file(8), "MIT") }),
            "executor",
        ),
    ];
    for (f, check, words) in cases {
        m.embed_files.insert(sha(&f), check);
        refused(&load(&mut m, "acme/m", &f), EMBEDDING_MODEL_REJECTED, words);
        assert_eq!((count(&mut m, LOADS_COLL), count(&mut m, WEIGHTS_COLL)), (0, 0), "{words}");
    }
    assert!(array(&list(&mut m), "models").is_empty());
}

/// [`node`] with node 2 live but not announced yet, as a node that has just joined; each pause of a waiting command
/// moves the clock a second.
fn joined(f: &[u8]) -> Mem {
    let mut m = node(f);
    m.embed_models.models.forget(NodeId(2));
    m.pauses_left = 1_000;
    m.pause_ms = 1_000;
    m
}

#[test]
fn the_first_portion_waits_for_a_node_that_has_not_announced_its_inference() {
    let f = file(10);
    let mut m = joined(&f);
    // Node 2 announces during the wait, with less memory of models than the file declares: its own check refuses.
    let small =
        NodeInference { model_memory_free: 50, ..m.embed_models.models.nodes[&NodeId(1)].clone() };
    m.announce_on_pause = Some((NodeId(2), small));
    let r = m.run(MODELS_DB, portion("acme/m", &f, sha(&f), 0, 30));
    refused(&r, EMBEDDING_MODEL_REJECTED, "node 2 has 50 left");
    assert_eq!(count(&mut m, LOADS_COLL), 0);
}

#[test]
fn past_its_deadline_the_load_goes_on_with_the_nodes_that_announced() {
    let f = file(11);
    let mut m = joined(&f);
    m.embed_files.insert(sha(&f), Ok(entry(LISTED, &f, "Apache-2.0")));
    // Without maxTimeMS the first portion waits 30 s, then checks node 1 alone; Group 0 registers with node 1.
    let start = m.now;
    let r = m.run(MODELS_DB, portion(LISTED, &f, sha(&f), 0, 30));
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    let waited = m.now - start;
    assert!((30_000..32_000).contains(&waited), "waited {waited} ms");
    let r = load(&mut m, LISTED, &f);
    assert!(ok(&r), "{r:?}");
    assert_eq!(r.get("state"), Some(&Value::from("REGISTERING")));
    // The node that announced nothing still lacks its copy.
    let models = array(&list(&mut m), "models");
    assert_eq!(
        models[0].get("missingOn"),
        Some(&Value::Array(vec![Value::Int64(1), Value::Int64(2)]))
    );
    // With maxTimeMS the wait is the load's own time limit.
    let g = file(12);
    let start = m.now;
    let mut first = portion("acme/n", &g, sha(&g), 0, 30);
    first.insert("maxTimeMS", Value::Int32(5_000));
    let r = m.run(MODELS_DB, first);
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    let waited = m.now - start;
    assert!((5_000..7_000).contains(&waited), "waited {waited} ms");
}

#[test]
fn a_load_no_node_announced_for_is_refused() {
    let f = file(13);
    let mut m = joined(&f);
    m.embed_models.models.forget(NodeId(1));
    let r = m.run(MODELS_DB, portion("acme/m", &f, sha(&f), 0, 30));
    refused(&r, EMBEDDING_MODEL_REJECTED, "memory of models");
    assert_eq!(count(&mut m, LOADS_COLL), 0);
}

#[test]
fn a_tenant_sees_only_its_own_indexes_among_the_pins() {
    let f = file(14);
    let mut m = node(&f);
    let mut model = entry("acme/m", &f, "MIT");
    model.state = ModelState::Ready;
    for (id, tenant) in [([1; 12], 1), ([2; 12], 2)] {
        model.pinned_by.insert(id, IndexPin { chunker_version: 1 });
        let db = teseladb_meta::tenants::qualified_db(tenant, "shop");
        m.embed_models.pinned_names.insert(id, (format!("{db}.items"), format!("idx{tenant}")));
    }
    m.embed_models.models.models.insert(model.key(), model);
    // The default tenant sees every pin of the cluster.
    let all = array(&list(&mut m), "models");
    assert_eq!(array(&all[0], "pinnedBy").len(), 2, "{all:?}");
    // A tenant sees its own index by the names it gives it, and nothing of the other tenant's.
    m.running_tenant = 1;
    let own = list(&mut m);
    let pins = array(&array(&own, "models")[0], "pinnedBy");
    assert_eq!(pins.len(), 1, "{pins:?}");
    assert_eq!(pins[0].get("ns"), Some(&Value::from("shop.items")));
    assert_eq!(pins[0].get("index"), Some(&Value::from("idx1")));
}

#[test]
fn a_drop_retires_what_no_index_pins() {
    let f = file(9);
    let mut m = node(&f);
    m.embed_files.insert(sha(&f), Ok(entry("acme/m", &f, "MIT")));
    assert!(ok(&load(&mut m, "acme/m", &f)));
    let taken = file(10);
    refused(
        &m.run(MODELS_DB, portion("acme/m", &taken, sha(&taken), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "taken",
    );
    // Pinned: refused, with the index named.
    let key = ModelKey { name: "acme/m".into(), version: 1 };
    m.embed_models
        .models
        .models
        .get_mut(&key)
        .unwrap()
        .pinned_by
        .insert([7; 12], IndexPin { chunker_version: 1 });
    m.embed_models.pinned_names.insert([7; 12], ("db.c".into(), "idx".into()));
    let drop = Document::new().with(DROP_EMBEDDING_MODEL, "acme/m");
    refused(&m.run(MODELS_DB, drop.clone()), EMBEDDING_MODEL_IN_USE, "db.c idx");
    let pinned = array(&list(&mut m), "models");
    assert_eq!(array(&pinned[0], "pinnedBy")[0].get("index"), Some(&Value::from("idx")));
    // Unpinned, it goes from REGISTERING to RETIRING with its portions.
    m.embed_models.models.unpin([7; 12]);
    assert!(ok(&m.run(MODELS_DB, drop.clone())), "a model in REGISTERING");
    assert_eq!(m.embed_models.models.get(&key).map(|e| e.state), Some(ModelState::Retiring));
    assert_eq!(count(&mut m, WEIGHTS_COLL), 0);
    assert!(ok(&m.run(MODELS_DB, drop)), "again");
    refused(
        &m.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, "acme/none")),
        EMBEDDING_MODEL_NOT_FOUND,
        "acme/none",
    );
    let builtin = ModelEntry {
        source: ModelSource::Builtin,
        state: ModelState::Ready,
        ..entry("teseladb/b", &f, "MIT")
    };
    m.embed_models.models.models.insert(builtin.key(), builtin);
    refused(
        &m.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, "teseladb/b")),
        ILLEGAL_OPERATION,
        "built-in",
    );
    // A load in progress goes with a drop of its name.
    let half = file(11);
    assert!(ok(&m.run(MODELS_DB, portion("acme/half", &half, sha(&half), 0, 30))));
    assert!(ok(&m.run(MODELS_DB, Document::new().with(DROP_EMBEDDING_MODEL, "acme/half"))));
    assert_eq!(count(&mut m, LOADS_COLL), 0);
}

#[test]
fn a_load_without_portions_for_an_hour_is_swept() {
    let f = file(12);
    let mut m = node(&f);
    m.now = 1_000;
    assert!(ok(&m.run(MODELS_DB, portion("acme/slow", &f, sha(&f), 0, 30))));
    let shared = std::mem::take(&mut m.shared);
    let hour = teseladb_wire::commands::embedding_models::ABANDON_MS;
    assert_eq!(sweep(&mut m, &shared, 1_000 + i64::try_from(hour).unwrap() - 1, hour).unwrap(), 0);
    assert_eq!(sweep(&mut m, &shared, 1_001 + i64::try_from(hour).unwrap(), hour).unwrap(), 1);
    assert_eq!((count(&mut m, LOADS_COLL), count(&mut m, WEIGHTS_COLL)), (0, 0));
}
