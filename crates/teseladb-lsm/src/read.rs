//! Reads over a view (FR-005, FR-006, FR-008, FR-013, FR-017).
//!
//! A read walks the sources of its version in order of precedence. Blocks come from the cache; a
//! block that is not there queues its read and the call returns `Miss`: the caller runs the I/O
//! and calls again. A point read starts over (cheap, everything is cached by then); a scan keeps
//! its cursors and the state of the key it was on, and goes on from there.
//!
//! The newest version of a key up to the read timestamp wins, except:
//! - a `Retract` hides the version with its own timestamp in the sources after it (a resolved
//!   intent), and the read goes on to older versions;
//! - a deletion, or a range tombstone with timestamp between the version and the read, means the
//!   key is not there.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_keys::Hlc;
use teseladb_keys::zone::Zones;
use teseladb_raftlog::{IoErrno, IoOp};
use teseladb_types::Bytes;

use crate::cache::{BlockCache, WRITTEN_SLOT};
use crate::candidates::{self, Plan, Span};
use crate::columnar::{self, ColumnStep, Held};
use crate::cursor::{Choice, Cursor, MemCursor, Pos, Readahead};
use crate::entry::{self, Kind, RangeTombstone};
use crate::error::LsmError;
use crate::lsm::Lsm;
use crate::memtable::Memtable;
use crate::sst::block::{Block, BlockCursor};
use crate::sst::reader::Table;
use crate::sst::value::{self, ValueRef};
use crate::sst::{file_id, filter};
use crate::version::{Version, View};

/// Identifies a read waiting for the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReadToken(pub u64);

/// A version found by a read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Its timestamp.
    pub ts: Hlc,
    /// [`Kind::Put`] or [`Kind::Intent`].
    pub kind: Kind,
    /// Its value.
    pub value: Bytes,
}

/// The version a read holds for a key so far: its value, or where it is while the read has not
/// read it from its value file (FR-034).
pub(crate) struct Cand {
    ts: Hlc,
    kind: Kind,
    /// Where a scan found it, for its counts: a byte beside `kind`.
    decided_in: Option<Decider>,
    value: Bytes,
    deferred: Option<Box<Deferred>>,
}

/// The source of the version that decided a key of a scan.
#[derive(Clone, Copy)]
enum Decider {
    Memtable,
    Level0,
    /// A file of a level under level 0, or a history file.
    Deeper,
}

/// A value a read finds where it is once the version is decided.
#[derive(Clone)]
pub(crate) enum Deferred {
    /// In a value file (FR-034): the file, the version's internal key and the reference.
    Value { file: Arc<Table>, ikey: Vec<u8>, at: ValueRef },
    /// An old version whose value is a delta against a version elsewhere (FR-035): the history
    /// file, its data file, the block of the version and its internal key.
    Based { history: Arc<Table>, data: Arc<Table>, block: usize, ikey: Vec<u8> },
}

impl Deferred {
    fn id(&self) -> (u64, &[u8]) {
        match self {
            Deferred::Value { file, ikey, .. } => (file.number, ikey),
            Deferred::Based { history, ikey, .. } => (history.number, ikey),
        }
    }
}

impl PartialEq for Deferred {
    fn eq(&self, other: &Deferred) -> bool {
        self.id() == other.id()
    }
}

impl Eq for Deferred {}

impl std::fmt::Debug for Deferred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (file, _) = self.id();
        f.debug_struct("Deferred").field("file", &file).finish()
    }
}

/// Most bases elsewhere a value of a history file goes through: one per block its key's
/// versions span, which a key with this many would never fill.
const MOST_BASES: usize = 64;

/// The value of the entry `c` of `table` stands at, block `i`: its bytes, or where they are when
/// it is a reference to a value file (FR-034) or a delta against a version elsewhere, for which
/// `data` is the data file of history file `table` (FR-035).
pub(crate) fn stored(
    table: &Arc<Table>,
    data: Option<&Arc<Table>>,
    i: usize,
    c: &BlockCursor,
) -> Result<(Bytes, Option<Box<Deferred>>), LsmError> {
    if c.pending().is_some() {
        let data = data.ok_or_else(|| corrupt(table, i))?.clone();
        let ikey = c.key().to_vec();
        let based = Deferred::Based { history: table.clone(), data, block: i, ikey };
        return Ok((Bytes::new(), Some(Box::new(based))));
    }
    if !c.is_ref() {
        return Ok((c.value(), None));
    }
    let at = ValueRef::decode(c.value_slice()).map_err(|_| corrupt(table, i))?;
    let file = table.value_file(at.slot).map_err(|_| corrupt(table, i))?.clone();
    Ok((Bytes::new(), Some(Box::new(Deferred::Value { file, ikey: c.key().to_vec(), at }))))
}

/// Reads the value `d` points to: `Ok(Err(token))` while a block is being read.
pub(crate) fn fetch<B: Blocks>(
    r: &mut B,
    d: &Deferred,
) -> Result<Result<Bytes, ReadToken>, LsmError> {
    match d {
        Deferred::Value { file, ikey, at } => {
            let bad = |i| corrupt(file, i);
            let i = value::block_of(file, ikey, at).map_err(|_| bad(0))?;
            match r.block(file, i)? {
                Fetch::Wait(token) => Ok(Err(token)),
                Fetch::Ready(block) => {
                    Ok(Ok(value::value_in(block, ikey, at).map_err(|_| bad(i))?))
                }
            }
        }
        Deferred::Based { history, data, block, ikey } => {
            based(r, (history, data), *block, ikey, MOST_BASES)
        }
    }
}

/// The value of the version `ikey` in block `i` of history file `files.0`, a delta against a
/// version elsewhere or after one in the block: the run of deltas from the entry with the base,
/// on the base found in the history file or in its data file `files.1` (FR-035).
fn based<B: Blocks>(
    r: &mut B,
    files: (&Arc<Table>, &Arc<Table>),
    i: usize,
    ikey: &[u8],
    left: usize,
) -> Result<Result<Bytes, ReadToken>, LsmError> {
    let history = files.0;
    let bad = || corrupt(history, i);
    let block = match r.block(history, i)? {
        Fetch::Wait(token) => return Ok(Err(token)),
        Fetch::Ready(b) => b,
    };
    let at = |key: &[u8]| -> Result<BlockCursor, LsmError> {
        let c = BlockCursor::seek(block.clone(), key, entry::compare).map_err(|_| bad())?;
        match c.valid() && c.key() == key {
            true => Ok(c),
            false => Err(bad()),
        }
    };
    let Some(start) = at(ikey)?.pending().map(<[u8]>::to_vec) else {
        return Ok(Ok(at(ikey)?.value()));
    };
    let mut c = at(&start)?;
    let base_key = c.base().ok_or_else(bad)?;
    let base = match version_of(r, files, &base_key, left.checked_sub(1).ok_or_else(bad)?)? {
        Err(token) => return Ok(Err(token)),
        Ok(v) => v,
    };
    c.resolve(&base).map_err(|_| bad())?;
    while c.key() != ikey {
        c.advance().map_err(|_| bad())?;
        if !c.valid() {
            return Err(bad());
        }
    }
    match c.pending() {
        None => Ok(Ok(c.value())),
        Some(_) => Err(bad()),
    }
}

/// The value of the version `ikey`, a `Put` with its value in line, in history file `files.0` or
/// in its data file `files.1` (FR-035).
fn version_of<B: Blocks>(
    r: &mut B,
    files: (&Arc<Table>, &Arc<Table>),
    ikey: &[u8],
    left: usize,
) -> Result<Result<Bytes, ReadToken>, LsmError> {
    for t in [files.0, files.1] {
        let Some(i) = t.find_block(ikey) else { continue };
        let block = match r.block(t, i)? {
            Fetch::Wait(token) => return Ok(Err(token)),
            Fetch::Ready(b) => b,
        };
        let c = BlockCursor::seek(block, ikey, entry::compare).map_err(|_| corrupt(t, i))?;
        if !c.valid() || c.key() != ikey {
            continue;
        }
        if c.kind() != Kind::Put || c.is_ref() {
            return Err(corrupt(t, i));
        }
        return match c.pending() {
            Some(_) if Arc::ptr_eq(t, files.0) => based(r, files, i, ikey, left),
            Some(_) => Err(corrupt(t, i)),
            None => Ok(Ok(c.value())),
        };
    }
    Err(corrupt(files.0, 0))
}

/// Result of [`View::get`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The key's visible version.
    Hit(Found),
    /// No visible version.
    NotFound,
    /// A block is being read: run the I/O and call again.
    Miss(ReadToken),
    /// The core is corrupt or stopped.
    Failed(LsmError),
}

/// A version returned by a scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Logical key.
    pub key: Vec<u8>,
    /// Timestamp.
    pub ts: Hlc,
    /// [`Kind::Put`] or [`Kind::Intent`].
    pub kind: Kind,
    /// Value.
    pub value: Bytes,
}

/// Result of [`Scan::next`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The next key's visible version.
    Item(Item),
    /// A block is being read: run the I/O and call again.
    Miss(ReadToken),
    /// No more keys.
    Done,
    /// The core is corrupt or stopped.
    Failed(LsmError),
}

/// A block, or the read it waits for.
pub(crate) enum Fetch {
    Ready(Block),
    Wait(ReadToken),
}

/// Where a read gets the blocks of the files: the core's [`Reader`], which queues the reads it
/// misses for the disk thread, or a reader on another thread (FR-026), which asks its caller.
pub(crate) trait Blocks {
    /// Block `i` of `table`, or the read it waits for.
    fn block(&mut self, table: &Arc<Table>, i: usize) -> Result<Fetch, LsmError>;
    /// Data block `i`'s column block in `table` (010 FR-033), which it must have: its payload or
    /// the read to wait for; `None` when these reads give no column blocks.
    fn columns(
        &mut self,
        _table: &Arc<Table>,
        _i: usize,
    ) -> Result<Option<Result<Bytes, ReadToken>>, LsmError> {
        Ok(None)
    }
    /// [`Blocks::block`] for a cursor that reads `table` in order (FR-044): a miss reads with
    /// block `i` the blocks after it, up to `ahead` bytes, in one read. Also how many blocks the
    /// read it asked for holds: 0 when it asked for none (a hit, or a block already being read).
    fn block_ahead(
        &mut self,
        table: &Arc<Table>,
        i: usize,
        _ahead: u64,
    ) -> Result<(Fetch, usize), LsmError> {
        self.block(table, i).map(|f| (f, 0))
    }
    /// [`Blocks::columns`] for a cursor that reads `table` in order, as [`Blocks::block_ahead`].
    fn columns_ahead(
        &mut self,
        table: &Arc<Table>,
        i: usize,
        _ahead: u64,
    ) -> Result<(Option<Result<Bytes, ReadToken>>, usize), LsmError> {
        self.columns(table, i).map(|c| (c, 0))
    }
    /// The core's failure, which ends every read.
    fn failure(&self) -> Option<&LsmError>;
    /// Starts a read attempt.
    fn begin(&mut self) {}
    /// Ends a read attempt that missed nothing.
    fn finish(&mut self) {}
    /// Counts a point read that searched `probes` files.
    fn counted(&mut self, _probes: u64) {}
    /// Whether these reads run on the core that writes the memtables: only there may a scan
    /// ask a memtable for what is the core's, as the zones of its collections (FR-039).
    fn of_the_core(&self) -> bool {
        false
    }
}

