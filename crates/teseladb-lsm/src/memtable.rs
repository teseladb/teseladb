//! Memtables (FR-002, FR-026): the writes not yet in an SST.
//!
//! A memtable is an adaptive radix tree by internal key (FR-038) with one writer, the core, and
//! readers on any thread without a lock ([`crate::art`]); the tree walks the bytes of
//! [`entry::byte_order`], which sort as internal keys do. When it reaches its budget it is frozen
//! (no more writes) and waits for its flush. Each memtable keeps its range tombstones, the lowest and highest
//! timestamps it holds and, per range, the lowest and highest Raft index applied to it (FR-010,
//! FR-011). The exact timestamps and the applied indexes are the core's; readers on other threads
//! see the physical part of the timestamps, which only ever widens, to skip a memtable that cannot
//! hold what they look for.
//!
//! Its bytes, which the budget counts (012 FR-013), are those it holds from the allocator: what
//! the trees count of themselves ([`Art::heap_bytes`]), each value's buffer, the ends of each
//! range tombstone, and a bound of the map of applied indexes. A version written again at the
//! same internal key keeps the one it replaced until the memtable drops, so both count.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use teseladb_keys::Hlc;
use teseladb_keys::zone::Zones;
use teseladb_types::{Bytes, GroupId};

use crate::art::{Art, BYTES_ORDER, Order, Place, WriterCell};
use crate::entry::{self, Kind, RangeTombstone};
use crate::mem_zone::{MemZones, ZonesSnapshot};
use crate::shared::Published;

/// The order of the versions' tree: the bytes of [`entry::byte_order`].
const VERSION_ORDER: Order =
    Order { encode: entry::byte_order, compare: entry::byte_order_compare };

#[cfg(test)]
thread_local! {
    /// The searches from a tree's root this thread asked the memtables for ([`Memtable::seek`]).
    static SEARCHES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The searches from a tree's root this thread asked the memtables for.
#[cfg(test)]
pub(crate) fn searches() -> u64 {
    SEARCHES.with(std::cell::Cell::get)
}

/// The heap of a value of `len` bytes in a [`Bytes`]: one block of two counters and the bytes,
/// rounded up to the alignment of the counters.
fn value_heap(len: usize) -> u64 {
    (2 * size_of::<usize>() + len).next_multiple_of(align_of::<usize>()) as u64
}

/// A bound of what the map of applied indexes grows by with one more range. A node of the
/// standard library's `BTreeMap` holds from 1 to 11 entries and, when inner, 12 edges, besides
/// a parent pointer and two counters; there are never more nodes than entries, so a node per
/// range bounds the map.
const APPLIED_RANGE_BYTES: u64 = (11 * (size_of::<GroupId>() + size_of::<Applied>())
    + 12 * size_of::<usize>()
    + 2 * size_of::<usize>()) as u64;

/// What a version of a key of `key_len` bytes (the internal key) and a value of `value_len`
/// bytes adds to a memtable's bytes at least: its leaf, its key and its value. The inner nodes
/// over it come on top.
pub(crate) fn version_bytes(key_len: usize, value_len: usize) -> u64 {
    key_len as u64 + value_heap(value_len) + Art::<Slot>::LEAF_BYTES
}

/// A version's kind and value.
#[derive(Clone, Debug)]
pub(crate) struct Slot {
    pub(crate) kind: Kind,
    pub(crate) value: Bytes,
    /// Written where an older source may hold a version of the same key and mark, an intent it
    /// resolves ([`Memtable::insert_over`]): a flush keeps it in its file whatever its value
    /// (FR-047).
    pub(crate) over: bool,
    /// Whether a read in key order goes past it without standing at it (FR-049): it only serves
    /// the history and came by a direct write. Said when it is written, so the cursor that
    /// passes it reads neither its key nor its value (FR-038).
    pub(crate) passes: bool,
}

impl Slot {
    /// The version of kind `kind` and stored value `value` written under logical key `key`,
    /// over one an older source may hold at its key and mark when `over`.
    pub(crate) fn new(key: &[u8], kind: Kind, value: &[u8], over: bool) -> Slot {
        let passes = !over && crate::serves_history(key, kind, value);
        Slot { kind, value: Bytes::copy_from_slice(value), over, passes }
    }
}

/// A place among the versions of a memtable ([`Memtable::place`]), which is the only memtable
/// that moves and reads it.
#[derive(Debug, Default)]
pub(crate) struct MemPlace(Place<Slot>);

/// Lowest and highest Raft index applied to a memtable for one range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Applied {
    pub(crate) first: u64,
    pub(crate) last: u64,
}

