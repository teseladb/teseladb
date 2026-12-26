//! Reads from threads other than the core (004 FR-026, H-013): a connection's thread takes the
//! version the core published and reads it with the same walk the core uses, without the core and
//! without a lock. A block it misses is not queued for the disk thread: the read answers
//! [`SharedRead::Need`] with the file, offset and length, the caller reads those bytes itself (the
//! I/O stays outside this crate, constitution principle II) and gives them back with
//! [`SharedLsm::supply`], which decodes them into the shared block cache.
//!
//! The cache is split in shards, each a [`TryCell`]: a read that finds its shard busy takes it
//! as a miss and never waits.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_keys::Hlc;
use teseladb_types::Bytes;

use crate::cache::{BlockCache, WRITTEN_SLOT};
use crate::columnar::ColumnStep;
use crate::error::LsmError;
use crate::read::{self, Blocks, Fetch, Found, Item, Lookup, ReadToken, Scan, Step, corrupt};
use crate::read_back::BackScan;
use crate::shared::{Published, TryCell};
use crate::sst::block::Block;
use crate::sst::file_name;
use crate::sst::reader::Table;
use crate::version::{Version, View};

/// Shards of the shared block cache.
const SHARDS: usize = 64;

/// The looks again of a lookup that finds its shard held by another thread, before it takes its
/// block as not cached: whoever holds the shard does so for one lookup or one block put in, and
/// a block taken as not cached is read from its file.
const BUSY_LOOKS: u32 = 256;

/// The handle readers on other threads keep: cheap to clone, `Send` and `Sync`.
#[derive(Clone)]
pub struct SharedLsm {
    inner: Arc<Inner>,
}

struct Inner {
    current: Published<Version>,
    cache: Box<[TryCell<BlockCache>]>,
    dir: PathBuf,
}

impl std::fmt::Debug for SharedLsm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedLsm").field("dir", &self.inner.dir).finish()
    }
}

/// A block a read misses: the bytes of `len` at `offset` of the file at `path`, the aligned pages
/// that hold it.
#[derive(Clone)]
pub struct BlockNeed {
    /// The file's path, as the core's disk names it.
    pub path: String,
    /// Where the block starts.
    pub offset: u64,
    /// Its length on disk.
    pub len: u64,
    table: Arc<Table>,
    block: usize,
}

impl std::fmt::Debug for BlockNeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockNeed")
            .field("path", &self.path)
            .field("offset", &self.offset)
            .field("len", &self.len)
            .finish()
    }
}

/// What a point read from another thread gives.
#[derive(Clone, Debug)]
pub enum SharedRead {
    /// The key's visible version.
    Hit(Found),
    /// No visible version.
    NotFound,
    /// A block to read and [`SharedLsm::supply`]; then the read runs again.
    Need(BlockNeed),
    /// The read failed.
    Failed(LsmError),
}

/// What a step of a scan from another thread gives.
#[derive(Clone, Debug)]
pub enum SharedStep {
    /// The next key's visible version.
    Item(Item),
    /// No more keys.
    Done,
    /// A block to read and [`SharedLsm::supply`]; then the step runs again.
    Need(BlockNeed),
    /// The scan failed.
    Failed(LsmError),
}

/// What a step of a scan from another thread that takes columns gives (010 FR-033).
#[derive(Debug)]
pub enum SharedColumnStep {
    /// A step as [`SharedScan::next`] gives.
    Step(SharedStep),
    /// The next documents of the scan, in key order, as the columns of their block.
    Columns(crate::columnar::Columns),
}

/// The view one reader thread keeps between its reads ([`SharedLsm::view_cached`]), with the LSM
/// it came from: another LSM (one opened again) starts its versions again.
#[derive(Default)]
pub struct ViewCache {
    held: Option<(Arc<Inner>, u64, SharedView)>,
}

impl ViewCache {
    /// Lets go of the version this cache holds: a reader that stops reading would otherwise keep
    /// every file of it, and the core deletes a file only once nothing holds it.
    pub fn release(&mut self) {
        self.held = None;
    }

    /// Whether the cache holds a version.
    pub fn holds(&self) -> bool {
        self.held.is_some()
    }
}