impl Blocks for Reader {
    fn of_the_core(&self) -> bool {
        true
    }

    fn block(&mut self, table: &Arc<Table>, i: usize) -> Result<Fetch, LsmError> {
        Reader::block(self, table, i)
    }

    fn columns(
        &mut self,
        table: &Arc<Table>,
        i: usize,
    ) -> Result<Option<Result<Bytes, ReadToken>>, LsmError> {
        Reader::columns(self, table, i).map(Some)
    }

    fn block_ahead(
        &mut self,
        table: &Arc<Table>,
        i: usize,
        ahead: u64,
    ) -> Result<(Fetch, usize), LsmError> {
        let (payload, asked) = self.payload_ahead(table, i, ahead)?;
        let fetch = match payload {
            Ok(p) => Fetch::Ready(Block::parse(p).map_err(|_| corrupt(table, i))?),
            Err(token) => Fetch::Wait(token),
        };
        Ok((fetch, asked))
    }

    fn columns_ahead(
        &mut self,
        table: &Arc<Table>,
        i: usize,
        ahead: u64,
    ) -> Result<(Option<Result<Bytes, ReadToken>>, usize), LsmError> {
        let slot = crate::sst::reader::COLUMN_SLOT + i;
        self.payload_ahead(table, slot, ahead).map(|(p, asked)| (Some(p), asked))
    }

    fn failure(&self) -> Option<&LsmError> {
        self.failure.as_ref()
    }

    fn begin(&mut self) {
        Reader::begin(self);
    }

    fn finish(&mut self) {
        Reader::finish(self);
    }

    fn counted(&mut self, probes: u64) {
        self.gets += 1;
        self.probes += probes;
    }
}

/// Reads of blocks: the cache and the reads in flight.
#[derive(Debug)]
pub(crate) struct Reader {
    pub(crate) cache: BlockCache,
    queue: VecDeque<IoOp>,
    /// Each read in flight: its file, the first slot it reads and how many slots it holds (FR-044).
    waiting: HashMap<u64, (Arc<Table>, usize, usize)>,
    by_block: HashMap<(u64, usize), u64>,
    next_token: u64,
    /// The last block reads asked for: file, first slot and slots ([`Reader::probe`]).
    recent: VecDeque<(u64, usize, usize)>,
    pub(crate) failure: Option<LsmError>,
    /// Blocks just read, held until the read that asked for them takes them, so that a cache
    /// smaller than one read's blocks cannot evict them before the read comes back.
    fresh: HashMap<(u64, usize), (Bytes, u64)>,
    /// Fresh blocks the current attempt used: they leave `fresh` when it ends without a miss.
    touched: Vec<(u64, usize)>,
    /// How many reads of several steps are open, one inside the other ([`Reader::hold`]): while one is, each attempt
    /// is a step of it.
    held: u32,
    /// Blocks a read took along with the one it was asked for (FR-044), as they were read:
    /// their file, the read's bytes from the first page of the block, and when it came. Each
    /// is checked and unpacked when a reader comes to it ([`Reader::unpacked_ahead`]), not
    /// when the read comes back: a read of 256 KiB brings tens of blocks, and unpacking them
    /// all in the turn that took the read held the core for milliseconds.
    ahead: HashMap<(u64, usize), (Arc<Table>, Bytes, u64)>,
    reads_done: u64,
    /// Point reads that finished, and the files they searched.
    pub(crate) gets: u64,
    pub(crate) probes: u64,
    /// The cache the readers on other threads share, when it is large enough to hold the data
    /// blocks: the core keeps its data blocks there too, so that a block both read is cached
    /// once, and `cache` holds the meta bytes of the open files.
    pub(crate) shared: Option<crate::concurrent::SharedLsm>,
}

/// How many of the last block reads asked for [`Reader::probe`] tells.
const RECENT_READS: usize = 12;

/// Completed reads after which a block nobody came back for leaves [`Reader::fresh`].
const FRESH_LIFETIME: u64 = 1024;

/// Completed reads after which a block read ahead that no reader came to leaves
/// [`Reader::ahead`]: it holds the bytes of the whole read it came in, up to 256 KiB, so the
/// blocks waiting hold 16 MiB at the most. A scan in order comes to its next blocks within a
/// few reads; one that stopped reads them again if it goes on.
const AHEAD_LIFETIME: u64 = 64;

/// The error of bad bytes in block `block` of `table`.
pub(crate) fn corrupt(table: &Table, block: usize) -> LsmError {
    LsmError::Corrupt { file: table.number, offset: table.slot_handle(block).offset }
}

impl Reader {
    pub(crate) fn new(budget: u64) -> Reader {
        Reader {
            cache: BlockCache::new(budget),
            queue: VecDeque::new(),
            waiting: HashMap::new(),
            by_block: HashMap::new(),
            next_token: 1,
            recent: VecDeque::new(),
            failure: None,
            fresh: HashMap::new(),
            touched: Vec::new(),
            held: 0,
            ahead: HashMap::new(),
            reads_done: 0,
            gets: 0,
            probes: 0,
            shared: None,
        }
    }

    /// Block `block` of `file` from the cache that holds the data blocks, counting a hit.
    fn cached(&mut self, file: u64, block: u32) -> Option<Bytes> {
        let Some(shared) = &self.shared else {
            return self.cache.get(file, block);
        };
        let found = shared.cached(file, block);
        if found.is_some() {
            self.cache.hits += 1;
        }
        found
    }

    /// Whether block `block` of `file` is cached, without counting a hit.
    fn holds(&self, file: u64, block: u32) -> bool {
        match &self.shared {
            Some(shared) => shared.holds(file, block),
            None => self.cache.contains(file, block),
        }
    }

    /// Caches a data block read from the disk; not one of a retired file, which only reads of
    /// older views still read.
    fn keep(&mut self, file: u64, block: u32, payload: Bytes) {
        match &self.shared {
            Some(_) if self.cache.is_retired(file) => {}
            Some(shared) => shared.keep(file, block, payload),
            None => self.cache.insert(file, block, payload),
        }
    }

    /// Drops block `block` of value file `file` from both caches, ready or as its writer left
    /// it (FR-052).
    pub(crate) fn drop_value_block(&mut self, file: u64, block: u32) {
        let slots = [block, WRITTEN_SLOT.saturating_add(block)];
        self.cache.drop_blocks(file, slots);
        if let Some(shared) = &self.shared {
            for slot in slots {
                shared.drop_slot(file, slot);
            }
        }
    }

    /// Keeps data block `block` of `file` as its writer left it (FR-048), for the first reader
    /// that comes to it ([`Reader::unpack_written`]).
    pub(crate) fn keep_written(&mut self, file: u64, block: u32, payload: Bytes) {
        if block < WRITTEN_SLOT {
            self.keep(file, WRITTEN_SLOT + block, payload);
        }
    }

    /// The payload of slot `i` of `table` from the block its file's writer left in the cache
    /// (FR-048): checked and unpacked now that a reader comes to it, and kept ready from here
    /// on in place of what the writer left. `None` when the cache has no such block.
    fn unpack_written(&mut self, table: &Arc<Table>, i: usize) -> Result<Option<Bytes>, LsmError> {
        let Some(block) = u32::try_from(i).ok().filter(|b| *b < WRITTEN_SLOT) else {
            return Ok(None);
        };
        let slot = WRITTEN_SLOT + block;
        let Some(written) = self.cached(table.number, slot) else { return Ok(None) };
        let Ok(payload) = table.unpacked(written) else {
            let bad = corrupt(table, i);
            self.failure.get_or_insert(bad.clone());
            return Err(bad);
        };
        self.keep(table.number, block, payload.clone());
        match &self.shared {
            Some(shared) => shared.drop_slot(table.number, slot),
            None => self.cache.drop_blocks(table.number, [slot]),
        }
        Ok(Some(payload))
    }

    /// One past the last block read asked for so far: what a request that just missed a block
    /// waits for ([`Reader::back`]).
    pub(crate) fn asked(&self) -> u64 {
        self.next_token
    }

    /// The last block reads asked for (file, first slot, slots; `r` marks a file this cache refuses), and what it holds:
    /// what a request that goes on missing blocks is told with.
    pub(crate) fn probe(&self) -> String {
        let recent: Vec<String> = self
            .recent
            .iter()
            .map(|&(file, slot, blocks)| {
                let refused = if self.cache.is_retired(file) { "r" } else { "" };
                format!("{file}{refused}:{slot}+{blocks}")
            })
            .collect();
        format!(
            "last reads {}; {} done, {} in flight, {} fresh, {} ahead, shared cache {}, budget {}, failure {:?}",
            recent.join(" "),
            self.reads_done,
            self.waiting.len(),
            self.fresh.len(),
            self.ahead.len(),
            self.shared.is_some(),
            self.cache.budget(),
            self.failure,
        )
    }

    /// Whether the block reads asked before `due` ([`Reader::asked`] then) came back, as many as
    /// that in the order they were asked, or one failed: every request hears of a failure.
    pub(crate) fn back(&self, due: u64) -> bool {
        self.failure.is_some() || self.next_token - self.waiting.len() as u64 >= due
    }

    /// The next read to issue.
    pub(crate) fn pop_op(&mut self) -> Option<IoOp> {
        self.queue.pop_front()
    }

    /// Block `i` of `table`, from the cache or after a read.
    /// Reads check the core's failure before they start, and nothing sets it while they run.
    pub(crate) fn block(&mut self, table: &Arc<Table>, i: usize) -> Result<Fetch, LsmError> {
        match self.payload(table, i)? {
            Ok(payload) => Block::parse(payload).map(Fetch::Ready).map_err(|_| corrupt(table, i)),
            Err(token) => Ok(Fetch::Wait(token)),
        }
    }

    /// Data block `i`'s column block in `table` (010 FR-033), which it must have: its payload,
    /// checked when it was read, or the read to wait for.
    pub(crate) fn columns(
        &mut self,
        table: &Arc<Table>,
        i: usize,
    ) -> Result<Result<Bytes, ReadToken>, LsmError> {
        self.payload(table, crate::sst::reader::COLUMN_SLOT + i)
    }

    /// The payload of the block of slot `i` of `table` (a data block, or a column block), from
    /// the cache or after a read.
    fn payload(
        &mut self,
        table: &Arc<Table>,
        i: usize,
    ) -> Result<Result<Bytes, ReadToken>, LsmError> {
        self.payload_ahead(table, i, 0).map(|(p, _)| p)
    }

