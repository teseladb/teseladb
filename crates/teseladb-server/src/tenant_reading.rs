//! The reading of the data each tenant uses in the cluster (007 FR-031), once in each epoch of
//! two seconds on every node, without reading again what did not change.
//!
//! A range wholly inside the tenant's keys answers from its state machine. The part of a range
//! that holds other tenants' data too had to be read key by key, every epoch: on the shared
//! cluster of dev, with a hundred tenants packed into a few ranges, the three nodes read the
//! same tens of thousands of keys every two seconds on their one core, and the backend's own
//! commands waited behind them. Now the node keeps what each such part held, with the counts the
//! range's state machine keeps of the tenant's collections that reach into it (007 FR-039) and
//! the identifiers and states of their indexes, and reads the part again only when one of those
//! changed, a count is estimated, an index is being built, or the part held a key of a
//! collection the catalog no longer has (a dropped collection not purged yet).
//!
//! The derived writes of a tenant's documents (026 FR-066) count too: a range wholly the tenant's
//! has them in its live bytes, and a shared part reads them from the span of the part in each of
//! the tenant's indexes that derive their vectors. Their coming and retiring changes none of the
//! documents' counts, so a shared part with such an index is read every time.
//!
//! A tenant without a storage quota is read for `/metrics` and `GET /admin/tenants/<name>/usage`
//! only, never to admit a write: when its data changes, it is read again once the time since its
//! last reading is [`UNCAPPED_SPACING`] times what that reading took, so that such readings take
//! at most a tenth of the time of the thread that makes them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use teseladb_keys::KeyBuilder;
use teseladb_keys::space::{DOCUMENTS, collection_id_of};
use teseladb_meta::catalog::CollectionEntry;
use teseladb_meta::indexes::{IndexEntry, IndexState};
use teseladb_range::read::ReadConcern;
use teseladb_router::table::RouteEntry;
use teseladb_wire::commands::Backend;
use teseladb_wire::error::CommandError;

use crate::tenant_limits::{tenant_end, tenant_start};

/// Keys a part of a range is read by at a time.
const PART_CHUNK: usize = teseladb_wire::commands::query::SCAN_CHUNK;

/// How many times what a reading of a tenant without a storage quota took must pass before its
/// changed data is read again: 9 keeps those readings under a tenth of the reader's time.
pub const UNCAPPED_SPACING: u32 = 9;

/// What the reading of the tenants' data asks of the node.
pub trait UsageSource {
    /// The ranges as the node's router knows them.
    fn route_entries(&mut self) -> Result<Vec<RouteEntry>, CommandError>;
    /// The live bytes of range `e`, from its state machine.
    fn range_live_bytes(&mut self, e: &RouteEntry) -> Result<u64, CommandError>;
    /// At most `limit` keys of `[start, end)` with their values, in key order.
    fn scan_keys(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError>;
    /// The live documents of collection number `coll` in `span` with their bytes of BSON and of
    /// keys, from the counts of its ranges; `None` when one of them is estimated.
    fn doc_tally(
        &mut self,
        coll: (u32, u32),
        span: (&[u8], &[u8]),
    ) -> Result<Option<(u64, u64, u64)>, CommandError>;
    /// The secondary indexes of collection `collection`.
    fn indexes(&mut self, collection: u32) -> Result<Vec<IndexEntry>, CommandError>;
    /// The bytes of the archive objects of `tenant` (025 FR-079).
    fn archive_bytes(&mut self, tenant: u32) -> u64;
    /// The identifiers in the derived writes of the search indexes of collection `collection`
    /// whose vectors come from derived writes (026 FR-066).
    fn derived_indexes(&mut self, collection: u32) -> Result<Vec<u64>, CommandError>;
    /// The bytes the derived writes of the documents of `span` take, from the leaders of its
    /// ranges.
    fn derived_bytes(&mut self, span: (&[u8], &[u8])) -> Result<u64, CommandError>;
}

impl UsageSource for crate::backend::ServerBackend {
    fn route_entries(&mut self) -> Result<Vec<RouteEntry>, CommandError> {
        Backend::route_entries(self)
    }

