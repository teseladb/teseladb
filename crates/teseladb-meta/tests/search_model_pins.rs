//! 026 T089 (FR-017): the stored definition of a search index fixes the name, version and SHA-256 of each distinct
//! model its `autoEmbed` fields use and the versions of their tokenizer and chunker; creating the index marks every
//! one as pinned in the same Group 0 entry (all or nothing), a change pins the new set and lets go of the models no
//! longer used, and dropping it, or purging its collection, lets them all go. The pins travel in Group 0's snapshot
//! from its format 29, and while a node records format 28 an index that pins a model waits.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_bson::Document;
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::embedding_models::{
    ArchValue, IndexPin, ModelEntry, ModelError, ModelKey, ModelKind, ModelLevel, ModelSource,
    ModelState, NodeInference, StateChange,
};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION,
    SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS,
};
use teseladb_meta::indexes::{IndexCommand, SearchIndexKind, SearchIndexStatus, SearchModelPin};
use teseladb_meta::node_versions::{FORMAT, all_read_entry, key as node_key};
use teseladb_multiraft::StateMachine;
use teseladb_types::NodeId;

const FIRST: &str = "acme/first";
const SECOND: &str = "acme/second";
const SHA: [u8; 32] = [0x44; 32];

fn entry(name: &str) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: vec![("scale".to_owned(), ArchValue::Float(0.5f32.to_bits()))],
        sha256: SHA,
        dimensions: 256,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 4,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: "MIT".to_owned(),
        origin: "origin@1".to_owned(),
        source: ModelSource::Custom,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes: 1 << 20,
        operator_set: 0,
    }
}

fn key(name: &str) -> ModelKey {
    ModelKey { name: name.to_owned(), version: 1 }
}

fn pin(name: &str) -> SearchModelPin {
    SearchModelPin {
        name: name.to_owned(),
        version: 1,
        sha256: SHA,
        tokenizer_version: 4,
        chunker_version: 2,
    }
}

/// A node recording `format`, a collection and the models [`FIRST`] and [`SECOND`] `READY` (registered while the
/// node reads format 29).
fn cluster(format: u8) -> (Group0Sm, u32) {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 2, ..NodeAddrs::default() },
        cert_fingerprint: [1; 32],
    };
    sm.apply_command(1, &boot);
    let copies = [FIRST, SECOND]
        .into_iter()
        .map(|n| teseladb_meta::embedding_models::ModelCopy {
            name: n.to_owned(),
            version: 1,
            sha256: SHA,
        })
        .collect();
    let inference = NodeInference {
        executors: BTreeMap::from([("static".to_owned(), 0)]),
        copies,
        model_memory_free: 1 << 30,
        cpu: Default::default(),
        inference_threads: 0,
        tokenizers: BTreeSet::new(),
        ..NodeInference::default()
    };
    sm.embedding_models.announce(NodeId(1), inference);
    for (i, name) in [FIRST, SECOND].into_iter().enumerate() {
        let at = 2 + 2 * i as u64;
        let register = Group0Command::RegisterEmbeddingModel(Box::new(entry(name)));
        assert_eq!(sm.apply_command(at, &register), Group0Result::Ok);
        let ready =
            Group0Command::SetEmbeddingModelState { model: key(name), change: StateChange::Ready };
        assert_eq!(sm.apply_command(at + 1, &ready), Group0Result::Ok);
    }
    let value = Document::new().with(FORMAT, i64::from(format)).to_bytes().unwrap();
    sm.apply_command(6, &Group0Command::SetSetting { key: node_key(NodeId(1)), value });
    let create = CatalogCommand::Create {
        ns: Namespace { db: "db".into(), coll: "docs".into() },
        uuid: [9; 16],
        options: vec![],
        if_absent: false,
    };
    let Group0Result::Collection(c) = sm.apply_command(7, &Group0Command::Catalog(create)) else {
        panic!("collection")
    };
    (sm, c.id)
}

fn create(collection: u32, model: Option<SearchModelPin>) -> Group0Command {
    create_with(collection, model.into_iter().collect())
}

fn create_with(collection: u32, models: Vec<SearchModelPin>) -> Group0Command {
    Group0Command::Indexes(IndexCommand::CreateSearch {
        id: [5; 12],
        at_ms: 1_000,
        collection,
        name: "vec".into(),
        kind: SearchIndexKind::VectorSearch,
        definition: vec![1, 2],
        models,
    })
}