    /// [`Reader::payload`] that, on a miss, reads with slot `i` the slots after it, up to `ahead`
    /// bytes in all (FR-044); also how many blocks the read it asked for holds (0: none asked).
    fn payload_ahead(
        &mut self,
        table: &Arc<Table>,
        i: usize,
        ahead: u64,
    ) -> Result<(Result<Bytes, ReadToken>, usize), LsmError> {
        let key = (table.number, i);
        let cached = match self.fresh.get(&key) {
            Some((payload, _)) => {
                self.touched.push(key);
                Some(payload.clone())
            }
            None => self.cached(table.number, i as u32),
        };
        let cached = match cached {
            Some(payload) => Some(payload),
            None => match self.unpack_written(table, i)? {
                Some(payload) => Some(payload),
                None => self.unpacked_ahead(key)?,
            },
        };
        if let Some(payload) = cached {
            return Ok((Ok(payload), 0));
        }
        if let Some(t) = self.by_block.get(&(table.number, i)) {
            return Ok((Err(ReadToken(*t)), 0));
        }
        // A disk read asked for: the one miss of this block until it comes back (FR-013).
        self.cache.note_miss();
        let token = self.next_token;
        self.next_token += 1;
        let (offset, len) = table.pages(i);
        let mut end = offset + len;
        let mut blocks = 1;
        while let Some(stop) = self.along(table, i + blocks, (offset, end), ahead) {
            end = stop;
            blocks += 1;
        }
        self.queue.push_back(IoOp::ReadAt {
            file: file_id(table.number),
            offset,
            len: (end - offset) as u32,
            token,
        });
        if self.recent.len() >= RECENT_READS {
            self.recent.pop_front();
        }
        self.recent.push_back((table.number, i, blocks));
        self.waiting.insert(token, (table.clone(), i, blocks));
        for s in i..i + blocks {
            self.by_block.insert((table.number, s), token);
        }
        Ok((Err(ReadToken(token)), blocks))
    }

    /// The end of the pages of slot `s` of `table` when the read of `[offset, end)` takes it
    /// along (FR-044): the file has it, it starts in the read's last page or right after it,
    /// nobody holds it or reads it, and the read stays within `ahead` bytes.
    fn along(&self, table: &Table, s: usize, (offset, end): (u64, u64), ahead: u64) -> Option<u64> {
        if !table.has_slot(s) {
            return None;
        }
        let (from, len) = table.pages(s);
        let stop = from + len;
        let written = u32::try_from(s).ok().filter(|b| *b < WRITTEN_SLOT).map(|b| WRITTEN_SLOT + b);
        let held = self.fresh.contains_key(&(table.number, s))
            || self.ahead.contains_key(&(table.number, s))
            || self.holds(table.number, s as u32)
            || written.is_some_and(|slot| self.holds(table.number, slot))
            || self.by_block.contains_key(&(table.number, s));
        let follows = from >= offset && from <= end && stop >= end;
        (follows && stop - offset <= ahead && !held).then_some(stop)
    }

    /// Starts a read attempt.
    pub(crate) fn begin(&mut self) {
        if self.held == 0 {
            self.touched.clear();
        }
    }

    /// Ends a read attempt that missed nothing: the fresh blocks it used are no longer held, unless it is a step of a
    /// read that holds them ([`Reader::hold`]).
    pub(crate) fn finish(&mut self) {
        if self.held > 0 {
            return;
        }
        for key in self.touched.drain(..) {
            self.fresh.remove(&key);
        }
    }

    /// Makes the attempts from here to [`Reader::release`] the steps of one read: the fresh blocks they use stay held
    /// until all of it is read. A read of several steps starts again from the first one when a block is missing; with
    /// each step that ended letting its blocks go, a cache that holds fewer blocks than the read needs had it read
    /// them again at every miss, and with three steps it never ended (FR-058). One may be open inside another: the
    /// read of a key of a request that reads several.
    pub(crate) fn hold(&mut self) {
        if self.held == 0 {
            self.touched.clear();
        }
        self.held += 1;
    }

    /// Ends the read that [`Reader::hold`] began. `done` says that it missed nothing, and the fresh blocks it used are
    /// no longer held, unless it is inside another one; one that waits for a block keeps them for when it starts again.
    pub(crate) fn release(&mut self, done: bool) {
        self.held = self.held.saturating_sub(1);
        if done {
            self.finish();
        }
    }

    /// Takes the result of one of its reads (the tokens of the jobs go elsewhere).
    pub(crate) fn on_read(&mut self, token: u64, data: Result<Bytes, IoErrno>) {
        let (table, i, blocks) = self.waiting.remove(&token).expect("a token of a block read");
        for s in i..i + blocks {
            self.by_block.remove(&(table.number, s));
        }
        let bytes = match data {
            Err(errno) => {
                self.failure.get_or_insert(LsmError::Stopped(errno));
                return;
            }
            Ok(bytes) => bytes,
        };
        self.reads_done += 1;
        let now = self.reads_done;
        self.fresh.retain(|_, (_, at)| now - *at < FRESH_LIFETIME);
        self.ahead.retain(|_, (_, _, at)| now - *at < AHEAD_LIFETIME);
        // The read starts at the first page of slot `i`; each slot after it starts where its
        // own first page falls in it (FR-044), and each is checked on its own (FR-014).
        let base = table.pages(i).0;
        for s in i..i + blocks {
            let skip = usize::try_from(table.pages(s).0 - base).unwrap_or(usize::MAX);
            let Some(read) = (skip <= bytes.len()).then(|| bytes.slice(skip..)) else {
                self.failure.get_or_insert(corrupt(&table, s));
                return;
            };
            if s > i {
                // A block read ahead waits as it was read for the reader that comes to it.
                self.ahead.insert((table.number, s), (table.clone(), read, now));
                continue;
            }
            let Ok(payload) = table.payload(s, &read) else {
                self.failure.get_or_insert(corrupt(&table, s));
                return;
            };
            let payload = own_bytes(payload, &bytes);
            // The block the read was asked for is held for its reader.
            self.fresh.insert((table.number, s), (payload.clone(), now));
            self.keep(table.number, s as u32, payload);
        }
    }

    /// The payload of a block a read took along (FR-044), checked and unpacked now that a
    /// reader comes to it, and kept in the cache from here on; `None` when no read brought it.
    fn unpacked_ahead(&mut self, key: (u64, usize)) -> Result<Option<Bytes>, LsmError> {
        let Some((table, read, _)) = self.ahead.remove(&key) else { return Ok(None) };
        let Ok(payload) = table.payload(key.1, &read) else {
            let bad = corrupt(&table, key.1);
            self.failure.get_or_insert(bad.clone());
            return Err(bad);
        };
        let payload = own_bytes(payload, &read);
        self.cache.hits += 1;
        self.keep(key.0, key.1 as u32, payload.clone());
        Ok(Some(payload))
    }
}

/// `payload` with bytes of its own when it is a part of the bytes of `read` (a block stored
/// without compression): a cache that kept the part would keep the whole read, the pages around
/// the block and the blocks read with it.
pub(crate) fn own_bytes(payload: Bytes, read: &Bytes) -> Bytes {
    if payload.len() < read.len() && read.as_ptr_range().contains(&payload.as_ptr()) {
        Bytes::copy_from_slice(&payload)
    } else {
        payload
    }
}

/// The newest timestamp of a range tombstone over `key` that a read at `read` sees.
fn note_tombstones<'a>(
    hidden: &mut Option<Hlc>,
    tombstones: impl IntoIterator<Item = &'a RangeTombstone>,
    key: &[u8],
    read: Hlc,
) {
    for t in tombstones {
        if t.start.as_slice() <= key && key < t.end.as_slice() && t.ts <= read {
            *hidden = Some(hidden.map_or(t.ts, |h| h.max(t.ts)));
        }
    }
}

/// What a source says about one key: keep walking, or this version is its answer.
enum Seen {
    Next,
    Answer,
    /// A value that only serves the history: walked past as a retraction of its own mark.
    Passed,
}

/// Takes a version of `key` in the order the source gives them.
fn see(
    key: &[u8],
    ts: Hlc,
    kind: Kind,
    value: impl FnOnce() -> Result<(Bytes, Option<Box<Deferred>>), LsmError>,
    retracted: &mut Vec<Hlc>,
    best: &mut Option<Cand>,
) -> Result<Seen, LsmError> {
    if retracted.contains(&ts) {
        return Ok(Seen::Next);
    }
    if kind == Kind::Retract {
        retracted.push(ts);
        return Ok(Seen::Next);
    }
    if best.as_ref().is_none_or(|b| ts > b.ts) {
        let (value, deferred) = value()?;
        // A value that only serves the history is no answer of a read (FR-047): the versions
        // under it are read as if it were not there.
        // As a `Retract` of its own mark: it hides what an older source holds at that mark
        // (the intent whose commit it is) and the read goes on under it.
        if deferred.is_none() && crate::serves_history(key, kind, &value) {
            retracted.push(ts);
            return Ok(Seen::Passed);
        }
        *best = Some(Cand { ts, kind, decided_in: None, value, deferred });
    }
    Ok(Seen::Answer)
}

fn get_in_memtable(
    m: &Memtable,
    key: &[u8],
    target: &[u8],
    retracted: &mut Vec<Hlc>,
    best: &mut Option<Cand>,
) {
    let mut at = m.seek(target);
    while let Some((pos, k, slot)) = at {
        let (logical, ts) = entry::split(k);
        if logical != key {
            return;
        }
        let inline = || Ok((slot.value.clone(), None));
        if let Ok(Seen::Answer) = see(key, ts, slot.kind, inline, retracted, best) {
            return;
        }
        at = m.next_after(pos, k);
    }
}

/// Walks one file for the key; `Ok(Some(token))` if a block is missing.
fn get_in_table<B: Blocks>(
    r: &mut B,
    (t, data): (&Arc<Table>, Option<&Arc<Table>>),
    key: &[u8],
    target: &[u8],
    retracted: &mut Vec<Hlc>,
    best: &mut Option<Cand>,
    passed: &mut bool,
) -> Result<Option<ReadToken>, LsmError> {
    let Some(mut i) = t.find_block(target) else {
        return Ok(None);
    };
    let mut first = true;
    while i < t.blocks() {
        let block = match r.block(t, i)? {
            Fetch::Ready(b) => b,
            Fetch::Wait(token) => return Ok(Some(token)),
        };
        let mut c = if first {
            BlockCursor::seek(block, target, entry::compare)
        } else {
            BlockCursor::first(block)
        }
        .map_err(|_| corrupt(t, i))?;
        first = false;
        while c.valid() {
            let (logical, ts) = entry::split(c.key());
            if logical != key {
                return Ok(None);
            }
            let value = || stored(t, data, i, &c);
            if let Seen::Answer = see(key, ts, c.kind(), value, retracted, best)? {
                return Ok(None);
            }
            // A version passed over: what the read wants is under it.
            *passed = true;
            c.advance().map_err(|_| corrupt(t, i))?;
        }
        i += 1;
    }
    Ok(None)
}

/// Whether `key` may have a version in `v`, without reading a block (H-042): a memtable
/// holds an entry of it, or a file covering it whose filter does not
/// rule it out. `false` is certain; `true` may be a false positive of a filter, or a version that
/// deletes the key.
pub(crate) fn may_exist(v: &Version, key: &[u8]) -> bool {
    let newest = entry::internal_key(key, Hlc { physical: u64::MAX, logical: u32::MAX });
    let in_memtable = v
        .memtables
        .iter()
        .any(|m| m.seek(&newest).is_some_and(|(_, k, _)| entry::split(k).0 == key));
    if in_memtable {
        return true;
    }
    let hashes = filter::hashes(key);
    v.tables_for(key).any(|t| t.may_contain(hashes))
}

