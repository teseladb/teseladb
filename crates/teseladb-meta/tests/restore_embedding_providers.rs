//! 026 T194 (FR-018): a backup's `RestoreCatalog` carries the configuration of the embedding providers with their keys
//! sealed, never in clear. A restore puts them back in place of the cluster's own, with their models in the catalog
//! and versions the cluster never gave, and with the archive key that seals them the keys open again. A restore asks
//! no provider for a vector: it changes only Group 0, and the vectors come back in the segment files of the ranges.

use std::collections::BTreeMap;

use teseladb_bson::Document;
use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_meta::command::{Group0Command, NodeAddrs, RestoredSecurity};
use teseladb_meta::embedding_models::{
    ModelEntry, ModelError, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_meta::embedding_providers::{
    KeyUse, ProviderApi, ProviderChange, ProviderConfig, ProviderModel, SealedSecret, open_secret,
    seal_secret, secret_aad,
};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS,
};
use teseladb_meta::indexes::{IndexCommand, SearchIndexKind, SearchModelPin};
use teseladb_meta::node_versions::{FORMAT, key as node_key, restore_format};
use teseladb_meta::tenants::qualified_db;
use teseladb_types::{Decoder, Encoder, NodeId};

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

/// The security a backup of `sm` carries, as the server's dump builds it.
fn security_of(sm: &Group0Sm) -> RestoredSecurity {
    RestoredSecurity {
        tenants: (*sm.tenants).clone(),
        security: sm.security.clone(),
        archive_keys: sm.archive_keys.shared_only(),
        providers: (*sm.embedding_providers).clone(),
        ..RestoredSecurity::default()
    }
}

/// The bytes of the `RestoreCatalog` a backup of `sm` keeps in its manifest.
fn backup_bytes(sm: &Group0Sm) -> Vec<u8> {
    let mut e = Encoder::new();
    let security = security_of(sm);
    teseladb_meta::command::encode_restore(&mut e, &sm.catalog, &sm.indexes, Some(&security));
    e.finish()
}

