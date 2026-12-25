//! 026 T111 (FR-018): a backup's `RestoreCatalog` carries the catalog of embedding models and the models its search
//! indexes pin. A restore puts the loaded and custom models back in `REGISTERING`, until every node announces the copy
//! it rebuilds from the restored weights, with the pins of the restored indexes; a built-in or a loaded model the
//! cluster already has keeps its entry when its SHA-256 is the backup's, and a pin the cluster cannot honour refuses
//! the restore before anything changes.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_bson::Document;
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_meta::command::{Group0Command, NodeAddrs, RestoredSecurity};
use teseladb_meta::embedding_models::{
    IndexPin, ModelCopy, ModelEntry, ModelError, ModelKey, ModelKind, ModelLevel, ModelSource,
    ModelState, NodeInference, StateChange,
};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS,
};
use teseladb_meta::indexes::{IndexCommand, SearchIndexKind, SearchModelPin};
use teseladb_meta::node_versions::{FORMAT, key as node_key, restore_format};
use teseladb_types::{Decoder, Encoder, NodeId};

const LOADED: &str = "acme/loaded";
const SPARE: &str = "acme/spare";
const SHA: [u8; 32] = [0x31; 32];
const INDEX: [u8; 12] = [6; 12];

fn run(sm: &mut Group0Sm, cmd: &Group0Command) -> Group0Result {
    let index = sm.applied + 1;
    sm.applied = index;
    sm.apply_command(index, cmd)
}

fn entry(name: &str, source: ModelSource) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: Vec::new(),
        sha256: SHA,
        dimensions: 64,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 2,
        max_tokens: 128,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: "MIT".to_owned(),
        origin: "origin@1".to_owned(),
        source,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes: 1 << 16,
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
        tokenizer_version: 2,
        chunker_version: 1,
    }
}

/// A cluster of one node reading format 29 whose node has copies of `models`.
fn cluster(models: &[&str]) -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 1, ..NodeAddrs::default() },
        cert_fingerprint: [1; 32],
    };
    run(&mut sm, &boot);
    let copies = models
        .iter()
        .map(|n| ModelCopy { name: (*n).to_owned(), version: 1, sha256: SHA })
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
    let value = Document::new().with(FORMAT, i64::from(SNAPSHOT_VERSION)).to_bytes().unwrap();
    run(&mut sm, &Group0Command::SetSetting { key: node_key(NodeId(1)), value });
    sm
}

fn register(sm: &mut Group0Sm, e: ModelEntry) {
    let name = e.name.clone();
    assert_eq!(run(sm, &Group0Command::RegisterEmbeddingModel(Box::new(e))), Group0Result::Ok);
    let ready =
        Group0Command::SetEmbeddingModelState { model: key(&name), change: StateChange::Ready };
    assert_eq!(run(sm, &ready), Group0Result::Ok);
}

/// A source cluster with [`LOADED`] and [`SPARE`] and a collection whose search index pins [`LOADED`].
fn source() -> Group0Sm {
    let mut sm = cluster(&[LOADED, SPARE]);
    register(&mut sm, entry(LOADED, ModelSource::Custom));
    register(&mut sm, entry(SPARE, ModelSource::Custom));
    let ns = Namespace { db: "db".into(), coll: "docs".into() };
    let options = Document::new().to_bytes().unwrap();
    let create = CatalogCommand::Create { ns, uuid: [9; 16], options, if_absent: false };
    let Group0Result::Collection(c) = run(&mut sm, &Group0Command::Catalog(create)) else {
        panic!("collection")
    };
    let index = IndexCommand::CreateSearch {
        id: INDEX,
        at_ms: 1_000,
        collection: c.id,
        name: "semantic".into(),
        kind: SearchIndexKind::VectorSearch,
        definition: vec![1],
        models: vec![pin(LOADED)],
    };
    assert_eq!(run(&mut sm, &Group0Command::Indexes(index)), Group0Result::Ok);
    sm
}

