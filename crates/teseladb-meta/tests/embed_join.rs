//! 026 T082 (FR-014, FR-017): a node that lacks a built-in model of the catalog, an executor or the operator set a
//! model needs, a tokenizer or chunker version some index pins, or whose memory of models is short for the loaded
//! models, does not join, and the refusal says what it lacks.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::embedding_models::{
    ArchValue, IndexPin, JoinGap, ListedModel, ModelCopy, ModelEntry, ModelKey, ModelKind,
    ModelLevel, ModelSource, ModelState, NodeInference, StateChange,
};
use teseladb_meta::group0::{Group0Result, Group0Sm, JOIN_REFUSED, SNAPSHOT_VERSION, join_refusal};
use teseladb_meta::node_versions::{FORMAT, key as node_key};
use teseladb_types::NodeId;

const BUILTIN: &str = "teseladb/static-multilingual-1";
const LOADED: &str = "acme/encoder";
const SHA: [u8; 32] = [0x33; 32];
const MIB: u64 = 1 << 20;

fn addrs(name: &str) -> NodeAddrs {
    NodeAddrs {
        name: name.as_bytes().to_vec(),
        peer_addr: format!("{name}:7421").into_bytes(),
        cores: 2,
        ..NodeAddrs::default()
    }
}

fn entry(name: &str, source: ModelSource) -> ModelEntry {
    let graph = source != ModelSource::Builtin;
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level: if graph { ModelLevel::Encoder } else { ModelLevel::Static },
        kind: ModelKind::Embedding,
        executor: if graph { "graph" } else { "static" }.to_owned(),
        architecture: vec![("scale".to_owned(), ArchValue::Float(0.5f32.to_bits()))],
        sha256: SHA,
        dimensions: 384,
        matryoshka_dimensions: Vec::new(),
        tokenizer: if graph { 1 } else { 0 },
        tokenizer_version: 2,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: "Apache-2.0".to_owned(),
        origin: "origin@1".to_owned(),
        source,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes: if graph { 300 * MIB } else { 0 },
        operator_set: if graph { 2 } else { 0 },
    }
}

/// What a node needs to join the cluster of [`cluster`]: the built-in model, both executors with operator set 2,
/// the tokenizers and chunker the index pins, and room for the loaded model.
fn complete() -> NodeInference {
    NodeInference {
        listed: vec![ListedModel {
            name: BUILTIN.to_owned(),
            version: 1,
            sha256: SHA,
            builtin: true,
        }],
        executors: BTreeMap::from([("static".to_owned(), 0), ("graph".to_owned(), 2)]),
        tokenizers: BTreeSet::from([(0, 2), (1, 2)]),
        chunkers: BTreeSet::from([3]),
        copies: BTreeSet::new(),
        model_memory_free: 512 * MIB,
        cpu: Default::default(),
        inference_threads: 0,
    }
}

/// One node with the built-in model and a loaded one `READY`, and an index pinning the built-in one with chunker 3.
fn cluster() -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: addrs("n1"),
        cert_fingerprint: [1; 32],
    };
    sm.apply_command(1, &boot);
    let value = Document::new().with(FORMAT, i64::from(SNAPSHOT_VERSION)).to_bytes().unwrap();
    sm.apply_command(2, &Group0Command::SetSetting { key: node_key(NodeId(1)), value });
    let copy = ModelCopy { name: LOADED.to_owned(), version: 1, sha256: SHA };
    let first = NodeInference { copies: BTreeSet::from([copy]), ..complete() };
    let announce = Group0Command::SetNodeInference { node: NodeId(1), inference: Box::new(first) };
    assert_eq!(sm.apply_command(3, &announce), Group0Result::Ok);
    for (i, e) in [entry(BUILTIN, ModelSource::Builtin), entry(LOADED, ModelSource::Custom)]
        .into_iter()
        .enumerate()
    {
        let register = Group0Command::RegisterEmbeddingModel(Box::new(e));
        assert_eq!(sm.apply_command(4 + i as u64, &register), Group0Result::Ok);
    }
    let loaded = ModelKey { name: LOADED.to_owned(), version: 1 };
    let ready = Group0Command::SetEmbeddingModelState { model: loaded, change: StateChange::Ready };
    assert_eq!(sm.apply_command(6, &ready), Group0Result::Ok);
    let builtin = ModelKey { name: BUILTIN.to_owned(), version: 1 };
    sm.embedding_models.pin(&builtin, [5; 12], IndexPin { chunker_version: 3 }).unwrap();
    sm
}

#[test]
fn a_node_with_everything_the_catalog_uses_joins() {
    assert!(cluster().join_gaps(&complete()).is_empty());
}

#[test]
fn a_node_without_a_builtin_model_does_not_join() {
    let sm = cluster();
    let other =
        ListedModel { name: BUILTIN.to_owned(), version: 1, sha256: [0; 32], builtin: true };
    for listed in [Vec::new(), vec![other]] {
        let gaps = sm.join_gaps(&NodeInference { listed, ..complete() });
        let model = ModelKey { name: BUILTIN.to_owned(), version: 1 };
        assert_eq!(gaps, vec![JoinGap::Model(model)]);
    }
}

#[test]
fn a_node_without_an_executor_or_its_operator_set_does_not_join() {
    let sm = cluster();
    let older = BTreeMap::from([("static".to_owned(), 0), ("graph".to_owned(), 1)]);
    let gaps = sm.join_gaps(&NodeInference { executors: older, ..complete() });
    assert_eq!(gaps, vec![JoinGap::Executor { name: "graph".to_owned(), operator_set: 2 }]);
    let none = BTreeMap::from([("graph".to_owned(), 2)]);
    let gaps = sm.join_gaps(&NodeInference { executors: none, ..complete() });
    assert_eq!(gaps, vec![JoinGap::Executor { name: "static".to_owned(), operator_set: 0 }]);
}

#[test]
fn a_node_without_a_pinned_tokenizer_or_chunker_version_does_not_join() {
    let sm = cluster();
    let gaps = sm.join_gaps(&NodeInference { tokenizers: BTreeSet::from([(1, 2)]), ..complete() });
    assert_eq!(gaps, vec![JoinGap::Tokenizer { tokenizer: 0, version: 2 }]);
    let gaps = sm.join_gaps(&NodeInference { chunkers: BTreeSet::from([2]), ..complete() });
    assert_eq!(gaps, vec![JoinGap::Chunker(3)]);
}

#[test]
fn a_node_whose_model_memory_is_short_does_not_join() {
    let sm = cluster();
    let gaps = sm.join_gaps(&NodeInference { model_memory_free: 100 * MIB, ..complete() });
    assert_eq!(gaps, vec![JoinGap::Memory { needed: 300 * MIB, free: 100 * MIB }]);
}

#[test]
fn the_refusal_says_what_the_node_lacks() {
    let sm = cluster();
    let gaps = sm.join_gaps(&NodeInference::default());
    let text = join_refusal(&gaps);
    assert!(text.starts_with(JOIN_REFUSED), "{text}");
    for part in [
        "built-in model teseladb/static-multilingual-1 version 1",
        "executor graph with operator set 2",
        "executor static",
        "tokenizer 0 version 2",
        "chunker version 3",
        "memory of models: the loaded models need 314572800 bytes and the node has 0",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert!(join_refusal(&[]).is_empty(), "nothing lacking, nothing to say");
}