pub(crate) fn get<B: Blocks>(r: &mut B, v: &Version, key: &[u8], read: Hlc) -> Lookup {
    r.begin();
    let found = get_once(r, v, key, read);
    if !matches!(found, Lookup::Miss(_)) {
        r.finish();
    }
    found
}

pub(crate) fn get_once<B: Blocks>(r: &mut B, v: &Version, key: &[u8], read: Hlc) -> Lookup {
    if let Some(e) = r.failure() {
        return Lookup::Failed(e.clone());
    }
    let target = entry::internal_key(key, read);
    let mut retracted = Vec::new();
    let mut best: Option<Cand> = None;
    let mut hidden: Option<Hlc> = None;
    for m in &v.memtables {
        note_tombstones(&mut hidden, m.tombstones(), key, read);
        let newer = best.as_ref().is_none_or(|b| m.may_hold_after(b.ts));
        if newer && m.may_hold_at(read) {
            get_in_memtable(m, key, &target, &mut retracted, &mut best);
        }
    }
    let hashes = filter::hashes(key);
    let mut waiting = None;
    let mut probes = 0;
    for t in v.tables_for(key) {
        note_tombstones(&mut hidden, &t.props.tombstones, key, read);
        let before = best.as_ref().map(|b| b.ts);
        let mut passed = false;
        // The file, then its history file (FR-031): what it holds of a key is older than the
        // version its file has of it. It is read below the file's highest mark, where that
        // version may be above the read, and when the read passed over the file's version (a
        // `Retract` of its mark in a newer source); never when the file gave the key's version.
        let history = t.history.as_ref().map(|h| (h, false));
        for (f, of_level) in std::iter::once((t, true)).chain(history) {
            let gave = best.as_ref().map(|b| b.ts) != before;
            // Also when the version found, from a newer source, is below a deletion the file
            // sent whole to its history file: it may be one of the key.
            let under = before.is_some_and(|b| t.props.apart.is_some_and(|a| b < a));
            // And when a newer source retracted a mark at or below such a deletion's: it may be
            // that deletion, and the version the read then shows is under it, in the history
            // file alone. The file keeps no version of the key to pass over.
            let unhidden = t.props.apart.is_some_and(|a| retracted.iter().any(|r| *r <= a));
            let wanted =
                of_level || (!gave && (read < t.props.max_ts || passed || under || unhidden));
            let newer = best.as_ref().is_none_or(|b| f.props.max_ts > b.ts);
            if !wanted || !newer || f.props.min_ts > read || !f.may_contain(hashes) {
                continue;
            }
            probes += 1;
            let files = (f, (!of_level).then_some(t));
            match get_in_table(r, files, key, &target, &mut retracted, &mut best, &mut passed) {
                Err(e) => return Lookup::Failed(e),
                Ok(Some(token)) => {
                    waiting.get_or_insert(token);
                }
                Ok(None) => {}
            }
        }
    }
    if let Some(token) = waiting {
        return Lookup::Miss(token);
    }
    r.counted(probes);
    match best {
        Some(mut b) if b.kind != Kind::Delete && hidden.is_none_or(|h| b.ts > h) => {
            // A value in a value file is read once the version is decided (FR-034).
            if let Some(d) = b.deferred.take() {
                match fetch(r, &d) {
                    Err(e) => return Lookup::Failed(e),
                    Ok(Err(token)) => return Lookup::Miss(token),
                    // A delta of a history file that turns out to only serve the history is no
                    // answer either (FR-047), and its key shows nothing: a key that holds a
                    // version of history holds no other a read by key gives, so the read does
                    // not go on below it. Read again below each mark, the old metas of a
                    // document written thousands of times took a read through all of them, each
                    // a delta to apply from the newest (FR-035): a third of the reactors' time
                    // in the one-node load of 0.3.0 without its fixed marks (002, pass xnf2).
                    Ok(Ok(value)) if crate::serves_history(key, b.kind, &value) => {
                        return Lookup::NotFound;
                    }
                    Ok(Ok(value)) => b.value = value,
                }
            }
            Lookup::Hit(Found { ts: b.ts, kind: b.kind, value: b.value })
        }
        _ => Lookup::NotFound,
    }
}

impl View {
    /// The visible version of `key` at `ts` (FR-005).
    pub fn get(&self, lsm: &mut Lsm, key: &[u8], ts: Hlc) -> Lookup {
        get(&mut lsm.reader, &self.version, key, ts)
    }

    /// A scan of `[start, end)` at `ts`: one visible version per key, in key order (FR-005).
    pub fn scan(&self, start: &[u8], end: &[u8], ts: Hlc) -> Scan {
        Scan {
            version: self.version.clone(),
            start: start.to_vec(),
            end: end.to_vec(),
            read: ts,
            cursors: None,
            heap: None,
            moved: false,
            lower: 0,
            passed_before: 0,
            past: 0,
            asleep: Vec::new(),
            held: Vec::new(),
            looking: Vec::new(),
            joining: Joining::NONE,
            tombstones: Vec::new(),
            current: None,
            spare: Vec::new(),
            ready: None,
            finished: false,
            skipped: 0,
            want: None,
            entries: 0,
            items: 0,
            passed: 0,
            planned: false,
            piece: candidates::FIRST_PIECE_BLOCKS,
            rest: None,
        }
    }
}

/// Older versions of a decided key a scan steps over in a file one by one before it seeks past
/// them: a key has a few versions in each file, and a seek builds a key and searches the block.
const VERSIONS_STEPPED: usize = 8;

/// Whether cursor `a` goes before cursor `b`: the smaller internal key, and with the same one
/// the source that comes first (the newer one).
fn goes_before(cursors: &[Cursor], a: usize, b: usize) -> bool {
    let key = |i: usize| cursors[i].key().expect("a cursor in the heap is at an entry");
    entry::compare(key(a), key(b)).then(a.cmp(&b)).is_lt()
}

/// Whether a filtered scan passes over data block `i` of `table` without reading it (FR-039):
/// its zones exist and `prune` rules them out, and no source after it in the order of precedence
/// may hold a key of the block. `older` are those sources' cursors, and `asleep(j)` says that the
/// `j`-th of them is a history file the read keeps closed, which counts only at or above its
/// file's highest mark: below it, a version of the file above the read wakes that history file
/// at its key (FR-031), and a block passed over would never wake it. A newer version elsewhere
/// hides the block's versions anyway; an older one would show through once they are passed
/// over, and could match where the block's newer version, or its deletion, does not.
fn skippable(
    table: &Table,
    i: usize,
    prune: &dyn Fn(&dyn Zones) -> bool,
    older: &[Cursor],
    (asleep, read): (impl Fn(usize) -> bool, Hlc),
) -> bool {
    let Some(zones) = table.zones.as_ref().and_then(|z| z.block(i)) else { return false };
    if prune(&zones) {
        return false;
    }
    let (lo, hi) = table.block_span(i);
    older.iter().enumerate().all(|(j, c)| match c {
        Cursor::Table { table: t, data, .. } => {
            let closed = asleep(j) && data.as_ref().is_none_or(|f| read >= f.props.max_ts);
            closed || !t.may_hold(lo, hi)
        }
        Cursor::Mem(_) => true,
    })
}

/// The first file from `from` on, older than source `i`, whose history file is closed, that may
/// hold `key` and sent there whole a deletion at or above `ts`, which may be one of the key:
/// above a version, it hides it; at the mark of a retraction, it is what the retraction takes
/// away, and the versions under it are in that history file alone. It is one of the key only if
/// that history file holds the key, which its bounds and its filter say (FR-031): the mark and
/// the span of the file alone woke the history file of a file of the last level for most keys
/// of a load, and an open history file is an older source that keeps the scan from passing
/// over the blocks its zones rule out.
fn closed_history_over(
    cursors: &[Cursor],
    asleep: &[Option<usize>],
    (i, from): (usize, usize),
    key: &[u8],
    ts: Hlc,
) -> Option<usize> {
    let mut hashes = None;
    ((i + 1).max(from)..cursors.len()).find(|&m| {
        let (Some(j), Cursor::Table { table: t, .. }) = (asleep[m], &cursors[m]) else {
            return false;
        };
        if !(t.props.apart.is_some_and(|a| a >= ts) && spans(t, key)) {
            return false;
        }
        match &cursors[j] {
            Cursor::Table { table: h, .. } => {
                spans(h, key)
                    && (h.may_contain(*hashes.get_or_insert_with(|| filter::hashes(key)))
                        || every_filter_lets_through())
            }
            Cursor::Mem(_) => true,
        }
    })
}

/// Whether `key` is within the bounds of `t`.
fn spans(t: &Table, key: &[u8]) -> bool {
    t.props.lo.as_slice() <= key && key <= t.props.hi.as_slice()
}