/// What only the core reads and writes.
#[derive(Debug, Default)]
struct Meta {
    applied: BTreeMap<GroupId, Applied>,
    min_ts: Option<Hlc>,
    max_ts: Option<Hlc>,
    /// The bytes it holds besides those the trees count.
    bytes: u64,
    tombstones: u64,
    /// What its versions hold of each collection's documents (FR-039).
    zones: MemZones,
}

/// A memtable.
pub(crate) struct Memtable {
    versions: Art<Slot>,
    /// Range tombstones by their order of arrival.
    tombstones: Art<RangeTombstone>,
    /// Lowest and highest physical time of its versions and tombstones (`u64::MAX` and 0 while
    /// empty), for readers on any thread.
    min_physical: AtomicU64,
    max_physical: AtomicU64,
    frozen: AtomicBool,
    meta: WriterCell<Meta>,
    /// Versions that began to come in, counted before each one goes into the tree: a reader that
    /// finds the count of a snapshot of the zones knows the snapshot covers the whole tree.
    noted: AtomicU64,
    /// The count at the last snapshot of the zones: the core's, to publish only what changed.
    zones_at: AtomicU64,
    /// The zones as the core last published them, for the scans of other threads (FR-039).
    zones_published: Published<ZonesSnapshot>,
}

impl std::fmt::Debug for Memtable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memtable").field("versions", &self.versions.len()).finish()
    }
}

/// Bytes of the frozen memtables still alive in the process (012 FR-016): those of the cores'
/// versions and those that only a reader's view keeps after their flush.
static FROZEN_ALIVE: AtomicU64 = AtomicU64::new(0);

/// Bytes of the frozen memtables alive in the process: a memtable counts from its freeze until
/// the last version or view that holds it lets it go.
pub fn frozen_alive_bytes() -> u64 {
    FROZEN_ALIVE.load(Ordering::Relaxed)
}

/// A memtable nothing reads any more, freed a few nodes at a time ([`MemTeardown::step`]): it
/// counts as alive until the last of them goes.
pub(crate) struct MemTeardown {
    versions: crate::art::Teardown<Slot>,
    tombstones: crate::art::Teardown<RangeTombstone>,
    /// The memtable, emptied, dropped at the end (its bytes stop counting then).
    table: Option<Memtable>,
}

impl std::fmt::Debug for MemTeardown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemTeardown").field("done", &self.table.is_none()).finish()
    }
}

impl MemTeardown {
    /// Takes the nodes of `table` to free them a few at a time.
    pub(crate) fn new(mut table: Memtable) -> MemTeardown {
        let versions = table.versions.teardown();
        let tombstones = table.tombstones.teardown();
        MemTeardown { versions, tombstones, table: Some(table) }
    }

    /// Frees up to `budget` nodes and values; whether the memtable is all freed.
    pub(crate) fn step(&mut self, budget: usize) -> bool {
        let done = self.tombstones.step(budget) && self.versions.step(budget);
        if done {
            self.table = None;
        }
        done
    }
}

impl Drop for Memtable {
    fn drop(&mut self) {
        if self.frozen.load(Ordering::Acquire) {
            FROZEN_ALIVE.fetch_sub(self.bytes(), Ordering::Relaxed);
        }
    }
}

impl Default for Memtable {
    fn default() -> Memtable {
        Memtable {
            versions: Art::new(VERSION_ORDER),
            tombstones: Art::new(BYTES_ORDER),
            min_physical: AtomicU64::new(u64::MAX),
            max_physical: AtomicU64::new(0),
            frozen: AtomicBool::new(false),
            meta: WriterCell::new(Meta::default()),
            noted: AtomicU64::new(0),
            zones_at: AtomicU64::new(0),
            zones_published: Published::new(std::sync::Arc::default()),
        }
    }
}