    fn range_live_bytes(&mut self, e: &RouteEntry) -> Result<u64, CommandError> {
        Backend::range_live_bytes(self, e)
    }

    fn scan_keys(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        Backend::scan(self, start, end, limit, ReadConcern::Local)
    }

    fn doc_tally(
        &mut self,
        coll: (u32, u32),
        span: (&[u8], &[u8]),
    ) -> Result<Option<(u64, u64, u64)>, CommandError> {
        Backend::doc_tally(self, coll, span)
    }

    fn indexes(&mut self, collection: u32) -> Result<Vec<IndexEntry>, CommandError> {
        Backend::indexes(self, collection)
    }

    fn archive_bytes(&mut self, tenant: u32) -> u64 {
        Backend::archive_bytes(self, tenant)
    }

    fn derived_indexes(&mut self, collection: u32) -> Result<Vec<u64>, CommandError> {
        let indexes = Backend::search_indexes(self, collection)?;
        // A provider's index derives without the catalog; one of level 2 needs it (026 FR-084).
        let catalog = match indexes.iter().all(|e| e.models.is_empty() || e.derives()) {
            true => None,
            false => Some(Backend::embed_models(self)?.models),
        };
        let derives = |e: &&teseladb_meta::indexes::SearchIndexEntry| {
            e.derives() || catalog.as_ref().is_some_and(|c| e.derives_in(c))
        };
        Ok(indexes.iter().filter(derives).map(|e| e.derived_index()).collect())
    }

    fn derived_bytes(&mut self, span: (&[u8], &[u8])) -> Result<u64, CommandError> {
        self.derived_bytes_in(span)
    }
}

/// What told a part of a range apart when the node read it: for each collection number of the
/// tenant that reaches into it, its live documents with their bytes of BSON and of keys, and the
/// identifiers of its indexes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Signature(Vec<(u32, (u64, u64, u64), Vec<u32>)>);

impl Signature {
    /// Whether key `key` is of one of the collection numbers the signature speaks of.
    fn covers(&self, key: &[u8]) -> bool {
        collection_id_of(key).is_some_and(|n| self.0.iter().any(|(c, _, _)| *c == n))
    }
}

/// A part of a range the node read, and what it held.
#[derive(Clone, Debug)]
struct Kept {
    signature: Signature,
    bytes: u64,
}

/// The last reading of a tenant without a storage quota.
#[derive(Clone, Copy, Debug)]
struct Uncapped {
    bytes: u64,
    /// No changed data of it is read before this instant.
    next: Instant,
}

/// What a reading of a tenant gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// The data it uses now.
    Now(u64),
    /// The data it used at its last reading: a tenant without a storage quota read again too
    /// recently.
    Kept(u64),
}

impl Reading {
    /// The bytes, of now or of the last reading.
    #[must_use]
    pub fn bytes(self) -> u64 {
        match self {
            Reading::Now(b) | Reading::Kept(b) => b,
        }
    }
}

/// What the node keeps from one reading of the tenants' data to the next.
#[derive(Debug, Default)]
pub struct ReadingMemo {
    /// Each part of a range shared with other tenants' data, by tenant and bounds.
    parts: BTreeMap<(u32, Vec<u8>, Vec<u8>), Kept>,
    /// The tenants without a storage quota.
    uncapped: BTreeMap<u32, Uncapped>,
}