#[cfg(test)]
thread_local! {
    /// Set by a test: the filter of every history file lets every key through, as a filter does
    /// now and then for a key its file does not hold.
    static FILTERS_LET_THROUGH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a test asked the filters of the history files to let every key through.
#[cfg(test)]
fn every_filter_lets_through() -> bool {
    FILTERS_LET_THROUGH.with(std::cell::Cell::get)
}

/// No filter lets through what it does not hold but by its own rate of false positives.
#[cfg(not(test))]
const fn every_filter_lets_through() -> bool {
    false
}

/// Puts the cursor at `at` of `heap` in its place below.
fn sift_down(heap: &mut [usize], cursors: &[Cursor], mut at: usize) {
    loop {
        let left = 2 * at + 1;
        if left >= heap.len() {
            return;
        }
        let right = left + 1;
        let first = match right < heap.len() && goes_before(cursors, heap[right], heap[left]) {
            true => right,
            false => left,
        };
        if !goes_before(cursors, heap[first], heap[at]) {
            return;
        }
        heap.swap(first, at);
        at = first;
    }
}

/// Puts the first cursor of `heap` in its place below once it moved. `lower` is which of its two
/// children goes first, kept while neither moves (0: not known): a scan takes most of its entries
/// from one source in a row, and each of them then costs one comparison where the heap asked for
/// two. Only the first cursor of a heap moves, so the two under it stay as they were until one
/// of them takes its place.
fn sift_first(heap: &mut [usize], cursors: &[Cursor], lower: &mut u8) {
    if heap.len() < 3 {
        *lower = 0;
        return sift_down(heap, cursors, 0);
    }
    if *lower == 0 {
        *lower = if goes_before(cursors, heap[2], heap[1]) { 2 } else { 1 };
    }
    let first = usize::from(*lower);
    if !goes_before(cursors, heap[first], heap[0]) {
        return;
    }
    heap.swap(first, 0);
    *lower = 0;
    sift_down(heap, cursors, first);
}

/// The most keys handed back a scan keeps for its next ones ([`Scan::recycle`]): a batch of a
/// reader that filters its documents sixty-four at a time.
const MOST_SPARE_KEYS: usize = 64;

/// The key a scan is deciding.
struct KeyState {
    key: Vec<u8>,
    retracted: Vec<Hlc>,
    found: Option<Cand>,
}

/// A history file's cursor that a key woke, on its way to the heap, in 32 bits as the counts of
/// a scan (its size is the size of the enums that hold it beside a backward scan): its place
/// among the cursors, and whether it sleeps again when it holds nothing of the key that woke it
/// (FR-031).
#[derive(Clone, Copy)]
struct Joining(u32);

impl Joining {
    const NONE: Joining = Joining(u32::MAX);
    const BACK: u32 = 1 << 31;

    /// Cursor `j` joins; with `back`, only at the key that woke it.
    fn of(j: usize, back: bool) -> Joining {
        Joining(j as u32 | if back { Joining::BACK } else { 0 })
    }

    /// The cursor that joins and whether it may sleep again, when one joins.
    fn get(self) -> Option<(usize, bool)> {
        let (j, back) = ((self.0 & !Joining::BACK) as usize, self.0 & Joining::BACK != 0);
        (self.0 != Joining::NONE.0).then_some((j, back))
    }
}

/// A range read in progress: call [`Scan::next`] until [`Step::Done`].
pub struct Scan {
    version: Arc<Version>,
    start: Vec<u8>,
    end: Vec<u8>,
    read: Hlc,
    cursors: Option<Vec<Cursor>>,
    /// The cursors at an entry, as a heap by [`goes_before`]: the next entry of the scan is the
    /// one of its first cursor. `None` until every cursor is at its first entry. A scan of a
    /// collection reads a cursor per file it overlaps, tens of them, and looking at each one
    /// for every entry cost more than reading the entries.
    heap: Option<Vec<usize>>,
    /// The first cursor of the heap moved: it is made ready and put in its place before the
    /// scan looks at the heap again.
    moved: bool,
    /// Which of the two cursors under the heap's first goes before the other ([`sift_first`]);
    /// 0 when the heap changed under its first cursor since it was last known.
    lower: u8,
    /// The versions that only serve the history the cursors of the spans it left went past
    /// (FR-049): a scan that goes on at its next span opens its sources again. 32 bits,
    /// saturating, as its other counts.
    passed_before: u32,
    /// The files before this one were asked for a deletion set apart of the key the scan is
    /// deciding ([`closed_history_over`]), and their history files do not hold the key.
    past: u32,
    /// For each cursor of a file, the cursor of its history file when the scan left it closed
    /// (FR-031): a read at or above the file's highest mark needs it only for a key whose
    /// version in the file it passes over, and opens it then.
    asleep: Vec<Option<usize>>,
    /// What a scan that asks for columns knows each of its sources holds in its span ([`Held`]), and the cursors of
    /// the closed history files it has yet to look at ([`Scan::look`]).
    held: Vec<Held>,
    looking: Vec<usize>,
    /// A history file's cursor that a key woke: once at its entry it joins the heap, or sleeps
    /// again when a deletion its file set apart woke it and it holds nothing of the key.
    joining: Joining,
    tombstones: Vec<RangeTombstone>,
    current: Option<KeyState>,
    /// The bytes of the keys the scan gave and its reader handed back ([`Scan::recycle`]), or of
    /// those it decided and gave nothing for: the next key it decides is copied into one of
    /// them, with no allocation. A reader that filters its documents a batch at a time hands
    /// back a batch of them at once.
    spare: Vec<Vec<u8>>,
    /// A decided item whose value is still in its value file (FR-034); boxed, since few scans
    /// hold one and every scan carries the field.
    ready: Option<Box<(Item, Box<Deferred>)>>,
    finished: bool,
    /// Data blocks passed over by their zone maps (FR-039). 32 bits, saturating, as the counts
    /// below.
    skipped: u32,
    /// The versions that only serve the history it walked past (FR-046): entries it took and
    /// gave no one.
    passed: u32,
    /// The top-level fields whose columns the scan takes in place of whole data blocks (010
    /// FR-033), when it takes any.
    want: Option<columnar::Want>,
    /// Entries the scan took from its sources and items it gave: its read amplification, added
    /// to the process's totals ([`scan_totals`]) when it ends. 32 bits each, saturating: a
    /// wider pair made `Scan` too large beside a backward scan in the enums that hold either.
    entries: u32,
    items: u32,
    /// Its first step looked for the spans with candidates of its interval, when it has a
    /// filter (FR-039).
    planned: bool,
    /// The most blocks of one file its next plan looks at ([`candidates::next_piece`]).
    piece: u16,
    /// The spans with candidates the scan has still to read after the one it is in, the last
    /// one first. A scan that reads its whole interval has none. Behind a pointer: few scans
    /// have any, and every scan carries the field.
    rest: Option<Box<Spans>>,
}

/// What a scan that reads spans with candidates has still to read after the one it is in.
#[derive(Debug)]
struct Spans {
    /// The spans of the piece of its interval it planned, the last one first.
    spans: Vec<Span>,
    /// What of its interval comes after that piece, still to plan.
    then: Option<Span>,
}

/// The most pieces of its interval a scan plans in one go when the ones before hold nothing to
/// read: what comes after them is read whole, as far as the caller's step goes, and the scan
/// that goes on from there plans again. A plan runs on the core, tens of microseconds a piece.
const MOST_PIECES: usize = 16;

/// A scan's entries taken from its sources, the items it gave, and how many scans: the
/// process's totals ([`scan_totals`]) or one scan's ([`Scan::counts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanCounts {
    /// Scans ended (1 for one scan's counts).
    pub scans: u64,
    /// Entries taken from the sources: versions, deletions and intents included.
    pub entries: u64,
    /// Items given.
    pub items: u64,
    /// Data blocks passed over by their zone maps (FR-039).
    pub skipped: u64,
    /// Versions that only serve the history among those entries (FR-046): the scan walked past
    /// them and gave none.
    pub passed: u64,
}

static SCANS: AtomicU64 = AtomicU64::new(0);
static SCAN_PASSED: AtomicU64 = AtomicU64::new(0);
static SCAN_ENTRIES: AtomicU64 = AtomicU64::new(0);
static SCAN_ITEMS: AtomicU64 = AtomicU64::new(0);
static SCAN_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// Why a scan took an entry and from where (002 run p44: scans took 4.0 entries for each item).
/// Tallied per thread, so that a scan's steps touch no shared counter and `Scan` does not grow,
/// and added to the process's totals ([`scan_breakdown`]) when a scan ends.
#[derive(Clone, Copy)]
enum Took {
    /// A version above the read's mark, passed over.
    Newer,
    /// A version of a key already decided, passed over.
    Older,
    /// The version that decides its key (shown, deleted, or an intent's).
    Decided,
    /// From a memtable.
    Memtable,
    /// From a file of a level.
    Tables,
    /// From a history file (FR-031).
    History,
    /// A deletion that decided its key: no item.
    Deleted,
    /// A retraction, or a version one retracted, passed over by `see`.
    Retracted,
    /// A history file opened at the scan's start: the read is below its file's highest mark.
    HistoryOpened,
    /// A history file the scan left closed, opened at a key (FR-031).
    HistoryWoken,
    /// A version of a key already decided that came from a memtable.
    OlderMemtable,
    /// A version of a key already decided that came from a history file.
    OlderHistory,
    /// A memtable a scan opened a cursor on.
    SourceMemtable,
    /// A file of level 0 a scan opened a cursor on.
    SourceLevel0,
    /// A file of a deeper level a scan opened a cursor on.
    SourceDeeper,
    /// A version of a key already decided that came from a file of level 0.
    OlderLevel0,
    /// A version of a level under level 0 whose key a memtable's version decided.
    OlderDeeperUnderMemtable,
    /// A version of a level under level 0 whose key a version of a file of level 0 decided.
    OlderDeeperUnderLevel0,
}

const TOOK_KINDS: usize = 18;

thread_local! {
    /// A cell for each kind: an entry adds to two of them, where a tally kept whole was copied
    /// out and back for each.
    static TOOK: [std::cell::Cell<u64>; TOOK_KINDS] =
        const { [const { std::cell::Cell::new(0) }; TOOK_KINDS] };
}

static TOOK_TOTALS: [AtomicU64; TOOK_KINDS] = [const { AtomicU64::new(0) }; TOOK_KINDS];

fn took_one(kind: Took) {
    TOOK.with(|t| {
        let n = &t[kind as usize];
        n.set(n.get() + 1);
    });
}

fn took(why: Took, from: Took) {
    took_one(why);
    took_one(from);
}

/// The entries every ended scan took, by why and from where, since the process started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanBreakdown {
    /// Versions above the read's mark, passed over.
    pub newer: u64,
    /// Versions of keys already decided, passed over.
    pub older: u64,
    /// The versions that decided their keys.
    pub decided: u64,
    /// Entries from memtables.
    pub memtable: u64,
    /// Entries from files of the levels.
    pub tables: u64,
    /// Entries from history files.
    pub history: u64,
    /// Deletions that decided their keys.
    pub deleted: u64,
    /// Retractions and the versions they retracted, passed over.
    pub retracted: u64,
    /// History files opened at the scans' start.
    pub history_opened: u64,
    /// History files left closed and opened at a key.
    pub history_woken: u64,
    /// Versions of keys already decided that came from memtables.
    pub older_memtable: u64,
    /// Versions of keys already decided that came from history files.
    pub older_history: u64,
    /// Versions of keys already decided that came from files of level 0: with those of the
    /// memtables and of the history files, what is left of `older` came from the deeper levels.
    pub older_level0: u64,
    /// Versions of the levels under level 0 whose key a memtable's version decided.
    pub older_deeper_under_memtable: u64,
    /// Versions of the levels under level 0 whose key a version of a file of level 0 decided:
    /// what is left of those of the deeper levels had the version that decided in those levels.
    pub older_deeper_under_level0: u64,
    /// Memtables the scans opened a cursor on.
    pub source_memtables: u64,
    /// Files of level 0 the scans opened a cursor on.
    pub source_level0: u64,
    /// Files of deeper levels the scans opened a cursor on.
    pub source_deeper: u64,
}

/// [`ScanBreakdown`] of every scan ended since the process started.
pub fn scan_breakdown() -> ScanBreakdown {
    let n = |k: Took| TOOK_TOTALS[k as usize].load(Ordering::Relaxed);
    ScanBreakdown {
        newer: n(Took::Newer),
        older: n(Took::Older),
        decided: n(Took::Decided),
        memtable: n(Took::Memtable),
        tables: n(Took::Tables),
        history: n(Took::History),
        deleted: n(Took::Deleted),
        retracted: n(Took::Retracted),
        history_opened: n(Took::HistoryOpened),
        history_woken: n(Took::HistoryWoken),
        older_memtable: n(Took::OlderMemtable),
        older_history: n(Took::OlderHistory),
        older_level0: n(Took::OlderLevel0),
        older_deeper_under_memtable: n(Took::OlderDeeperUnderMemtable),
        older_deeper_under_level0: n(Took::OlderDeeperUnderLevel0),
        source_memtables: n(Took::SourceMemtable),
        source_level0: n(Took::SourceLevel0),
        source_deeper: n(Took::SourceDeeper),
    }
}