fn update(collection: u32, model: Option<SearchModelPin>) -> Group0Command {
    update_with(collection, model.into_iter().collect())
}

fn update_with(collection: u32, models: Vec<SearchModelPin>) -> Group0Command {
    Group0Command::Indexes(IndexCommand::UpdateSearch {
        at_ms: 2_000,
        collection,
        name: "vec".into(),
        definition: vec![3],
        models,
    })
}

/// The new definition of the index built: it replaces the one before.
fn ready(collection: u32) -> Group0Command {
    Group0Command::Indexes(IndexCommand::SetSearchStatus {
        collection,
        name: "vec".into(),
        status: SearchIndexStatus::Ready,
    })
}

fn stored(sm: &Group0Sm, c: u32) -> Vec<SearchModelPin> {
    sm.indexes.search[&(c, "vec".to_owned())].models.clone()
}

fn pins(sm: &Group0Sm, name: &str) -> Vec<([u8; 12], IndexPin)> {
    let e = sm.embedding_models.get(&key(name)).expect("model");
    e.pinned_by.iter().map(|(i, p)| (*i, *p)).collect()
}

fn refused(e: ModelError) -> Group0Result {
    Group0Result::Err(Group0Error::EmbeddingModel(e))
}

#[test]
fn a_pinned_search_command_round_trips_and_an_unpinned_one_keeps_its_bytes() {
    for models in [vec![], vec![pin(FIRST)], vec![pin(FIRST), pin(SECOND)]] {
        for cmd in [create_with(3, models.clone()), update_with(3, models.clone())] {
            assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
        }
    }
    // Without a model the entry is the one of before: code 3 after the kind.
    assert_eq!(create(3, None).encode()[2], 3);
    assert_ne!(create(3, Some(pin(FIRST))).encode()[2], 3);
}

#[test]
fn creating_an_index_pins_its_model_in_the_same_entry() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    assert!(all_read_entry(&sm, &create(c, Some(pin(FIRST)))));
    assert_eq!(sm.apply_command(8, &create(c, Some(pin(FIRST)))), Group0Result::Ok);
    assert_eq!(stored(&sm, c), vec![pin(FIRST)], "the definition fixes the model");
    assert_eq!(pins(&sm, FIRST), vec![([5; 12], IndexPin { chunker_version: 2 })]);
    // A pinned model does not retire.
    let retire =
        Group0Command::SetEmbeddingModelState { model: key(FIRST), change: StateChange::Retiring };
    assert_eq!(sm.apply_command(9, &retire), refused(ModelError::InUse));
    // The pins travel in the snapshot.
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert_eq!(copy.indexes, sm.indexes);
    assert_eq!(copy.embedding_models, sm.embedding_models);
}

/// The pin a backend hands to the search index commands for a model of the catalog
/// (`SearchModelPin::of`, with the node's chunker version) is the one Group 0 takes: the command
/// that carries it creates the index and pins the model in the same entry.
#[test]
fn the_pin_of_a_catalog_entry_lands() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    let model = sm.embedding_models.get(&key(FIRST)).expect("model").clone();
    let given = SearchModelPin::of(&model, 2);
    assert_eq!(given, pin(FIRST));
    assert_eq!(sm.apply_command(8, &create(c, Some(given.clone()))), Group0Result::Ok);
    assert_eq!(stored(&sm, c), vec![given]);
    assert_eq!(pins(&sm, FIRST), vec![([5; 12], IndexPin { chunker_version: 2 })]);
}

/// Each `autoEmbed` field names its own model: an index whose fields use two models of the catalog pins both in the
/// same entry, and the definition keeps both.
#[test]
fn an_index_of_two_models_pins_both() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    let both = vec![pin(FIRST), pin(SECOND)];
    assert_eq!(sm.apply_command(8, &create_with(c, both.clone())), Group0Result::Ok);
    assert_eq!(stored(&sm, c), both);
    assert_eq!(pins(&sm, FIRST), vec![([5; 12], IndexPin { chunker_version: 2 })]);
    assert_eq!(pins(&sm, SECOND), vec![([5; 12], IndexPin { chunker_version: 2 })]);
    for name in [FIRST, SECOND] {
        let retire = Group0Command::SetEmbeddingModelState {
            model: key(name),
            change: StateChange::Retiring,
        };
        assert_eq!(sm.apply_command(9, &retire), refused(ModelError::InUse), "{name} is pinned");
    }
    // Both travel in the snapshot.
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert_eq!(copy.indexes, sm.indexes);
    assert_eq!(copy.embedding_models, sm.embedding_models);
}

