use std::collections::{BTreeMap, BTreeSet};

use crate::error::{BAD_VALUE, Code};
use teseladb_meta::embedding_models::{IndexPin, ListedModel, ModelKey, ModelKind, NodeInference};

use super::*;
use crate::model_node::memory::Memory;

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
fn node(listed: &[u8]) -> Memory {
    let mut m = Memory { now: 1_000, ..Memory::default() };
    let row =
        ListedModel { name: LISTED.to_owned(), version: 1, sha256: sha(listed), builtin: false };
    let inference = NodeInference {
        listed: vec![row],
        executors: BTreeMap::from([("static".to_owned(), 0)]),
        model_memory_free: MEMORY,
        ..NodeInference::default()
    };
    m.view.live = vec![NodeId(1), NodeId(2)];
    for n in [1, 2] {
        m.view.models.announce(NodeId(n), inference.clone());
    }
    m
}

fn portion(name: &str, f: &[u8], declared: [u8; 32], at: usize, len: usize) -> Document {
    let end = (at + len).min(f.len());
    Document::new()
        .with("name", name)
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

type Answer = Result<Document, CommandError>;

fn refused(r: Answer, code: Code, words: &str) {
    let e = r.expect_err("accepted");
    assert_eq!(e.code, code, "{}", e.errmsg);
    assert!(e.errmsg.contains(words), "`{words}` in {}", e.errmsg);
}

/// Sends the whole file in portions of 30 bytes.
fn whole(m: &mut Memory, name: &str, f: &[u8]) -> Answer {
    let mut at = 0;
    loop {
        let r = load(m, &portion(name, f, sha(f), at, 30))?;
        if int(&r, "nextOffset") as usize >= f.len() {
            return Ok(r);
        }
        at = int(&r, "nextOffset") as usize;
    }
}

fn listed(m: &mut Memory) -> Document {
    list(m).expect("a list")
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

/// How many loads and portions the store has.
fn stored(m: &Memory) -> (usize, usize) {
    (m.loads.len(), m.portions.len())
}

#[test]
fn a_file_goes_by_portions_resumes_and_registers_when_whole() {
    let f = file(0);
    let mut m = node(&f);
    m.files.insert(sha(&f), Ok(entry(LISTED, &f, "Apache-2.0")));
    let r = load(&mut m, &portion(LISTED, &f, sha(&f), 0, 30)).unwrap();
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    // A repeated portion and one out of order change nothing; the answer says where the load goes on.
    assert_eq!(int(&load(&mut m, &portion(LISTED, &f, sha(&f), 0, 30)).unwrap(), "nextOffset"), 30);
    assert_eq!(
        int(&load(&mut m, &portion(LISTED, &f, sha(&f), 60, 30)).unwrap(), "nextOffset"),
        30
    );
    let loads = array(&listed(&mut m), "loads");
    assert_eq!(loads.len(), 1);
    assert_eq!((int(&loads[0], "receivedBytes"), int(&loads[0], "totalBytes")), (30, 100));
    assert_eq!(stored(&m).1, 1);
    let r = whole(&mut m, LISTED, &f).unwrap();
    assert_eq!(r.get("state"), Some(&Value::from("REGISTERING")));
    assert_eq!(m.copies.get(&sha(&f)), Some(&f), "the node checked its whole copy");
    assert_eq!(stored(&m).0, 0, "the load has its entry");
    assert_eq!(stored(&m).1, 4, "the weights stay in the system collection");
    let all = listed(&mut m);
    let models = array(&all, "models");
    assert_eq!(models.len(), 1);
    let e = &models[0];
    assert_eq!(e.get("state"), Some(&Value::from("REGISTERING")));
    assert_eq!(e.get("source"), Some(&Value::from("loaded")));
    assert_eq!(int(e, "memoryBytes"), 100);
    assert_eq!(e.get("missingOn"), Some(&Value::Array(vec![Value::Int64(1), Value::Int64(2)])));
    assert!(array(&all, "loads").is_empty());
    assert_eq!(array(&all, "nodes").len(), 2);
    // A portion after the end changes nothing.
    assert_eq!(
        int(&load(&mut m, &portion(LISTED, &f, sha(&f), 30, 30)).unwrap(), "nextOffset"),
        100
    );
}

#[test]
fn the_first_portion_checks_the_name_the_size_and_the_memory() {
    let f = file(1);
    let mut m = node(&f);
    let other = file(2);
    refused(
        load(&mut m, &portion(LISTED, &other, sha(&other), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "SHA-256",
    );
    refused(
        load(&mut m, &portion(teseladb_names::MODEL_ENCODER_EN_1, &f, sha(&f), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "closed list",
    );
    refused(
        load(&mut m, &portion("plain", &f, sha(&f), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "<organization>",
    );
    let mut huge = portion("acme/m", &f, sha(&f), 0, 30);
    huge.insert("totalBytes", Value::Int64(5 << 30));
    refused(load(&mut m, &huge), EMBEDDING_MODEL_REJECTED, "4 GiB");
    let mut big = portion("acme/m", &f, sha(&f), 0, 30);
    big.insert("memoryBytes", Value::Int64(MEMORY as i64 + 1));
    refused(load(&mut m, &big), EMBEDDING_MODEL_REJECTED, "memory of models");
    refused(load(&mut m, &portion("acme/m", &f, sha(&f), 30, 30)), BAD_VALUE, "offset 0");
    m.view.models.set_provider_models(0, BTreeSet::from(["acme/m".to_owned()])).unwrap();
    refused(
        load(&mut m, &portion("acme/m", &f, sha(&f), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "taken",
    );
    assert_eq!(stored(&m).0, 0);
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
        (with("name", Value::Int32(1)), "a model's portion.name must be a string"),
        (without("offset"), "a model's portion needs offset"),
        (with("offset", Value::Int64(-1)), "a model's portion.offset must not be negative"),
        (with("sha256", Value::from("x")), "a model's portion.sha256 must be binary data"),
        (
            with("sha256", Value::Binary { subtype: 0, bytes: vec![1; 31] }),
            "a model's portion.sha256 takes 32 bytes",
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
        refused(load(&mut m, &cmd), BAD_VALUE, message);
    }
    let r = load(&mut m, &portion("acme/m", &f, sha(&f), 0, 30)).unwrap();
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    refused(
        load(&mut m, &portion("acme/n", &f, sha(&f), 30, 30)),
        BAD_VALUE,
        "this file is being loaded as acme/m with 100 bytes",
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
        m.files.insert(sha(&f), check);
        refused(whole(&mut m, "acme/m", &f), EMBEDDING_MODEL_REJECTED, words);
        assert_eq!(stored(&m), (0, 0), "{words}");
    }
    assert!(array(&listed(&mut m), "models").is_empty());
}

/// [`node`] with node 2 live but not announced yet, as a node that has just joined; each pause of a waiting command
/// moves the clock a second.
fn joined(f: &[u8]) -> Memory {
    let mut m = node(f);
    m.view.models.forget(NodeId(2));
    m
}

#[test]
fn the_first_portion_waits_for_a_node_that_has_not_announced_its_inference() {
    let f = file(10);
    let mut m = joined(&f);
    // Node 2 announces during the wait, with less memory of models than the file declares: its own check refuses.
    let small = NodeInference { model_memory_free: 50, ..m.view.models.nodes[&NodeId(1)].clone() };
    m.announces = Some((NodeId(2), small));
    let r = load(&mut m, &portion("acme/m", &f, sha(&f), 0, 30));
    refused(r, EMBEDDING_MODEL_REJECTED, "node 2 has 50 left");
    assert_eq!(stored(&m).0, 0);
}

#[test]
fn past_its_deadline_the_load_goes_on_with_the_nodes_that_announced() {
    let f = file(11);
    let mut m = joined(&f);
    m.files.insert(sha(&f), Ok(entry(LISTED, &f, "Apache-2.0")));
    // Without maxTimeMS the first portion waits 30 s, then checks node 1 alone; Group 0 registers with node 1.
    let start = m.now;
    let r = load(&mut m, &portion(LISTED, &f, sha(&f), 0, 30)).unwrap();
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    let waited = m.now - start;
    assert!((30_000..32_000).contains(&waited), "waited {waited} ms");
    let r = whole(&mut m, LISTED, &f).unwrap();
    assert_eq!(r.get("state"), Some(&Value::from("REGISTERING")));
    // The node that announced nothing still lacks its copy.
    let models = array(&listed(&mut m), "models");
    assert_eq!(
        models[0].get("missingOn"),
        Some(&Value::Array(vec![Value::Int64(1), Value::Int64(2)]))
    );
    // With maxTimeMS the wait is the load's own time limit.
    let g = file(12);
    let start = m.now;
    let mut first = portion("acme/n", &g, sha(&g), 0, 30);
    first.insert("maxTimeMS", Value::Int32(5_000));
    let r = load(&mut m, &first).unwrap();
    assert_eq!(int(&r, "nextOffset"), 30, "{r:?}");
    let waited = m.now - start;
    assert!((5_000..7_000).contains(&waited), "waited {waited} ms");
}

#[test]
fn a_load_no_node_announced_for_is_refused() {
    let f = file(13);
    let mut m = joined(&f);
    m.view.models.forget(NodeId(1));
    let r = load(&mut m, &portion("acme/m", &f, sha(&f), 0, 30));
    refused(r, EMBEDDING_MODEL_REJECTED, "memory of models");
    assert_eq!(stored(&m).0, 0);
}

#[test]
fn the_list_names_the_indexes_that_pin_a_model() {
    let f = file(14);
    let mut m = node(&f);
    let mut model = entry("acme/m", &f, "MIT");
    model.state = ModelState::Ready;
    for id in [[1; 12], [2; 12]] {
        model.pinned_by.insert(id, IndexPin { chunker_version: 1 });
    }
    m.view.models.models.insert(model.key(), model);
    let Some(Value::Array(pins)) = array(&listed(&mut m), "models")[0].get("pinnedBy").cloned()
    else {
        panic!("the pins")
    };
    assert_eq!(pins, [Value::from("01".repeat(12)), Value::from("02".repeat(12))]);
}

#[test]
fn a_drop_retires_what_no_index_pins() {
    let f = file(9);
    let mut m = node(&f);
    m.files.insert(sha(&f), Ok(entry("acme/m", &f, "MIT")));
    whole(&mut m, "acme/m", &f).unwrap();
    let taken = file(10);
    refused(
        load(&mut m, &portion("acme/m", &taken, sha(&taken), 0, 30)),
        EMBEDDING_MODEL_REJECTED,
        "taken",
    );
    // Pinned: refused, with the index named.
    let key = ModelKey { name: "acme/m".into(), version: 1 };
    m.view
        .models
        .models
        .get_mut(&key)
        .unwrap()
        .pinned_by
        .insert([7; 12], IndexPin { chunker_version: 1 });
    refused(drop_model(&mut m, "acme/m"), EMBEDDING_MODEL_IN_USE, &"07".repeat(12));
    // Unpinned, it goes from REGISTERING to RETIRING with its portions.
    m.view.models.unpin([7; 12]);
    drop_model(&mut m, "acme/m").unwrap();
    assert_eq!(m.view.models.get(&key).map(|e| e.state), Some(ModelState::Retiring));
    assert_eq!(stored(&m).1, 0);
    drop_model(&mut m, "acme/m").unwrap();
    refused(drop_model(&mut m, "acme/none"), EMBEDDING_MODEL_NOT_FOUND, "acme/none");
    let builtin = ModelEntry {
        source: ModelSource::Builtin,
        state: ModelState::Ready,
        ..entry("teseladb/b", &f, "MIT")
    };
    m.view.models.models.insert(builtin.key(), builtin);
    refused(drop_model(&mut m, "teseladb/b"), ILLEGAL_OPERATION, "built-in");
    // A load in progress goes with a drop of its name.
    let half = file(11);
    load(&mut m, &portion("acme/half", &half, sha(&half), 0, 30)).unwrap();
    drop_model(&mut m, "acme/half").unwrap();
    assert_eq!(stored(&m).0, 0);
}

#[test]
fn a_load_without_portions_for_an_hour_is_swept() {
    let f = file(12);
    let mut m = node(&f);
    m.now = 1_000;
    load(&mut m, &portion("acme/slow", &f, sha(&f), 0, 30)).unwrap();
    assert_eq!(sweep(&mut m, Some(1_000 + ABANDON_MS), ABANDON_MS).unwrap(), 0);
    assert_eq!(sweep(&mut m, None, ABANDON_MS).unwrap(), 0, "the clock may not give the time");
    assert_eq!(sweep(&mut m, Some(1_001 + ABANDON_MS), ABANDON_MS).unwrap(), 1);
    assert_eq!(stored(&m), (0, 0));
}
