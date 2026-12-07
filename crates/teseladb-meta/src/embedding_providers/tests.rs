//! 026 T178 (FR-062, FR-063): the configuration of the embedding providers in Group 0.

use std::collections::BTreeMap;

use teseladb_crypto::at_rest::{AtRestError, CipherMode, KeyRing};
use teseladb_types::NodeId;

use super::*;
use crate::catalog::{CatalogCommand, Namespace};
use crate::command::{Group0Command, NodeAddrs};
use crate::embedding_models::{
    ArchValue, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
};
use crate::indexes::{SearchIndexEntry, SearchIndexKind, SearchIndexStatus, SearchModelPin};

const ENDPOINT: &str = "https://embeddings.example.net";
/// The cluster's archive key that seals the providers' keys, as the node that made it drew it.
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

/// A cluster of one node with tenant 1 (`t1`) and tenant 2 (`t2`), and archive key 1, which node 1 made: wrapped with
/// its master key `[1; 32]` and with the ring every node derives from the PKI ([`PKI_KEY`]).
fn cluster() -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 2, ..NodeAddrs::default() },
        cert_fingerprint: [1; 32],
    };
    sm.apply_command(1, &boot);
    for (i, t) in ["t1", "t2"].into_iter().enumerate() {
        let r = sm.apply_command(2 + i as u64, &Group0Command::CreateTenant { name: t.to_owned() });
        assert_eq!(r, Group0Result::Tenant(i as u32 + 1));
    }
    let key = Group0Command::ArchiveKey {
        key_id: 1,
        node: NodeId(1),
        wrapped: ring(&[1; 32]).wrap_key(&ARCHIVE_KEY).unwrap().to_vec(),
        shared: Some(ring(&PKI_KEY).wrap_key(&ARCHIVE_KEY).unwrap().to_vec()),
    };
    assert_eq!(sm.apply_command(4, &key), Group0Result::Ok);
    sm
}

fn sealed(tenant: u32, provider: &str, key: KeyUse, plain: &[u8]) -> SealedSecret {
    let aad = secret_aad(tenant, provider, key);
    SealedSecret { key_id: 1, sealed: seal_secret(&ring(&ARCHIVE_KEY), &aad, plain).unwrap() }
}

fn model(name: &str) -> ProviderModel {
    ProviderModel { name: name.to_owned(), dimensions: 1024, matryoshka_dimensions: vec![256, 512] }
}

fn provider(tenant: u32, name: &str, models: &[&str]) -> ProviderConfig {
    ProviderConfig {
        indexing_key: Some(sealed(tenant, name, KeyUse::Indexing, &test_key(1))),
        query_key: Some(sealed(tenant, name, KeyUse::Query, &test_key(2))),
        models: models.iter().map(|m| model(m)).collect(),
        ..ProviderConfig::new(name, ProviderApi::WithRerank, ENDPOINT)
    }
}

fn set(sm: &mut Group0Sm, at: u64, tenant: u32, c: ProviderConfig) -> Group0Result {
    let change = ProviderChange::Set(Box::new(c));
    sm.apply_command(at, &Group0Command::SetEmbeddingProvider { tenant, change })
}

fn clear(sm: &mut Group0Sm, at: u64, tenant: u32, name: &str) -> Group0Result {
    let change = ProviderChange::Clear(name.to_owned());
    sm.apply_command(at, &Group0Command::SetEmbeddingProvider { tenant, change })
}

fn refused(e: ProviderError) -> Group0Result {
    Group0Result::Err(Group0Error::EmbeddingProvider(e))
}