impl Memtable {
    /// Bytes counted against the budget: those it holds from the allocator.
    pub(crate) fn bytes(&self) -> u64 {
        self.meta.with(|m| m.bytes) + self.versions.heap_bytes() + self.tombstones.heap_bytes()
    }

    /// Number of versions.
    pub(crate) fn len(&self) -> usize {
        self.versions.len()
    }

    /// Whether it holds nothing (no version and no range tombstone).
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0 && self.tombstones.len() == 0
    }

    /// The applied indexes of each range (the core's).
    pub(crate) fn applied(&self) -> BTreeMap<GroupId, Applied> {
        self.meta.with(|m| m.applied.clone())
    }

    /// The applied indexes of `range` (the core's).
    pub(crate) fn applied_of(&self, range: GroupId) -> Option<Applied> {
        self.meta.with(|m| m.applied.get(&range).copied())
    }

    /// Its lowest and highest timestamps (the core's).
    pub(crate) fn times(&self) -> (Option<Hlc>, Option<Hlc>) {
        self.meta.with(|m| (m.min_ts, m.max_ts))
    }

    /// Whether it may hold a version at or below `read`.
    pub(crate) fn may_hold_at(&self, read: Hlc) -> bool {
        self.min_physical.load(Ordering::Acquire) <= read.physical
    }

    /// Whether it may hold a version newer than `ts`.
    pub(crate) fn may_hold_after(&self, ts: Hlc) -> bool {
        self.max_physical.load(Ordering::Acquire) >= ts.physical
    }

    fn note(&self, m: &mut Meta, range: GroupId, index: u64, ts: Hlc) {
        note_applied(m, range, index);
        m.min_ts = Some(m.min_ts.map_or(ts, |t| t.min(ts)));
        m.max_ts = Some(m.max_ts.map_or(ts, |t| t.max(ts)));
        // Only the core writes them: a store when they widen, no read-modify-write per version.
        if ts.physical < self.min_physical.load(Ordering::Relaxed) {
            self.min_physical.store(ts.physical, Ordering::Release);
        }
        if ts.physical > self.max_physical.load(Ordering::Relaxed) {
            self.max_physical.store(ts.physical, Ordering::Release);
        }
    }

    /// Adds a version; one already there at the same internal key is replaced.
    pub(crate) fn insert(
        &self,
        range: GroupId,
        index: u64,
        key: &[u8],
        ts: Hlc,
        kind: Kind,
        value: &[u8],
    ) {
        let slot = Slot::new(key, kind, value, false);
        self.place_slot(range, index, entry::internal_key(key, ts), slot);
    }

    /// Adds a version that may stand over one an older source holds at the same key and mark:
    /// what resolves an intent (FR-007). One already there at the same internal key is replaced.
    pub(crate) fn insert_over(
        &self,
        range: GroupId,
        index: u64,
        key: &[u8],
        ts: Hlc,
        kind: Kind,
        value: &[u8],
    ) {
        let slot = Slot::new(key, kind, value, true);
        self.place_slot(range, index, entry::internal_key(key, ts), slot);
    }

    fn place_slot(&self, range: GroupId, index: u64, ikey: Vec<u8>, slot: Slot) {
        debug_assert!(!self.frozen.load(Ordering::Relaxed), "a frozen memtable takes no writes");
        let ts = entry::split(&ikey).1;
        let value_len = slot.value.len();
        let ikey = ikey.into_boxed_slice();
        // Counted before it is in the tree: no reader takes a snapshot of the zones for the
        // whole tree once this version may be in it.
        self.noted.fetch_add(1, Ordering::Release);
        self.meta.with(|m| {
            // The time first: a reader that finds the version also finds the memtable may hold
            // it. And its collection's zones, which a scan asks before it reads the tree.
            self.note(m, range, index, ts);
            m.bytes += m.zones.note(entry::logical(&ikey), slot.kind, &slot.value);
            // A replaced version stays until the memtable drops: its bytes stay counted.
            self.versions.insert_owned(ikey, slot);
            m.bytes += value_heap(value_len);
        });
    }

    /// Whether a version of the documents under `prefix` (a collection's, FR-039) may be one
    /// `may_match` accepts, by the summary of that collection (the core's).
    pub(crate) fn may_match(&self, prefix: &[u8], may_match: &dyn Fn(&dyn Zones) -> bool) -> bool {
        self.meta.with(|m| m.zones.may_match(prefix, may_match))
    }

    /// Publishes its collections' zones as they are now for the scans of other threads
    /// (FR-039); the core calls it after each batch it applies, and nothing is published when no
    /// version came since the last time.
    pub(crate) fn publish_zones(&self) {
        let noted = self.noted.load(Ordering::Acquire);
        if self.zones_at.load(Ordering::Relaxed) == noted {
            return;
        }
        let snapshot = self.meta.with(|m| m.zones.snapshot(noted));
        self.zones_published.store(std::sync::Arc::new(snapshot));
        self.zones_at.store(noted, Ordering::Relaxed);
    }

    /// As [`Memtable::may_match`], for a scan of another thread: by the zones the core
    /// published, when they cover every version that came; a memtable with a version they do
    /// not cover may hold a match.
    pub(crate) fn may_match_published(
        &self,
        prefix: &[u8],
        may_match: &dyn Fn(&dyn Zones) -> bool,
    ) -> bool {
        let zones = self.zones_published.load();
        zones.noted() != self.noted.load(Ordering::Acquire) || zones.may_match(prefix, may_match)
    }

    /// About the bytes of the keys and the values of the versions of the logical keys in `[lo, hi)`, by some of them.
    pub(crate) fn weigh(&self, lo: &[u8], hi: &[u8]) -> u64 {
        /// How many versions are read.
        const LOOKED: usize = 2_000;
        let ends = (entry::first_version(lo), entry::first_version(hi));
        let weight = |key: &[u8], slot: &Slot| (key.len() + slot.value.len()) as u64;
        self.versions.weigh((&ends.0, &ends.1), LOOKED, &weight)
    }

    /// Whether it holds a version of a logical key in `[lo, hi)`.
    pub(crate) fn holds_in(&self, lo: &[u8], hi: &[u8]) -> bool {
        let first = self.versions.seek(&entry::first_version(lo));
        first.is_some_and(|e| entry::logical(e.key()) < hi)
    }

    /// Adds a range tombstone.
    pub(crate) fn insert_tombstone(&self, range: GroupId, index: u64, t: RangeTombstone) {
        debug_assert!(!self.frozen.load(Ordering::Relaxed), "a frozen memtable takes no writes");
        let order = self.meta.with(|m| {
            m.bytes += (t.start.capacity() + t.end.capacity()) as u64;
            self.note(m, range, index, t.ts);
            m.tombstones += 1;
            m.tombstones
        });
        self.tombstones.insert(order.to_be_bytes(), t);
    }

    /// Records an applied index of a range.
    pub(crate) fn note_index(&self, range: GroupId, index: u64) {
        self.meta.with(|m| note_applied(m, range, index));
    }

    /// Whether no more writes come.
    pub(crate) fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::Acquire)
    }

    /// No more writes come.
    pub(crate) fn freeze(&self) {
        if !self.frozen.swap(true, Ordering::AcqRel) {
            FROZEN_ALIVE.fetch_add(self.bytes(), Ordering::Relaxed);
        }
    }

    /// Its range tombstones, in order of arrival.
    pub(crate) fn tombstones(&self) -> impl Iterator<Item = &RangeTombstone> {
        self.tombstones.iter().map(|e| e.value())
    }

    /// The first version at or after the internal key `at`, with a position for
    /// [`Memtable::next_after`] (positions are not used: the next version is found by key).
    pub(crate) fn seek(&self, at: &[u8]) -> Option<(usize, &[u8], &Slot)> {
        #[cfg(test)]
        SEARCHES.with(|n| n.set(n.get() + 1));
        self.versions.seek(at).map(|e| (0, e.key(), e.value()))
    }

    /// The versions after `key` (from the first without it), in order: a flush walks them one
    /// chunk at a time without seeking each one.
    pub(crate) fn from(&self, key: Option<&[u8]>) -> impl Iterator<Item = (&[u8], &Slot)> {
        let walk = match key {
            Some(k) => self.versions.walk_after(k),
            None => self.versions.iter(),
        };
        walk.map(|e| (e.key(), e.value()))
    }

    /// Puts `place` at the first version at or after the internal key `at`, for a cursor that
    /// then walks the versions in order with [`Memtable::step`] without searching each one from
    /// the root (FR-038). The walk sees the versions there are now.
    pub(crate) fn place(&self, at: &[u8], place: &mut MemPlace) {
        self.versions.place(at, false, &mut place.0);
    }

    /// Moves `place` to the version after the one it stands at.
    pub(crate) fn step(&self, place: &mut MemPlace) {
        self.versions.step(&mut place.0);
    }

    /// Moves `place` past every version of the logical key it stands at.
    pub(crate) fn pass_key(&self, place: &mut MemPlace) {
        if let Some((key, _)) = self.at(place) {
            let shared = entry::byte_order_shared(key);
            self.versions.step_past(&mut place.0, shared);
        }
    }

    /// The version `place` stands at: its internal key and the slot it had when the place got
    /// to it, which a version written again at its mark since does not change ([`Art::held`]).
    pub(crate) fn at(&self, place: &MemPlace) -> Option<(&[u8], &Slot)> {
        self.versions.held(&place.0)
    }

    /// The version after the one at `key`.
    pub(crate) fn next_after(&self, _pos: usize, key: &[u8]) -> Option<(usize, &[u8], &Slot)> {
        self.versions.after(key).map(|e| (0, e.key(), e.value()))
    }

    /// The last version before the internal key `at`.
    pub(crate) fn before(&self, at: &[u8]) -> Option<&[u8]> {
        self.versions.before(at).map(|e| e.key())
    }
}