impl ReadingMemo {
    /// Reads the data `tenant` uses at `now`. `capped`: the tenant has a storage quota, and the
    /// reading admits its writes. `collections`: its collections, or `None` when the catalog could
    /// not be read, and every shared part is read key by key.
    ///
    /// # Errors
    ///
    /// A range that did not answer; the tenant keeps its last value.
    pub fn read<S: UsageSource + ?Sized>(
        &mut self,
        source: &mut S,
        tenant: u32,
        (capped, collections): (bool, Option<&[CollectionEntry]>),
        now: Instant,
    ) -> Result<Reading, CommandError> {
        let last = (!capped).then(|| self.uncapped.get(&tenant).copied()).flatten();
        if let Some(u) = last
            && now < u.next
        {
            return Ok(Reading::Kept(u.bytes));
        }
        if capped {
            self.uncapped.remove(&tenant);
        }
        let began = Instant::now();
        let (bytes, read_keys) = self.storage(source, tenant, collections)?;
        if !capped {
            let took = began.elapsed();
            // A reading that read no key of a shared part costs nothing worth spacing out.
            let spacing = if read_keys { took * UNCAPPED_SPACING } else { Duration::ZERO };
            self.uncapped.insert(tenant, Uncapped { bytes, next: now + spacing });
        }
        Ok(Reading::Now(bytes))
    }

    /// The data `tenant` uses, and whether some part was read key by key.
    fn storage<S: UsageSource + ?Sized>(
        &mut self,
        source: &mut S,
        tenant: u32,
        collections: Option<&[CollectionEntry]>,
    ) -> Result<(u64, bool), CommandError> {
        let start = tenant_start(tenant);
        let end = tenant_end(tenant);
        let mut total = 0u64;
        let mut read_keys = false;
        let mut seen: BTreeSet<(u32, Vec<u8>, Vec<u8>)> = BTreeSet::new();
        // The derived writes of the tenant's documents (026 FR-066) are in their ranges under the
        // derived space, by index: a range wholly the tenant's counts them in its live bytes, and
        // a shared part reads them from each index's span of the part.
        let mut derived = Vec::new();
        for c in collections.into_iter().flatten().filter(|c| c.tenant == tenant) {
            derived.extend(source.derived_indexes(c.id)?);
        }
        for e in source.route_entries()? {
            // An empty end is no end.
            let range_end = if e.end.is_empty() { None } else { Some(e.end.as_slice()) };
            if range_end.is_some_and(|re| re <= start.as_slice())
                || e.start.as_slice() >= end.as_slice()
            {
                continue;
            }
            let contained = e.start >= start && range_end.is_some_and(|re| re <= end.as_slice());
            if contained {
                total += source.range_live_bytes(&e)?;
                continue;
            }
            let from = e.start.clone().max(start.clone());
            let to = range_end.map_or(end.clone(), |re| re.min(end.as_slice()).to_vec());
            // The documents' counts do not change when their derived writes come or retire: a
            // part with an index that derives its vectors is read each time.
            let signature = match collections {
                Some(cols) if derived.is_empty() => signature(source, tenant, cols, (&from, &to))?,
                _ => None,
            };
            if !derived.is_empty() {
                total += source.derived_bytes((&from, &to))?;
            }
            let key = (tenant, from, to);
            let kept = self.parts.get(&key).filter(|k| Some(&k.signature) == signature.as_ref());
            let bytes = match kept {
                Some(k) => k.bytes,
                None => {
                    read_keys = true;
                    let (bytes, foreign) = read_part(source, (&key.1, &key.2), signature.as_ref())?;
                    match signature {
                        Some(signature) if !foreign => {
                            self.parts.insert(key.clone(), Kept { signature, bytes });
                        }
                        _ => {
                            self.parts.remove(&key);
                        }
                    }
                    bytes
                }
            };
            total += bytes;
            seen.insert(key);
        }
        // The parts whose bounds changed are not kept.
        self.parts.retain(|k, _| k.0 != tenant || seen.contains(k));
        // The tenant's archive objects count too (025 FR-079): they are its data in the cold tier.
        Ok((total.saturating_add(source.archive_bytes(tenant)), read_keys))
    }

    /// Forgets the tenants not in `tenants` (dropped ones).
    pub fn keep_only(&mut self, tenants: &BTreeSet<u32>) {
        self.parts.retain(|k, _| tenants.contains(&k.0));
        self.uncapped.retain(|t, _| tenants.contains(t));
    }
}