#[test]
fn a_provider_is_added_changed_and_taken_out_with_its_models_in_the_catalog() {
    let mut sm = cluster();
    assert_eq!(
        set(&mut sm, 10, 1, provider(1, "remote", &["embed-a", "embed-b"])),
        Group0Result::Ok
    );
    let p = sm.embedding_providers.get(1, "remote").expect("the provider");
    assert_eq!((p.endpoint.as_str(), p.models.len()), (ENDPOINT, 2));
    assert_eq!(p.timeout_ms, DEFAULT_TIMEOUT_MS);
    let names =
        |sm: &Group0Sm| sm.embedding_models.provider_models.get(&1).cloned().unwrap_or_default();
    assert_eq!(names(&sm), BTreeSet::from(["embed-a".to_owned(), "embed-b".to_owned()]));

    // A change replaces the whole configuration, its models included.
    let changed = ProviderConfig { timeout_ms: 5_000, ..provider(1, "remote", &["embed-c"]) };
    assert_eq!(set(&mut sm, 11, 1, changed), Group0Result::Ok);
    assert_eq!(sm.embedding_providers.get(1, "remote").unwrap().timeout_ms, 5_000);
    assert_eq!(names(&sm), BTreeSet::from(["embed-c".to_owned()]));
    assert_eq!(sm.embedding_providers.of(1).count(), 1, "one provider per tenant and name");

    assert_eq!(clear(&mut sm, 12, 1, "remote"), Group0Result::Ok);
    assert!(sm.embedding_providers.get(1, "remote").is_none());
    assert!(names(&sm).is_empty());
    assert!(sm.embedding_providers.is_empty());
    assert_eq!(clear(&mut sm, 13, 1, "remote"), refused(ProviderError::NotFound));
}

#[test]
fn taking_out_one_of_two_providers_keeps_the_other_and_its_models() {
    let mut sm = cluster();
    assert_eq!(set(&mut sm, 10, 1, provider(1, "first", &["embed-a"])), Group0Result::Ok);
    assert_eq!(set(&mut sm, 11, 1, provider(1, "second", &["embed-b"])), Group0Result::Ok);
    assert_eq!(clear(&mut sm, 12, 1, "first"), Group0Result::Ok);
    assert!(sm.embedding_providers.get(1, "first").is_none());
    assert!(sm.embedding_providers.get(1, "second").is_some());
    let names = sm.embedding_models.provider_models.get(&1).cloned().unwrap_or_default();
    assert_eq!(names, BTreeSet::from(["embed-b".to_owned()]));
}

#[test]
fn a_key_given_again_counts_as_changed() {
    let before = ProviderConfig { indexing_key: None, query_key: None, ..provider(1, "p", &[]) };
    let with_keys = provider(1, "p", &[]);
    let changed = with_keys.changed_fields(Some(&before));
    assert!(changed.contains(&"indexingKey") && changed.contains(&"queryKey"), "{changed:?}");
    let without = ProviderConfig { indexing_key: None, query_key: None, ..with_keys.clone() };
    let changed = without.changed_fields(Some(&with_keys));
    assert!(changed.contains(&"indexingKey") && changed.contains(&"queryKey"), "{changed:?}");
    assert!(before.changed_fields(Some(&before)).is_empty());
}

