//! The footers, page indexes and Bloom filters of archived files a node keeps for the SQL scans of the archive (025
//! FR-067, T240): each piece of a fragment opens the files of its read, and without them would read those byte
//! ranges again from the store.
//!
//! A range is kept by the object, the version of the object its manifest entry names ([`ObjectVersion`]: its bytes in
//! the store and the checksum of its documents), where the range starts and its length. An object written again under
//! its name (a store restored, a job that ran twice) is another version, so nothing kept of the old one is taken for
//! it. The ranges go least recently used first past the cache's bytes.

use std::collections::BTreeMap;
use std::ops::Deref;

/// An object of the store as its manifest entry names it: its bytes in the store and the checksum of its documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ObjectVersion {
    /// The object's bytes in the store: a sealed object is longer than its file.
    pub bytes: u64,
    /// The checksum of its documents, as the manifest has it.
    pub checksum: u64,
}

/// The key of a kept range: the object, which of its versions, where the range starts and its length.
pub type FooterKey = (String, ObjectVersion, u64, u32);

/// The byte ranges of files' footers and page indexes a node read, by [`FooterKey`], least recently used first out
/// past [`FooterCache::limit`] bytes. `V` holds a range's bytes (shared between the cache and the reads it answers).
#[derive(Debug, Clone)]
pub struct FooterCache<V> {
    ranges: BTreeMap<FooterKey, (V, u64)>,
    bytes: usize,
    limit: usize,
    tick: u64,
    hits: u64,
    misses: u64,
}

impl<V: Clone + Deref<Target = Vec<u8>>> FooterCache<V> {
    /// An empty cache that keeps at most `limit` bytes.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self { ranges: BTreeMap::new(), bytes: 0, limit, tick: 0, hits: 0, misses: 0 }
    }

    /// The range kept at `key`, counted as a hit, or `None`, counted as a miss.
    pub fn get(&mut self, key: &FooterKey) -> Option<V> {
        self.tick += 1;
        let tick = self.tick;
        // Faulty variant (025 FR-067, lane SIM1): a range is kept by the object's name and its place from the object's
        // end, its version left out, so a range kept of another version is taken for this one whatever their lengths
        // (a footer is always read at the end); the simulator's `sql-archive` workload writes an object again under
        // its name and its SQL reads meet the old footer.
        #[cfg(teseladb_bug = "sql_footer_cache_ignores_version")]
        let found = {
            let (object, version, offset, len) = key;
            let from_end = version.bytes.saturating_sub(*offset);
            self.ranges
                .iter_mut()
                .find(|((o, v, at, l), _)| {
                    o == object && l == len && v.bytes.saturating_sub(*at) == from_end
                })
                .map(|(_, kept)| kept)
        };
        #[cfg(not(teseladb_bug = "sql_footer_cache_ignores_version"))]
        let found = self.ranges.get_mut(key);
        match found {
            Some((bytes, used)) => {
                *used = tick;
                self.hits += 1;
                Some(bytes.clone())
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    /// Keeps `bytes` at `key`, the least recently used ranges going out past the limit; a range larger than the whole
    /// cache is not kept.
    pub fn put(&mut self, key: FooterKey, bytes: V) {
        if bytes.len() > self.limit {
            return;
        }
        self.tick += 1;
        self.bytes += bytes.len();
        if let Some((old, _)) = self.ranges.insert(key, (bytes, self.tick)) {
            self.bytes -= old.len();
        }
        while self.bytes > self.limit {
            // Past the limit some range is kept: the least recently used one goes out.
            let oldest =
                self.ranges.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| k.clone());
            let Some((gone, _)) = oldest.and_then(|key| self.ranges.remove(&key)) else {
                break;
            };
            self.bytes -= gone.len();
        }
    }

    /// Drops the ranges of the objects `forgotten` says. The counters of hits and misses go on: `serverStatus` shows
    /// them since the process started.
    pub fn drop_objects(&mut self, forgotten: impl Fn(&str) -> bool) {
        let mut freed = 0;
        self.ranges.retain(|(object, ..), (bytes, _)| {
            let keep = !forgotten(object);
            if !keep {
                freed += bytes.len();
            }
            keep
        });
        self.bytes = self.bytes.saturating_sub(freed);
    }

    /// Whether a range is kept at `key` exactly (neither a hit nor a miss).
    #[must_use]
    pub fn contains(&self, key: &FooterKey) -> bool {
        self.ranges.contains_key(key)
    }

    /// The ranges kept.
    #[must_use]
    pub fn entries(&self) -> usize {
        self.ranges.len()
    }

    /// The bytes kept.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The most bytes kept.
    #[must_use]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// The lookups a kept range answered.
    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// The lookups no kept range answered.
    #[must_use]
    pub fn misses(&self) -> u64 {
        self.misses
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use super::*;

    fn key(object: &str, checksum: u64) -> FooterKey {
        (object.to_owned(), ObjectVersion { bytes: 256, checksum }, 192, 64)
    }

    #[test]
    fn a_range_kept_of_one_version_of_an_object_is_never_taken_for_another() {
        let mut cache = FooterCache::new(1 << 20);
        cache.put(key("o", 1), Rc::new(vec![1; 64]));

        assert_eq!(cache.get(&key("o", 1)).map(|b| b[0]), Some(1));
        assert!(cache.get(&key("o", 2)).is_none(), "another version of the same object");
        assert_eq!((cache.hits(), cache.misses()), (1, 1));
    }

    #[test]
    fn the_ranges_kept_go_least_recently_used_first_and_forget_keeps_the_counters() {
        let mut cache = FooterCache::new(100);
        cache.put(key("a", 1), Rc::new(vec![1; 40]));
        cache.put(key("b", 1), Rc::new(vec![2; 40]));
        assert!(cache.get(&key("a", 1)).is_some());
        cache.put(key("c", 1), Rc::new(vec![3; 40]));
        assert!(cache.bytes() <= cache.limit());
        assert!(!cache.contains(&key("b", 1)), "the least recently used went out");
        assert!(cache.contains(&key("a", 1)) && cache.contains(&key("c", 1)));
        cache.put(key("d", 1), Rc::new(vec![4; 101]));
        assert!(!cache.contains(&key("d", 1)), "larger than the cache");

        cache.drop_objects(|object| object == "a");

        assert_eq!((cache.entries(), cache.bytes()), (1, 40));
        assert_eq!((cache.hits(), cache.misses()), (1, 0));
    }

    #[test]
    fn a_range_kept_again_at_its_key_replaces_the_old_one_and_its_bytes() {
        let mut cache = FooterCache::new(100);
        cache.put(key("a", 1), Rc::new(vec![1; 40]));
        cache.put(key("a", 1), Rc::new(vec![2; 30]));
        assert_eq!((cache.entries(), cache.bytes()), (1, 30));
        assert_eq!(cache.get(&key("a", 1)).map(|b| b[0]), Some(2));
    }
}
