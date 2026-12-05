//! 026 T079 (FR-011, FR-012, FR-014, FR-015, FR-017): the model catalog in Group 0. `RegisterEmbeddingModel` (kind
//! 57) and `SetEmbeddingModelState` (kind 58) came with Group 0's format 29: while a node records format 28 they are
//! refused, and their proposer asks first. The catalog travels in the snapshot of format 29; one of format 28 restores
//! without it.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs, NodeState, kind};
use teseladb_meta::embedding_models::{
    ArchValue, ModelCopy, ModelEntry, ModelError, ModelKey, ModelKind, ModelLevel, ModelSource,
    ModelState, NodeInference, StateChange,
};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION,
    SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS,
};
use teseladb_meta::node_versions::{FORMAT, all_read_entry, key as node_key};
use teseladb_meta::request::RequestId;
use teseladb_multiraft::StateMachine;
use teseladb_types::NodeId;

const NAME: &str = "acme/model";
const SHA: [u8; 32] = [0x5A; 32];
const STATIC: &str = "static";
const MIB: u64 = 1 << 20;

fn addrs(name: &str) -> NodeAddrs {
    NodeAddrs {
        name: name.as_bytes().to_vec(),
        peer_addr: format!("{name}:7421").into_bytes(),
        cores: 2,
        ..NodeAddrs::default()
    }
}

/// Nodes 1 and 2 recording format `format`, each announcing the static executor and `copies`.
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
        sm.embedding_models.announce(NodeId(n), inference(false));
    }
    sm
}

fn inference(copy: bool) -> NodeInference {
    let copies = match copy {
        true => BTreeSet::from([ModelCopy { name: NAME.to_owned(), version: 1, sha256: SHA }]),
        false => BTreeSet::new(),
    };
    NodeInference {
        executors: BTreeMap::from([(STATIC.to_owned(), 0)]),
        copies,
        model_memory_free: 512 * MIB,
        ..NodeInference::default()
    }
}

fn entry() -> ModelEntry {
    ModelEntry {
        name: NAME.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: STATIC.to_owned(),
        architecture: vec![("scale".to_owned(), ArchValue::Float(0.5f32.to_bits()))],
        sha256: SHA,
        dimensions: 256,
        matryoshka_dimensions: vec![64],
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: "query: ".to_owned(),
        document_prefix: String::new(),
        license: "Apache-2.0".to_owned(),
        origin: "acme@1".to_owned(),
        source: ModelSource::Custom,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes: MIB,
        operator_set: 0,
    }
}

fn key() -> ModelKey {
    ModelKey { name: NAME.to_owned(), version: 1 }
}

fn register() -> Group0Command {
    Group0Command::RegisterEmbeddingModel(Box::new(entry()))
}

fn change(c: StateChange) -> Group0Command {
    Group0Command::SetEmbeddingModelState { model: key(), change: c }
}

fn refused(e: ModelError) -> Group0Result {
    Group0Result::Err(Group0Error::EmbeddingModel(e))
}

#[test]
fn the_catalog_orders_round_trip_with_their_own_kinds() {
    assert_eq!(register().kind(), kind::REGISTER_EMBEDDING_MODEL);
    assert_eq!(kind::REGISTER_EMBEDDING_MODEL, 57);
    assert_eq!(Group0Command::decode(&register().encode()), Ok(register()));
    for c in [StateChange::Ready, StateChange::Retiring, StateChange::Gone] {
        assert_eq!(change(c).kind(), kind::SET_EMBEDDING_MODEL_STATE);
        assert_eq!(Group0Command::decode(&change(c).encode()), Ok(change(c)));
    }
    assert_eq!(kind::SET_EMBEDDING_MODEL_STATE, 58);
}