impl std::fmt::Debug for ViewCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewCache").field("version", &self.held.as_ref().map(|h| h.1)).finish()
    }
}

/// A version the core published, read from any thread.
#[derive(Clone)]
pub struct SharedView {
    version: Arc<Version>,
}

impl std::fmt::Debug for SharedView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedView").finish()
    }
}

impl SharedLsm {
    pub(crate) fn new(version: Arc<Version>, cache_bytes: u64, dir: PathBuf) -> SharedLsm {
        let per_shard = (cache_bytes / SHARDS as u64).max(1);
        let cache = (0..SHARDS).map(|_| TryCell::new(BlockCache::new(per_shard))).collect();
        SharedLsm { inner: Arc::new(Inner { current: Published::new(version), cache, dir }) }
    }

    /// Keeps the blocks of every shard in `memory` (012 FR-032). The core calls it once it opened
    /// the LSM; a shard busy at that moment is waited for, as a block read waits for it.
    pub(crate) fn place_blocks(&self, memory: &Arc<dyn crate::BlockMemory>) {
        for shard in &self.inner.cache {
            shard.with_waiting(|c| c.set_memory(Arc::clone(memory)));
        }
    }

    /// Gives the shared cache a budget of `cache_bytes`, split evenly among its shards as at its
    /// start; a shard busy at that moment is waited for.
    pub(crate) fn set_cache_budget(&self, cache_bytes: u64) {
        let per_shard = (cache_bytes / SHARDS as u64).max(1);
        for shard in &self.inner.cache {
            shard.with_waiting(|c| c.set_budget(per_shard));
        }
    }

    /// The version the core published last.
    pub fn view(&self) -> SharedView {
        SharedView { version: self.inner.current.load() }
    }