fn backup_of(sm: &Group0Sm) -> Group0Command {
    let bytes = backup_bytes(sm);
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
fn the_backups_catalog_carries_the_providers_with_their_keys_sealed() {
    let src = source();
    let Group0Command::RestoreCatalog { security, .. } = backup_of(&src) else { unreachable!() };
    let security = security.expect("a backup carries its security");
    let carried = security.providers.get(1, PROVIDER).expect("the provider travels");
    assert_eq!(Some(carried), src.embedding_providers.get(1, PROVIDER));
    let bytes = backup_bytes(&src);
    for plain in [test_key(1), test_key(2)] {
        assert!(!bytes.windows(plain.len()).any(|w| w == plain.as_slice()), "a key in clear");
    }
    let cmd = backup_of(&src);
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
}

#[test]
fn a_restore_with_providers_needs_every_node_to_read_format_29() {
    let Group0Command::RestoreCatalog { catalog, security, .. } = backup_of(&source()) else {
        unreachable!()
    };
    assert_eq!(
        restore_format(&catalog, security.as_deref()),
        Some(SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS)
    );
}

#[test]
fn a_restore_puts_the_providers_back_and_their_keys_open_with_the_restored_archive_key() {
    let src = source();
    let mut dst = cluster(false);
    assert_eq!(run(&mut dst, &backup_of(&src)), Group0Result::Ok);
    let p = dst.embedding_providers.get(1, PROVIDER).expect("restored provider");
    let before = src.embedding_providers.get(1, PROVIDER).unwrap();
    assert_eq!(
        ProviderConfig { version: 0, ..p.clone() },
        ProviderConfig { version: 0, ..before.clone() }
    );
    assert!(dst.archive_keys.keys.contains_key(&1), "the key that seals them comes back");
    let keys = [(KeyUse::Indexing, &p.indexing_key, 1), (KeyUse::Query, &p.query_key, 2)];
    for (use_, key, salt) in keys {
        let key = key.as_ref().expect("sealed key");
        let aad = secret_aad(1, PROVIDER, use_);
        assert_eq!(open_secret(&ring(&ARCHIVE_KEY), &aad, &key.sealed).unwrap(), test_key(salt));
    }
    let names = dst.embedding_models.provider_models.get(&1).expect("the provider's models");
    assert!(names.contains(MODEL));
    // The restored provider is configured like any other: clearing it takes its models out of the catalog.
    let change = ProviderChange::Clear(PROVIDER.to_owned());
    let cleared = run(&mut dst, &Group0Command::SetEmbeddingProvider { tenant: 1, change });
    assert_eq!(cleared, Group0Result::Ok);
    assert!(!dst.embedding_models.provider_models.contains_key(&1));
}

#[test]
fn a_restore_replaces_the_clusters_providers_with_versions_it_never_gave() {
    let src = source();
    let mut dst = cluster(true);
    set(&mut dst, 1, provider(1, "own", "own-model"));
    for _ in 0..5 {
        set(&mut dst, 1, provider(1, "own", "own-model"));
    }
    let seen = dst.embedding_providers.get(1, "own").unwrap().version;
    let mut dst_without_keys = dst.clone();
    dst_without_keys.archive_keys = Default::default();
    assert_eq!(run(&mut dst_without_keys, &backup_of(&src)), Group0Result::Ok);
    let dst = dst_without_keys;
    assert!(dst.embedding_providers.get(1, "own").is_none(), "the backup's providers replace them");
    let restored = dst.embedding_providers.get(1, PROVIDER).unwrap().version;
    let original = src.embedding_providers.get(1, PROVIDER).unwrap().version;
    assert!(restored > seen && restored > original, "{restored} after {seen} and {original}");
    let names = dst.embedding_models.provider_models.get(&1).unwrap();
    assert!(names.contains(MODEL) && !names.contains("own-model"));
}

const INDEX: [u8; 12] = [6; 12];

/// [`source`] with a collection of tenant 1 whose search index embeds with the provider's [`MODEL`].
fn source_with_index() -> Group0Sm {
    let mut sm = source();
    let ns = Namespace { db: qualified_db(1, "shop"), coll: "pets".into() };
    let options = Document::new().to_bytes().unwrap();
    let create = CatalogCommand::Create { ns, uuid: [9; 16], options, if_absent: false };
    let Group0Result::Collection(c) = run(&mut sm, &Group0Command::Catalog(create)) else {
        panic!("collection")
    };
    let pin = SearchModelPin {
        name: MODEL.to_owned(),
        version: 0,
        sha256: [0; 32],
        tokenizer_version: 0,
        chunker_version: 1,
    };
    assert!(pin.is_provider());
    let index = IndexCommand::CreateSearch {
        id: INDEX,
        at_ms: 1_000,
        collection: c.id,
        name: "ae".into(),
        kind: SearchIndexKind::VectorSearch,
        definition: vec![1],
        models: vec![pin],
    };
    assert_eq!(run(&mut sm, &Group0Command::Indexes(index)), Group0Result::Ok);
    sm
}

#[test]
fn a_restore_brings_back_an_index_that_embeds_with_a_providers_model() {
    let src = source_with_index();
    let mut dst = cluster(false);
    assert_eq!(run(&mut dst, &backup_of(&src)), Group0Result::Ok);
    assert_eq!(dst.indexes.search.len(), 1, "the provider's index comes back");
    assert!(dst.embedding_providers.with_model(1, MODEL).is_some());
}

#[test]
fn an_index_whose_providers_model_the_backup_lacks_refuses_the_restore() {
    let src = source_with_index();
    let Group0Command::RestoreCatalog { catalog, indexes, security } = backup_of(&src) else {
        unreachable!()
    };
    let mut security = security.expect("a backup carries its security");
    security.providers = Default::default();
    let cmd = Group0Command::RestoreCatalog { catalog, indexes, security: Some(security) };
    let mut dst = cluster(false);
    assert_eq!(
        run(&mut dst, &cmd),
        Group0Result::Err(Group0Error::EmbeddingModel(ModelError::NotFound))
    );
    assert!(dst.indexes.search.is_empty() && dst.embedding_providers.is_empty());
}

fn entry(name: &str) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: Vec::new(),
        sha256: [0x31; 32],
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
        state: ModelState::Ready,
        pinned_by: BTreeMap::new(),
        memory_bytes: 1 << 16,
        operator_set: 0,
    }
}

#[test]
fn a_provider_model_named_as_a_model_of_the_cluster_refuses_the_restore_before_anything_changes() {
    let src = source();
    let mut dst = cluster(false);
    dst.embedding_models.models.insert(entry(MODEL).key(), entry(MODEL));
    let before = (dst.embedding_models.clone(), dst.embedding_providers.clone());
    assert_eq!(
        run(&mut dst, &backup_of(&src)),
        Group0Result::Err(Group0Error::EmbeddingModel(ModelError::NameTaken))
    );
    assert_eq!((dst.embedding_models.clone(), dst.embedding_providers.clone()), before);
    assert!(dst.tenants.name_of(1).is_some() && dst.archive_keys.is_empty());
}