#[test]
fn the_version_goes_up_with_every_change_and_never_repeats_after_a_clear() {
    let mut sm = cluster();
    let mut seen = Vec::new();
    for at in 10..13 {
        assert_eq!(set(&mut sm, at, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
        seen.push(sm.embedding_providers.get(1, "remote").unwrap().version);
    }
    assert_eq!(clear(&mut sm, 13, 1, "remote"), Group0Result::Ok);
    assert_eq!(set(&mut sm, 14, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
    seen.push(sm.embedding_providers.get(1, "remote").unwrap().version);
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
    // The version is Group 0's: the one the entry carries does not count.
    let forged = ProviderConfig { version: 1_000, ..provider(1, "remote", &["embed-a"]) };
    assert_eq!(set(&mut sm, 15, 1, forged), Group0Result::Ok);
    assert_eq!(sm.embedding_providers.get(1, "remote").unwrap().version, seen[3] + 1);
}

#[test]
fn two_tenants_have_providers_of_the_same_name_and_models_apart() {
    let mut sm = cluster();
    assert_eq!(set(&mut sm, 10, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
    assert_eq!(set(&mut sm, 11, 2, provider(2, "remote", &["embed-a"])), Group0Result::Ok);
    let other = ProviderConfig { endpoint: format!("{ENDPOINT}/v2"), ..provider(0, "remote", &[]) };
    assert_eq!(set(&mut sm, 12, 0, other), Group0Result::Ok, "the default tenant has its own");
    assert_eq!(sm.embedding_providers.get(1, "remote").unwrap().endpoint, ENDPOINT);
    assert_eq!(sm.embedding_providers.get(0, "remote").unwrap().endpoint, format!("{ENDPOINT}/v2"));
    assert_eq!(clear(&mut sm, 13, 1, "remote"), Group0Result::Ok);
    assert!(sm.embedding_providers.get(2, "remote").is_some(), "the other tenant keeps its own");
    assert!(sm.embedding_models.provider_models.get(&2).is_some_and(|n| n.contains("embed-a")));
    // A tenant Group 0 does not have.
    let r = set(&mut sm, 14, 9, provider(9, "remote", &[]));
    assert_eq!(r, Group0Result::Err(Group0Error::TenantNotFound));
    // A tenant that goes takes its providers and their models.
    assert_eq!(clear(&mut sm, 15, 0, "remote"), Group0Result::Ok);
    assert_eq!(
        sm.apply_command(16, &Group0Command::DropTenant { name: "t2".to_owned() }),
        Group0Result::Ok
    );
    assert!(sm.embedding_providers.is_empty());
    assert!(sm.embedding_models.provider_models.is_empty());
}

fn cluster_model(name: &str) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: "static".to_owned(),
        architecture: vec![("scale".to_owned(), ArchValue::Float(0.5f32.to_bits()))],
        sha256: [3; 32],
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
        source: ModelSource::Custom,
        state: ModelState::Ready,
        pinned_by: BTreeMap::new(),
        memory_bytes: 1 << 20,
        operator_set: 0,
    }
}

#[test]
fn a_model_name_another_model_has_is_refused() {
    let mut sm = cluster();
    let own = cluster_model("acme/own");
    sm.embedding_models.models.insert(own.key(), own);
    let r = set(&mut sm, 10, 1, provider(1, "remote", &["acme/own"]));
    assert_eq!(r, refused(ProviderError::Model(ModelError::NameTaken)));
    let r = set(&mut sm, 11, 1, provider(1, "remote", &["teseladb/x"]));
    assert_eq!(r, refused(ProviderError::Model(ModelError::ReservedName)));
    // Twice in the provider, a rerank model with an embedding model's name, or another provider's of the tenant.
    let r = set(&mut sm, 12, 1, provider(1, "remote", &["embed-a", "embed-a"]));
    assert_eq!(r, refused(ProviderError::RepeatedModel));
    let rerank = ProviderConfig {
        rerank_models: vec!["embed-a".to_owned()],
        ..provider(1, "remote", &["embed-a"])
    };
    assert_eq!(set(&mut sm, 13, 1, rerank), refused(ProviderError::RepeatedModel));
    assert_eq!(set(&mut sm, 14, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
    let r = set(&mut sm, 15, 1, provider(1, "second", &["embed-a"]));
    assert_eq!(r, refused(ProviderError::RepeatedModel));
    assert!(sm.embedding_providers.get(1, "second").is_none());
}

#[test]
fn an_endpoint_that_is_not_https_or_carries_credentials_is_refused() {
    let mut sm = cluster();
    for endpoint in [
        "http://embeddings.example.net",
        "https://user:pass@embeddings.example.net",
        "https://token@embeddings.example.net/v1",
        "https://",
        "https:///v1",
        "ftp://embeddings.example.net",
        "embeddings.example.net",
        "https://embeddings.example.net/a b",
        "https://embeddings.example.net:",
        "https://embeddings.example.net:84a3/api",
        &format!("https://embeddings.example.net/{}", "a".repeat(MAX_ENDPOINT)),
    ] {
        let c = ProviderConfig { endpoint: endpoint.to_owned(), ..provider(1, "remote", &[]) };
        assert_eq!(set(&mut sm, 10, 1, c), refused(ProviderError::InvalidEndpoint), "{endpoint}");
    }
    for endpoint in ["https://embeddings.example.net:8443/api", "https://10.1.2.3"] {
        let c = ProviderConfig { endpoint: endpoint.to_owned(), ..provider(1, "remote", &[]) };
        assert_eq!(set(&mut sm, 11, 1, c), Group0Result::Ok, "{endpoint}");
    }
}

#[test]
fn a_ninth_provider_and_a_sixty_fifth_model_are_refused() {
    let mut sm = cluster();
    for i in 0..MAX_PROVIDERS {
        let name = format!("p{i}");
        let c = provider(1, &name, &[&format!("m{i}")]);
        assert_eq!(set(&mut sm, 10 + i as u64, 1, c), Group0Result::Ok);
    }
    let r = set(&mut sm, 20, 1, provider(1, "ninth", &[]));
    assert_eq!(r, refused(ProviderError::TooManyProviders));
    // A change of one of the eight is not a ninth.
    assert_eq!(set(&mut sm, 21, 1, provider(1, "p0", &["m0"])), Group0Result::Ok);

    let names: Vec<String> = (0..MAX_MODELS).map(|i| format!("x{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(set(&mut sm, 22, 2, provider(2, "big", &refs)), Group0Result::Ok);
    let over =
        ProviderConfig { rerank_models: vec!["rerank-1".to_owned()], ..provider(2, "big", &refs) };
    assert_eq!(set(&mut sm, 23, 2, over), refused(ProviderError::TooManyModels));
}

#[test]
fn invalid_names_models_and_limits_are_refused() {
    let mut sm = cluster();
    let long = "n".repeat(MAX_NAME + 1);
    assert_eq!(set(&mut sm, 10, 1, provider(1, "", &[])), refused(ProviderError::InvalidName));
    assert_eq!(set(&mut sm, 11, 1, provider(1, &long, &[])), refused(ProviderError::InvalidName));
    assert_eq!(set(&mut sm, 12, 1, provider(1, "p", &[""])), refused(ProviderError::InvalidName));
    let flat = ProviderModel { name: "m".to_owned(), dimensions: 0, matryoshka_dimensions: vec![] };
    let c = ProviderConfig { models: vec![flat], ..provider(1, "p", &[]) };
    assert_eq!(set(&mut sm, 13, 1, c), refused(ProviderError::InvalidModel));
    let down = ProviderModel {
        name: "m".to_owned(),
        dimensions: 512,
        matryoshka_dimensions: vec![256, 128],
    };
    let c = ProviderConfig { models: vec![down], ..provider(1, "p", &[]) };
    assert_eq!(set(&mut sm, 14, 1, c), refused(ProviderError::InvalidModel));
    let above =
        ProviderModel { name: "m".to_owned(), dimensions: 512, matryoshka_dimensions: vec![1024] };
    let c = ProviderConfig { models: vec![above], ..provider(1, "p", &[]) };
    assert_eq!(set(&mut sm, 15, 1, c), refused(ProviderError::InvalidModel));
    let empty = ProviderModel {
        name: "m".to_owned(),
        dimensions: 512,
        matryoshka_dimensions: vec![0, 256],
    };
    let c = ProviderConfig { models: vec![empty], ..provider(1, "p", &[]) };
    assert_eq!(set(&mut sm, 15, 1, c), refused(ProviderError::InvalidModel));
    for c in [
        ProviderConfig { timeout_ms: 0, ..provider(1, "p", &[]) },
        ProviderConfig { max_batch_texts: 0, ..provider(1, "p", &[]) },
        ProviderConfig { max_batch_tokens: 0, ..provider(1, "p", &[]) },
        ProviderConfig { max_connections: 0, ..provider(1, "p", &[]) },
    ] {
        assert_eq!(set(&mut sm, 16, 1, c), refused(ProviderError::InvalidLimits));
    }
}

#[test]
fn an_unknown_api_form_is_refused() {
    assert_eq!(ProviderApi::parse(PROVIDER_API_WITH_RERANK), Some(ProviderApi::WithRerank));
    assert_eq!(ProviderApi::parse(PROVIDER_API_PLAIN), Some(ProviderApi::Plain));
    assert_eq!(ProviderApi::parse("other"), None);
    assert_eq!(ProviderApi::parse(""), None);
    // An entry with an unknown form does not decode.
    let cmd = Group0Command::SetEmbeddingProvider {
        tenant: 1,
        change: ProviderChange::Set(Box::new(provider(1, "p", &["m"]))),
    };
    let mut bytes = cmd.encode();
    assert_eq!(Group0Command::decode(&bytes), Ok(cmd.clone()));
    // The byte of the form: the first one that differs from the same entry with the other form.
    let plain = ProviderConfig { api: ProviderApi::Plain, ..provider(1, "p", &["m"]) };
    let other = Group0Command::SetEmbeddingProvider {
        tenant: 1,
        change: ProviderChange::Set(Box::new(plain)),
    }
    .encode();
    let at = (0..bytes.len()).find(|i| bytes[*i] != other[*i]).unwrap();
    bytes[at] = 9;
    assert!(Group0Command::decode(&bytes).is_err());
}

#[test]
fn the_keys_are_sealed_with_the_cluster_key_and_nodes_with_other_master_keys_open_them() {
    let mut sm = cluster();
    let (indexing, query) = (test_key(1), test_key(2));
    assert_eq!(set(&mut sm, 10, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
    let p = sm.embedding_providers.get(1, "remote").unwrap().clone();
    let keys = &sm.archive_keys.keys[&1];

    // Node 1 opens the archive key with its own wrapping; node 2, whose master key is another, with the shared form
    // every node derives from the PKI. Both open both keys of the provider.
    let own = ring(&[1; 32]).unwrap_key(&keys.nodes[&NodeId(1)]).unwrap();
    let other_node = ring(&[2; 32]);
    assert_eq!(other_node.unwrap_key(&keys.nodes[&NodeId(1)]), Err(AtRestError::WrongKey));
    let shared = ring(&PKI_KEY).unwrap_key(&keys.shared).unwrap();
    for archive in [own, shared] {
        let cluster_ring = ring(&archive);
        for (key, use_, plain) in
            [(&p.indexing_key, KeyUse::Indexing, &indexing), (&p.query_key, KeyUse::Query, &query)]
        {
            let s = key.as_ref().unwrap();
            assert_eq!(s.key_id, 1);
            let aad = secret_aad(1, "remote", use_);
            assert_eq!(&open_secret(&cluster_ring, &aad, &s.sealed).unwrap(), plain);
        }
    }

    // A sealed key moved to another provider, another tenant or the other use does not open.
    let s = p.indexing_key.as_ref().unwrap();
    let cluster_ring = ring(&ARCHIVE_KEY);
    for aad in [
        secret_aad(1, "other", KeyUse::Indexing),
        secret_aad(2, "remote", KeyUse::Indexing),
        secret_aad(1, "remote", KeyUse::Query),
    ] {
        assert!(open_secret(&cluster_ring, &aad, &s.sealed).is_err());
    }
    assert!(
        open_secret(&ring(&[3; 32]), &secret_aad(1, "remote", KeyUse::Indexing), &s.sealed)
            .is_err()
    );
    // Bytes shorter than a wrapped key and its seal are no key at all.
    let aad = secret_aad(1, "remote", KeyUse::Indexing);
    assert_eq!(open_secret(&cluster_ring, &aad, &s.sealed[..3]), Err(AtRestError::Corrupt));

    // Never in clear: not in the snapshot, not in the entry, not in what the state prints.
    let snapshot = sm.encode_snapshot_as(crate::group0::SNAPSHOT_VERSION);
    let entry = Group0Command::SetEmbeddingProvider {
        tenant: 1,
        change: ProviderChange::Set(Box::new(p.clone())),
    }
    .encode();
    let printed = format!("{:?}", sm.embedding_providers).into_bytes();
    for plain in [&indexing, &query] {
        for bytes in [&snapshot, &entry, &printed] {
            assert!(!bytes.windows(plain.len()).any(|w| w == plain.as_slice()), "a key in clear");
        }
    }
}

#[test]
fn a_key_sealed_with_an_archive_key_the_cluster_lacks_or_does_not_share_is_refused() {
    let mut sm = cluster();
    let mut c = provider(1, "remote", &[]);
    c.indexing_key = Some(SealedSecret { key_id: 2, ..c.indexing_key.clone().unwrap() });
    assert_eq!(set(&mut sm, 10, 1, c), refused(ProviderError::UnsealedKey));
    let mut c = provider(1, "remote", &[]);
    c.query_key = Some(SealedSecret { key_id: 1, sealed: test_key(3) });
    assert_eq!(set(&mut sm, 11, 1, c), refused(ProviderError::UnsealedKey), "bytes in clear");
    // Archive key 2 without a shared form: the other nodes could not open what it seals.
    let lone = Group0Command::ArchiveKey {
        key_id: 2,
        node: NodeId(1),
        wrapped: ring(&[1; 32]).wrap_key(&[0x33; 32]).unwrap().to_vec(),
        shared: Some(Vec::new()),
    };
    assert_eq!(sm.apply_command(12, &lone), Group0Result::Ok);
    let mut c = provider(1, "remote", &[]);
    c.indexing_key = Some(SealedSecret { key_id: 2, ..c.indexing_key.clone().unwrap() });
    assert_eq!(set(&mut sm, 13, 1, c), refused(ProviderError::UnsealedKey));
    // Without keys the provider is kept, keyless.
    let bare = ProviderConfig::new("bare", ProviderApi::Plain, ENDPOINT);
    assert_eq!(set(&mut sm, 14, 1, bare), Group0Result::Ok);
}

#[test]
fn a_provider_a_search_index_uses_does_not_go() {
    let mut sm = cluster();
    assert_eq!(set(&mut sm, 10, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
    let create = CatalogCommand::Create {
        ns: Namespace { db: crate::tenants::qualified_db(1, "app"), coll: "docs".into() },
        uuid: [9; 16],
        options: vec![],
        if_absent: false,
    };
    let Group0Result::Collection(c) = sm.apply_command(11, &Group0Command::Catalog(create)) else {
        panic!("collection")
    };
    let index = SearchIndexEntry {
        id: [4; 12],
        collection: c.id,
        name: "semantic".to_owned(),
        kind: SearchIndexKind::VectorSearch,
        definition: Vec::new(),
        status: SearchIndexStatus::Ready,
        version: 0,
        defined_ms: 0,
        models: vec![SearchModelPin {
            name: "embed-a".to_owned(),
            version: 0,
            sha256: [0; 32],
            tokenizer_version: 0,
            chunker_version: 0,
        }],
    };
    let at = (index.collection, index.name.clone());
    sm.indexes.search.insert(at.clone(), index);
    assert_eq!(clear(&mut sm, 12, 1, "remote"), refused(ProviderError::InUse));
    // A change that drops the model it uses is refused too; one that keeps it is not.
    let r = set(&mut sm, 13, 1, provider(1, "remote", &["embed-b"]));
    assert_eq!(r, refused(ProviderError::InUse));
    assert_eq!(
        set(&mut sm, 14, 1, provider(1, "remote", &["embed-a", "embed-b"])),
        Group0Result::Ok
    );
    // The same model name in another tenant's index does not hold this tenant's provider.
    assert_eq!(set(&mut sm, 15, 2, provider(2, "remote", &["embed-a"])), Group0Result::Ok);
    assert_eq!(clear(&mut sm, 16, 2, "remote"), Group0Result::Ok);
    sm.indexes.search.remove(&at);
    assert_eq!(clear(&mut sm, 17, 1, "remote"), Group0Result::Ok);
}

#[test]
fn the_providers_travel_in_the_snapshot_and_the_entry_reads_back() {
    use teseladb_multiraft::StateMachine;
    let mut sm = cluster();
    assert_eq!(set(&mut sm, 10, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
    let plain = ProviderConfig {
        rerank_models: vec!["rerank-1".to_owned()],
        ..ProviderConfig::new("plain", ProviderApi::Plain, ENDPOINT)
    };
    assert_eq!(set(&mut sm, 11, 0, plain), Group0Result::Ok);
    let snap = sm.snapshot();
    let mut back = Group0Sm::default();
    back.restore(&snap).unwrap();
    assert_eq!(back.embedding_providers, sm.embedding_providers);
    let clear = Group0Command::SetEmbeddingProvider {
        tenant: 3,
        change: ProviderChange::Clear("remote".to_owned()),
    };
    assert_eq!(Group0Command::decode(&clear.encode()), Ok(clear));
}

#[test]
fn every_error_keeps_its_code() {
    let all =
        ProviderError::OWN.into_iter().chain(ModelError::ALL.into_iter().map(ProviderError::Model));
    for (i, e) in all.enumerate() {
        assert_eq!(usize::from(e.code()), i);
        assert_eq!(ProviderError::from_code(e.code()), Some(e));
    }
    assert_eq!(ProviderError::from_code(200), None);
}

#[test]
fn the_audit_names_the_fields_that_change_and_never_a_key() {
    let a = provider(1, "remote", &["embed-a"]);
    assert_eq!(
        a.changed_fields(None),
        ["api", "endpoint", "models", "rerankModels", "indexingKey", "queryKey"]
    );
    let keyless = ProviderConfig { indexing_key: None, query_key: None, ..a.clone() };
    let b = ProviderConfig { timeout_ms: 1, ..keyless.clone() };
    assert_eq!(b.changed_fields(Some(&keyless)), ["timeoutMillis"]);
    let printed = format!("{a:?}");
    assert!(printed.contains("SealedSecret { key_id: 1, len:"), "{printed}");
}

/// 026 T188 (FR-017, FR-072): a search index of a model of its tenant's provider pins that model, which only that
/// tenant's provider gives; the pin holds the provider while the index lives, and another tenant's provider of the
/// same name does not count.
#[test]
fn a_search_index_pins_a_model_of_its_tenants_provider() {
    let mut sm = cluster();
    assert_eq!(set(&mut sm, 10, 2, provider(2, "remote", &["embed-a"])), Group0Result::Ok);
    let create = CatalogCommand::Create {
        ns: Namespace { db: crate::tenants::qualified_db(1, "app"), coll: "docs".into() },
        uuid: [9; 16],
        options: vec![],
        if_absent: false,
    };
    let Group0Result::Collection(c) = sm.apply_command(11, &Group0Command::Catalog(create)) else {
        panic!("collection")
    };
    let pin = SearchModelPin::provider("embed-a", 1);
    assert!(pin.is_provider());
    let index = |id: u8| {
        Group0Command::Indexes(crate::indexes::IndexCommand::CreateSearch {
            id: [id; 12],
            at_ms: 0,
            collection: c.id,
            name: format!("semantic{id}"),
            kind: SearchIndexKind::VectorSearch,
            definition: Vec::new(),
            models: vec![pin.clone()],
        })
    };
    let missing = sm.apply_command(12, &index(1));
    assert_eq!(
        missing,
        Group0Result::Err(Group0Error::EmbeddingModel(
            crate::embedding_models::ModelError::NotFound
        )),
        "tenant 1 has no provider of the model"
    );
    assert_eq!(set(&mut sm, 13, 1, provider(1, "remote", &["embed-a"])), Group0Result::Ok);
    let created = sm.apply_command(14, &index(2));
    assert!(!matches!(created, Group0Result::Err(_)), "{created:?}");
    assert_eq!(clear(&mut sm, 15, 1, "remote"), refused(ProviderError::InUse));
    assert_eq!(clear(&mut sm, 16, 2, "remote"), Group0Result::Ok);
}