    /// The version the core published last, kept in `cache` between reads of one thread: it is
    /// taken again only when the core published another one since, so a read touches no
    /// counter that other readers write. A version published
    /// before the core answered a write is seen by any read that starts after that answer.
    pub fn view_cached<'a>(&self, cache: &'a mut ViewCache) -> &'a SharedView {
        let now = self.inner.current.version();
        let stale = cache
            .held
            .as_ref()
            .is_none_or(|(lsm, v, _)| *v != now || !Arc::ptr_eq(lsm, &self.inner));
        if stale {
            let (v, version) = self.inner.current.load_versioned();
            cache.held = Some((self.inner.clone(), v, SharedView { version }));
        }
        &cache.held.as_ref().expect("just taken").2
    }

    pub(crate) fn publish(&self, version: Arc<Version>) {
        self.inner.current.store(version);
    }

    /// Bytes the shared cache holds.
    pub fn cache_bytes(&self) -> u64 {
        self.inner.cache.iter().map(|shard| shard.with_waiting(|c| c.used())).sum()
    }

    /// Bytes the shared cache holds by the kind of block, in the order of
    /// [`crate::CACHE_KINDS`].
    pub fn cache_bytes_by_kind(&self) -> [u64; 4] {
        let mut bytes = [0u64; 4];
        for shard in &self.inner.cache {
            let of_shard = shard.with_waiting(|c| c.bytes_by_kind());
            for (total, n) in bytes.iter_mut().zip(of_shard) {
                *total += n;
            }
        }
        bytes
    }

    /// Drops the blocks of file `file` from the shared cache: the file is gone, and its blocks
    /// would hold the cache's memory until other blocks evict them.
    pub(crate) fn forget(&self, file: u64, blocks: usize) {
        self.drop_blocks(file, blocks);
    }

    /// Drops the blocks of file `file`, which left the current version, from the shared cache.
    /// A reader of an older view that still reads it puts the blocks it reads back, since its
    /// next try looks for them there; they go with the file ([`SharedLsm::forget`]).
    pub(crate) fn retire(&self, file: u64, blocks: usize) {
        self.drop_blocks(file, blocks);
    }

    /// Drops the blocks of a file of `blocks` data blocks, each from the one shard it hashes
    /// to: asking every shard for every block made a file's removal 64 times the work.
    fn drop_blocks(&self, file: u64, blocks: usize) {
        let mut by_shard: Vec<Vec<u32>> = vec![Vec::new(); self.inner.cache.len()];
        for b in crate::cache::file_slots(blocks) {
            by_shard[self.inner.shard_of(file, b as usize)].push(b);
        }
        for (shard, slots) in self.inner.cache.iter().zip(by_shard) {
            if !slots.is_empty() {
                shard.with_waiting(|c| c.drop_blocks(file, slots.iter().copied()));
            }
        }
    }

    /// Drops slot `slot` of `file` from the shared cache: a block as its writer left it, once a
    /// reader made it ready (FR-048).
    pub(crate) fn drop_slot(&self, file: u64, slot: u32) {
        self.inner.shard(file, slot as usize).with_waiting(|c| c.drop_blocks(file, [slot]));
    }

    /// The core's lookup of block `block` of `file`: `None` when it is not cached, or when a
    /// reader holds its shard, which the core then takes as a miss rather than wait.
    pub(crate) fn cached(&self, file: u64, block: u32) -> Option<Bytes> {
        let shard = self.inner.shard(file, block as usize);
        let found = shard.try_with_looks(BUSY_LOOKS, |c| c.get(file, block), std::hint::spin_loop);
        if found.is_none() {
            BUSY_FOR_CORES.fetch_add(1, Ordering::Relaxed);
        }
        found.flatten()
    }

    /// Whether block `block` of `file` is cached (`false` when a reader holds its shard).
    pub(crate) fn holds(&self, file: u64, block: u32) -> bool {
        let shard = self.inner.shard(file, block as usize);
        shard.try_with(|c| c.contains(file, block)).unwrap_or(false)
    }

    /// Caches a block the core read from the disk.
    pub(crate) fn keep(&self, file: u64, block: u32, payload: Bytes) {
        let shard = self.inner.shard(file, block as usize);
        shard.with_waiting(|c| c.insert(file, block, payload.clone()));
    }

    /// Whether each shard of the cache can hold at least `blocks` blocks of `block_bytes`.
    pub(crate) fn holds_blocks(&self, blocks: u64, block_bytes: u64) -> bool {
        self.inner
            .cache
            .first()
            .is_some_and(|s| s.with_waiting(|c| c.budget()) >= blocks * block_bytes)
    }

    /// Bytes of the blocks in the shared cache of the files `live` says no.
    pub(crate) fn bytes_outside(&self, live: &dyn Fn(u64) -> bool) -> u64 {
        self.inner.cache.iter().map(|shard| shard.with_waiting(|c| c.bytes_outside(live))).sum()
    }

    /// Gives the cache the block `need` names, read from its file as `bytes`.
    pub fn supply(&self, need: &BlockNeed, bytes: &[u8]) -> Result<(), LsmError> {
        let raw = Bytes::copy_from_slice(bytes);
        let payload =
            need.table.payload(need.block, &raw).map_err(|_| corrupt(&need.table, need.block))?;
        let payload = read::own_bytes(payload, &raw);
        let (file, block) = (need.table.number, need.block);
        let shard = self.inner.shard(file, block);
        // A miss already cost a read of the disk; a moment's retry keeps the block for the next
        // reads instead of dropping it when another thread holds the shard.
        shard.with_waiting(|c| c.insert(file, block as u32, payload.clone()));
        Ok(())
    }
}

impl Inner {
    fn shard(&self, file: u64, block: usize) -> &TryCell<BlockCache> {
        &self.cache[self.shard_of(file, block)]
    }

    fn shard_of(&self, file: u64, block: usize) -> usize {
        let h = file.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (block as u64);
        (h as usize) % self.cache.len()
    }

    /// What a reader of another thread finds in slot `slot` of `file`, looking again while
    /// somebody else has the slot's shard (FR-050). `None` when the shard stayed taken past
    /// its looks, which counts among the readers' lookups that found it so
    /// ([`shared_cache_busy`]); the reader then reads the block from its file.
    fn look(&self, file: u64, slot: u32) -> Option<Option<Bytes>> {
        let shard = self.shard(file, slot as usize);
        let found = shard.try_with_looks(BUSY_LOOKS, |c| c.get(file, slot), std::hint::spin_loop);
        if found.is_none() {
            BUSY_FOR_READERS.fetch_add(1, Ordering::Relaxed);
        }
        found
    }
}