#[test]
fn a_model_goes_through_its_states_in_group_0_and_travels_in_the_snapshot() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert!(all_read_entry(&sm, &register()));
    assert_eq!(sm.apply_command(5, &register()), Group0Result::Ok);
    assert_eq!(sm.embedding_models.get(&key()).map(|e| e.state), Some(ModelState::Registering));
    assert_eq!(sm.apply_command(6, &change(StateChange::Ready)), refused(ModelError::CopyMissing));
    for n in 1..=2 {
        sm.embedding_models.announce(NodeId(n), inference(true));
    }
    assert_eq!(sm.apply_command(7, &change(StateChange::Ready)), Group0Result::Ok);
    sm.embedding_models
        .pin(&key(), [9; 12], teseladb_meta::embedding_models::IndexPin { chunker_version: 1 })
        .unwrap();
    assert_eq!(sm.apply_command(8, &change(StateChange::Retiring)), refused(ModelError::InUse));
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert_eq!(copy.embedding_models, sm.embedding_models);
    assert_eq!(sm.snapshot()[0], SNAPSHOT_VERSION);
}

#[test]
fn a_removed_node_does_not_hold_a_model_back() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(5, &register()), Group0Result::Ok);
    sm.embedding_models.announce(NodeId(1), inference(true));
    assert_eq!(sm.apply_command(6, &change(StateChange::Ready)), refused(ModelError::CopyMissing));
    let gone = Group0Command::SetNodeState { node: NodeId(2), state: NodeState::Removed };
    assert_eq!(sm.apply_command(7, &gone), Group0Result::Ok);
    assert_eq!(sm.apply_command(8, &change(StateChange::Ready)), Group0Result::Ok);
}

#[test]
fn a_refusal_is_kept_as_the_result_of_an_idempotent_order() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    let req = RequestId { origin: NodeId(1), id: 1 };
    let wrapped = Group0Command::Idempotent { req, cmd: Box::new(change(StateChange::Ready)) };
    assert_eq!(sm.apply_command(5, &wrapped), refused(ModelError::NotFound));
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert_eq!(copy.requests.get(req), Some(&refused(ModelError::NotFound)));
}

#[test]
fn while_a_node_reads_format_28_the_catalog_orders_are_refused() {
    let mut sm = cluster(SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS);
    assert!(!all_read_entry(&sm, &register()), "its proposer asks first");
    assert!(!all_read_entry(&sm, &change(StateChange::Ready)));
    let not_yet = Group0Result::Err(Group0Error::NotEveryNodeRunsIt);
    assert_eq!(sm.apply_command(5, &register()), not_yet);
    assert_eq!(sm.apply_command(6, &change(StateChange::Ready)), not_yet);
    assert!(sm.embedding_models.models.is_empty());
    // The snapshot is written in format 28, which a node of the version before reads, without the catalog.
    assert_eq!(sm.snapshot()[0], SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS);
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert!(copy.embedding_models.nodes.is_empty());
}

#[test]
fn a_snapshot_of_format_28_restores_with_an_empty_catalog() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(5, &register()), Group0Result::Ok);
    let mut old = Group0Sm::default();
    old.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS))
        .expect("restores");
    assert!(old.embedding_models.models.is_empty());
    assert_eq!(old.catalog, sm.catalog);
    assert_eq!(old.split_cores, sm.split_cores);
}

/// 026 T084 (FR-014): a node without the whole copy of a `READY` loaded model, one that joined or lost it, takes no
/// replica until it announces the copy; a model in `REGISTERING` holds no node back.
#[test]
fn a_node_without_the_copy_of_a_ready_model_takes_no_replica() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(10, &register()), Group0Result::Ok);
    let models = &mut sm.embedding_models;
    assert!(models.holds_ready_copies(NodeId(1)) && models.holds_ready_copies(NodeId(9)));
    models.announce(NodeId(1), inference(true));
    models.announce(NodeId(2), inference(true));
    assert!(models.set_state(&key(), StateChange::Ready, &[NodeId(1), NodeId(2)]).is_ok());
    assert!(models.holds_ready_copies(NodeId(1)));
    models.announce(NodeId(2), inference(false));
    assert!(!models.holds_ready_copies(NodeId(2)), "it lost its copy");
    assert!(!models.holds_ready_copies(NodeId(9)), "it announced nothing yet");
}
