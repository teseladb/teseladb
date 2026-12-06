//! 026 T080 (FR-012, FR-014, FR-017): each node announces its inference to Group 0 with `SetNodeInference` (kind 60),
//! which reaches `EmbeddingModels::announce`: the built-in models it carries and the loadable rows of the closed list,
//! each with its name, version and SHA-256, its executors with the operator set of each, the tokenizer and chunker
//! versions it runs, the loaded models it has whole and the memory of models it has left. A built-in model enters the
//! catalog once every node that is not removed announces it with the same version and SHA-256.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs, NodeState, kind};
use teseladb_meta::embedding_models::{
    ArchValue, ListedModel, ModelCopy, ModelEntry, ModelError, ModelKey, ModelKind, ModelLevel,
    ModelSource, ModelState, NodeInference,
};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION,
    SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS,
};
use teseladb_meta::node_versions::{FORMAT, all_read_entry, builtins_announced, key as node_key};
use teseladb_multiraft::StateMachine;
use teseladb_types::NodeId;

const BUILTIN: &str = "teseladb/static-multilingual-1";
const LOADABLE: &str = "teseladb/encoder-en-1";
const SHA: [u8; 32] = [0x11; 32];
const OTHER_SHA: [u8; 32] = [0x22; 32];
const MIB: u64 = 1 << 20;

fn addrs(name: &str) -> NodeAddrs {
    NodeAddrs {
        name: name.as_bytes().to_vec(),
        peer_addr: format!("{name}:7421").into_bytes(),
        cores: 2,
        ..NodeAddrs::default()
    }
}

/// Nodes 1 and 2, each recording Group 0 format `format`, neither announcing anything yet.
fn cluster(format: u8) -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: addrs("n1"),
        cert_fingerprint: [1; 32],
    };
    sm.apply_command(1, &boot);
    let add = Group0Command::AddNode { node: addrs("n2"), cert_fingerprint: [2; 32] };
    assert!(matches!(sm.apply_command(2, &add), Group0Result::Node(_)));
    for n in 1..=2 {
        let value = Document::new().with(FORMAT, i64::from(format)).to_bytes().expect("bytes");
        let set = Group0Command::SetSetting { key: node_key(NodeId(n)), value };
        assert_eq!(sm.apply_command(2 + n, &set), Group0Result::Ok);
    }
    sm
}

/// What a node announces: the built-in model with `sha`, the loadable row, the static and graph executors, one
/// tokenizer, one chunker version and one whole copy.
fn inference(sha: [u8; 32]) -> NodeInference {
    NodeInference {
        listed: vec![
            ListedModel { name: BUILTIN.to_owned(), version: 1, sha256: sha, builtin: true },
            ListedModel { name: LOADABLE.to_owned(), version: 1, sha256: SHA, builtin: false },
        ],
        executors: BTreeMap::from([("static".to_owned(), 0), ("graph".to_owned(), 1)]),
        tokenizers: BTreeSet::from([(0, 1)]),
        chunkers: BTreeSet::from([1]),
        copies: BTreeSet::from([ModelCopy { name: "acme/m".to_owned(), version: 2, sha256: SHA }]),
        model_memory_free: 256 * MIB,
        cpu: Default::default(),
        inference_threads: 4,
    }
}

fn announce(node: u64, inference: NodeInference) -> Group0Command {
    Group0Command::SetNodeInference { node: NodeId(node), inference: Box::new(inference) }
}