/// The counts of every scan ended since the process started.
pub fn scan_totals() -> ScanCounts {
    ScanCounts {
        scans: SCANS.load(Ordering::Relaxed),
        entries: SCAN_ENTRIES.load(Ordering::Relaxed),
        items: SCAN_ITEMS.load(Ordering::Relaxed),
        skipped: SCAN_SKIPPED.load(Ordering::Relaxed),
        passed: SCAN_PASSED.load(Ordering::Relaxed),
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        // Once per scan, so that a scan's steps touch no shared counter.
        SCANS.fetch_add(1, Ordering::Relaxed);
        SCAN_ENTRIES.fetch_add(u64::from(self.entries), Ordering::Relaxed);
        SCAN_ITEMS.fetch_add(u64::from(self.items), Ordering::Relaxed);
        if self.skipped != 0 {
            SCAN_SKIPPED.fetch_add(u64::from(self.skipped), Ordering::Relaxed);
        }
        let passed = self.history_passed();
        if passed != 0 {
            SCAN_PASSED.fetch_add(passed, Ordering::Relaxed);
        }
        TOOK.with(|t| {
            for (total, n) in TOOK_TOTALS.iter().zip(t) {
                let n = n.replace(0);
                if n != 0 {
                    total.fetch_add(n, Ordering::Relaxed);
                }
            }
        });
    }
}

impl std::fmt::Debug for Scan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scan")
            .field("start", &self.start)
            .field("end", &self.end)
            .field("read", &self.read)
            .finish()
    }
}

impl Scan {
    fn open(&mut self) -> Vec<Cursor> {
        let first = entry::first_version(&self.start);
        let v = &self.version;
        let mut cursors = Vec::new();
        for m in &v.memtables {
            self.tombstones.extend(m.tombstones().filter(|t| t.ts <= self.read).cloned());
            let mut c = Cursor::Mem(MemCursor::in_key_order(m.clone()));
            c.seek(first.clone());
            cursors.push(c);
            took_one(Took::SourceMemtable);
        }
        let mut asleep = vec![None; cursors.len()];
        for t in v.tables() {
            // The file, then its history file (FR-031), right after it in the order of
            // precedence. It opens at the start below a deletion the file sent there whole, and
            // when every version of the file is above the read (the scan passes the file by);
            // otherwise at the key whose version in the file is above the read, or passed over.
            let open = t.props.apart.is_some_and(|a| self.read < a) || self.read < t.props.min_ts;
            let history = t.history.as_ref().map(|h| (h, open));
            let mut of_level = None;
            for (f, open) in std::iter::once((t, true)).chain(history) {
                if f.props.hi.as_slice() < self.start.as_slice()
                    || f.props.lo.as_slice() >= self.end.as_slice()
                {
                    continue;
                }
                self.tombstones
                    .extend(f.props.tombstones.iter().filter(|x| x.ts <= self.read).cloned());
                // A file that sent every key it had whole to its history file keeps its bounds, its mark and no
                // version (FR-031): it gives nothing, and it still stands in the order of the sources, for the
                // keys under its deletions to find its history file left closed ([`closed_history_over`]). Passed
                // by, a write below one of those deletions showed as if the key were not deleted.
                let empty = f.props.versions == 0;
                let stands = Arc::ptr_eq(f, t) && t.history.is_some() && t.props.apart.is_some();
                if f.props.min_ts > self.read || (empty && !stands) {
                    continue;
                }
                let pos = if open && !empty { Pos::Seek(first.clone()) } else { Pos::Done };
                if open && !Arc::ptr_eq(f, t) {
                    took_one(Took::HistoryOpened);
                }
                let data = (!Arc::ptr_eq(f, t)).then(|| t.clone());
                let level0 = data.is_none()
                    && v.levels.first().is_some_and(|l| l.iter().any(|x| Arc::ptr_eq(x, t)));
                if data.is_none() {
                    took_one(if level0 { Took::SourceLevel0 } else { Took::SourceDeeper });
                }
                cursors.push(Cursor::Table {
                    table: f.clone(),
                    data,
                    pos,
                    ahead: Readahead::default(),
                    level0,
                    spare: Vec::new(),
                });
                asleep.push(None);
                let at = cursors.len() - 1;
                if Arc::ptr_eq(f, t) {
                    of_level = Some(at);
                } else if let (false, Some(file)) = (open, of_level) {
                    asleep[file] = Some(at);
                }
                // A history file left closed under a deletion its file set apart keeps the blocks of the other
                // files out of columns wherever its bounds reach: a scan that asks for columns looks at it once.
                if !open && self.want.is_some() && !Arc::ptr_eq(f, t) && t.props.apart.is_some() {
                    self.looking.push(at);
                }
            }
        }
        self.asleep = asleep;
        self.held = vec![Held::Unknown; cursors.len()];
        cursors
    }

    /// Looks at the first key each closed history file of `looking` holds in the scan's span, and leaves it closed
    /// again. Such a file answers a block of another file by its bounds alone ([`Cursor::may_give`]), and those of
    /// a small one are its first and its last key: a history file of 206 versions, of keys before and after a
    /// table, kept every block of the table out of columns (025 campaign, profiled pass t2-all). It costs a seek
    /// into each of those files for each scan.
    fn look<B: Blocks>(&mut self, r: &mut B) -> Result<Option<ReadToken>, LsmError> {
        let cursors = self.cursors.as_mut().expect("opened");
        while let Some(&j) = self.looking.last() {
            if cursors[j].is_done() {
                cursors[j].seek(entry::first_version(&self.start));
            }
            if let Some(token) = cursors[j].ready(r)? {
                return Ok(Some(token));
            }
            let first = cursors[j].key().map(entry::logical).filter(|k| *k < self.end.as_slice());
            self.held[j] = first.map_or(Held::Nothing, |k| Held::From(k.to_vec()));
            cursors[j].close();
            self.looking.pop();
        }
        Ok(None)
    }

    /// Looks for the spans of the scan's interval where a source may hold a version that
    /// `may_match` accepts (FR-039), and leaves the scan at the first one, with the others to
    /// read after it. `false` when there is none: the scan has nothing to read.
    fn plan(&mut self, core: bool, may_match: &dyn Fn(&dyn Zones) -> bool) -> bool {
        for _ in 0..MOST_PIECES {
            let interval = (self.start.as_slice(), self.end.as_slice());
            // Each piece it plans is of twice the blocks of the one before: a scan that stops
            // early looked at the zones of few.
            let at = (self.read, self.piece);
            self.piece = candidates::next_piece(self.piece);
            let (mut spans, skipped, next) =
                match candidates::plan(&self.version, interval, at, core, may_match) {
                    Plan::Whole => return true,
                    Plan::Spans { spans, skipped, next } => (spans, skipped, next),
                };
            let skipped = u32::try_from(skipped).unwrap_or(u32::MAX);
            self.skipped = self.skipped.saturating_add(skipped);
            spans.reverse();
            // What comes after the piece planned, up to the end of the scan's interval.
            let then = next.map(|from| (from, std::mem::take(&mut self.end)));
            match (spans.pop(), then) {
                (Some((start, end)), then) => {
                    (self.start, self.end) = (start, end);
                    if !spans.is_empty() || then.is_some() {
                        self.rest = Some(Box::new(Spans { spans, then }));
                    }
                    return true;
                }
                // Nothing to read in the piece: the next one is planned.
                (None, Some((start, end))) => (self.start, self.end) = (start, end),
                (None, None) => return false,
            }
        }
        true
    }

    /// Leaves the scan at its next span with candidates, or at the piece of its interval still
    /// to plan; `false` when it has read them all.
    fn next_span(&mut self) -> bool {
        let Some(rest) = self.rest.as_mut() else { return false };
        match (rest.spans.pop(), rest.then.take()) {
            (Some(span), then) => {
                rest.then = then;
                self.goes_to(span);
            }
            (None, Some(piece)) => {
                self.rest = None;
                self.planned = false;
                self.goes_to(piece);
            }
            (None, None) => return false,
        }
        true
    }

    /// Leaves the scan at the start of `span`, its sources to be opened there.
    fn goes_to(&mut self, (start, end): (Vec<u8>, Vec<u8>)) {
        (self.start, self.end) = (start, end);
        // What its cursors went past stays in what the scan walked.
        self.passed_before = u32::try_from(self.passed_by_cursors()).unwrap_or(u32::MAX);
        self.past = 0;
        self.cursors = None;
        self.heap = None;
        self.moved = false;
        self.lower = 0;
        self.asleep.clear();
        self.held.clear();
        self.looking.clear();
        self.joining = Joining::NONE;
        self.tombstones.clear();
    }

    /// Hands back the key of an item the scan gave, when its reader keeps nothing of it: the
    /// scan copies the next key it decides into those bytes. A scan gave a key in a fresh
    /// allocation for each document, a fifth of the time of a walk of one file (bench
    /// `scan_merge`, 009 FR-024).
    pub fn recycle(&mut self, key: Vec<u8>) {
        if self.spare.len() < MOST_SPARE_KEYS {
            self.spare.push(key);
        }
    }

    /// The decided key's item, if it shows: ready, or waiting for its value (FR-034).
    fn emit(&mut self, st: KeyState) -> Option<Item> {
        let Some(f) = st.found else {
            self.recycle(st.key);
            return None;
        };
        if f.kind == Kind::Delete
            || self.tombstones.iter().any(|t| t.hides(&st.key, f.ts, self.read))
        {
            self.recycle(st.key);
            return None;
        }
        let item = Item { key: st.key, ts: f.ts, kind: f.kind, value: f.value };
        self.items = self.items.saturating_add(1);
        match f.deferred {
            None => Some(item),
            Some(d) => {
                self.ready = Some(Box::new((item, d)));
                None
            }
        }
    }

    /// The waiting item shows nothing: it is not one of the items the scan gave, and its key's
    /// bytes go back to it.
    fn drop_ready(&mut self) {
        if let Some(ready) = self.ready.take() {
            self.items = self.items.saturating_sub(1);
            self.recycle(ready.0.key);
        }
    }

    /// The item waiting for its value, once the value is read (FR-034); `None` when its key
    /// shows nothing after all: the scan goes on with the next one.
    fn deliver<B: Blocks>(&mut self, r: &mut B) -> Option<Step> {
        let (item, d) = &mut **self.ready.as_mut().expect("an item waits");
        match fetch(r, d) {
            Err(e) => Some(Step::Failed(e)),
            Ok(Err(token)) => Some(Step::Miss(token)),
            // A delta of a history file whose value only serves the history is no answer
            // (FR-047), as `see` passes one whose value it holds (F004 of the 026 tester: the
            // scans gave change metas as documents, which their readers refused as BSON with
            // a broken frame), and its key shows nothing: a key that holds a version of
            // history holds no other a scan in key order gives, so the scan does not read it
            // again below that mark ([`get_once`]).
            Ok(Ok(value)) if crate::serves_history(&item.key, item.kind, &value) => {
                self.drop_ready();
                None
            }
            Ok(Ok(value)) => {
                item.value = value;
                Some(Step::Item(self.ready.take().expect("an item waits").0))
            }
        }
    }