/// All or nothing: one model that cannot be pinned refuses the command, and the other is not pinned either.
#[test]
fn one_model_it_cannot_pin_refuses_the_whole_index() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    let bad = SearchModelPin { tokenizer_version: 3, ..pin(SECOND) };
    let refused_create = create_with(c, vec![pin(FIRST), bad.clone()]);
    assert_eq!(sm.apply_command(8, &refused_create), refused(ModelError::TokenizerMismatch));
    assert!(sm.indexes.search.is_empty());
    assert!(pins(&sm, FIRST).is_empty() && pins(&sm, SECOND).is_empty());
    // The same on a change: the index keeps its definition and its pins.
    assert_eq!(sm.apply_command(9, &create(c, Some(pin(FIRST)))), Group0Result::Ok);
    let refused_update = update_with(c, vec![pin(SECOND), bad]);
    assert_eq!(sm.apply_command(10, &refused_update), refused(ModelError::TokenizerMismatch));
    assert_eq!(stored(&sm, c), vec![pin(FIRST)]);
    assert_eq!(pins(&sm, FIRST).len(), 1);
    assert!(pins(&sm, SECOND).is_empty());
}

/// A change pins the new set and, once the new definition is built, lets go of the models it no longer uses; a model
/// it keeps stays pinned.
#[test]
fn a_change_keeps_the_models_it_still_uses_and_lets_the_others_go() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    assert_eq!(
        sm.apply_command(8, &create_with(c, vec![pin(FIRST), pin(SECOND)])),
        Group0Result::Ok
    );
    assert_eq!(sm.apply_command(9, &update_with(c, vec![pin(SECOND)])), Group0Result::Ok);
    assert_eq!(
        pins(&sm, FIRST).len(),
        1,
        "the definition before answers until the new one is built"
    );
    assert_eq!(sm.apply_command(9, &ready(c)), Group0Result::Ok);
    assert!(pins(&sm, FIRST).is_empty(), "no field uses it any more");
    assert_eq!(pins(&sm, SECOND).len(), 1);
    assert_eq!(stored(&sm, c), vec![pin(SECOND)]);
    assert_eq!(
        sm.apply_command(10, &update_with(c, vec![pin(FIRST), pin(SECOND)])),
        Group0Result::Ok
    );
    assert_eq!((pins(&sm, FIRST).len(), pins(&sm, SECOND).len()), (1, 1));
    let drop = IndexCommand::DropSearch { collection: c, name: "vec".into() };
    assert_eq!(sm.apply_command(11, &Group0Command::Indexes(drop)), Group0Result::Ok);
    assert!(pins(&sm, FIRST).is_empty() && pins(&sm, SECOND).is_empty(), "a drop lets both go");
}

/// Node `node` built version `version` of the index, with the nodes that serve it.
fn built(collection: u32, version: u32, node: u64, serving: &[u64]) -> Group0Command {
    Group0Command::Indexes(IndexCommand::SearchBuilt {
        collection,
        name: "vec".into(),
        version,
        node,
        serving: serving.to_vec(),
    })
}