/// The `RestoreCatalog` a backup of `sm` sends, through the bytes the manifest keeps.
fn backup_of(sm: &Group0Sm) -> Group0Command {
    let security = RestoredSecurity {
        tenants: (*sm.tenants).clone(),
        security: sm.security.clone(),
        models: sm.embedding_models.models.values().cloned().collect(),
        ..RestoredSecurity::default()
    };
    let mut e = Encoder::new();
    teseladb_meta::command::encode_restore(&mut e, &sm.catalog, &sm.indexes, Some(&security));
    let bytes = e.finish();
    let mut d = Decoder::new(&bytes);
    let (catalog, indexes, security) =
        teseladb_meta::command::decode_restore(&mut d).expect("the backup's catalog reads");
    d.finish().expect("nothing left");
    Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: security.map(Box::new),
    }
}

#[test]
fn the_backups_catalog_carries_the_models_and_the_pins() {
    let src = source();
    let Group0Command::RestoreCatalog { indexes, security, .. } = backup_of(&src) else {
        unreachable!()
    };
    let stored = indexes.search.values().next().expect("the search index");
    assert_eq!(stored.models, vec![pin(LOADED)], "the pin travels");
    let models = security.expect("a backup carries its security").models;
    let names: Vec<&str> = models.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, [LOADED, SPARE]);
    // The entry decodes back to itself.
    let cmd = backup_of(&src);
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
}

#[test]
fn a_restore_with_models_needs_every_node_to_read_format_29() {
    let Group0Command::RestoreCatalog { catalog, security, .. } = backup_of(&source()) else {
        unreachable!()
    };
    assert_eq!(
        restore_format(&catalog, security.as_deref()),
        Some(SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS)
    );
}

#[test]
fn a_restore_puts_the_models_back_registering_with_the_pins_of_its_indexes() {
    let src = source();
    let mut dst = cluster(&[]);
    assert_eq!(run(&mut dst, &backup_of(&src)), Group0Result::Ok);
    let pinned = &dst.indexes.search.values().next().expect("restored index").models;
    assert_eq!(pinned, &vec![pin(LOADED)]);
    let loaded = dst.embedding_models.get(&key(LOADED)).expect("restored model");
    assert_eq!(loaded.state, ModelState::Registering, "until every node has its copy");
    assert_eq!(loaded.pinned_by, BTreeMap::from([(INDEX, IndexPin { chunker_version: 1 })]));
    let spare = dst.embedding_models.get(&key(SPARE)).expect("an unpinned model comes back too");
    assert!(spare.pinned_by.is_empty());
    // A pinned model does not retire.
    let retire =
        Group0Command::SetEmbeddingModelState { model: key(LOADED), change: StateChange::Retiring };
    assert_eq!(
        run(&mut dst, &retire),
        Group0Result::Err(Group0Error::EmbeddingModel(ModelError::InUse))
    );
}

#[test]
fn a_model_the_cluster_has_with_the_same_sha256_keeps_its_entry() {
    let src = source();
    let mut dst = cluster(&[LOADED]);
    register(&mut dst, entry(LOADED, ModelSource::Custom));
    assert_eq!(run(&mut dst, &backup_of(&src)), Group0Result::Ok);
    let loaded = dst.embedding_models.get(&key(LOADED)).expect("model");
    assert_eq!(loaded.state, ModelState::Ready, "the cluster's own entry stays");
    assert_eq!(loaded.pinned_by.len(), 1);
}

#[test]
fn a_pin_the_cluster_cannot_honour_refuses_the_restore_before_anything_changes() {
    let src = source();
    // The cluster has the model under another SHA-256.
    let mut other = cluster(&[]);
    other.embedding_models.models.insert(
        key(LOADED),
        ModelEntry {
            sha256: [0; 32],
            state: ModelState::Ready,
            ..entry(LOADED, ModelSource::Custom)
        },
    );
    let before = other.embedding_models.clone();
    assert_eq!(
        run(&mut other, &backup_of(&src)),
        Group0Result::Err(Group0Error::EmbeddingModel(ModelError::ShaMismatch))
    );
    assert!(other.catalog.collections.is_empty() && other.indexes.search.is_empty());
    assert_eq!(other.embedding_models, before);
    // A built-in model is the binary's: a cluster without it cannot take an index that pins it.
    let mut builtin_src = source();
    for m in builtin_src.embedding_models.models.values_mut() {
        m.source = ModelSource::Builtin;
    }
    let mut dst = cluster(&[]);
    assert_eq!(
        run(&mut dst, &backup_of(&builtin_src)),
        Group0Result::Err(Group0Error::EmbeddingModel(ModelError::NotFound))
    );
    assert!(dst.catalog.collections.is_empty());
}