    /// The next key's visible version.
    pub fn next(&mut self, lsm: &mut Lsm) -> Step {
        self.next_with(&mut lsm.reader)
    }

    /// [`Scan::next`] passing over the data blocks whose zones `prune` rules out (FR-039):
    /// `prune` says whether a block may hold a version the scan's filter accepts.
    pub fn next_pruned(&mut self, lsm: &mut Lsm, prune: &dyn Fn(&dyn Zones) -> bool) -> Step {
        self.next_pruned_with(&mut lsm.reader, Some(prune))
    }

    /// The scan taking each data block it may as its column block, with the columns of the
    /// top-level fields `want` (010 FR-033): [`Scan::next_columns`] gives those batches in key
    /// order among the other documents.
    pub fn with_columns(mut self, want: Arc<[String]>) -> Scan {
        self.want = Some(columnar::Want::Fields(want));
        self
    }

    /// The scan taking each data block it may as the rows of SQL of its column block, with the type of each column (032
    /// FR-013): [`Scan::next_columns`] gives those batches, which [`crate::Columns::rows`] opens, in key order among the
    /// other rows.
    pub fn with_rows(mut self) -> Scan {
        self.want = Some(columnar::Want::Rows);
        self
    }

    /// The entries this scan took from its sources and the items it gave so far.
    pub fn counts(&self) -> ScanCounts {
        ScanCounts {
            scans: 1,
            entries: u64::from(self.entries),
            items: u64::from(self.items),
            skipped: u64::from(self.skipped),
            passed: self.history_passed(),
        }
    }

    /// The versions that only serve the history the scan passed over so far: those it took a
    /// step for, and those its memtables' cursors went past (FR-049).
    fn history_passed(&self) -> u64 {
        u64::from(self.passed) + self.passed_by_cursors()
    }

    /// The versions that only serve the history its memtables' cursors went past so far
    /// (FR-049), those of the spans it left included: no entries of the scan. It never goes
    /// back, since whoever drives the scan measures a step by how much it grew.
    fn passed_by_cursors(&self) -> u64 {
        // Its memtables' cursors are the first ones.
        let open = self.cursors.iter().flatten().take_while(|c| matches!(c, Cursor::Mem(_)));
        u64::from(self.passed_before) + open.map(|c| u64::from(c.passed())).sum::<u64>()
    }

    /// What the scan read from its sources so far, whatever it gave: the entries it took and
    /// the versions its memtables' cursors went past. The measure of the work of a step of
    /// whoever drives it.
    pub fn walked(&self) -> u64 {
        u64::from(self.entries) + self.passed_by_cursors()
    }

    /// [`Scan::next_pruned`] for a scan [`Scan::with_columns`]: the next document, or the next
    /// batch of them.
    pub fn next_columns(
        &mut self,
        lsm: &mut Lsm,
        prune: Option<&dyn Fn(&dyn Zones) -> bool>,
    ) -> ColumnStep {
        self.next_columns_with(&mut lsm.reader, prune)
    }

    /// [`Scan::next_columns`] with the blocks from `r`.
    pub(crate) fn next_columns_with<B: Blocks>(
        &mut self,
        r: &mut B,
        prune: Option<&dyn Fn(&dyn Zones) -> bool>,
    ) -> ColumnStep {
        r.begin();
        let step = self.step(r, prune);
        if !matches!(step, ColumnStep::Step(Step::Miss(_))) {
            r.finish();
        }
        step
    }

    /// Data blocks the scan passed over by their zone maps so far (FR-039).
    pub fn skipped_blocks(&self) -> u64 {
        u64::from(self.skipped)
    }

    /// [`Scan::next`] with the blocks from `r`.
    pub(crate) fn next_with<B: Blocks>(&mut self, r: &mut B) -> Step {
        self.next_pruned_with(r, None)
    }

    /// [`Scan::next_pruned`] with the blocks from `r`.
    pub(crate) fn next_pruned_with<B: Blocks>(
        &mut self,
        r: &mut B,
        prune: Option<&dyn Fn(&dyn Zones) -> bool>,
    ) -> Step {
        r.begin();
        let step = match self.step(r, prune) {
            ColumnStep::Step(s) => s,
            ColumnStep::Columns(_) => unreachable!("only a scan that asks for columns takes them"),
        };
        if !matches!(step, Step::Miss(_)) {
            r.finish();
        }
        step
    }

    /// Makes cursor `at` ready, passing over the blocks `prune` lets it skip.
    fn ready_at<B: Blocks>(
        &mut self,
        at: usize,
        r: &mut B,
        prune: Option<&dyn Fn(&dyn Zones) -> bool>,
    ) -> Result<Option<ReadToken>, LsmError> {
        let cursors = self.cursors.as_mut().expect("opened");
        if prune.is_none() && self.want.is_none() {
            return cursors[at].ready(r);
        }
        let (newer, rest) = cursors.split_at_mut(at);
        let (this, older) = rest.split_first_mut().expect("a cursor at `at`");
        let asleep = &self.asleep;
        let (held_newer, held_rest) = self.held.split_at(at);
        let held_older = &held_rest[1..];
        let skipped = &mut self.skipped;
        let want = self.want.as_ref();
        let read = self.read;
        let ask = columnar::Ask { read, end: &self.end, tombstones: &self.tombstones };
        let mut choose = |table: &Table, i: usize, target: Option<&[u8]>| {
            let passes = |k: usize| {
                prune.is_some_and(|prune| {
                    let asleep = |j| asleep.contains(&Some(at + 1 + j));
                    skippable(table, k, prune, older, (asleep, read))
                })
            };
            if passes(i) {
                *skipped = skipped.saturating_add(1);
                return Choice::Skip;
            }
            if want.is_none() {
                return Choice::Read;
            }
            let others = || newer.iter().zip(held_newer).chain(older.iter().zip(held_older));
            match columnar::takes_from(table, i, target, &ask, others) {
                0 => Choice::Read,
                // A block of the run the scan passes over unread ends the batch before it.
                blocks => {
                    Choice::Columns(1 + (i + 1..i + blocks).take_while(|k| !passes(*k)).count())
                }
            }
        };
        let fits = |payload: &Bytes| want.and_then(|w| columnar::fits(payload, w));
        this.ready_choosing(r, &mut choose, &fits)
    }