fn builtin_entry() -> ModelEntry {
    ModelEntry {
        name: BUILTIN.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: vec![("scale".to_owned(), ArchValue::Float(0.25f32.to_bits()))],
        sha256: SHA,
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
        pinned_by: BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

#[test]
fn the_announcement_has_kind_60_and_round_trips() {
    let cmd = announce(3, inference(SHA));
    assert_eq!(kind::SET_NODE_INFERENCE, 60);
    assert_eq!(cmd.kind(), kind::SET_NODE_INFERENCE);
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
    let empty = announce(1, NodeInference::default());
    assert_eq!(Group0Command::decode(&empty.encode()), Ok(empty));
}

#[test]
fn an_announcement_reaches_the_catalog_and_travels_in_the_snapshot() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert!(all_read_entry(&sm, &announce(1, inference(SHA))));
    assert_eq!(sm.apply_command(5, &announce(1, inference(SHA))), Group0Result::Ok);
    assert_eq!(sm.embedding_models.nodes.get(&NodeId(1)), Some(&inference(SHA)));
    // A later announcement takes the place of the earlier one.
    let less = NodeInference { model_memory_free: MIB, ..inference(SHA) };
    assert_eq!(sm.apply_command(6, &announce(1, less.clone())), Group0Result::Ok);
    assert_eq!(sm.embedding_models.nodes.get(&NodeId(1)), Some(&less));
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert_eq!(copy.embedding_models.nodes, sm.embedding_models.nodes);
}

#[test]
fn only_a_node_of_the_cluster_announces() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    let none = Group0Result::Err(Group0Error::NoSuchNode);
    assert_eq!(sm.apply_command(5, &announce(9, inference(SHA))), none);
    let gone = Group0Command::SetNodeState { node: NodeId(2), state: NodeState::Removed };
    assert_eq!(sm.apply_command(6, &gone), Group0Result::Ok);
    assert_eq!(sm.apply_command(7, &announce(2, inference(SHA))), none);
    assert!(sm.embedding_models.nodes.is_empty());
}

#[test]
fn while_a_node_reads_format_28_the_announcement_waits() {
    let mut sm = cluster(SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS);
    assert!(!all_read_entry(&sm, &announce(1, inference(SHA))), "its proposer asks first");
    let not_yet = Group0Result::Err(Group0Error::NotEveryNodeRunsIt);
    assert_eq!(sm.apply_command(5, &announce(1, inference(SHA))), not_yet);
    assert!(sm.embedding_models.nodes.is_empty());
}

#[test]
fn a_builtin_model_enters_the_catalog_once_every_node_announces_it() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    let register = Group0Command::RegisterEmbeddingModel(Box::new(builtin_entry()));
    assert_eq!(sm.apply_command(5, &announce(1, inference(SHA))), Group0Result::Ok);
    assert!(builtins_announced(&sm).is_empty(), "node 2 announced nothing");
    let refused = Group0Result::Err(Group0Error::EmbeddingModel(ModelError::NotAnnounced));
    assert_eq!(sm.apply_command(6, &register), refused);
    // Node 2 carries the same name with another file: still not every node has it.
    assert_eq!(sm.apply_command(7, &announce(2, inference(OTHER_SHA))), Group0Result::Ok);
    assert!(builtins_announced(&sm).is_empty());
    assert_eq!(sm.apply_command(8, &announce(2, inference(SHA))), Group0Result::Ok);
    let row = ListedModel { name: BUILTIN.to_owned(), version: 1, sha256: SHA, builtin: true };
    assert_eq!(builtins_announced(&sm), vec![row], "the loadable row is not a built-in one");
    assert_eq!(sm.apply_command(9, &register), Group0Result::Ok);
    let key = ModelKey { name: BUILTIN.to_owned(), version: 1 };
    assert_eq!(sm.embedding_models.get(&key).map(|e| e.state), Some(ModelState::Ready));
    assert!(builtins_announced(&sm).is_empty(), "it is in the catalog");
}

#[test]
fn a_removed_node_does_not_hold_a_builtin_model_back() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(5, &announce(1, inference(SHA))), Group0Result::Ok);
    let gone = Group0Command::SetNodeState { node: NodeId(2), state: NodeState::Removed };
    assert_eq!(sm.apply_command(6, &gone), Group0Result::Ok);
    assert_eq!(builtins_announced(&sm).len(), 1);
}

#[test]
fn an_announcement_travels_as_bytes_for_a_join() {
    let i = inference(SHA);
    assert_eq!(NodeInference::from_bytes(&i.to_bytes()), Some(i.clone()));
    let mut longer = i.to_bytes();
    longer.push(0);
    assert_eq!(NodeInference::from_bytes(&longer), None, "trailing bytes");
    assert_eq!(NodeInference::from_bytes(&[1]), None);
}