/// 026 T095 (FR-033, `contracts/model-catalog.md`, «Modelo que fija un índice»): the pins of the definition before go
/// only once every node that serves the index reported the new definition built; a node removed holds nothing back,
/// and the reports travel in the snapshot.
#[test]
fn the_pins_before_go_once_every_node_that_serves_the_index_built_the_new_definition() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    for (at, name) in [(20, b"n2".to_vec()), (21, b"n3".to_vec())] {
        let add = Group0Command::AddNode {
            node: NodeAddrs {
                peer_addr: [b"p-".as_slice(), &name].concat(),
                http_addr: [b"h-".as_slice(), &name].concat(),
                native_addr: [b"c-".as_slice(), &name].concat(),
                name,
                cores: 2,
            },
            cert_fingerprint: [at as u8; 32],
        };
        assert!(matches!(sm.apply_command(at, &add), Group0Result::Node(_)));
    }
    let report = built(3, 1, 2, &[1, 2, 3]);
    assert_eq!(Group0Command::decode(&report.encode()), Ok(report));
    assert_eq!(sm.apply_command(22, &create(c, Some(pin(FIRST)))), Group0Result::Ok);
    assert_eq!(sm.apply_command(23, &update(c, Some(pin(SECOND)))), Group0Result::Ok);
    // A report of the definition before changes nothing.
    assert_eq!(sm.apply_command(24, &built(c, 0, 1, &[1, 2, 3])), Group0Result::Ok);
    assert!(sm.indexes.builds_of(c, "vec").is_none());
    // Two of the three nodes built it: the model before stays pinned.
    assert_eq!(sm.apply_command(25, &built(c, 1, 1, &[1, 2, 3])), Group0Result::Ok);
    assert_eq!(sm.apply_command(26, &built(c, 1, 2, &[1, 2, 3])), Group0Result::Ok);
    assert_eq!(pins(&sm, FIRST).len(), 1, "the third node still serves the definition before");
    assert_eq!(sm.indexes.search[&(c, "vec".to_owned())].status, SearchIndexStatus::Pending);
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert_eq!(copy.indexes, sm.indexes, "the reports travel in the snapshot");
    // The third one too: `Ready`, and the model before goes.
    assert_eq!(sm.apply_command(27, &built(c, 1, 3, &[1, 2, 3])), Group0Result::Ok);
    assert!(pins(&sm, FIRST).is_empty());
    assert_eq!(pins(&sm, SECOND).len(), 1);
    assert_eq!(sm.indexes.search[&(c, "vec".to_owned())].status, SearchIndexStatus::Ready);
    assert!(sm.indexes.builds_of(c, "vec").is_none());

    // A node removed before it reported holds nothing back.
    assert_eq!(sm.apply_command(28, &update(c, Some(pin(FIRST)))), Group0Result::Ok);
    assert_eq!(sm.apply_command(29, &built(c, 2, 1, &[1, 3])), Group0Result::Ok);
    assert_eq!(pins(&sm, SECOND).len(), 1);
    let remove = Group0Command::SetNodeState {
        node: NodeId(3),
        state: teseladb_meta::command::NodeState::Removed,
    };
    assert_eq!(sm.apply_command(30, &remove), Group0Result::Ok);
    assert!(pins(&sm, SECOND).is_empty(), "the only node left that serves it built it");
    assert_eq!(pins(&sm, FIRST).len(), 1);
}

#[test]
fn an_index_is_not_created_with_a_model_it_cannot_pin() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    let other_sha = SearchModelPin { sha256: [0; 32], ..pin(FIRST) };
    let other_tokenizer = SearchModelPin { tokenizer_version: 3, ..pin(FIRST) };
    let missing = SearchModelPin { version: 2, ..pin(FIRST) };
    for (bad, why) in [
        (other_sha, ModelError::ShaMismatch),
        (other_tokenizer, ModelError::TokenizerMismatch),
        (missing, ModelError::NotFound),
    ] {
        assert_eq!(sm.apply_command(8, &create(c, Some(bad))), refused(why));
        assert!(sm.indexes.search.is_empty(), "no index without its pin");
    }
    // A tokenizer that does not match has a code of its own, after those of before.
    assert_eq!(ModelError::TokenizerMismatch.code(), 16);
    assert_eq!(ModelError::ALL[16], ModelError::TokenizerMismatch);
    let codes: BTreeSet<u8> = ModelError::ALL.iter().map(|e| e.code()).collect();
    assert_eq!(codes.len(), ModelError::ALL.len());
    let retire =
        Group0Command::SetEmbeddingModelState { model: key(SECOND), change: StateChange::Retiring };
    assert_eq!(sm.apply_command(9, &retire), Group0Result::Ok);
    assert_eq!(sm.apply_command(10, &create(c, Some(pin(SECOND)))), refused(ModelError::NotReady));
    assert!(sm.indexes.search.is_empty());
    assert!(pins(&sm, FIRST).is_empty() && pins(&sm, SECOND).is_empty());
}

