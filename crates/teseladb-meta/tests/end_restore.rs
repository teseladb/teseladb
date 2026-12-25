//! 039 T004 (FR-006): a cluster that waits for a backup takes the models, the providers with their keys sealed and the
//! keys that open them when the restore ends, all or nothing, and then waits no more.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_bson::Document;
use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_meta::bootstrap::{wait_for_restore, waits_for_restore};
use teseladb_meta::command::{Group0Command, NodeAddrs, RestoredModels};
use teseladb_meta::embedding_models::{
    ModelEntry, ModelError, ModelKind, ModelLevel, ModelSource, ModelState, NodeInference,
};
use teseladb_meta::embedding_providers::{
    KeyUse, ProviderApi, ProviderChange, ProviderConfig, ProviderModel, SealedSecret, open_secret,
    seal_secret, secret_aad,
};
use teseladb_meta::group0::{Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION};
use teseladb_meta::node_versions::{FORMAT, key as node_key};
use teseladb_types::{Decoder, Encoder, NodeId};

const LOADED: &str = "acme/loaded";
const SHA: [u8; 32] = [0x31; 32];
const ENDPOINT: &str = "https://embeddings.example.net";
const PROVIDER: &str = "remote";
const MODEL: &str = "remote-embed-1";
/// The cluster's archive key that seals the providers' keys.
const ARCHIVE_KEY: [u8; 32] = [0x5a; 32];
/// The PKI master key every node derives the shared ring from.
const PKI_KEY: [u8; 32] = [0x77; 32];

fn seed(out: &mut [u8]) -> std::io::Result<()> {
    out.iter_mut().enumerate().for_each(|(i, b)| *b = (i as u8).wrapping_mul(31).wrapping_add(7));
    Ok(())
}

fn ring(master: &[u8; 32]) -> KeyRing {
    KeyRing::new(master, CipherMode::Gcm, seed, "teseladb")
}

/// A key of a provider made in the test: never a real one.
fn test_key(salt: u8) -> Vec<u8> {
    (0..48u8).map(|i| b'a' + (i.wrapping_mul(7).wrapping_add(salt) % 26)).collect()
}

fn run(sm: &mut Group0Sm, cmd: &Group0Command) -> Group0Result {
    let index = sm.applied + 1;
    sm.applied = index;
    sm.apply_command(index, cmd)
}

/// A cluster of one node reading format 29 with tenant 1 (`t1`); with `keys`, archive key 1 too, wrapped with the
/// node's master key and with the ring every node derives from the PKI.
fn cluster(keys: bool) -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 1, ..NodeAddrs::default() },
        cert_fingerprint: [1; 32],
    };
    run(&mut sm, &boot);
    let inference = NodeInference {
        executors: BTreeMap::from([("static".to_owned(), 0)]),
        tokenizers: BTreeSet::new(),
        model_memory_free: 1 << 30,
        ..NodeInference::default()
    };
    sm.embedding_models.announce(NodeId(1), inference);
    let value = Document::new().with(FORMAT, i64::from(SNAPSHOT_VERSION)).to_bytes().unwrap();
    run(&mut sm, &Group0Command::SetSetting { key: node_key(NodeId(1)), value });
    assert_eq!(
        run(&mut sm, &Group0Command::CreateTenant { name: "t1".into() }),
        Group0Result::Tenant(1)
    );
    if keys {
        let key = Group0Command::ArchiveKey {
            key_id: 1,
            node: NodeId(1),
            wrapped: ring(&[1; 32]).wrap_key(&ARCHIVE_KEY).unwrap().to_vec(),
            shared: Some(ring(&PKI_KEY).wrap_key(&ARCHIVE_KEY).unwrap().to_vec()),
        };
        assert_eq!(run(&mut sm, &key), Group0Result::Ok);
    }
    sm
}

fn sealed(tenant: u32, provider: &str, key: KeyUse, plain: &[u8]) -> SealedSecret {
    let aad = secret_aad(tenant, provider, key);
    SealedSecret { key_id: 1, sealed: seal_secret(&ring(&ARCHIVE_KEY), &aad, plain).unwrap() }
}

fn provider(tenant: u32, name: &str, model: &str) -> ProviderConfig {
    ProviderConfig {
        indexing_key: Some(sealed(tenant, name, KeyUse::Indexing, &test_key(1))),
        query_key: Some(sealed(tenant, name, KeyUse::Query, &test_key(2))),
        models: vec![ProviderModel {
            name: model.to_owned(),
            dimensions: 1024,
            matryoshka_dimensions: vec![256],
        }],
        ..ProviderConfig::new(name, ProviderApi::WithRerank, ENDPOINT)
    }
}