/// The signature of the part `[from, to)` of a range for `tenant`, whose collections are `cols`:
/// `None` when it cannot tell a change (a count estimated, an index not ready), and the part is
/// read key by key.
fn signature<S: UsageSource + ?Sized>(
    source: &mut S,
    tenant: u32,
    cols: &[CollectionEntry],
    (from, to): (&[u8], &[u8]),
) -> Result<Option<Signature>, CommandError> {
    let mut out = Vec::new();
    for c in cols.iter().filter(|c| c.tenant == tenant) {
        let Ok(partitions) = c.partitions() else { return Ok(None) };
        let reaches = partitions.numbers().any(|n| {
            let start = KeyBuilder::collection_start(tenant, n);
            let end = KeyBuilder::collection_end(tenant, n);
            end.as_bytes() > from && start.as_bytes() < to
        });
        if !reaches {
            continue;
        }
        let indexes = source.indexes(c.id)?;
        if indexes.iter().any(|i| i.state != IndexState::Ready) {
            return Ok(None);
        }
        let mut ids: Vec<u32> = indexes.iter().map(|i| i.id).collect();
        ids.sort_unstable();
        // Every partition counts: an index entry may be under another number than its document.
        for n in partitions.numbers() {
            let docs_start = KeyBuilder::index_prefix(tenant, n, DOCUMENTS);
            let docs_end = KeyBuilder::index_prefix(tenant, n, DOCUMENTS + 1);
            let span = (docs_start.as_bytes(), docs_end.as_bytes());
            let Some(tally) = source.doc_tally((tenant, n), span)? else { return Ok(None) };
            out.push((n, tally, ids.clone()));
        }
    }
    out.sort_unstable_by_key(|(n, _, _)| *n);
    Ok(Some(Signature(out)))
}