#[test]
fn changing_or_dropping_the_index_lets_its_pin_go() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(8, &create(c, Some(pin(FIRST)))), Group0Result::Ok);
    // A change to another model pins it, and lets the model before go once the new definition is built (FR-033):
    // until then the model before cannot retire.
    assert_eq!(sm.apply_command(9, &update(c, Some(pin(SECOND)))), Group0Result::Ok);
    assert_eq!(pins(&sm, FIRST).len(), 1);
    let retire =
        Group0Command::SetEmbeddingModelState { model: key(FIRST), change: StateChange::Retiring };
    assert_eq!(sm.apply_command(9, &retire), refused(ModelError::InUse));
    assert_eq!(sm.apply_command(9, &ready(c)), Group0Result::Ok);
    assert!(pins(&sm, FIRST).is_empty());
    assert_eq!(pins(&sm, SECOND).len(), 1);
    assert_eq!(stored(&sm, c), vec![pin(SECOND)]);
    // A change the model refuses changes nothing.
    let bad = SearchModelPin { sha256: [1; 32], ..pin(FIRST) };
    assert_eq!(sm.apply_command(10, &update(c, Some(bad))), refused(ModelError::ShaMismatch));
    assert_eq!(pins(&sm, SECOND).len(), 1);
    assert_eq!(sm.indexes.search[&(c, "vec".to_owned())].definition, vec![3]);
    // A change to a definition without a model lets it go once built.
    assert_eq!(sm.apply_command(11, &update(c, None)), Group0Result::Ok);
    assert_eq!(pins(&sm, SECOND).len(), 1);
    assert_eq!(sm.apply_command(11, &ready(c)), Group0Result::Ok);
    assert!(pins(&sm, SECOND).is_empty());
    assert!(stored(&sm, c).is_empty());
    // Dropping the index lets its pin go.
    assert_eq!(sm.apply_command(12, &update(c, Some(pin(FIRST)))), Group0Result::Ok);
    let drop = IndexCommand::DropSearch { collection: c, name: "vec".into() };
    assert_eq!(sm.apply_command(13, &Group0Command::Indexes(drop)), Group0Result::Ok);
    assert!(pins(&sm, FIRST).is_empty());
    let retire =
        Group0Command::SetEmbeddingModelState { model: key(FIRST), change: StateChange::Retiring };
    assert_eq!(sm.apply_command(14, &retire), Group0Result::Ok, "nothing pins it any more");
}

#[test]
fn purging_the_collection_lets_its_pins_go() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(8, &create(c, Some(pin(FIRST)))), Group0Result::Ok);
    let ns = Namespace { db: "db".into(), coll: "docs".into() };
    assert_eq!(
        sm.apply_command(9, &Group0Command::Catalog(CatalogCommand::Drop { ns })),
        Group0Result::Ok
    );
    assert_eq!(pins(&sm, FIRST).len(), 1, "dropped, not purged yet");
    let purged = Group0Command::Catalog(CatalogCommand::Purged { id: c });
    assert_eq!(sm.apply_command(10, &purged), Group0Result::Ok);
    assert!(pins(&sm, FIRST).is_empty());
}

#[test]
fn while_a_node_reads_format_28_an_index_that_pins_a_model_waits() {
    let (mut sm, c) = cluster(SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS);
    assert!(!all_read_entry(&sm, &create(c, Some(pin(FIRST)))), "its proposer asks first");
    assert!(all_read_entry(&sm, &create(c, None)));
    let not_yet = Group0Result::Err(Group0Error::NotEveryNodeRunsIt);
    assert_eq!(sm.apply_command(8, &create(c, Some(pin(FIRST)))), not_yet);
    assert!(sm.indexes.search.is_empty());
    assert_eq!(sm.apply_command(9, &create(c, None)), Group0Result::Ok);
    assert_eq!(sm.apply_command(10, &update(c, Some(pin(FIRST)))), not_yet);
    // A snapshot of format 28 restores without the pins.
    let mut old = Group0Sm::default();
    old.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_EMBEDDING_MODELS))
        .expect("restores");
    assert!(old.indexes.search[&(c, "vec".to_owned())].models.is_empty());
    // One of format 29 brings every pin of an index back.
    let mut sm29 = cluster(SNAPSHOT_VERSION).0;
    assert_eq!(
        sm29.apply_command(8, &create_with(c, vec![pin(FIRST), pin(SECOND)])),
        Group0Result::Ok
    );
    let mut new = Group0Sm::default();
    new.restore(&sm29.snapshot()).expect("restores");
    assert_eq!(new.indexes.search[&(c, "vec".to_owned())].models, vec![pin(FIRST), pin(SECOND)]);
}