fn set(sm: &mut Group0Sm, tenant: u32, c: ProviderConfig) {
    let change = ProviderChange::Set(Box::new(c));
    assert_eq!(run(sm, &Group0Command::SetEmbeddingProvider { tenant, change }), Group0Result::Ok);
}

/// A source cluster whose tenant 1 has [`PROVIDER`], changed once so its version is past 1.
fn source() -> Group0Sm {
    let mut sm = cluster(true);
    set(&mut sm, 1, provider(1, PROVIDER, MODEL));
    set(&mut sm, 1, ProviderConfig { timeout_ms: 10_000, ..provider(1, PROVIDER, MODEL) });
    sm
}

/// The model [`LOADED`], of the user's own, with file `sha256`.
fn entry(sha256: [u8; 32]) -> ModelEntry {
    ModelEntry {
        name: LOADED.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: Vec::new(),
        sha256,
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
        source: ModelSource::Custom,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes: 1 << 16,
        operator_set: 0,
    }
}

fn register(sm: &mut Group0Sm, e: ModelEntry) {
    assert_eq!(run(sm, &Group0Command::RegisterEmbeddingModel(Box::new(e))), Group0Result::Ok);
}

/// A cluster that waits for a backup, with `sm` as it is besides.
fn waiting(mut sm: Group0Sm) -> Group0Sm {
    assert_eq!(run(&mut sm, &wait_for_restore()), Group0Result::Ok);
    sm
}

/// What a backup of `sm` carries, through its bytes.
fn backup_of(sm: &Group0Sm) -> RestoredModels {
    let mut e = Encoder::new();
    RestoredModels::of(sm).encode(&mut e);
    let bytes = e.finish();
    for plain in [test_key(1), test_key(2)] {
        assert!(!bytes.windows(plain.len()).any(|w| w == plain.as_slice()), "a key in clear");
    }
    let mut d = Decoder::new(&bytes);
    let read = RestoredModels::decode(&mut d).expect("what a backup carries reads");
    d.finish().expect("nothing left");
    read
}

fn end(backup: RestoredModels) -> Group0Command {
    let cmd = Group0Command::EndRestore(Box::new(backup));
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd.clone()));
    cmd
}

#[test]
fn a_restore_ends_with_the_models_and_the_providers_of_the_backup() {
    let mut src = source();
    register(&mut src, entry(SHA));
    let mut dst = waiting(cluster(false));
    assert!(waits_for_restore(&dst.settings));

    assert_eq!(run(&mut dst, &end(backup_of(&src))), Group0Result::Ok);

    assert!(!waits_for_restore(&dst.settings));
    let model = dst.embedding_models.models.values().find(|m| m.name == LOADED);
    assert_eq!(model.expect("the model of the backup").state, ModelState::Registering);
    let p = dst.embedding_providers.get(1, PROVIDER).expect("the provider of the backup");
    for (use_, key, salt) in
        [(KeyUse::Indexing, &p.indexing_key, 1), (KeyUse::Query, &p.query_key, 2)]
    {
        let aad = secret_aad(1, PROVIDER, use_);
        let sealed = &key.as_ref().expect("a sealed key").sealed;
        assert_eq!(open_secret(&ring(&ARCHIVE_KEY), &aad, sealed).unwrap(), test_key(salt));
    }
    assert!(dst.archive_keys.keys.contains_key(&1), "the key that seals them");
    assert!(dst.embedding_models.provider_models[&1].contains(MODEL));
}

#[test]
fn a_cluster_that_does_not_wait_takes_no_backup() {
    let mut dst = cluster(false);
    let before = dst.clone();
    assert_eq!(run(&mut dst, &end(backup_of(&source()))), Group0Result::Err(Group0Error::NotEmpty));
    assert_eq!(dst.embedding_providers, before.embedding_providers);

    // Nor does it twice.
    let mut dst = waiting(dst);
    assert_eq!(run(&mut dst, &end(RestoredModels::default())), Group0Result::Ok);
    assert_eq!(
        run(&mut dst, &end(RestoredModels::default())),
        Group0Result::Err(Group0Error::NotEmpty)
    );
}

#[test]
fn a_model_that_is_another_one_here_leaves_the_cluster_waiting() {
    let mut src = cluster(false);
    register(&mut src, entry([9; 32]));
    let mut dst = cluster(false);
    register(&mut dst, entry(SHA));
    let mut dst = waiting(dst);

    let refused = Group0Result::Err(Group0Error::EmbeddingModel(ModelError::ShaMismatch));
    assert_eq!(run(&mut dst, &end(backup_of(&src))), refused);
    assert!(waits_for_restore(&dst.settings));
}

#[test]
fn a_backup_without_providers_carries_no_keys() {
    let backup = backup_of(&cluster(true));
    assert!(backup.providers.is_empty() && backup.keys.is_empty());
}