/// Lookups of the shared cache that found their shard held by another thread and took the
/// block as not cached: those of readers on other threads, and those of the cores.
static BUSY_FOR_READERS: AtomicU64 = AtomicU64::new(0);
static BUSY_FOR_CORES: AtomicU64 = AtomicU64::new(0);

/// The lookups of the shared block caches that found their shard held by another thread since
/// the process started, of readers on other threads and of the cores: each one took its block
/// as not cached, and a reader then reads it from its file.
pub fn shared_cache_busy() -> (u64, u64) {
    (BUSY_FOR_READERS.load(Ordering::Relaxed), BUSY_FOR_CORES.load(Ordering::Relaxed))
}

/// Point reads from other threads that ended, and the files they searched.
static OUTSIDE_GETS: AtomicU64 = AtomicU64::new(0);
static OUTSIDE_PROBES: AtomicU64 = AtomicU64::new(0);

/// The point reads served from other threads since the process started and the files they
/// searched (a file whose filter rules the key out is not searched).
pub fn outside_probes() -> (u64, u64) {
    (OUTSIDE_GETS.load(Ordering::Relaxed), OUTSIDE_PROBES.load(Ordering::Relaxed))
}

/// The blocks of a read from another thread: the shared cache, or the one block it needs.
struct Source<'a> {
    inner: &'a Inner,
    need: Option<BlockNeed>,
}

impl Source<'_> {
    /// The payload of slot `slot` of `table` from the shared cache, or `None` after naming the
    /// read it needs (the first miss of the attempt).
    fn payload(&mut self, table: &Arc<Table>, slot: usize) -> Option<Bytes> {
        if let Some(Some(payload)) = self.inner.look(table.number, slot as u32) {
            return Some(payload);
        }
        if let Some(payload) = self.unpack_written(table, slot) {
            return Some(payload);
        }
        if self.need.is_none() {
            let (offset, len) = table.pages(slot);
            self.need = Some(BlockNeed {
                path: self.inner.dir.join(file_name(table.number)).display().to_string(),
                offset,
                len,
                table: table.clone(),
                block: slot,
            });
        }
        None
    }
}

impl Source<'_> {
    /// The payload of slot `slot` of `table` from the block its file's writer left in the shared
    /// cache (FR-048): unpacked by this reader, and kept ready for the next ones in place of
    /// what the writer left. `None` when the cache has no such block, when another thread holds
    /// its shard past the reader's looks ([`Inner::look`]), and for a block that does not check,
    /// which the read of the disk then reports.
    fn unpack_written(&self, table: &Arc<Table>, slot: usize) -> Option<Bytes> {
        let block = u32::try_from(slot).ok().filter(|b| *b < WRITTEN_SLOT)?;
        let (file, at) = (table.number, WRITTEN_SLOT + block);
        let written = self.inner.look(file, at).flatten()?;
        let payload = table.unpacked(written).ok()?;
        self.inner.shard(file, slot).with_waiting(|c| c.insert(file, block, payload.clone()));
        self.inner.shard(file, at as usize).with_waiting(|c| c.drop_blocks(file, [at]));
        Some(payload)
    }
}

impl Blocks for Source<'_> {
    fn block(&mut self, table: &Arc<Table>, i: usize) -> Result<Fetch, LsmError> {
        match self.payload(table, i) {
            Some(payload) => Block::parse(payload).map(Fetch::Ready).map_err(|_| corrupt(table, i)),
            None => Ok(Fetch::Wait(ReadToken(0))),
        }
    }

    /// The column block of data block `i` (010 FR-033), from the shared cache or named as the
    /// read the caller supplies: without it a scan from another thread never took columns.
    fn columns(
        &mut self,
        table: &Arc<Table>,
        i: usize,
    ) -> Result<Option<Result<Bytes, ReadToken>>, LsmError> {
        let slot = crate::sst::reader::COLUMN_SLOT + i;
        Ok(Some(self.payload(table, slot).ok_or(ReadToken(0))))
    }

    fn failure(&self) -> Option<&LsmError> {
        None
    }

    fn counted(&mut self, probes: u64) {
        OUTSIDE_GETS.fetch_add(1, Ordering::Relaxed);
        OUTSIDE_PROBES.fetch_add(probes, Ordering::Relaxed);
    }
}

