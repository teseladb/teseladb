//! The cache of query vectors of each core (026 FR-040, FR-049, `data-model.md` §11).
//!
//! The coordinator embeds the text of a `$vectorSearch` query once; a core keeps the vector here, keyed by tenant, the
//! model's identity, the dimensions, the mode and the SHA-256 of the text, so that the same query on the same core
//! does not embed again. The tenant is part of the key: a tenant never hits an entry of another. The cache keeps the
//! digest of the text and never the text. Each core owns its cache and nothing in it is shared between threads (no
//! `Arc`, lock or atomic type); the server reads [`QueryCache::hits`], [`QueryCache::misses`] and
//! [`QueryCache::bytes`] into the metrics of its core.
//!
//! The bytes are bounded by `--embed-query-cache-bytes`: inserting past it evicts the least recently used entries
//! first, and an entry larger than the whole cache is not kept. Maps are ordered, so nothing here draws a random seed.

use std::collections::BTreeMap;
use std::mem::size_of;

/// Bytes of one dimension of a query vector (`f32`).
const DIMENSION_BYTES: u64 = 4;

/// The identity of a model in a key (FR-040): a model of the cluster (levels 1 and 2) by name, version and the
/// SHA-256 of its model file; a provider's model (level 3) by provider, model and the version of the provider's
/// configuration, so that a changed configuration does not answer with the vectors of the previous one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ModelIdentity {
    /// A model of the cluster's catalog.
    Cluster {
        /// Its name.
        name: String,
        /// Its version.
        version: u32,
        /// SHA-256 of its model file.
        sha256: [u8; 32],
    },
    /// A model of a tenant's provider.
    Provider {
        /// Name of the provider.
        provider: String,
        /// Name of the model at the provider.
        model: String,
        /// Version of the provider's configuration.
        config_version: u64,
    },
}

impl ModelIdentity {
    /// Bytes of its names, which the key holds on the heap.
    fn heap_bytes(&self) -> u64 {
        match self {
            ModelIdentity::Cluster { name, .. } => name.len() as u64,
            ModelIdentity::Provider { provider, model, .. } => {
                (provider.len() + model.len()) as u64
            }
        }
    }
}

/// How a text is embedded: as a query or as a document, with the prefix and the provider's input type of each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EmbedMode {
    /// The text of a query.
    Query,
    /// The text of a document.
    Document,
}

/// The key of an entry.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct QueryKey {
    tenant: u32,
    model: ModelIdentity,
    dimensions: u32,
    mode: EmbedMode,
    text_sha256: [u8; 32],
}

impl QueryKey {
    /// The key of `text` embedded for `tenant` with `model` in `dimensions` and `mode`.
    #[must_use]
    pub fn new(
        tenant: u32,
        model: ModelIdentity,
        dimensions: u32,
        mode: EmbedMode,
        text: &str,
    ) -> QueryKey {
        QueryKey {
            tenant,
            model,
            dimensions,
            mode,
            text_sha256: teseladb_hash::sha256(text.as_bytes()),
        }
    }

    /// The SHA-256 of the text, which the key keeps instead of the text.
    #[must_use]
    pub fn text_sha256(&self) -> &[u8; 32] {
        &self.text_sha256
    }

    /// The bytes an entry of `key` with a vector of `dimensions` counts against the cache: the key twice (in the
    /// entries and in the order of use) with its names, the use mark twice and the vector.
    #[must_use]
    pub fn entry_bytes(key: &QueryKey, dimensions: usize) -> u64 {
        let key_bytes = size_of::<QueryKey>() as u64 + key.model.heap_bytes();
        let entry = size_of::<Entry>() as u64 + size_of::<u64>() as u64;
        2 * key_bytes + entry + dimensions as u64 * DIMENSION_BYTES
    }
}

/// An entry: the vector and the mark of its last use.
#[derive(Debug)]
struct Entry {
    vector: Vec<f32>,
    used: u64,
    bytes: u64,
}

/// The cache of embedded queries of one core.
#[derive(Debug)]
pub struct QueryCache {
    capacity: u64,
    bytes: u64,
    /// The mark of the next use; it grows by one on each use.
    clock: u64,
    entries: BTreeMap<QueryKey, Entry>,
    /// The keys by the mark of their last use, the least recent first.
    by_use: BTreeMap<u64, QueryKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl QueryCache {
    /// An empty cache of at most `capacity` bytes (`--embed-query-cache-bytes`).
    #[must_use]
    pub fn new(capacity: u64) -> QueryCache {
        QueryCache {
            capacity,
            bytes: 0,
            clock: 0,
            entries: BTreeMap::new(),
            by_use: BTreeMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    fn tick(&mut self) -> u64 {
        let now = self.clock;
        self.clock += 1;
        now
    }

    /// The vector of `key`, counted as a hit and made the most recently used; `None` counted as a miss.
    pub fn get(&mut self, key: &QueryKey) -> Option<&[f32]> {
        let now = self.tick();
        let Some(entry) = self.entries.get_mut(key) else {
            self.misses += 1;
            return None;
        };
        self.hits += 1;
        let previous = std::mem::replace(&mut entry.used, now);
        if let Some(k) = self.by_use.remove(&previous) {
            self.by_use.insert(now, k);
        }
        Some(&entry.vector)
    }

    /// Keeps `vector` under `key`, evicting the least recently used entries until it fits, and replacing what `key`
    /// had. `false` when the entry is larger than the whole cache, which then keeps nothing of `key`.
    pub fn insert(&mut self, key: QueryKey, vector: Vec<f32>) -> bool {
        self.remove(&key);
        let bytes = QueryKey::entry_bytes(&key, vector.len());
        if bytes > self.capacity {
            return false;
        }
        self.evict_to(self.capacity - bytes);
        let used = self.tick();
        self.by_use.insert(used, key.clone());
        self.entries.insert(key, Entry { vector, used, bytes });
        self.bytes += bytes;
        true
    }

    /// Changes the capacity, evicting the least recently used entries down to it.
    pub fn set_capacity(&mut self, capacity: u64) {
        self.capacity = capacity;
        self.evict_to(capacity);
    }

    fn remove(&mut self, key: &QueryKey) {
        if let Some(old) = self.entries.remove(key) {
            self.by_use.remove(&old.used);
            self.bytes -= old.bytes;
        }
    }

    /// Evicts the least recently used entries until the cache holds at most `limit` bytes.
    fn evict_to(&mut self, limit: u64) {
        while self.bytes > limit {
            let Some((_, key)) = self.by_use.pop_first() else { return };
            if let Some(old) = self.entries.remove(&key) {
                self.bytes -= old.bytes;
                self.evictions += 1;
            }
        }
    }

    /// Bytes held now (`teseladb_embed_query_cache_bytes`).
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Its capacity in bytes.
    #[must_use]
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Entries held now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it holds no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Lookups that found their vector (`teseladb_embed_query_cache_hits_total`).
    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Lookups that did not.
    #[must_use]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// Entries evicted to make room.
    #[must_use]
    pub fn evictions(&self) -> u64 {
        self.evictions
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