fn note_applied(m: &mut Meta, range: GroupId, index: u64) {
    match m.applied.get_mut(&range) {
        Some(a) => {
            a.first = a.first.min(index);
            a.last = a.last.max(index);
        }
        None => {
            m.applied.insert(range, Applied { first: index, last: index });
            m.bytes += APPLIED_RANGE_BYTES;
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn ts(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    fn walk(m: &Memtable) -> Vec<(Vec<u8>, Hlc, Kind)> {
        let mut out = Vec::new();
        let mut at = m.seek(&entry::first_version(b""));
        while let Some((pos, k, s)) = at {
            let (l, t) = entry::split(k);
            out.push((l.to_vec(), t, s.kind));
            let key = k.to_vec();
            at = m.next_after(pos, &key);
        }
        out
    }

    #[test]
    fn a_version_says_when_written_whether_a_read_in_key_order_passes_it() {
        let m = Memtable::default();
        let (doc, history) = ([crate::DOCUMENT_VALUE, 9], [crate::HISTORY_VALUE, 9]);
        m.insert(GroupId(1), 1, b"a", ts(1), Kind::Put, &doc);
        m.insert(GroupId(1), 2, b"b", ts(1), Kind::Put, &history);
        m.insert(GroupId(1), 3, b"c", ts(1), Kind::Delete, &[]);
        // One written over an intent's mark may hide that intent in an older source.
        m.insert_over(GroupId(1), 4, b"d", ts(1), Kind::Put, &history);
        // Under the keys of raw bytes the first byte of a value is not its type.
        m.insert(GroupId(1), 5, &[crate::RAW_KEYS, 1], ts(1), Kind::Put, &history);
        let mut place = MemPlace::default();
        m.place(&entry::first_version(b""), &mut place);
        let mut passes = Vec::new();
        while let Some((k, s)) = m.at(&place) {
            passes.push((entry::logical(k).to_vec(), s.passes));
            m.step(&mut place);
        }
        let raw = vec![crate::RAW_KEYS, 1];
        let want: Vec<(Vec<u8>, bool)> = vec![
            (raw, false),
            (b"a".to_vec(), false),
            (b"b".to_vec(), true),
            (b"c".to_vec(), false),
            (b"d".to_vec(), false),
        ];
        assert_eq!(passes, want);
        // The place holds the slot it found: one written again at its mark is the next read's.
        m.place(&entry::first_version(b"b"), &mut place);
        m.insert(GroupId(1), 6, b"b", ts(1), Kind::Put, &doc);
        assert!(m.at(&place).is_some_and(|(_, s)| s.passes && s.value[..] == history));
        m.place(&entry::first_version(b"b"), &mut place);
        assert!(m.at(&place).is_some_and(|(_, s)| !s.passes && s.value[..] == doc));
    }

    #[test]
    fn a_frozen_memtable_counts_as_alive_until_it_is_dropped() {
        let m = Memtable::default();
        m.insert(GroupId(1), 1, b"k", ts(1), Kind::Put, &[7; 1000]);
        let bytes = m.bytes();
        assert!(bytes >= 1000);
        // Other tests freeze memtables at the same time: the counter only moves by at least ours.
        let before = frozen_alive_bytes();
        m.freeze();
        m.freeze();
        let frozen = frozen_alive_bytes();
        assert!(frozen >= before + bytes || frozen >= bytes, "{before} then {frozen}");
        let held = std::sync::Arc::new(m);
        let view = held.clone();
        drop(held);
        assert!(frozen_alive_bytes() >= bytes, "a view still holds it");
        drop(view);
    }

    #[test]
    fn walks_the_same_before_and_after_freezing() {
        let m = Memtable::default();
        let g = GroupId(1);
        m.insert(g, 5, b"b", ts(1), Kind::Put, b"x");
        m.insert(g, 3, b"a", ts(2), Kind::Put, b"y");
        m.insert(GroupId(2), 9, b"a", ts(7), Kind::Delete, b"");
        m.insert(g, 4, b"a", ts(2), Kind::Intent, b"zz");
        assert_eq!(m.len(), 3);
        let before = walk(&m);
        assert_eq!(
            before,
            vec![
                (b"a".to_vec(), ts(7), Kind::Delete),
                (b"a".to_vec(), ts(2), Kind::Intent),
                (b"b".to_vec(), ts(1), Kind::Put)
            ]
        );
        let (pos, k, _) = m.seek(&entry::first_version(b"a")).unwrap();
        let held = k.to_vec();
        m.freeze();
        assert_eq!(walk(&m), before);
        let (_, k, _) = m.next_after(pos, &held).unwrap();
        assert_eq!(entry::split(k), (&b"a"[..], ts(2)));
        assert_eq!(m.len(), 3);
        assert_eq!(m.applied()[&g], Applied { first: 3, last: 5 });
        assert_eq!(m.times(), (Some(ts(1)), Some(ts(7))));
        assert!(m.may_hold_at(ts(1)) && !m.may_hold_at(ts(0)));
        assert!(m.may_hold_after(ts(7)) && !m.may_hold_after(ts(8)));
        let (_, k, _) = m.seek(&entry::internal_key(b"a", ts(3))).unwrap();
        assert_eq!(entry::split(k), (&b"a"[..], ts(2)));
        assert!(m.seek(&entry::after_all_versions(b"b")).is_none());
        let last_a = m.before(&entry::first_version(b"b")).map(|k| entry::split(k).0.to_vec());
        assert_eq!(last_a, Some(b"a".to_vec()));
    }

    /// A small random internal key: logical keys of up to 4 bytes from an alphabet with the
    /// zero byte and 0xFF, so that some are the start of others, and a few timestamps.
    fn random_key(rng: &mut u64) -> Vec<u8> {
        let len = (next(rng) % 5) as usize;
        let logical: Vec<u8> =
            (0..len).map(|_| [0, 1, b'a', 0xFF][(next(rng) % 4) as usize]).collect();
        let at = Hlc { physical: next(rng) % 4, logical: (next(rng) % 2) as u32 };
        entry::internal_key(&logical, at)
    }

    /// The next number of a xorshift generator.
    fn next(rng: &mut u64) -> u64 {
        *rng ^= *rng << 13;
        *rng ^= *rng >> 7;
        *rng ^= *rng << 17;
        *rng
    }

    /// Keys the memtable may be asked about: any internal key, and the first and last bounds of
    /// a logical key that the reads build.
    fn random_probe(rng: &mut u64) -> Vec<u8> {
        let k = random_key(rng);
        match next(rng) % 3 {
            0 => k,
            1 => entry::first_version(entry::logical(&k)),
            _ => entry::after_all_versions(entry::logical(&k)),
        }
    }

    const KINDS: [Kind; 4] = [Kind::Put, Kind::Delete, Kind::Intent, Kind::Retract];

    /// Every version from the first, by `seek` and `next_after`.
    fn forward(m: &Memtable) -> Vec<(Vec<u8>, Kind, Vec<u8>)> {
        let mut out = Vec::new();
        let mut at = m.seek(&entry::first_version(b""));
        while let Some((pos, k, s)) = at {
            out.push((k.to_vec(), s.kind, s.value.to_vec()));
            at = m.next_after(pos, k);
        }
        out
    }

    /// Every key from the last, by `before`.
    fn backward(m: &Memtable) -> Vec<Vec<u8>> {
        let end = entry::after_all_versions(&[0xFF; 8]);
        std::iter::successors(m.before(&end), |k| m.before(k)).map(<[u8]>::to_vec).collect()
    }

    /// FR-038: for every seed, the memtable over the radix tree gives the answers the skiplist
    /// gave under the order of internal keys: puts, deletions, intents and retractions of several
    /// versions of keys that start one another, versions written again, walks in both directions
    /// and the neighbours of any key.
    #[test]
    fn the_tree_answers_as_the_skiplist_did() {
        use crate::skiplist::SkipList;
        // Fewer seeds and steps under Miri, the same cases.
        let (seeds, steps): (u64, u64) = if cfg!(miri) { (2, 120) } else { (64, 600) };
        for seed in 0..seeds {
            let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let m = Memtable::default();
            let list: SkipList<Slot> = SkipList::new(entry::compare);
            let mut place = MemPlace::default();
            for step in 0..steps {
                let k = random_key(&mut rng);
                let kind = KINDS[(next(&mut rng) % 4) as usize];
                let value = match kind {
                    Kind::Put | Kind::Intent => step.to_be_bytes().to_vec(),
                    Kind::Delete | Kind::Retract => Vec::new(),
                };
                let (logical, ts) = entry::split(&k);
                m.insert(GroupId(1), step, logical, ts, kind, &value);
                list.insert(k.clone(), Slot::new(logical, kind, &value, false));
                let probe = random_probe(&mut rng);
                let ours = m.seek(&probe).map(|(_, k, s)| (k.to_vec(), s.kind));
                let theirs = list.seek(&probe).map(|e| (e.key().to_vec(), e.value().kind));
                assert_eq!(ours, theirs, "seed {seed} step {step}");
                let ours = m.next_after(0, &probe).map(|(_, k, _)| k.to_vec());
                assert_eq!(ours, list.after(&probe).map(|e| e.key().to_vec()), "seed {seed}");
                let ours = m.before(&probe).map(<[u8]>::to_vec);
                assert_eq!(ours, list.before(&probe).map(|e| e.key().to_vec()), "seed {seed}");
                let ours: Vec<Vec<u8>> = m.from(Some(&probe)).map(|(k, _)| k.to_vec()).collect();
                let start = list.after(&probe);
                let theirs: Vec<Vec<u8>> =
                    std::iter::successors(start, |e| e.next()).map(|e| e.key().to_vec()).collect();
                assert_eq!(ours, theirs, "seed {seed} step {step}");
                // A cursor's place walks from the first version at or after the probe.
                m.place(&probe, &mut place);
                let mut ours = Vec::new();
                while let Some((k, s)) = m.at(&place) {
                    ours.push((k.to_vec(), s.kind));
                    m.step(&mut place);
                }
                let theirs: Vec<(Vec<u8>, Kind)> =
                    std::iter::successors(list.seek(&probe), |e| e.next())
                        .map(|e| (e.key().to_vec(), e.value().kind))
                        .collect();
                assert_eq!(ours, theirs, "seed {seed} step {step}");
            }
            let theirs: Vec<(Vec<u8>, Kind, Vec<u8>)> = list
                .iter()
                .map(|e| (e.key().to_vec(), e.value().kind, e.value().value.to_vec()))
                .collect();
            assert_eq!(forward(&m), theirs, "seed {seed}");
            let mut reversed: Vec<Vec<u8>> = theirs.into_iter().map(|e| e.0).collect();
            reversed.reverse();
            assert_eq!(backward(&m), reversed, "seed {seed}");
            let all: Vec<Vec<u8>> = m.from(None).map(|(k, _)| k.to_vec()).collect();
            assert_eq!(all.len(), list.len(), "seed {seed}");
            assert_eq!(m.len(), list.len(), "seed {seed}");
        }
    }

    /// FR-038, FR-026: readers on other threads walk the memtable in both directions while the
    /// core writes; each sees keys in order, each with the value written with it, and every key
    /// written before the walk started.
    #[test]
    fn readers_walk_both_ways_while_the_core_writes() {
        let n: u64 = if cfg!(miri) { 40 } else { 4_000 };
        let m = std::sync::Arc::new(Memtable::default());
        let written = std::sync::Arc::new(AtomicU64::new(0));
        let readers: Vec<_> = (0..3)
            .map(|r| {
                let (m, written) = (m.clone(), written.clone());
                std::thread::spawn(move || {
                    loop {
                        let floor = written.load(Ordering::Acquire);
                        let keys = match r % 2 {
                            0 => forward(&m).into_iter().map(|e| (e.0, e.2)).collect::<Vec<_>>(),
                            _ => {
                                let mut keys: Vec<(Vec<u8>, Vec<u8>)> = backward(&m)
                                    .into_iter()
                                    .map(|k| {
                                        let (_, _, s) = m.seek(&k).expect("a key it walked");
                                        (k, s.value.to_vec())
                                    })
                                    .collect();
                                keys.reverse();
                                keys
                            }
                        };
                        assert!(keys.windows(2).all(|w| entry::compare(&w[0].0, &w[1].0).is_lt()));
                        for (k, v) in &keys {
                            assert_eq!(entry::logical(k), &v[..], "a whole version");
                        }
                        assert!(keys.len() as u64 >= floor, "{} of {floor}", keys.len());
                        if floor == n {
                            break;
                        }
                    }
                })
            })
            .collect();
        let mut rng = 0xC0FFEE;
        for i in 0..n {
            // Distinct logical keys in random order, the value being the key itself.
            let logical = [(next(&mut rng) % 7) as u8, (i >> 8) as u8, i as u8];
            m.insert(GroupId(1), i, &logical, ts(next(&mut rng) % 3), Kind::Put, &logical);
            written.store(i + 1, Ordering::Release);
        }
        for r in readers {
            r.join().expect("a reader");
        }
    }

    #[test]
    fn the_bytes_of_internal_keys_sort_as_the_keys_do() {
        let mut rng = 0x5EED;
        for _ in 0..if cfg!(miri) { 200 } else { 5_000 } {
            let (a, b) = (random_key(&mut rng), random_key(&mut rng));
            let (mut x, mut y) = (Vec::new(), Vec::new());
            entry::byte_order(&a, &mut x);
            entry::byte_order(&b, &mut y);
            assert_eq!(x.cmp(&y), entry::compare(&a, &b), "{a:?} {b:?}");
            assert!(a == b || !(x.starts_with(&y) || y.starts_with(&x)), "{a:?} {b:?}");
        }
    }

    #[test]
    fn a_replaced_version_counts_until_the_memtable_drops() {
        let m = Memtable::default();
        m.insert(GroupId(1), 1, b"k", ts(1), Kind::Put, b"1234");
        let one = m.bytes();
        assert!(one >= version_bytes(b"k".len() + teseladb_keys::VERSION_LEN, 4));
        m.insert(GroupId(1), 2, b"k", ts(1), Kind::Put, b"5678");
        // The new value's box and buffer, and the list of replaced values.
        assert!(m.bytes() >= one + size_of::<Slot>() as u64 + value_heap(4), "{}", m.bytes());
        assert_eq!(m.len(), 1);
        let one = m.bytes();
        m.insert_tombstone(
            GroupId(1),
            3,
            RangeTombstone { start: b"a".to_vec(), end: b"z".to_vec(), ts: ts(9) },
        );
        m.insert_tombstone(
            GroupId(1),
            4,
            RangeTombstone { start: b"b".to_vec(), end: b"c".to_vec(), ts: ts(8) },
        );
        assert!(m.bytes() > one);
        let order: Vec<Hlc> = m.tombstones().map(|t| t.ts).collect();
        assert_eq!(order, vec![ts(9), ts(8)], "in order of arrival");
        m.note_index(GroupId(4), 8);
        assert_eq!(m.applied_of(GroupId(4)), Some(Applied { first: 8, last: 8 }));
        assert!(!m.is_empty());
        assert!(Memtable::default().is_empty());
        assert!(!Memtable::default().may_hold_at(ts(u64::MAX - 1)));
    }
}