impl SharedView {
    /// The visible version of `key` at `ts` (FR-005).
    pub fn get(&self, shared: &SharedLsm, key: &[u8], ts: Hlc) -> SharedRead {
        let mut s = Source { inner: &shared.inner, need: None };
        match read::get(&mut s, &self.version, key, ts) {
            Lookup::Hit(f) => SharedRead::Hit(f),
            Lookup::NotFound => SharedRead::NotFound,
            Lookup::Miss(_) => SharedRead::Need(s.need.expect("a miss names its block")),
            Lookup::Failed(e) => SharedRead::Failed(e),
        }
    }

    /// Whether the core writes already in a memtable that this version does not have: what it applied since is not here,
    /// though its writes no longer hold their latches. `false` says that every write applied when it was asked is here.
    #[must_use]
    pub fn lacks_a_memtable(&self) -> bool {
        self.version.memtables[0].is_frozen()
    }

    /// Whether `key` may have a version, without reading a block: `false` is certain (H-042).
    pub fn may_exist(&self, key: &[u8]) -> bool {
        read::may_exist(&self.version, key)
    }

    /// The keys that cut `[start, end)` into up to `pieces` pieces of about as many data blocks
    /// of the file that has the most there, in order (012 FR-039): several readers scan a piece
    /// each. None when no file has that many blocks in the interval.
    #[must_use]
    pub fn cuts(&self, start: &[u8], end: &[u8], pieces: usize) -> Vec<Vec<u8>> {
        self.version.cuts(start, end, pieces)
    }

    /// [`SharedView::cuts`], cutting at every block of the widest file when it has fewer blocks in the interval than
    /// `pieces` (025 FR-045): what a SQL fragment's pieces are cut at.
    pub fn cuts_at_most(&self, start: &[u8], end: &[u8], pieces: usize) -> Vec<Vec<u8>> {
        self.version.cuts_at_most(start, end, pieces)
    }

    /// The bytes of the data blocks of the files that may hold a key of `[start, end)` (025
    /// FR-045): what cuts a SQL fragment's range into pieces of at most so many bytes.
    #[must_use]
    pub fn bytes_over(&self, start: &[u8], end: &[u8]) -> u64 {
        self.version.bytes_over(start, end)
    }

    /// A scan of `[start, end)` at `ts`: one visible version per key, in key order.
    pub fn scan(&self, start: &[u8], end: &[u8], ts: Hlc) -> SharedScan {
        SharedScan { scan: View { version: self.version.clone() }.scan(start, end, ts) }
    }

    /// [`SharedView::scan`] from the last key down (H-003 of the native tests).
    pub fn scan_back(&self, start: &[u8], end: &[u8], ts: Hlc) -> SharedBackScan {
        SharedBackScan { scan: View { version: self.version.clone() }.scan_back(start, end, ts) }
    }
}

/// A backward scan from another thread: call [`SharedBackScan::next`] until
/// [`SharedStep::Done`].
#[derive(Debug)]
pub struct SharedBackScan {
    scan: BackScan,
}

impl SharedBackScan {
    /// The previous key's visible version.
    pub fn next(&mut self, shared: &SharedLsm) -> SharedStep {
        let mut s = Source { inner: &shared.inner, need: None };
        match self.scan.next_with(&mut s) {
            Step::Item(i) => SharedStep::Item(i),
            Step::Done => SharedStep::Done,
            Step::Miss(_) => SharedStep::Need(s.need.expect("a miss names its block")),
            Step::Failed(e) => SharedStep::Failed(e),
        }
    }
}

/// A scan from another thread: call [`SharedScan::next`] until [`SharedStep::Done`].
#[derive(Debug)]
pub struct SharedScan {
    scan: Scan,
}

impl SharedScan {
    /// Hands back the keys of items whose reader keeps nothing of them, and leaves `keys`
    /// empty: the scan copies its next keys into their bytes ([`Scan::recycle`]).
    pub fn recycle(&mut self, keys: &mut Vec<Vec<u8>>) {
        for key in keys.drain(..) {
            self.scan.recycle(key);
        }
    }

    /// The next key's visible version.
    pub fn next(&mut self, shared: &SharedLsm) -> SharedStep {
        self.step(shared, None)
    }

