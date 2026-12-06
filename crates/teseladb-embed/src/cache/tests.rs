//! 026 T103 (FR-040, FR-049): the cache of embedded queries of a core.

use super::*;

const SHA: [u8; 32] = [0x5a; 32];

fn model() -> ModelIdentity {
    ModelIdentity::Cluster { name: "acme/static".to_owned(), version: 1, sha256: SHA }
}

fn key(tenant: u32, text: &str) -> QueryKey {
    QueryKey::new(tenant, model(), 4, EmbedMode::Query, text)
}

fn vector(x: f32) -> Vec<f32> {
    vec![x; 4]
}

#[test]
fn a_query_embedded_once_is_found_again() {
    let mut c = QueryCache::new(1 << 20);
    assert_eq!(c.get(&key(1, "red shoes")), None);
    assert!(c.insert(key(1, "red shoes"), vector(0.5)));
    assert_eq!(c.get(&key(1, "red shoes")), Some(&vector(0.5)[..]));
    assert_eq!((c.hits(), c.misses()), (1, 1));
    assert_eq!(c.len(), 1);
}

#[test]
fn a_tenant_never_hits_the_entry_of_another() {
    let mut c = QueryCache::new(1 << 20);
    assert!(c.insert(key(1, "red shoes"), vector(0.5)));
    assert_eq!(c.get(&key(2, "red shoes")), None);
    assert_eq!(c.misses(), 1);
}

#[test]
fn every_part_of_the_key_tells_two_entries_apart() {
    let base = key(1, "red shoes");
    let other_sha =
        ModelIdentity::Cluster { name: "acme/static".to_owned(), version: 1, sha256: [0; 32] };
    let other_version =
        ModelIdentity::Cluster { name: "acme/static".to_owned(), version: 2, sha256: SHA };
    let other_name =
        ModelIdentity::Cluster { name: "acme/other".to_owned(), version: 1, sha256: SHA };
    let provider = ModelIdentity::Provider {
        provider: "p".to_owned(),
        model: "acme/static".to_owned(),
        config_version: 1,
    };
    let newer_config = ModelIdentity::Provider {
        provider: "p".to_owned(),
        model: "acme/static".to_owned(),
        config_version: 2,
    };
    let others = [
        QueryKey::new(1, other_sha, 4, EmbedMode::Query, "red shoes"),
        QueryKey::new(1, other_version, 4, EmbedMode::Query, "red shoes"),
        QueryKey::new(1, other_name, 4, EmbedMode::Query, "red shoes"),
        QueryKey::new(1, provider.clone(), 4, EmbedMode::Query, "red shoes"),
        QueryKey::new(1, newer_config, 4, EmbedMode::Query, "red shoes"),
        QueryKey::new(1, model(), 8, EmbedMode::Query, "red shoes"),
        QueryKey::new(1, model(), 4, EmbedMode::Document, "red shoes"),
        key(1, "red shoe"),
    ];
    let mut c = QueryCache::new(1 << 20);
    assert!(c.insert(base.clone(), vector(0.5)));
    assert!(c.insert(QueryKey::new(1, provider, 4, EmbedMode::Query, "x"), vector(0.1)));
    for k in &others {
        assert_ne!(k, &base);
        assert_eq!(c.get(k), None, "{k:?}");
    }
    assert_eq!(c.get(&base), Some(&vector(0.5)[..]));
}

#[test]
fn the_key_keeps_the_text_digest_and_not_the_text() {
    let k = key(1, "red shoes");
    assert_eq!(k.text_sha256(), &teseladb_hash::sha256(b"red shoes"));
}

#[test]
fn the_least_recently_used_entry_leaves_first() {
    let one = QueryKey::entry_bytes(&key(1, "a"), 4);
    let mut c = QueryCache::new(one * 2);
    assert!(c.insert(key(1, "a"), vector(1.0)));
    assert!(c.insert(key(1, "b"), vector(2.0)));
    // Using "a" makes "b" the least recently used.
    assert!(c.get(&key(1, "a")).is_some());
    assert!(c.insert(key(1, "c"), vector(3.0)));
    assert_eq!(c.get(&key(1, "b")), None, "b left");
    assert!(c.get(&key(1, "a")).is_some());
    assert!(c.get(&key(1, "c")).is_some());
    assert_eq!(c.evictions(), 1);
}

#[test]
fn the_bytes_never_pass_the_capacity() {
    let one = QueryKey::entry_bytes(&key(1, "a"), 4);
    let capacity = one * 3 + one / 2;
    let mut c = QueryCache::new(capacity);
    // Under Miri a dozen inserts already evict several times over; natively, a hundred.
    let inserts: u32 = if cfg!(miri) { 12 } else { 100 };
    for i in 0..inserts {
        assert!(c.insert(key(i % 7, &i.to_string()), vector(f32::from(u16::try_from(i).unwrap()))));
        assert!(c.bytes() <= capacity, "{} > {capacity}", c.bytes());
    }
    assert_eq!(c.len(), 3);
    assert_eq!(c.bytes(), one * 3);
}

#[test]
fn an_entry_larger_than_the_cache_is_not_kept() {
    let mut c = QueryCache::new(QueryKey::entry_bytes(&key(1, "a"), 4) - 1);
    assert!(!c.insert(key(1, "a"), vector(1.0)));
    assert_eq!((c.len(), c.bytes()), (0, 0));
    assert!(c.is_empty());
    let mut kept = QueryCache::new(1 << 20);
    assert!(kept.insert(key(1, "a"), vector(1.0)));
    assert!(!kept.is_empty());
}

#[test]
fn inserting_a_key_again_replaces_its_vector_and_its_bytes() {
    let mut c = QueryCache::new(1 << 20);
    assert!(c.insert(key(1, "a"), vector(1.0)));
    let bytes = c.bytes();
    assert!(c.insert(key(1, "a"), vector(2.0)));
    assert_eq!(c.bytes(), bytes);
    assert_eq!(c.len(), 1);
    assert_eq!(c.get(&key(1, "a")), Some(&vector(2.0)[..]));
}

#[test]
fn the_bytes_count_the_vector_and_the_provider_names() {
    let small = QueryKey::entry_bytes(&key(1, "a"), 4);
    assert_eq!(QueryKey::entry_bytes(&key(1, "a"), 8), small + 16, "four bytes per dimension");
    let named = |provider: &str| {
        let m = ModelIdentity::Provider {
            provider: provider.to_owned(),
            model: "m".to_owned(),
            config_version: 1,
        };
        QueryKey::entry_bytes(&QueryKey::new(1, m, 4, EmbedMode::Query, "a"), 4)
    };
    assert!(named("longer-provider-name") > named("p"));
}

#[test]
fn a_smaller_capacity_evicts_down_to_it() {
    let one = QueryKey::entry_bytes(&key(1, "a"), 4);
    let mut c = QueryCache::new(one * 4);
    for t in ["a", "b", "c", "d"] {
        assert!(c.insert(key(1, t), vector(1.0)));
    }
    c.set_capacity(one * 2);
    assert_eq!(c.len(), 2);
    assert!(c.get(&key(1, "a")).is_none() && c.get(&key(1, "b")).is_none());
    assert!(c.get(&key(1, "c")).is_some() && c.get(&key(1, "d")).is_some());
    assert_eq!(c.capacity(), one * 2);
}