/// The bytes of the keys and values stored in `[from, to)`, and whether one of them is of a
/// collection number `signature` does not speak of.
fn read_part<S: UsageSource + ?Sized>(
    source: &mut S,
    (from, to): (&[u8], &[u8]),
    signature: Option<&Signature>,
) -> Result<(u64, bool), CommandError> {
    let mut next = from.to_vec();
    let mut total = 0u64;
    let mut foreign = false;
    loop {
        let rows = source.scan_keys(&next, to, PART_CHUNK)?;
        for (key, value) in &rows {
            total += (key.len() + value.len()) as u64;
            foreign |= signature.is_none_or(|s| !s.covers(key));
        }
        match rows.last() {
            Some((key, _)) if rows.len() >= PART_CHUNK => {
                next = key.clone();
                next.push(0);
            }
            _ => return Ok((total, foreign)),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_types::GroupId;

    /// Ranges, keys and counts held in memory, with how many keys were read.
    #[derive(Default)]
    struct Fake {
        ranges: Vec<RouteEntry>,
        keys: BTreeMap<Vec<u8>, Vec<u8>>,
        /// The counts of each collection number; a number without them is estimated.
        tallies: BTreeMap<(u32, u32), (u64, u64, u64)>,
        indexes: BTreeMap<u32, Vec<IndexEntry>>,
        /// The indexes of each collection whose vectors come from derived writes.
        derived: BTreeMap<u32, Vec<u64>>,
        keys_read: usize,
        pause: Duration,
    }

    impl UsageSource for Fake {
        fn route_entries(&mut self) -> Result<Vec<RouteEntry>, CommandError> {
            Ok(self.ranges.clone())
        }

        fn range_live_bytes(&mut self, e: &RouteEntry) -> Result<u64, CommandError> {
            let inside = |k: &Vec<u8>| *k >= e.start && (e.end.is_empty() || *k < e.end);
            Ok(self
                .keys
                .iter()
                .filter(|(k, _)| inside(k))
                .map(|(k, v)| (k.len() + v.len()) as u64)
                .sum())
        }

        fn scan_keys(
            &mut self,
            start: &[u8],
            end: &[u8],
            limit: usize,
        ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
            std::thread::sleep(self.pause);
            let rows: Vec<(Vec<u8>, Vec<u8>)> = self
                .keys
                .range(start.to_vec()..end.to_vec())
                .take(limit)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            self.keys_read += rows.len();
            Ok(rows)
        }

        fn doc_tally(
            &mut self,
            coll: (u32, u32),
            _span: (&[u8], &[u8]),
        ) -> Result<Option<(u64, u64, u64)>, CommandError> {
            Ok(self.tallies.get(&coll).copied())
        }

        fn indexes(&mut self, collection: u32) -> Result<Vec<IndexEntry>, CommandError> {
            Ok(self.indexes.get(&collection).cloned().unwrap_or_default())
        }

        fn archive_bytes(&mut self, _tenant: u32) -> u64 {
            0
        }

        fn derived_indexes(&mut self, collection: u32) -> Result<Vec<u64>, CommandError> {
            Ok(self.derived.get(&collection).cloned().unwrap_or_default())
        }

        fn derived_bytes(&mut self, (start, end): (&[u8], &[u8])) -> Result<u64, CommandError> {
            let of_span = |k: &[u8]| {
                teseladb_keys::space::DerivedKey::of(k)
                    .is_some_and(|d| d.document >= start && d.document < end)
            };
            let derived = self.keys.iter().filter(|(k, _)| of_span(k));
            Ok(derived.map(|(k, v)| (k.len() + v.len()) as u64).sum())
        }
    }

    /// The key of passage `ordinal` of a derived write of document `doc` for `index`.
    fn derived_key(index: u64, doc: &[u8], ordinal: u32) -> Vec<u8> {
        let version = teseladb_hlc::Hlc { physical: 5, logical: 0 };
        KeyBuilder::derived(index, doc, version, ordinal).as_bytes().to_vec()
    }

    #[test]
    fn a_shared_part_counts_the_tenants_derived_writes_as_they_come_and_retire() {
        let mut f = shared(3);
        let cols = [collection(1, 10), collection(2, 20)];
        f.derived.insert(10, vec![7]);
        f.derived.insert(20, vec![8]);
        let vector = |f: &mut Fake, index: u64, doc: Vec<u8>, ordinal: u32| {
            f.keys.insert(derived_key(index, &doc, ordinal), vec![1; 1024]);
        };
        vector(&mut f, 7, doc_key(1, 10, 0), 0);
        vector(&mut f, 8, doc_key(2, 20, 0), 0);
        let own = |f: &Fake| -> u64 {
            let derived = f.keys.iter().filter(|(k, _)| {
                teseladb_keys::space::DerivedKey::of(k)
                    .is_some_and(|d| d.document[1..5] == [0, 0, 0, 1])
            });
            bytes_of(f, 1) + derived.map(|(k, v)| (k.len() + v.len()) as u64).sum::<u64>()
        };
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        let first = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(first, Reading::Now(own(&f)), "the tenant's vector, not the other tenant's");
        assert!(first.bytes() > bytes_of(&f, 1) + 1024);
        // A vector comes for another document: the documents' counts do not change, the bytes do.
        vector(&mut f, 7, doc_key(1, 10, 1), 0);
        let second = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(second, Reading::Now(own(&f)));
        assert!(second.bytes() > first.bytes());
        // Both retire.
        f.keys.retain(|k, _| teseladb_keys::space::DerivedKey::of(k).is_none());
        let third = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(third, Reading::Now(bytes_of(&f, 1)));
    }

    fn range(g: u64, start: Vec<u8>, end: Vec<u8>) -> RouteEntry {
        RouteEntry {
            group: GroupId(g),
            start,
            end,
            core: 0,
            voters: Vec::new(),
            generation: 1,
            replica_epoch: 1,
            leader_hint: None,
            moved_ms: 0,
        }
    }

    fn collection(tenant: u32, id: u32) -> CollectionEntry {
        CollectionEntry {
            id,
            uuid: [0; 16],
            options: teseladb_bson::Document::new().to_bytes().unwrap(),
            created_index: 1,
            tenant,
        }
    }

    fn doc_key(tenant: u32, coll: u32, n: u32) -> Vec<u8> {
        let mut k = KeyBuilder::index_prefix(tenant, coll, DOCUMENTS).as_bytes().to_vec();
        k.extend_from_slice(&n.to_be_bytes());
        k
    }

    /// Tenants 1 and 2 in one range, with `n` documents of collection 10 of tenant 1 and three of
    /// collection 20 of tenant 2, and the counts of both.
    fn shared(n: u32) -> Fake {
        let mut f = Fake { ranges: vec![range(1, Vec::new(), Vec::new())], ..Fake::default() };
        for i in 0..n {
            f.keys.insert(doc_key(1, 10, i), vec![7; 40]);
        }
        for i in 0..3 {
            f.keys.insert(doc_key(2, 20, i), vec![7; 40]);
        }
        f.tallies.insert((1, 10), (u64::from(n), 40 * u64::from(n), 0));
        f.tallies.insert((2, 20), (3, 120, 0));
        f
    }

    const CAPPED: bool = true;
    const UNCAPPED: bool = false;

    fn bytes_of(f: &Fake, tenant: u32) -> u64 {
        let (start, end) = (tenant_start(tenant), tenant_end(tenant));
        f.keys.range(start..end).map(|(k, v)| (k.len() + v.len()) as u64).sum()
    }

    #[test]
    fn a_shared_part_whose_counts_did_not_change_is_not_read_again() {
        let mut f = shared(2_500);
        let cols = [collection(1, 10), collection(2, 20)];
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        let first = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(first, Reading::Now(bytes_of(&f, 1)));
        let read = f.keys_read;
        assert_eq!(read, 2_500);
        let second = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(second, first);
        assert_eq!(f.keys_read, read, "the second reading read keys again");
    }

    #[test]
    fn a_shared_part_is_read_again_once_a_count_of_the_tenant_changes() {
        let mut f = shared(10);
        let cols = [collection(1, 10), collection(2, 20)];
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        f.keys.insert(doc_key(1, 10, 99), vec![7; 400]);
        f.tallies.insert((1, 10), (11, 800, 0));
        let after = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(after, Reading::Now(bytes_of(&f, 1)));
    }

    #[test]
    fn another_tenant_s_writes_in_the_same_range_do_not_make_it_read_again() {
        let mut f = shared(10);
        let cols = [collection(1, 10), collection(2, 20)];
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        let read = f.keys_read;
        f.keys.insert(doc_key(2, 20, 50), vec![7; 400]);
        f.tallies.insert((2, 20), (4, 520, 0));
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(f.keys_read, read);
    }

    #[test]
    fn an_estimated_count_or_an_index_being_built_makes_the_part_read_each_time() {
        let cols = [collection(1, 10), collection(2, 20)];
        let now = Instant::now();
        let mut f = shared(10);
        f.tallies.remove(&(1, 10));
        let mut memo = ReadingMemo::default();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(f.keys_read, 20);
        let mut f = shared(10);
        let building = IndexEntry {
            id: 1,
            collection: 10,
            name: "a_1".to_owned(),
            spec: teseladb_bson::Document::new().to_bytes().unwrap(),
            buckets: 0,
            state: IndexState::Building,
        };
        f.indexes.insert(10, vec![building]);
        let mut memo = ReadingMemo::default();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(f.keys_read, 20);
    }

    #[test]
    fn a_new_index_makes_the_part_read_again() {
        let mut f = shared(10);
        let cols = [collection(1, 10), collection(2, 20)];
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        let mut entry = KeyBuilder::index_prefix(1, 10, 1).as_bytes().to_vec();
        entry.push(1);
        f.keys.insert(entry, Vec::new());
        let ready = IndexEntry {
            id: 1,
            collection: 10,
            name: "a_1".to_owned(),
            spec: teseladb_bson::Document::new().to_bytes().unwrap(),
            buckets: 0,
            state: IndexState::Ready,
        };
        f.indexes.insert(10, vec![ready]);
        let after = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(after, Reading::Now(bytes_of(&f, 1)));
    }

    #[test]
    fn the_keys_of_a_dropped_collection_keep_the_part_read_until_they_are_purged() {
        let mut f = shared(10);
        // Collection 11 was dropped: its keys stay until they are purged.
        f.keys.insert(doc_key(1, 11, 0), vec![7; 40]);
        let cols = [collection(1, 10), collection(2, 20)];
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        f.keys.remove(&doc_key(1, 11, 0));
        let after = memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        assert_eq!(after, Reading::Now(bytes_of(&f, 1)));
    }

    #[test]
    fn without_the_catalog_every_shared_part_is_read() {
        let mut f = shared(10);
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        memo.read(&mut f, 1, (CAPPED, None), now).unwrap();
        memo.read(&mut f, 1, (CAPPED, None), now).unwrap();
        assert_eq!(f.keys_read, 20);
    }

    #[test]
    fn a_range_of_the_tenant_alone_answers_from_its_live_bytes() {
        let mut f = shared(10);
        let middle = tenant_start(2);
        f.ranges = vec![
            range(1, Vec::new(), tenant_start(1)),
            range(2, tenant_start(1), middle.clone()),
            range(3, middle, Vec::new()),
        ];
        let mut memo = ReadingMemo::default();
        let read = memo.read(&mut f, 1, (CAPPED, None), Instant::now()).unwrap();
        assert_eq!(read, Reading::Now(bytes_of(&f, 1)));
        assert_eq!(f.keys_read, 0);
    }

    #[test]
    fn a_tenant_without_a_quota_whose_data_changed_waits_nine_times_its_last_reading() {
        let mut f = shared(10);
        f.pause = Duration::from_millis(20);
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        let first = memo.read(&mut f, 1, (UNCAPPED, None), now).unwrap();
        f.keys.insert(doc_key(1, 10, 99), vec![7; 400]);
        // Within nine times the 20 ms the first reading took, the last value stands.
        let soon =
            memo.read(&mut f, 1, (UNCAPPED, None), now + Duration::from_millis(100)).unwrap();
        assert_eq!(soon, Reading::Kept(first.bytes()));
        let later = memo.read(&mut f, 1, (UNCAPPED, None), now + Duration::from_secs(10)).unwrap();
        assert_eq!(later, Reading::Now(bytes_of(&f, 1)));
    }

    #[test]
    fn a_tenant_with_a_quota_is_read_every_time_it_is_asked() {
        let mut f = shared(10);
        f.pause = Duration::from_millis(20);
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        memo.read(&mut f, 1, (CAPPED, None), now).unwrap();
        f.keys.insert(doc_key(1, 10, 99), vec![7; 400]);
        let soon = memo.read(&mut f, 1, (CAPPED, None), now + Duration::from_millis(1)).unwrap();
        assert_eq!(soon, Reading::Now(bytes_of(&f, 1)));
    }

    #[test]
    fn the_parts_of_dropped_tenants_are_forgotten() {
        let mut f = shared(10);
        let cols = [collection(1, 10), collection(2, 20)];
        let mut memo = ReadingMemo::default();
        let now = Instant::now();
        memo.read(&mut f, 1, (CAPPED, Some(&cols)), now).unwrap();
        memo.read(&mut f, 2, (UNCAPPED, Some(&cols)), now).unwrap();
        memo.keep_only(&BTreeSet::from([2]));
        assert!(memo.parts.keys().all(|k| k.0 == 2));
        assert!(memo.uncapped.contains_key(&2));
    }
}