    fn step<B: Blocks>(
        &mut self,
        r: &mut B,
        prune: Option<&dyn Fn(&dyn Zones) -> bool>,
    ) -> ColumnStep {
        if let Some(e) = r.failure() {
            return ColumnStep::Step(Step::Failed(e.clone()));
        }
        if self.ready.is_some()
            && let Some(step) = self.deliver(r)
        {
            return ColumnStep::Step(step);
        }
        if self.finished {
            return ColumnStep::Step(Step::Done);
        }
        if !self.planned {
            // Its first step: with a filter, the spans where a source may hold a match.
            self.planned = true;
            if let Some(may_match) = prune
                && !self.plan(r.of_the_core(), may_match)
            {
                self.finished = true;
                return ColumnStep::Step(Step::Done);
            }
        }
        if self.cursors.is_none() {
            let c = self.open();
            self.cursors = Some(c);
        }
        if self.heap.is_none() {
            match self.look(r) {
                Err(e) => return ColumnStep::Step(Step::Failed(e)),
                Ok(Some(t)) => return ColumnStep::Step(Step::Miss(t)),
                Ok(None) => {}
            }
            // Every cursor at its first entry; then they are ordered once.
            let mut waiting = None;
            for at in 0..self.cursors.as_ref().expect("opened").len() {
                match self.ready_at(at, r, prune) {
                    Err(e) => return ColumnStep::Step(Step::Failed(e)),
                    Ok(Some(t)) => {
                        waiting.get_or_insert(t);
                    }
                    Ok(None) => {}
                }
            }
            if let Some(t) = waiting {
                return ColumnStep::Step(Step::Miss(t));
            }
            let cursors = self.cursors.as_mut().expect("opened");
            let mut heap: Vec<usize> =
                (0..cursors.len()).filter(|i| cursors[*i].key().is_some()).collect();
            for at in (0..heap.len() / 2).rev() {
                sift_down(&mut heap, cursors, at);
            }
            self.heap = Some(heap);
            self.lower = 0;
        }
        loop {
            if self.moved {
                // Only the first cursor moves: ready again, it goes to its place or leaves.
                let top = self.heap.as_ref().expect("ordered")[0];
                match self.ready_at(top, r, prune) {
                    Err(e) => return ColumnStep::Step(Step::Failed(e)),
                    Ok(Some(t)) => return ColumnStep::Step(Step::Miss(t)),
                    Ok(None) => {}
                }
                let cursors = self.cursors.as_mut().expect("opened");
                let heap = self.heap.as_mut().expect("ordered");
                self.moved = false;
                if cursors[top].key().is_none() {
                    // The last cursor takes the first place: the two under it are others now.
                    heap.swap_remove(0);
                    self.lower = 0;
                }
                sift_first(heap, cursors, &mut self.lower);
            }
            if let Some((j, back)) = self.joining.get() {
                // A history file a key woke: at its entry, it takes its place among the others.
                match self.ready_at(j, r, prune) {
                    Err(e) => return ColumnStep::Step(Step::Failed(e)),
                    Ok(Some(t)) => return ColumnStep::Step(Step::Miss(t)),
                    Ok(None) => {}
                }
                let cursors = self.cursors.as_mut().expect("opened");
                self.joining = Joining::NONE;
                // The history file a deletion set apart woke joins only at the key that woke
                // it. Elsewhere its filter let through a key it does not hold: it is closed
                // again, and the key asks the files after its own. A history file's cursor is
                // the one after its file's.
                let at_key = match (cursors[j].key(), &self.current) {
                    (Some(k), Some(st)) => entry::split(k).0 == st.key.as_slice(),
                    (found, _) => found.is_some(),
                };
                if back && !at_key {
                    self.asleep[j - 1] = Some(j);
                    self.past = j as u32;
                } else if cursors[j].key().is_some() {
                    let heap = self.heap.as_mut().expect("ordered");
                    heap.push(j);
                    for at in (0..heap.len() / 2).rev() {
                        sift_down(heap, cursors, at);
                    }
                    self.lower = 0;
                }
            }
            // A column block first in the heap: the key being decided goes out before its batch.
            let top = self.heap.as_ref().expect("ordered").first().copied();
            if let Some(i) = top.filter(|&i| self.cursors.as_ref().expect("opened")[i].at_columns())
            {
                if let Some(st) = self.current.take() {
                    if let Some(item) = self.emit(st) {
                        return ColumnStep::Step(Step::Item(item));
                    }
                    if self.ready.is_some()
                        && let Some(step) = self.deliver(r)
                    {
                        return ColumnStep::Step(step);
                    }
                }
                let cursors = self.cursors.as_mut().expect("opened");
                let taken = cursors[i].take_columns().expect("a cursor at a column block");
                self.moved = true;
                return ColumnStep::Columns(columnar::batch(
                    &taken.table,
                    taken.blocks,
                    taken.payload,
                    taken.rows,
                ));
            }
            // The first cursor's entry: its number, its mark and whether it is of the key being
            // decided (`None`: no key is).
            let head = self.heap.as_ref().expect("ordered").first().and_then(|&i| {
                let key = self.cursors.as_ref().expect("opened")[i].key().expect("in the heap");
                let (logical, ts) = entry::split(key);
                let same = self.current.as_ref().map(|s| s.key.as_slice() == logical);
                (logical < self.end.as_slice()).then_some((i, ts, same))
            });
            let Some((i, ts, same)) = head else {
                // The end of the span it reads: the key being decided goes out, and the scan
                // goes on at its next span with candidates, or ends.
                let st = self.current.take();
                let item = st.and_then(|s| self.emit(s));
                self.finished = !self.next_span();
                if let Some(item) = item {
                    return ColumnStep::Step(Step::Item(item));
                }
                if self.ready.is_some()
                    && let Some(step) = self.deliver(r)
                {
                    return ColumnStep::Step(step);
                }
                return match self.finished {
                    true => ColumnStep::Step(Step::Done),
                    false => self.step(r, prune),
                };
            };
            if same == Some(false) {
                let st = self.current.take().expect("checked");
                if let Some(item) = self.emit(st) {
                    return ColumnStep::Step(Step::Item(item));
                }
                if self.ready.is_some()
                    && let Some(step) = self.deliver(r)
                {
                    return ColumnStep::Step(step);
                }
                continue;
            }
            let read = self.read;
            let cursors = self.cursors.as_mut().expect("opened");
            // A key the scan starts to decide asked no file yet for a deletion set apart.
            if self.current.is_none() {
                self.past = 0;
            }
            let past = self.past;
            // The key is copied once, when the scan starts to decide it, into the bytes of a
            // key handed back if there is one.
            let st = match &mut self.current {
                Some(st) => st,
                none => {
                    let mut key = self.spare.pop().unwrap_or_default();
                    key.clear();
                    key.extend_from_slice(entry::split(cursors[i].key().expect("in the heap")).0);
                    none.insert(KeyState { key, retracted: Vec::new(), found: None })
                }
            };
            // A version below the highest mark of an older file whose history file is closed:
            // that file may have sent a newer deletion of the key there (FR-031), so the scan
            // opens it at this key before deciding.
            if ts <= read
                && st.found.is_none()
                && let Some(m) =
                    closed_history_over(cursors, &self.asleep, (i, past as usize), &st.key, ts)
            {
                let j = self.asleep[m].take().expect("found closed");
                took_one(Took::HistoryWoken);
                cursors[j].seek(entry::internal_key(&st.key, read));
                debug_assert_eq!(j, m + 1, "a history file's cursor is the one after its file's");
                self.joining = Joining::of(j, true);
                continue;
            }
            self.moved = true;
            self.entries = self.entries.saturating_add(1);
            let from = match &cursors[i] {
                Cursor::Mem(_) => Took::Memtable,
                Cursor::Table { data: Some(_), .. } => Took::History,
                Cursor::Table { .. } => Took::Tables,
            };
            if ts > read {
                took(Took::Newer, from);
                cursors[i].seek(entry::internal_key(&st.key, read));
                // The versions of the key under this one are in the history file left closed.
                if let Some(j) = self.asleep[i].take() {
                    took_one(Took::HistoryWoken);
                    cursors[j].seek(entry::internal_key(&st.key, read));
                    self.joining = Joining::of(j, false);
                }
                continue;
            }
            if st.found.is_some() {
                took(Took::Older, from);
                match from {
                    Took::Memtable => took_one(Took::OlderMemtable),
                    Took::History => took_one(Took::OlderHistory),
                    _ if matches!(&cursors[i], Cursor::Table { level0: true, .. }) => {
                        took_one(Took::OlderLevel0);
                    }
                    // From a level under level 0: with the source that decided its key.
                    _ => match st.found.as_ref().and_then(|c| c.decided_in) {
                        Some(Decider::Memtable) => took_one(Took::OlderDeeperUnderMemtable),
                        Some(Decider::Level0) => took_one(Took::OlderDeeperUnderLevel0),
                        Some(Decider::Deeper) | None => {}
                    },
                }
                if let Err(e) = cursors[i].skip_versions(&st.key, VERSIONS_STEPPED) {
                    return ColumnStep::Step(Step::Failed(e));
                }
                continue;
            }
            took(Took::Decided, from);
            let c = &cursors[i];
            let kind = c.kind();
            // A retraction met for the first time in a memtable: the resolution that left it
            // may have written the key's version at the commit's mark, at or below the read's,
            // after this cursor took its place there.
            let resolved_since =
                kind == Kind::Retract && matches!(c, Cursor::Mem(_)) && !st.retracted.contains(&ts);
            let stored = || c.stored();
            let seen = match see(&st.key, ts, kind, stored, &mut st.retracted, &mut st.found) {
                Ok(seen) => seen,
                Err(e) => return ColumnStep::Step(Step::Failed(e)),
            };
            if resolved_since {
                // The cursor seeks the key again and walks the versions there are now: the
                // committed one first, when the read sees it; otherwise this retraction again,
                // which is passed over as any version it retracts.
                took_one(Took::Retracted);
                cursors[i].seek(entry::internal_key(&st.key, read));
                continue;
            }
            match seen {
                Seen::Next => took_one(Took::Retracted),
                Seen::Passed => self.passed = self.passed.saturating_add(1),
                Seen::Answer if kind == Kind::Delete => took_one(Took::Deleted),
                Seen::Answer => {}
            }
            // The source of the version that decides the key.
            if let (Seen::Answer, Some(found)) = (&seen, st.found.as_mut())
                && found.decided_in.is_none()
            {
                found.decided_in = Some(match &cursors[i] {
                    Cursor::Mem(_) => Decider::Memtable,
                    Cursor::Table { level0: true, .. } => Decider::Level0,
                    Cursor::Table { .. } => Decider::Deeper,
                });
            }
            // The scan passes over this version: the ones under it may be in the history file
            // it left closed, which it opens at this key (FR-031).
            if let (Seen::Next, Some(j)) = (seen, self.asleep[i]) {
                self.asleep[i] = None;
                took_one(Took::HistoryWoken);
                cursors[j].seek(entry::internal_key(&st.key, read));
                self.joining = Joining::of(j, false);
            }
            if let Err(e) = cursors[i].advance() {
                return ColumnStep::Step(Step::Failed(e));
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_history_file_its_filter_woke_without_the_key_goes_back_to_sleep() {
        // FR-031: every key at 10, the first and the last deleted at 20 and set apart whole by
        // the compaction, the others written again at 15. The history file spans them all, and
        // here its filter lets every key through: each key wakes it, finds its cursor past the
        // key and leaves it closed, so the scan takes no entry of it and it sleeps at the end.
        use teseladb_types::Nanos;
        let mut disk = teseladb_raftlog::MemDisk::new();
        let cfg = crate::LsmConfig { dir: "core-00/lsm".into(), ..crate::LsmConfig::default() };
        let mut lsm = crate::Lsm::recover(&cfg, &mut disk).expect("recovery").0;
        let g = teseladb_types::GroupId(1);
        let at = |physical: u64| Hlc { physical, logical: 0 };
        let key = |i: u64| format!("k{i:04}").into_bytes();
        let mut index = 0;
        for i in 0..100 {
            index += 1;
            lsm.put(g, index, &key(i), at(10), b"v").expect("put");
        }
        for i in [0, 99] {
            index += 1;
            lsm.delete(g, index, &key(i), at(20)).expect("delete");
        }
        lsm.flush();
        lsm.run_io(&mut disk, Nanos::ZERO);
        let id = lsm.compact_now();
        assert_eq!(lsm.run_io(&mut disk, Nanos::ZERO).compacted, vec![id]);
        for i in 1..99 {
            index += 1;
            lsm.put(g, index, &key(i), at(15), b"w").expect("put");
        }
        let view = lsm.view();
        let mut scan = view.scan(b"k", b"l", at(30));
        FILTERS_LET_THROUGH.with(|f| f.set(true));
        let mut rows = 0;
        loop {
            match scan.next(&mut lsm) {
                Step::Item(item) => {
                    assert_eq!(item.value.to_vec(), b"w");
                    rows += 1;
                }
                Step::Miss(_) => {
                    lsm.run_io(&mut disk, Nanos::ZERO);
                }
                Step::Done => break,
                Step::Failed(e) => panic!("the scan failed: {e}"),
            }
        }
        FILTERS_LET_THROUGH.with(|f| f.set(false));
        assert_eq!(rows, 98);
        assert!(scan.asleep.iter().any(Option::is_some), "{:?}", scan.asleep);
        assert_eq!(TOOK.with(|t| t[Took::History as usize].get()), 0);
        assert_eq!(TOOK.with(|t| t[Took::HistoryWoken as usize].get()), 98);
    }

    #[test]
    fn what_a_scan_walked_does_not_go_back_when_it_leaves_a_span() {
        // FR-049: a scan that goes on at its next span opens its sources again there. What the
        // cursors of the span it leaves went past stays in what it walked, which whoever drives
        // the scan subtracts from to measure a step.
        let mut disk = teseladb_raftlog::MemDisk::new();
        let cfg = crate::LsmConfig { dir: "core-00/lsm".into(), ..crate::LsmConfig::default() };
        let mut lsm = crate::Lsm::recover(&cfg, &mut disk).expect("recovery").0;
        let g = teseladb_types::GroupId(1);
        let at = |physical: u64| Hlc { physical, logical: 0 };
        let mut index = 0;
        for key in [&b"a"[..], b"b", b"c"] {
            index += 2;
            lsm.put(g, index - 1, key, at(10), &[crate::DOCUMENT_VALUE, 1]).expect("put");
            let meta = [key, b"\0m"].concat();
            lsm.put(g, index, &meta, at(10), &[crate::HISTORY_VALUE, 1]).expect("put");
        }
        let view = lsm.view();
        let mut scan = view.scan(b"a", b"b", at(50));
        while !matches!(scan.next(&mut lsm), Step::Done) {}
        // The document of `a` is an entry, and its meta a version the memtable's cursor passed.
        assert_eq!((scan.walked(), scan.counts().passed), (2, 1));
        scan.goes_to((b"b".to_vec(), b"d".to_vec()));
        assert_eq!((scan.walked(), scan.counts().passed), (2, 1), "as it left the span");
        scan.finished = false;
        while !matches!(scan.next(&mut lsm), Step::Done) {}
        assert_eq!((scan.walked(), scan.counts().passed), (6, 3));
    }

    #[test]
    fn a_block_cut_from_a_larger_read_gets_bytes_of_its_own() {
        let read = Bytes::from_vec((0..=255u8).cycle().take(3 * 4096).collect());
        let part = read.slice(100..4196);
        let owned = own_bytes(part.clone(), &read);
        assert_eq!(owned, part);
        assert!(!read.as_ptr_range().contains(&owned.as_ptr()), "a copy, not a part of the read");
        // The whole read, and bytes from elsewhere (a decompressed block), stay as they are.
        assert_eq!(own_bytes(read.clone(), &read).as_ptr(), read.as_ptr());
        let other = Bytes::from_vec(vec![1; 10]);
        assert_eq!(own_bytes(other.clone(), &read).as_ptr(), other.as_ptr());
    }
}