    /// [`SharedScan::next`] for a scan with a filter, passing over the data blocks whose zones
    /// `prune` rules out without reading them (FR-039): `prune` says whether a block may hold a
    /// document the filter accepts.
    pub fn next_pruned(
        &mut self,
        shared: &SharedLsm,
        prune: &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
    ) -> SharedStep {
        self.step(shared, Some(prune))
    }

    /// Data blocks the scan passed over by their zone maps so far (FR-039).
    pub fn skipped_blocks(&self) -> u64 {
        self.scan.skipped_blocks()
    }

    /// What the scan read from its sources so far, whatever it gave: the entries it took and
    /// the versions its memtables' cursors went past ([`Scan::walked`]).
    pub fn taken(&self) -> u64 {
        self.scan.walked()
    }

    /// The scan taking each data block it may as its column block, with the columns of the
    /// top-level fields `want` (010 FR-033), as the core's [`Scan::with_columns`]:
    /// [`SharedScan::next_columns`] gives those batches in key order among the other documents.
    pub fn with_columns(self, want: Arc<[String]>) -> SharedScan {
        SharedScan { scan: self.scan.with_columns(want) }
    }

    /// The scan taking each data block it may as its rows of SQL (032 FR-013), as the core's [`Scan::with_rows`].
    pub fn with_rows(self) -> SharedScan {
        SharedScan { scan: self.scan.with_rows() }
    }

    /// [`SharedScan::next_pruned`] for a scan [`SharedScan::with_columns`]: the next document,
    /// or the next batch of them as the columns of their block.
    pub fn next_columns(
        &mut self,
        shared: &SharedLsm,
        prune: Option<&dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool>,
    ) -> SharedColumnStep {
        let mut s = Source { inner: &shared.inner, need: None };
        match self.scan.next_columns_with(&mut s, prune) {
            ColumnStep::Columns(c) => SharedColumnStep::Columns(c),
            ColumnStep::Step(Step::Item(i)) => SharedColumnStep::Step(SharedStep::Item(i)),
            ColumnStep::Step(Step::Done) => SharedColumnStep::Step(SharedStep::Done),
            ColumnStep::Step(Step::Miss(_)) => {
                SharedColumnStep::Step(SharedStep::Need(s.need.expect("a miss names its block")))
            }
            ColumnStep::Step(Step::Failed(e)) => SharedColumnStep::Step(SharedStep::Failed(e)),
        }
    }

    fn step(
        &mut self,
        shared: &SharedLsm,
        prune: Option<&dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool>,
    ) -> SharedStep {
        let mut s = Source { inner: &shared.inner, need: None };
        match self.scan.next_pruned_with(&mut s, prune) {
            Step::Item(i) => SharedStep::Item(i),
            Step::Done => SharedStep::Done,
            Step::Miss(_) => SharedStep::Need(s.need.expect("a miss names its block")),
            Step::Failed(e) => SharedStep::Failed(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: u64 = 7;

    fn lsm() -> SharedLsm {
        SharedLsm::new(Arc::new(Version::empty(7)), 1 << 20, PathBuf::from("unused"))
    }

    /// FR-050: a reader's lookup of a block as its writer left it looks again at a shard taken
    /// and counts when it gives up, as its lookup of a ready block does. It gave the block as
    /// missing at the first look, uncounted: in the run with the folds in pieces 25,855 blocks
    /// read from their files were not explained by the lookups counted.
    #[test]
    fn a_reader_s_lookup_counts_a_shard_taken_past_its_looks_for_either_kind_of_block() {
        let lsm = lsm();
        let inner = &lsm.inner;
        for slot in [3, WRITTEN_SLOT + 3] {
            inner.shard(FILE, slot as usize).with_waiting(|c| {
                c.insert(FILE, slot, Bytes::from_vec(vec![1; 8]));
            });
            assert_eq!(inner.look(FILE, slot).flatten().map(|b| b.len()), Some(8));
            let (before, _) = shared_cache_busy();
            // The shard is this thread's while it looks: every look finds it taken.
            let found = inner.shard(FILE, slot as usize).with_waiting(|_| inner.look(FILE, slot));
            assert!(found.is_none(), "slot {slot}");
            assert_eq!(shared_cache_busy().0 - before, 1, "slot {slot}");
        }
    }
}
