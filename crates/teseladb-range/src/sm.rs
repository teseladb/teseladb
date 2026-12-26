//! `RangeSm` (FR-001, FR-002, data model §1): the state machine of a range over the LSM of its
//! core. A `Write` goes into the LSM as one entry at the entry's mark: its versions, the range's
//! last mark (local key `03`) and its idempotence record (`02`); the GC threshold lives at `01`.
//! Local keys sort before the data (space `00` against `01`). Applying reads no clock and
//! evaluates nothing, so every replica ends in the same state; an unknown `kind` or a key outside
//! the range is an error that stops the group.
//!
//! The data is already in this node's LSM, so a snapshot only carries the local state: the
//! applied index, the last entry that wrote to the LSM, the GC threshold and the last mark.
//! Restoring one checks that the LSM has flushed that last write; a replica without the data
//! receives it by ingest (FR-012).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use teseladb_hlc::Hlc;
use teseladb_lsm::{EntryWrite, Kind, Lookup, Lsm, LsmError};
use teseladb_multiraft::{ApplyCtx, ApplyError, RestoreError, StateMachine};
use teseladb_raftlog::Disk;
use teseladb_types::{DecodeError, Decoder, Encoder, GroupId, Nanos};

use crate::archive::Archive;
use crate::command::{Command, DedupRecord, Put};
use crate::doc_count::{self, Change, Coll, Counts};
use crate::fence::Span;

mod derived;
mod opening;
mod rows;
pub(crate) use rows::done_name;
mod txn;

pub use opening::RangeOpening;

pub use derived::{
    DERIVED_VALUE, Delivered, Delivery, DerivedReadError, EmbedCatalog, IndexShape, StoredDerived,
    closed_bound_key,
};
#[cfg(test)]
pub(crate) use derived::{MAX_IO_ROUNDS as DERIVED_IO_ROUNDS, bounded_io as derived_io_wait};

/// Prefix of the local key space: the keys under which the storage takes the values as raw
/// bytes, with no type in their first byte (004 FR-047).
const LOCAL: u8 = teseladb_lsm::RAW_KEYS;
/// Local key of the GC threshold.
const GC_THRESHOLD: u8 = 0x01;
/// Local keys of the idempotence table.
const DEDUP: u8 = 0x02;
/// Local key of the last mark.
const LAST_MARK: u8 = 0x03;
/// Local key of the range's end once a split or a merge moved it (007).
const END: u8 = 0x04;
/// Local key of a range born from a split: its parent and the parent's `Split` (007), written by
/// its own `SplitGenesis`.
const GENESIS: u8 = 0x05;
/// Local key of a range born from a split: its parent and the parent's `Split`, written by the
/// parent's `Split`, so that the embedder opening the new range knows its genesis (007).
const PARENT: u8 = 0x06;
/// Local key of the range's live bytes (007 FR-005, D-068).
const LIVE: u8 = 0x07;
/// Local key of the merge the range is frozen for (007 FR-009).
const FROZEN: u8 = 0x08;
/// Local key of the last range this one absorbed, with its merge (007 FR-009).
const MERGED: u8 = 0x09;
/// Local key of the last merge this range gave up (007 FR-009).
const ABANDONED: u8 = 0x0A;
/// Local key of the core the range moved to and the intent that moved it (007 FR-011).
const RELOCATED: u8 = 0x0B;
/// Local key of the range the last `Split` gave the upper part to (007 FR-007, A007-3-1).
const CUT: u8 = 0x0C;
/// Local key of the range's write fences (018, [`crate::fence`]).
const FENCES: u8 = 0x0D;
/// Local key of the live documents of each collection and of the last entry that left them
/// estimated (007 FR-039, [`crate::doc_count`]).
const COUNTS: u8 = 0x0E;
/// Local key of the next local identifier the range gives a new document (009 FR-023,
/// [`crate::local_ids`]): a big-endian `u32`.
const NEXT_LOCAL: u8 = 0x0F;
/// Local key of the cold tier's cuts and released windows (025 FR-065, [`crate::archive`]),
/// written only by a range that has one.
const ARCHIVE: u8 = 0x10;
/// Local key of the intents of transactions on keys of documents not resolved yet (007 FR-039): a
/// big-endian `u64`, written by each entry that changes them. A range without it takes the number
/// its counts' local key carries; an earlier binary does not read it.
const INTENTS: u8 = 0x11;
/// Local keys of the embedding mark of each search index of levels 2 and 3 (026 FR-044):
/// `00 · range · 12 · index`, with the mark in its 12 bytes.
const EMBED_MARK: u8 = 0x12;
/// The mark of a range nothing was written to.
const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
/// The newest mark: reads of local keys see their last version.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };
/// Most I/O rounds a read of a local key may wait for.
const MAX_IO_ROUNDS: usize = 1000;

fn local_key(range: GroupId, sub: u8) -> Vec<u8> {
    let mut k = Vec::with_capacity(10);
    k.push(LOCAL);
    k.extend_from_slice(&range.0.to_be_bytes());
    k.push(sub);
    k
}

/// Local key of the range's last mark.
pub fn last_mark_key(range: GroupId) -> Vec<u8> {
    local_key(range, LAST_MARK)
}

/// Local key of the range's end after a split or a merge.
pub fn end_key(range: GroupId) -> Vec<u8> {
    local_key(range, END)
}

/// Local key of the parent of a range born from a split, with the index of the parent's `Split`.
pub fn parent_key(range: GroupId) -> Vec<u8> {
    local_key(range, PARENT)
}

/// Local key of the next local identifier the range gives (009 FR-023): a write that numbers
/// new documents puts it, the only key outside the range's data a write may put.
pub fn next_local_key(range: GroupId) -> Vec<u8> {
    local_key(range, NEXT_LOCAL)
}

/// Local key of the range's live bytes.
pub fn live_key(range: GroupId) -> Vec<u8> {
    local_key(range, LIVE)
}

/// Local key of the GC threshold.
pub fn gc_threshold_key(range: GroupId) -> Vec<u8> {
    local_key(range, GC_THRESHOLD)
}

/// Local key of an idempotence record, in `(lsid, txnNumber, stmtId)` order.
pub fn dedup_key(range: GroupId, lsid: u128, txn_number: i64, stmt_id: u32) -> Vec<u8> {
    let mut k = local_key(range, DEDUP);
    k.extend_from_slice(&lsid.to_be_bytes());
    // The sign bit flipped, so negative numbers sort first.
    k.extend_from_slice(&((txn_number as u64) ^ (1 << 63)).to_be_bytes());
    k.extend_from_slice(&stmt_id.to_be_bytes());
    k
}

/// Local key of the embedding mark of search index `index` in range `range` (026 FR-044).
pub fn embed_mark_key(range: GroupId, index: u64) -> Vec<u8> {
    let mut k = local_key(range, EMBED_MARK);
    k.extend_from_slice(&index.to_be_bytes());
    k
}

/// The interval of range `range`'s embedding marks, one per search index.
pub fn embed_mark_interval(range: GroupId) -> (Vec<u8>, Vec<u8>) {
    (local_key(range, EMBED_MARK), local_key(range, EMBED_MARK + 1))
}

/// The interval of range `range`'s idempotence records.
pub fn dedup_interval(range: GroupId) -> (Vec<u8>, Vec<u8>) {
    (local_key(range, DEDUP), local_key(range, DEDUP + 1))
}

/// The stored value of an idempotence record: the write's mark, then its result, so that a copy
/// made by a split (007) keeps the mark a retry gets back.
pub fn record_value(mark: Hlc, result: &[u8]) -> Vec<u8> {
    [&encode_hlc(mark)[..], result].concat()
}

/// The top bit of a stored record's mark: the record keeps the greatest data key its statement
/// wrote, before its result (007 FR-022). A mark's physical part never reaches it.
const REACH_FLAG: u64 = 1 << 63;

/// The stored value of an idempotence record that keeps `reach`, the greatest data key its
/// statement wrote: a split copies to its new range only the records that reach it (FR-022).
pub fn record_value_reaching(mark: Hlc, reach: &[u8], result: &[u8]) -> Vec<u8> {
    let flagged = Hlc { physical: mark.physical | REACH_FLAG, logical: mark.logical };
    let len = u32::try_from(reach.len()).unwrap_or(u32::MAX).to_be_bytes();
    [&encode_hlc(flagged)[..], &len, reach, result].concat()
}

/// The greatest data key and the result of a stored record after its mark: `None` for the key of
/// a record written before records kept it.
fn record_parts(stored: &[u8]) -> Option<(Option<&[u8]>, &[u8])> {
    let physical = u64::from_be_bytes(stored.get(..8)?.try_into().ok()?);
    let rest = stored.get(12..)?;
    if physical & REACH_FLAG == 0 {
        return Some((None, rest));
    }
    let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let reach = rest.get(4..4 + len)?;
    Some((Some(reach), &rest[4 + len..]))
}

/// The mark and result of a stored idempotence record.
pub fn parse_record_value(stored: &[u8]) -> Option<(Hlc, &[u8])> {
    let mark = decode_hlc(stored.get(..12)?)?;
    let (_, result) = record_parts(stored)?;
    Some((Hlc { physical: mark.physical & !REACH_FLAG, logical: mark.logical }, result))
}

/// The greatest data key the statement of a stored record wrote, if the record keeps it.
pub fn record_reach(stored: &[u8]) -> Option<&[u8]> {
    record_parts(stored)?.0
}

/// Splits a stored value into its type and the value written.
pub fn split_value(stored: &[u8]) -> Option<(u8, &[u8])> {
    stored.split_first().map(|(t, v)| (*t, v))
}

pub(crate) fn encode_hlc(ts: Hlc) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[..8].copy_from_slice(&ts.physical.to_be_bytes());
    b[8..].copy_from_slice(&ts.logical.to_be_bytes());
    b
}

/// The mark of 12 stored bytes; `None` for any other length.
pub(crate) fn decode_hlc(b: &[u8]) -> Option<Hlc> {
    let physical = u64::from_be_bytes(b.get(..8)?.try_into().ok()?);
    let logical = u32::from_be_bytes(b.get(8..12)?.try_into().ok()?);
    (b.len() == 12).then_some(Hlc { physical, logical })
}

/// What applying an entry gives whoever proposed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeOutput {
    /// Applied at the entry's mark.
    Applied {
        /// Mark of the entry.
        ts: Hlc,
    },
    /// Every replica sums the range at `at` (FR-014); its host reads the request with
    /// [`RangeState::checksum_request`].
    Checksum {
        /// Mark of the checksum.
        at: Hlc,
    },
    /// The range was cut (007 FR-007): `new_range` holds the rest from this entry, applied at
    /// mark `at`.
    Split {
        /// The new range.
        new_range: GroupId,
        /// Mark of the entry.
        at: Hlc,
    },
    /// The range absorbed `right` in merge `merge` (007 FR-009), at this entry or before.
    Merged {
        /// The range absorbed.
        right: GroupId,
        /// The merge.
        merge: u64,
    },
    /// The range gave merge `merge` of `right` up, at this entry or before: none of it applies.
    MergeGivenUp {
        /// The range that was to be absorbed.
        right: GroupId,
        /// The merge.
        merge: u64,
    },
    /// A `Write` or `PutIntents` with a key a fence holds (018): nothing of it was written.
    Fenced,
    /// A `Write` or `PutIntents` of a document whose rule field is a date below its collection's
    /// cut (025 FR-065): nothing of it was written. The client gets `IllegalOperation` (20).
    Frozen,
    /// A `Freeze` whose cut does not rise, or a `Release` that is not the next window below the
    /// cut (025 FR-065): nothing changed.
    ArchiveRefused,
    /// A command that writes the range's data or its transactions' records, applied after the
    /// range's `MergeFreeze` (007 FR-009): nothing of it was written, on every replica alike, and
    /// the range goes on. Its proposer gets `OutOfRange` and asks again where the keys went.
    MergeFrozen,
    /// A `DerivedWrite` the rules of `contracts/derived-writes.md` of 026 discard: a duplicate, a
    /// copy whose origin has no vectors, an index dropped or of another definition. Nothing of it
    /// was written, on every replica alike.
    DerivedDiscarded,
}

/// What the host of a core reads from the state machine of each of its ranges.
pub trait RangeState {
    /// GC threshold of the range, which the host hands to the LSM (FR-013).
    fn gc_threshold(&self) -> Hlc;
    /// The mark of the last entry the range applied that wrote anything: every version it holds
    /// is at or below it and every later entry is above it (005 FR-031). Without a default, so a
    /// wrapping state machine hands it on.
    fn applied_mark(&self) -> Hlc;
    /// The last entry of the range that resolved intents, noted before its versions are written:
    /// a resolution writes below the marks the range gives by then, so a view that has not
    /// applied it serves no scan (005 FR-031). Shared with the range's views. Without a default,
    /// so a wrapping state machine hands it on.
    fn resolved(&self) -> Arc<AtomicU64>;
    /// The last entry of the range that wrote a key past the indexes, where the multikey marks
    /// are, noted before its versions are written: while it is the same, the marks a planner
    /// read from a view that had applied it are those the range holds (010 FR-037). Shared with
    /// the range's views. Without a default, so a wrapping state machine hands it on.
    fn multikey(&self) -> Arc<AtomicU64>;
    /// The last checksum the log asked for: its entry and mark (FR-014).
    fn checksum_request(&self) -> Option<(u64, Hlc)>;
    /// The range's end as applied, which a split moves (007); `None` for a machine that is no
    /// range.
    fn end(&self) -> Option<&[u8]>;
    /// Whether the range is frozen for a merge (007 FR-009).
    fn frozen(&self) -> bool;
    /// The highest closed mark of the log and the index of its `SetClosedTs` (007 FR-012).
    fn closed_mark(&self) -> Option<(Hlc, u64)> {
        None
    }
    /// Whether the live documents of each collection are estimated (007 FR-039): its leader
    /// recounts them.
    fn counts_dirty(&self) -> bool {
        false
    }
    /// The live documents of each collection when they are exact, shared with whoever reads them
    /// from the range's published view (H-004 of the native tests). Without a default: a state
    /// machine that wraps a range's has to hand them on, or no view carries them.
    fn shared_counts(&self) -> Option<Arc<Counts>>;
    /// The index of the last applied entry that may have changed the transaction records (008
    /// FR-007, H-040): the applied index when the range opened or restored a snapshot. Without a
    /// default, so a wrapping state machine hands it on.
    fn txn_mark(&self) -> u64;

    /// The next local identifier the range gives a new document (009 FR-023). Without a default,
    /// so a wrapping state machine hands it on.
    fn next_local_id(&self) -> u32;
    /// The windows the range released whose `Release` is at or below its GC threshold (025
    /// FR-065): the compaction drops their documents. Without a default, so a wrapping state
    /// machine hands it on: with a default the node's machine kept none, and its compactions never
    /// freed a released window.
    fn released_drops(&self) -> Vec<teseladb_lsm::ReleasedDrop>;

    /// The intervals of the range's derived writes, one per search index it knows (026 FR-066):
    /// its GC threshold covers them too, so the compaction drops what their range tombstones
    /// retire. Without a default, so a wrapping state machine hands them on.
    fn embed_gc_intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)>;

    /// The intervals of the range's derived writes of the search indexes its catalog dropped
    /// (026 FR-066): the compaction drops them whole. Without a default, so a wrapping state
    /// machine hands them on.
    fn embed_dropped_spans(&self) -> Vec<(Vec<u8>, Vec<u8>)>;

    /// The cold tier's state, for the published view and the leader's evaluation of a write, when
    /// the range has a cut (025 FR-065). Without a default, so a wrapping state machine hands it
    /// on: with a default the node's machine gave none, and its writes neither saw the cut over
    /// the documents they changed nor hid the released ones.
    fn shared_archive(&self) -> Option<Arc<Archive>>;

    /// Whether a write fence holds `key` (018, [`crate::fence`]).
    fn fenced(&self, _key: &[u8]) -> bool {
        false
    }
}

/// The state machine of a range.
pub struct RangeSm {
    range: GroupId,
    start: Vec<u8>,
    end: Vec<u8>,
    lsm: Rc<RefCell<Lsm>>,
    applied: u64,
    last_write: u64,
    /// The last applied entry that may have changed the transaction records (H-040).
    txn_mark: u64,
    gc_threshold: Hlc,
    last_mark: Hlc,
    /// The last entry that resolved intents, noted before its versions are written (005 FR-031).
    resolved: Arc<AtomicU64>,
    /// The last entry that wrote a key past the indexes (a multikey mark), noted before its
    /// versions are written (010 FR-037).
    multikey: Arc<AtomicU64>,
    /// Where the node counts what its replicas write of each table of SQL.
    written: Option<Arc<crate::written::Written>>,
    checksum: Option<(u64, Hlc)>,
    /// Born from a split and its `SplitGenesis` not applied when it was opened: its parent and
    /// the parent's `Split`.
    born: Option<(GroupId, u64)>,
    /// Born from a split (its parent wrote its local keys).
    from_split: bool,
    /// Its end is the one its own state gives (007 FR-007): read from its local key, or moved
    /// by a split, a merge or a genesis it applied, or restored from a snapshot. False while it
    /// has the end its embedder gave it at the opening, which Group 0 may have moved already by
    /// a cut that the range re-applies from its log after a restart.
    end_applied: bool,
    /// Bytes of the range's live versions: keys, types and values (D-068).
    live: u64,
    /// Index of the last `Split` or `SplitGenesis` applied (of the snapshot restored, which may
    /// follow one): no snapshot below it leaves this replica, and every replica takes one at once
    /// past it (007, D-067). The log of a range born from a split lacks the data its parent left
    /// in the LSM, so whichever replica leads it later sends a snapshot and never that log.
    last_split: u64,
    /// The index at or below which the log no longer rebuilds the range (018: a restore ingested
    /// data without an entry): a replica whose log ends below it receives a snapshot, never those
    /// entries. At the opening it is the LSM's flushed index, which holds whatever was ingested
    /// before; a restored snapshot sets it to its own index.
    log_floor: u64,
    /// Opened with nothing of the range for a replica added to it: it waits for a snapshot and
    /// takes no entry before (007).
    expects_snapshot: bool,
    /// The LSM's flushed index when the range opened: the log replays the entries up to it after
    /// a restart, and their effects are in the LSM and in the local state read at the opening. A
    /// split among them already narrowed the range, so they are not applied again (a write of a
    /// key the split gave away would stop the group). A restored snapshot replays from its own
    /// state instead.
    in_lsm: u64,
    /// The LSM's flushed index when a snapshot older than it was restored (the replica's own,
    /// after a restart): the log replays from the snapshot's state, but the versions of the
    /// entries up to this index are in the LSM's files and are not written again. Written again
    /// they would go above newer ones at the same mark: the intent of a transaction over the
    /// commit that replaced it hid that commit until the resolution came again, and for good if
    /// the node stopped in between with the intent flushed (seed 883 of the simulator's
    /// `indexes`, plan `heavy`).
    in_files: u64,
    /// The merge the range is frozen for (0: none).
    frozen: u64,
    /// The last range it absorbed and the merge.
    merged: Option<(GroupId, u64)>,
    /// The last merge it gave up (0: none).
    abandoned: u64,
    /// The highest closed mark its log published, with the index of its entry (007 FR-012). It is
    /// not in the snapshots: a restarted replica learns it again from the entries it replays and
    /// from the heartbeats.
    closed: Option<(Hlc, u64)>,
    /// The core the last `Relocate` moved the range to, with its intent (007 FR-011).
    relocated: Option<(u16, u64)>,
    /// The core this replica runs on, as its embedder said (`None`: not told).
    core: Option<u16>,
    /// The replica goes on applying on its core after a `Relocate` to another one, until its
    /// cut (007 FR-011): its embedder exports the range meanwhile.
    lingers: bool,
    /// The intent whose cut the replica waits for while it goes on applying.
    lingering: Cell<Option<u64>>,
    /// The range the last `Split` applied gave the upper part to: what tells a split Group 0
    /// recorded from an earlier cut at the same key that a merge undid (A007-3-1).
    cut: Option<GroupId>,
    /// Its write fences (018).
    fences: Vec<Span>,
    /// Live documents of each collection (007 FR-039), shared with the leader's published view
    /// and replaced, never changed in place, by each entry that changes them.
    counts: Arc<Counts>,
    /// The changes of the counted writes applied since [`RangeSm::recent_from`], by entry: what
    /// a recount at an earlier entry adds to bring its counts up to now.
    recent: std::collections::VecDeque<(u64, Vec<(Coll, Change)>)>,
    /// Every counted write after this entry is in `recent`.
    recent_from: u64,
    /// The last entry applied since the range opened that put or resolved intents on keys of
    /// documents (0: none): a recount at an earlier entry says nothing of the intents now.
    intents_at: u64,
    /// The intents of transactions on keys of documents not resolved yet, known while the counts
    /// are exact (007 FR-039). Kept apart from the counts, so that an entry of intents changes a
    /// number and writes the eight bytes of local key [`INTENTS`] instead of copying and writing
    /// the counts; the counts' local key and a snapshot carry it whenever they are written.
    intents: u64,
    /// The mark of the newest entry whose versions the LSM held when the range opened (its last
    /// mark's local key; after a snapshot, the snapshot's mark). The data of a snapshot comes from
    /// a replica that may have applied entries past the snapshot's index (it exports its newest
    /// versions), so the LSM may hold, with the range's local keys, entries past its flushed
    /// index: an entry the log replays at or below this mark already counted its documents, its
    /// intents and its live bytes in the local keys the range opened with, and changes none of
    /// them again (007 FR-039). Entries' marks only go up, so no other entry is below it.
    held_mark: Hlc,
    /// The GC threshold the LSM held when the range restored a snapshot (026 FR-066): the
    /// replica's own snapshot, after a restart, may come from before a threshold whose
    /// retirements its files already hold. The log replays from the snapshot's threshold, so that
    /// every entry retires what it retired the first time, while reads are refused below this
    /// one: a read at the snapshot's threshold would not find the derived writes of a version its
    /// files retired.
    held_gc: Hlc,
    /// The next local identifier of a new document (009 FR-023): past every one a write gave.
    next_local: u32,
    /// The cold tier's cuts and released windows (025 FR-065), shared with the leader's
    /// published view and replaced, never changed in place.
    archive: Arc<Archive>,
    /// The versions waiting for their derived write and the embedding marks (026 FR-044).
    derived: derived::Derived,
}

/// What a `Write` carries besides its versions: its idempotence record, and its change of the
/// live bytes and of each collection's live documents.
/// The documents of each collection a leader counted, and their bytes from format 4 on.
type KeptCounts<'a> = (&'a [(Coll, u64)], Option<&'a [(Coll, doc_count::Size)]>);

type WriteExtras<'a> = (Option<&'a DedupRecord>, (i64, Option<&'a [(Coll, Change)]>));

/// Most counted writes a range remembers for its recounts: a recount whose entry is older than
/// what it remembers leaves the counts estimated, and the leader counts again.
const RECENT_WRITES: usize = 16_384;

/// A read of a local key at its last version that does not wait: `Ok(None)` when it needs a
/// block from the disk (the read is queued and the LSM's I/O brings it).
fn try_read_local_raw(lsm: &RefCell<Lsm>, key: &[u8]) -> Result<Option<Option<Vec<u8>>>, LsmError> {
    let view = lsm.borrow().view();
    let found = view.get(&mut lsm.borrow_mut(), key, NEWEST);
    match found {
        Lookup::Hit(f) => Ok(Some(Some(f.value.to_vec()))),
        Lookup::NotFound => Ok(Some(None)),
        Lookup::Failed(e) => Err(e),
        Lookup::Miss(_) => Ok(None),
    }
}

/// What a snapshot of a range carries.
struct SnapState {
    applied: u64,
    last_write: u64,
    gc: Hlc,
    mark: Hlc,
    end: Vec<u8>,
    live: u64,
    merges: MergeState,
    relocated: Option<(u16, u64)>,
    cut: Option<GroupId>,
    fences: Vec<Span>,
    next_local: u32,
    archive: Archive,
    /// The counts with the intents not resolved yet, when they were exact (007 FR-039).
    counts: Option<Counts>,
    /// The state of the derived writes at its index (026 FR-069), when the range had any.
    embed: Option<derived::Derived>,
}

/// The tag of the section of a snapshot that carries exact counts and the intents not resolved
/// yet (007 FR-039): the first version of that section. A snapshot taken while the counts were
/// estimated, or by an earlier binary, ends before it.
const SNAPSHOT_COUNTS_V1: u8 = 1;

/// The tag of the section of a snapshot that carries the state of the derived writes (026 FR-069),
/// after the counts' section when there is one. A range without indexes of levels 2 and 3 writes
/// none, and its snapshot is the same as before.
const SNAPSHOT_DERIVED_V1: u8 = 2;

/// What a range keeps of merges: the merge it is frozen for, the last range it absorbed and the
/// last merge it gave up (0: none).
#[derive(Clone, Copy, Debug, Default)]
struct MergeState {
    frozen: u64,
    merged: Option<(GroupId, u64)>,
    abandoned: u64,
}

fn decode_u32(v: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(v.try_into().ok()?))
}

fn decode_u64(v: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(v.try_into().ok()?))
}

/// The local state a range opens with, read from the LSM: GC threshold, last mark, persisted end
/// and genesis.
struct LocalState {
    gc: Hlc,
    mark: Hlc,
    end: Option<Vec<u8>>,
    born: Option<(GroupId, u64)>,
    from_split: bool,
    live: u64,
    merges: MergeState,
    relocated: Option<(u16, u64)>,
    cut: Option<GroupId>,
    fences: Vec<Span>,
    /// The counts of local key `0E`; `None` for a range written before they were kept.
    counts: Option<Counts>,
    /// The next local identifier of local key `0F`; 0 for a range that never gave one.
    next_local: u32,
    /// The cold tier's state of local key `10`; empty for a range that has none.
    archive: Archive,
    /// The intents not resolved yet of local key `11`; `None` for a range that never wrote it.
    intents: Option<u64>,
}

/// The value of local key `0B`: the target core (u16) and the intent (u64).
fn decode_relocated(v: &[u8]) -> Option<(u16, u64)> {
    let core = u16::from_be_bytes(v.get(..2)?.try_into().ok()?);
    let intent = u64::from_be_bytes(v.get(2..10)?.try_into().ok()?);
    (v.len() == 10).then_some((core, intent))
}

fn decode_parent(v: &[u8]) -> Option<(GroupId, u64)> {
    let parent = u64::from_be_bytes(v.get(..8)?.try_into().ok()?);
    let index = u64::from_be_bytes(v.get(8..16)?.try_into().ok()?);
    (v.len() == 16).then_some((GroupId(parent), index))
}

/// Reads the local state of `range` with `read`, which gives `Ok(None)` while a read waits for
/// the disk.
fn read_state(
    range: GroupId,
    mut read: impl FnMut(&[u8]) -> Result<Option<Option<Vec<u8>>>, LsmError>,
) -> Result<Option<LocalState>, LsmError> {
    let corrupt = || LsmError::Corrupt { file: 0, offset: 0 };
    let mut values = Vec::new();
    let subs = [
        GC_THRESHOLD,
        LAST_MARK,
        END,
        PARENT,
        GENESIS,
        LIVE,
        FROZEN,
        MERGED,
        ABANDONED,
        RELOCATED,
        CUT,
        FENCES,
        COUNTS,
        NEXT_LOCAL,
        ARCHIVE,
        INTENTS,
    ];
    for sub in subs {
        match read(&local_key(range, sub))? {
            Some(v) => values.push(v),
            None => return Ok(None),
        }
    }
    let mark = |v: &Option<Vec<u8>>| match v {
        Some(v) => decode_hlc(v).ok_or_else(corrupt),
        None => Ok(ZERO),
    };
    let born = match (&values[3], &values[4]) {
        (Some(p), None) => Some(decode_parent(p).ok_or_else(corrupt)?),
        _ => None,
    };
    Ok(Some(LocalState {
        gc: mark(&values[0])?,
        mark: mark(&values[1])?,
        end: values[2].clone(),
        born,
        from_split: values[3].is_some(),
        live: match &values[5] {
            Some(v) => decode_u64(v).ok_or_else(corrupt)?,
            None => 0,
        },
        merges: MergeState {
            frozen: values[6].as_deref().map_or(Some(0), decode_u64).ok_or_else(corrupt)?,
            merged: match &values[7] {
                Some(v) => Some(decode_parent(v).ok_or_else(corrupt)?),
                None => None,
            },
            abandoned: values[8].as_deref().map_or(Some(0), decode_u64).ok_or_else(corrupt)?,
        },
        relocated: match &values[9] {
            Some(v) => Some(decode_relocated(v).ok_or_else(corrupt)?),
            None => None,
        },
        cut: match &values[10] {
            Some(v) => Some(GroupId(decode_u64(v).ok_or_else(corrupt)?)),
            None => None,
        },
        fences: match &values[11] {
            Some(v) => crate::fence::decode(v).map_err(|_| corrupt())?,
            None => Vec::new(),
        },
        counts: match &values[12] {
            Some(v) => Some(Counts::decode(v).ok_or_else(corrupt)?),
            None => None,
        },
        next_local: match &values[13] {
            Some(v) => decode_u32(v).ok_or_else(corrupt)?,
            None => 0,
        },
        archive: match &values[14] {
            Some(v) => Archive::decode(v).map_err(|_| corrupt())?,
            None => Archive::default(),
        },
        intents: match &values[15] {
            Some(v) => Some(decode_u64(v).ok_or_else(corrupt)?),
            None => None,
        },
    }))
}

/// Reads a local key at its last version, running the I/O it waits for.
fn read_local_raw(
    lsm: &RefCell<Lsm>,
    disk: &mut dyn Disk,
    key: &[u8],
) -> Result<Option<Vec<u8>>, LsmError> {
    let view = lsm.borrow().view();
    for _ in 0..MAX_IO_ROUNDS {
        let found = view.get(&mut lsm.borrow_mut(), key, NEWEST);
        match found {
            Lookup::Hit(f) => return Ok(Some(f.value.to_vec())),
            Lookup::NotFound => return Ok(None),
            Lookup::Failed(e) => return Err(e),
            Lookup::Miss(_) => {
                lsm.borrow_mut().run_io(disk, Nanos::ZERO);
            }
        }
    }
    panic!("a read of a local key never finished")
}

impl RangeSm {
    /// Opens range `range` over `[start, end)` of the data space on the core's LSM, reading its
    /// local keys; it starts at the LSM's flushed index and the log replays the rest (FR-015). An
    /// end that a split or a merge persisted replaces `end` (007).
    pub fn open(
        range: GroupId,
        start: Vec<u8>,
        end: Vec<u8>,
        lsm: Rc<RefCell<Lsm>>,
        disk: &mut dyn Disk,
    ) -> Result<RangeSm, LsmError> {
        assert!(start.first().is_some_and(|b| *b > LOCAL) && start < end, "bounds of a data range");
        let state = read_state(range, |k| read_local_raw(&lsm, disk, k).map(Some))?
            .expect("a read that runs its I/O ends");
        let mut wait = |l: &RefCell<Lsm>| {
            l.borrow_mut().run_io(disk, Nanos::ZERO);
            true
        };
        let derived =
            derived::Derived::load(&lsm, range, &mut wait)?.expect("a read that runs its I/O ends");
        let mut sm = RangeSm::with_state(range, start, end, lsm, state);
        sm.derived = derived;
        Ok(sm)
    }

    /// [`RangeSm::open`] without waiting for the disk: `Ok(None)` while a local key needs a block
    /// that is not in memory; the read is queued, and once the LSM's I/O has run the caller tries
    /// again. For a range created while the core runs (007), whose embedder has no disk at hand.
    /// A caller that tries again until the range opens keeps a [`RangeOpening`], which goes on
    /// from the block it missed: this one reads every key again.
    pub fn try_open(
        range: GroupId,
        start: Vec<u8>,
        end: Vec<u8>,
        lsm: Rc<RefCell<Lsm>>,
    ) -> Result<Option<RangeSm>, LsmError> {
        RangeOpening::new(range, start, end, lsm).poll()
    }

    fn with_state(
        range: GroupId,
        start: Vec<u8>,
        end: Vec<u8>,
        lsm: Rc<RefCell<Lsm>>,
        s: LocalState,
    ) -> RangeSm {
        let applied = lsm.borrow().flushed_index(range);
        let end_applied = s.end.is_some();
        // The last entry that changed the intents wrote their own key; a range that never wrote it
        // has the number its counts' key carries.
        let intents = s.intents.or(s.counts.as_ref().map(|c| c.intents)).unwrap_or(0);
        RangeSm {
            range,
            start,
            end: s.end.unwrap_or(end),
            lsm,
            applied,
            last_write: applied,
            txn_mark: applied,
            gc_threshold: s.gc,
            last_mark: s.mark,
            resolved: Arc::default(),
            // From what the range had applied when it was opened: opened again in the same
            // process, it never gives a planner a count it gave before a mark was written.
            multikey: Arc::new(AtomicU64::new(applied)),
            written: None,
            checksum: None,
            born: s.born,
            from_split: s.from_split,
            end_applied,
            live: s.live,
            // No split below what the LSM flushed is known: no snapshot below it leaves.
            last_split: applied,
            log_floor: applied,
            expects_snapshot: false,
            in_lsm: applied,
            in_files: applied,
            frozen: s.merges.frozen,
            merged: s.merges.merged,
            abandoned: s.merges.abandoned,
            closed: None,
            relocated: s.relocated,
            core: None,
            lingers: false,
            lingering: Cell::new(None),
            cut: s.cut,
            // A range without counts that has applied nothing and was not cut from another is
            // new and empty: its counts are exact. Any other one has data that was not counted.
            // The range keeps the intents apart: its counts in memory carry none.
            counts: Arc::new(s.counts.map_or_else(
                || match applied == 0 && !s.from_split {
                    true => Counts::default(),
                    false => Counts::unknown(applied),
                },
                |c| Counts { intents: 0, ..c },
            )),
            recent: std::collections::VecDeque::new(),
            recent_from: applied,
            intents_at: 0,
            intents,
            held_mark: s.mark,
            held_gc: s.gc,
            fences: s.fences,
            next_local: s.next_local,
            archive: Arc::new(s.archive),
            derived: derived::Derived::default(),
        }
    }

    /// Data entered the range without an entry, at what it applied (018: a restore's ingest): the
    /// log up to here no longer rebuilds it.
    pub fn data_ingested(&mut self) {
        self.log_floor = self.applied;
        // The documents ingested were counted by no entry (007 FR-039): the counts are estimated
        // until a recount, also after a restart. No entry carries this, so the local key goes at
        // the highest mark of the last mark's millisecond: above every exact count, which only a
        // counted write or a recount writes, and both move the last mark. A later exact count in
        // that same millisecond would read as estimated, which only sends `count` back to reading.
        self.counts = Arc::new(Counts::unknown(self.applied));
        // What was ingested may hold multikey marks no entry wrote (010 FR-037).
        self.multikey.fetch_max(self.applied, std::sync::atomic::Ordering::SeqCst);
        self.recent.clear();
        self.recent_from = self.applied;
        let ts = Hlc { physical: self.last_mark.physical, logical: u32::MAX };
        let (key, value) = (local_key(self.range, COUNTS), self.counts_bytes(&self.counts));
        let w = [EntryWrite { key: &key, kind: Kind::Put, value: &value }];
        // An LSM that cannot take it has stopped: the replica stops with it at its next entry.
        let _ = self.lsm.borrow_mut().write_entry(self.range, self.applied, ts, &w);
    }

    /// Whether the range keeps its end in a local key (a split or a merge moved it, or it was
    /// born from a split); a range without one opens with the end it is given.
    pub fn has_own_end(lsm: &RefCell<Lsm>, range: GroupId) -> Option<bool> {
        try_read_local_raw(lsm, &end_key(range)).ok().flatten().map(|v| v.is_some())
    }

    /// Whether the LSM holds the local key a split's cut writes for the range it gives (the key
    /// [`RangeSm::from_split`] opens from), read alone: `None` while it needs a block that is not
    /// in memory (the read is queued). A caller that only asks whether a cut wrote the range
    /// reads one key, not the whole state and the derived writes an opening reads.
    pub fn cut_wrote(lsm: &RefCell<Lsm>, range: GroupId) -> Option<bool> {
        try_read_local_raw(lsm, &local_key(range, PARENT)).ok().flatten().map(|v| v.is_some())
    }

    /// Whether the range was born from a split, as this replica opened it: the data its parent
    /// left in the LSM is not in its own log.
    pub fn from_split(&self) -> bool {
        self.from_split
    }

    /// Whether the range's end is the one its own state gives (007 FR-007): it was opened with
    /// the end of its local key, or it has since applied a split, a merge or a genesis, or
    /// restored a snapshot. A range opened without its end's key has the end it was given,
    /// Group 0's: after a restart that end may already be at a cut the range applies again
    /// from its log, and the range born from that cut has nothing of its own in the LSM until
    /// then.
    pub fn end_applied(&self) -> bool {
        self.end_applied
    }

    /// The replica was opened for a node Group 0 gave the range to: with nothing of the range
    /// here (no entry applied, no cut of its parent), it takes no entry from a leader until a
    /// snapshot is installed, since the range's log lacks what a split left in its parent's LSM
    /// and what compactions dropped. The first replica of the first range applies its entries as
    /// their leader, and from its first one it uses its log.
    pub fn expect_snapshot(&mut self) {
        self.expects_snapshot = self.applied == 0 && !self.from_split;
    }

    /// The end of the range in snapshot `snap` of it (`None`: not one of its snapshots): the
    /// data a replica that waits for it ingests ends there (D-067).
    pub fn snapshot_end(&self, snap: &[u8]) -> Option<Vec<u8>> {
        self.decode_snapshot(snap).ok().map(|s| s.end)
    }

    /// The range the last `Split` applied gave the upper part to (`None`: none applied).
    pub fn last_cut(&self) -> Option<GroupId> {
        self.cut
    }

    /// Whether this replica applied the split Group 0 recorded at `at` into `new_range`: its last
    /// cut is the one into `new_range`. Its end alone does not tell: a replica that applied an
    /// earlier cut at the same key, and not the merge that undid it, ends there too (A007-3-1).
    pub fn applied_split(&self, at: &[u8], new_range: GroupId) -> bool {
        // Faulty variant (007 A007-3-1): the end decides, and a stale replica completes the split.
        if cfg!(teseladb_bug = "split_done_by_end") {
            return self.end == at;
        }
        self.cut == Some(new_range) && self.end == at
    }

    /// The merge the range is frozen for (007 FR-009): it serves and writes nothing.
    pub fn frozen_for(&self) -> Option<u64> {
        (self.frozen != 0).then_some(self.frozen)
    }

    /// Tells the replica the core it runs on (007 FR-011).
    pub fn set_core(&mut self, core: u16) {
        self.core = Some(core);
    }

    /// Counts there what it writes of the tables of SQL from now on (032 FR-014).
    pub fn count_in(&mut self, written: Arc<crate::written::Written>) {
        self.written = Some(written);
    }

    /// The core the range moved to and the intent that moved it (007 FR-011), as the last
    /// `Relocate` applied left it.
    pub fn relocated(&self) -> Option<(u16, u64)> {
        self.relocated
    }

    /// Makes the replica go on applying on its core after a `Relocate` to another one, until its
    /// cut (007 FR-011, H-059 of the native tests): a repeat of that `Relocate`, another one, a
    /// restored snapshot or [`RangeSm::cut`]. Its embedder exports the range while it goes on,
    /// from a state that names the new core already, and hands it over once it stopped. A
    /// replica not told so stops at `Relocate`.
    pub fn set_lingers(&mut self, on: bool) {
        self.lingers = on;
    }

    /// Stops a replica that went on applying after its `Relocate` (007 FR-011): the cut of one
    /// that does not lead, once it has its files.
    pub fn cut(&self) {
        self.lingering.set(None);
    }

    /// The range moved to another core than the one this replica runs on: it applies nothing more
    /// here and hands the range over (007 FR-011). A replica that goes on until its cut is not
    /// halted before it.
    pub fn halted(&self) -> bool {
        match (self.relocated, self.core) {
            (Some((target, intent)), Some(core)) => {
                target != core && self.lingering.get() != Some(intent)
            }
            _ => false,
        }
    }

    /// `Relocate` (007 FR-011): the range moves to `core`. A repeat of the last intent changes
    /// nothing of the state, and is the cut of a replica that went on applying after the first.
    /// Another intent ends that wait too: the range moves again.
    fn apply_relocate(&mut self, core: u16, intent: u64, ctx: &ApplyCtx) -> Result<(), ApplyError> {
        let waited = self.lingering.take();
        if self.relocated.is_some_and(|(_, last)| last == intent) {
            return Ok(());
        }
        let key = local_key(self.range, RELOCATED);
        let mut value = core.to_be_bytes().to_vec();
        value.extend_from_slice(&intent.to_be_bytes());
        self.write(ctx.index, ctx.ts, &[EntryWrite { key: &key, kind: Kind::Put, value: &value }])?;
        self.relocated = Some((core, intent));
        if self.lingers && waited.is_none() && self.core.is_some_and(|own| own != core) {
            self.lingering.set(Some(intent));
        }
        Ok(())
    }

    /// The last range this one absorbed and its merge (007 FR-009).
    pub fn absorbed(&self) -> Option<(GroupId, u64)> {
        self.merged
    }

    /// The last merge this range gave up (0: none).
    pub fn abandoned(&self) -> u64 {
        self.abandoned
    }

    /// Bytes of the range's live versions (D-068).
    pub fn live_bytes(&self) -> u64 {
        self.live
    }

    /// The last entry that wrote to the LSM (0: none).
    pub fn last_write(&self) -> u64 {
        self.last_write
    }

    /// Born from a split whose `SplitGenesis` was not applied when it was opened: its parent and
    /// the index of the parent's `Split`.
    pub fn born(&self) -> Option<(GroupId, u64)> {
        self.born
    }

    /// The intervals a snapshot of the range exports: its local keys and its data (FR-012).
    pub fn intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = vec![
            crate::snapshot::local_interval(self.range),
            (self.start.clone(), self.end.clone()),
        ];
        // The derived writes of its documents travel with them (026 FR-066).
        out.extend(self.derived_intervals());
        out
    }

    /// Its first key and the first key past it.
    pub fn bounds(&self) -> (&[u8], &[u8]) {
        (&self.start, &self.end)
    }

    /// GC threshold of the range: no read below it is answered. After a restored snapshot older
    /// than the LSM's data, the threshold the LSM held until the replay passes it.
    pub fn gc_threshold(&self) -> Hlc {
        self.gc_threshold.max(self.held_gc)
    }

    /// Mark of the last `Write` applied.
    pub fn last_mark(&self) -> Hlc {
        self.last_mark
    }

    /// Whether a write may touch `key`: a key of the range's interval.
    fn inside(&self, key: &[u8]) -> bool {
        self.start.as_slice() <= key && key < self.end.as_slice()
    }

    /// Notes entry `index` as one that writes a multikey mark when one of `keys` is past the
    /// indexes (010 FR-037). Before the versions: a planner that reads the marks from a view
    /// without the entry finds the note and does not keep them.
    pub(crate) fn note_multikey<'k>(&self, index: u64, mut keys: impl Iterator<Item = &'k [u8]>) {
        if keys.any(teseladb_keys::space::past_the_indexes) {
            self.multikey.fetch_max(index, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn write(&mut self, index: u64, ts: Hlc, writes: &[EntryWrite<'_>]) -> Result<(), ApplyError> {
        self.note_multikey(index, writes.iter().map(|w| w.key));
        if index > self.in_files {
            self.lsm
                .borrow_mut()
                .write_entry(self.range, index, ts, writes)
                .map_err(|e| ApplyError(format!("range {}: entry {index}: {e}", self.range.0)))?;
        }
        self.last_write = index;
        Ok(())
    }

    fn apply_write(
        &mut self,
        all_puts: &[Put],
        deletes: &[Vec<u8>],
        (dedup, (live_delta, docs)): WriteExtras<'_>,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        // A write that reaches a range frozen for a merge is refused before it gets here
        // (`RangeOutput::MergeFrozen`; only the faulty variant `merge_without_freeze` lets it in).
        // The range's next local identifier (009 FR-023) is the one key outside its data a write
        // puts: it only goes up.
        let next_key = next_local_key(self.range);
        let given = all_puts
            .iter()
            .filter(|p| p.key == next_key)
            .filter_map(|p| decode_u32(&p.value))
            .max()
            .filter(|n| *n > self.next_local);
        let puts: Vec<&Put> = all_puts.iter().filter(|p| p.key != next_key).collect();
        let outside =
            puts.iter().map(|p| &p.key).chain(deletes).find(|k| !self.inside(k.as_slice()));
        if let Some(key) = outside {
            return Err(ApplyError(format!(
                "range {}: entry {} writes {key:?} outside the range",
                self.range.0, ctx.index
            )));
        }
        let stored: Vec<Vec<u8>> =
            puts.iter().map(|p| [&[p.value_type][..], &p.value].concat()).collect();
        let mark_key = last_mark_key(self.range);
        let mark = encode_hlc(ctx.ts);
        // The record keeps the greatest key the statement wrote: a split gives it to its new range
        // only if a retry can go there (FR-022).
        let reach = puts.iter().map(|p| &p.key).chain(deletes).max();
        let dedup_entry = dedup.map(|r| {
            let key = dedup_key(self.range, r.lsid, r.txn_number, r.stmt_id);
            // Only a write of the format that keeps it (KIND_WRITE_REACHING): every replica stores
            // the same bytes, whatever binary it runs.
            let value = match reach.filter(|_| r.reaching) {
                Some(k) => record_value_reaching(ctx.ts, k, &r.result),
                None => record_value(ctx.ts, &r.result),
            };
            (key, value)
        });
        let mut writes: Vec<EntryWrite<'_>> = puts
            .iter()
            .zip(&stored)
            .map(|(p, v)| EntryWrite { key: &p.key, kind: Kind::Put, value: v })
            .chain(deletes.iter().map(|k| EntryWrite { key: k, kind: Kind::Delete, value: &[] }))
            .collect();
        writes.push(EntryWrite { key: &mark_key, kind: Kind::Put, value: &mark });
        let next_value = given.map(u32::to_be_bytes);
        if let Some(v) = &next_value {
            writes.push(EntryWrite { key: &next_key, kind: Kind::Put, value: v });
        }
        if let Some((key, result)) = &dedup_entry {
            writes.push(EntryWrite { key, kind: Kind::Put, value: result });
        }
        // An entry the LSM held when the range opened is in the live bytes and the counts it
        // opened with (`held_mark`).
        let held = ctx.ts <= self.held_mark;
        // The counter never goes below zero: a delta the leader got wrong cannot wrap it.
        let live = if held { self.live } else { self.live.saturating_add_signed(live_delta) };
        let (live_key, live_value) = (live_key(self.range), live.to_be_bytes());
        writes.push(EntryWrite { key: &live_key, kind: Kind::Put, value: &live_value });
        // The live documents of each collection go in the same entry (007 FR-039): with the
        // change the leader computed, or estimated from here when a write of documents lacks it.
        let mut counts = Counts::clone(&self.counts);
        match docs {
            _ if held => {}
            Some(delta) => counts.apply(delta, ctx.index),
            None if doc_count::touches_documents(all_puts, deletes) => counts.dirty(ctx.index),
            None => {}
        }
        if let Some(delta) = docs.filter(|d| !d.is_empty()) {
            self.remember(ctx.index, delta.to_vec());
        }
        let counts_value = (counts != *self.counts).then(|| self.counts_bytes(&counts));
        let counts_key = local_key(self.range, COUNTS);
        if let Some(v) = &counts_value {
            writes.push(EntryWrite { key: &counts_key, kind: Kind::Put, value: v });
        }
        // The versions of the documents of an index's collection wait for their derived write from
        // this entry, a deletion or one without text too (026 FR-066, FR-069); a range without a
        // catalog asks nothing.
        let pending = self.derived.pending_writes(
            self.range,
            ctx.ts,
            puts.iter().map(|p| (p.key.as_slice(), p.value_type, p.value.as_slice())),
            deletes,
        );
        for (_, _, key) in &pending {
            writes.push(EntryWrite { key, kind: Kind::Put, value: &derived::FIRST_ORDINAL });
        }
        self.write(ctx.index, ctx.ts, &writes)?;
        self.derived.note_pending(ctx.ts, pending);
        self.last_mark = ctx.ts;
        self.live = live;
        if let Some(n) = given {
            self.next_local = n;
        }
        if counts_value.is_some() {
            self.counts = Arc::new(counts);
        }
        Ok(())
    }

    /// Keeps the change of counted write `index` for the recounts.
    fn remember(&mut self, index: u64, delta: Vec<(Coll, Change)>) {
        self.recent.push_back((index, delta));
        let excess = self.recent.len().saturating_sub(RECENT_WRITES);
        if let Some((i, _)) = self.recent.drain(..excess).next_back() {
            self.recent_from = i;
        }
    }

    /// `AdjustCounts` (007 FR-039): the leader's count at entry `base` plus the changes of the
    /// counted writes since then gives the counts now, exact if nothing left them estimated after
    /// `base`. A replica that does not remember every counted write since `base` (it opened or
    /// restored a snapshot after it) keeps its counts estimated: it never takes the leader's
    /// numbers without the writes that followed them.
    fn apply_adjust(
        &mut self,
        base: u64,
        (counts, sizes): KeptCounts<'_>,
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        // An entry the LSM held when the range opened set the counts it opened with.
        if ctx.ts <= self.held_mark {
            return Ok(());
        }
        // Exact counts take only bytes, and only when those are what is estimated.
        let wanted = !self.counts.exact() || (sizes.is_some() && !self.counts.sized());
        if !wanted || self.counts.dirty_at > base || base < self.recent_from {
            return Ok(());
        }
        // The recount found no intent on a document at `base` (it proposes nothing when it meets
        // one); intents put or resolved after it are not in its count, and the counts stay
        // estimated until the next one.
        if self.intents_at > base {
            return Ok(());
        }
        if sizes.is_some() && self.counts.unsized_at > base {
            return Ok(());
        }
        let mut now = Counts {
            docs: counts.iter().filter(|(_, n)| *n > 0).copied().collect(),
            dirty_at: 0,
            sizes: sizes
                .unwrap_or_default()
                .iter()
                .filter(|(c, s)| *s != (0, 0) && counts.iter().any(|(d, n)| d == c && *n > 0))
                .copied()
                .collect(),
            // Without the bytes, they stay estimated from the leader's count on.
            unsized_at: if sizes.is_some() { 0 } else { base.max(1) },
            intents: 0,
        };
        for (i, delta) in self.recent.iter().filter(|(i, _)| *i > base) {
            now.apply(delta, *i);
        }
        // The recount found no intent: a number left from before the counts were estimated goes,
        // and so does its own key, which would otherwise be read back at the next opening.
        let stale = std::mem::replace(&mut self.intents, 0) != 0;
        let (key, value) = (local_key(self.range, COUNTS), self.counts_bytes(&now));
        let (mark_key, mark) = (last_mark_key(self.range), encode_hlc(ctx.ts));
        let (intents_key, zero) = (local_key(self.range, INTENTS), 0u64.to_be_bytes());
        let mut writes = vec![
            EntryWrite { key: &key, kind: Kind::Put, value: &value },
            EntryWrite { key: &mark_key, kind: Kind::Put, value: &mark },
        ];
        if stale {
            writes.push(EntryWrite { key: &intents_key, kind: Kind::Put, value: &zero });
        }
        self.write(ctx.index, ctx.ts, &writes)?;
        self.counts = Arc::new(now);
        self.last_mark = ctx.ts;
        Ok(())
    }

    /// Entry `index` changed each collection's live documents by `delta`, which the leader
    /// computed (a counted commit): the counts move by it, exact or estimated as they were, and
    /// the change is remembered for a recount. The local key goes with the entry's other writes.
    fn counts_change_write(
        &mut self,
        index: u64,
        delta: &[(Coll, Change)],
    ) -> Option<(Vec<u8>, Vec<u8>)> {
        let mut counts = Counts::clone(&self.counts);
        counts.apply(delta, index);
        if !delta.is_empty() {
            self.remember(index, delta.to_vec());
        }
        (counts != *self.counts).then(|| {
            self.counts = Arc::new(counts);
            (local_key(self.range, COUNTS), self.counts_bytes(&self.counts))
        })
    }

    /// Entry `index` changed the range's documents in a way that does not say by how many (a
    /// transaction's writes, a split, a merge or a snapshot): the counts are estimated from it
    /// until a recount (007 FR-039). The local key goes with the entry's other writes.
    fn counts_dirty_write(&mut self, index: u64) -> Option<(Vec<u8>, Vec<u8>)> {
        let mut counts = Counts::clone(&self.counts);
        counts.dirty(index);
        (counts != *self.counts).then(|| {
            self.counts = Arc::new(counts);
            (local_key(self.range, COUNTS), self.counts_bytes(&self.counts))
        })
    }

    /// The bytes of the local key of counts `c`: with the intents not resolved yet only once
    /// every node reads them (025 FR-056, [`Lsm::set_newer_range_state`]). A node of 0.2.2 takes
    /// a key with them for corrupt and does not open the range, so a node rolled back to it
    /// during an upgrade finds the layout it wrote; read again here, such counts are estimated
    /// and the leader recounts them.
    fn counts_bytes(&self, c: &Counts) -> Vec<u8> {
        // The range's own count of the intents, which an entry of intents changes without
        // writing the counts again; without the intents word while none is unresolved (MQLR row
        // 13): 8 bytes less per counted write outside transactions.
        c.encode_counted(self.newer_state(), self.intents)
    }

    /// Entry `index` put intents on `delta` keys of documents that had none of their transaction
    /// (positive) or resolved `-delta` of them (007 FR-039): the number changes in place, and its
    /// own local key, eight bytes, goes with the entry's writes. More resolved than were counted
    /// means the exact counts were wrong: they are estimated from `index`, and the counts' local
    /// key goes too, once.
    fn change_intents(&mut self, delta: i64, index: u64) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.intents_at = index;
        let mut writes = Vec::with_capacity(2);
        match self.intents.checked_add_signed(delta) {
            Some(n) => self.intents = n,
            None => {
                self.intents = 0;
                writes.extend(self.counts_dirty_write(index));
            }
        }
        writes.push((local_key(self.range, INTENTS), self.intents.to_be_bytes().to_vec()));
        writes
    }

    /// Whether every node reads the range's newer state ([`Lsm::set_newer_range_state`]); while
    /// the LSM is borrowed elsewhere, the older one, which every node reads.
    fn newer_state(&self) -> bool {
        self.lsm.try_borrow().is_ok_and(|l| l.newer_range_state())
    }

    /// Whether a snapshot of the range carries its exact counts (007 FR-039): once every node
    /// reads range format 7 ([`Lsm::set_snapshot_counts`]), which implies the newer state the
    /// cold tier's section before them needs (format 6). A node of an earlier binary refuses
    /// bytes past what it knows; a replica that restores a snapshot without them estimates its
    /// counts and its leader recounts them. While the LSM is borrowed elsewhere, not.
    fn snapshot_counts(&self) -> bool {
        self.lsm.try_borrow().is_ok_and(|l| l.newer_range_state() && l.snapshot_counts())
    }

    /// The live documents of each collection when they are exact and no intent of a transaction
    /// lies on a document of the range (007 FR-039); `None` otherwise: an intent not resolved
    /// yet may hold a commit a read at its mark finds and the counts lack.
    pub fn doc_counts(&self) -> Option<&std::collections::BTreeMap<Coll, u64>> {
        (self.counts.exact() && self.intents == 0).then_some(&self.counts.docs)
    }

    /// The counts' local key as the range last wrote it (007 FR-039, MQLR row 13): the mark of
    /// the entry that wrote it and what it reads back as (`None`: bytes it does not read). What
    /// a node opening the range, or one without the intents' own key, takes the counts for. `None`
    /// without the key, or while a block of it is being read.
    pub fn stored_counts(&self) -> Option<(Hlc, Option<Counts>)> {
        let key = local_key(self.range, COUNTS);
        let view = self.lsm.borrow().view();
        let found = view.get(&mut self.lsm.borrow_mut(), &key, NEWEST);
        match found {
            Lookup::Hit(f) => Some((f.ts, Counts::decode(&f.value))),
            Lookup::NotFound | Lookup::Miss(_) | Lookup::Failed(_) => None,
        }
    }

    /// The mark of the entry that last wrote the intents' own local key (007 FR-039): `Some(None)`
    /// if the range never wrote it, `None` while a block of it is being read. A counts' key
    /// written at or after it carries the range's present number of intents.
    pub fn stored_intents_mark(&self) -> Option<Option<Hlc>> {
        let key = local_key(self.range, INTENTS);
        let view = self.lsm.borrow().view();
        let found = view.get(&mut self.lsm.borrow_mut(), &key, NEWEST);
        match found {
            Lookup::Hit(f) => Some(Some(f.ts)),
            Lookup::NotFound => Some(None),
            Lookup::Miss(_) | Lookup::Failed(_) => None,
        }
    }

    /// The mark of the newest entry whose versions the LSM holds (the last mark's local key):
    /// above [`StateMachine::applied_mark`] while the replica has not applied every entry its LSM
    /// holds, as after a snapshot whose data a replica past its index exported. `None` without
    /// the key, or while a block of it is being read.
    pub fn stored_mark(&self) -> Option<Hlc> {
        let key = last_mark_key(self.range);
        let view = self.lsm.borrow().view();
        let found = view.get(&mut self.lsm.borrow_mut(), &key, NEWEST);
        match found {
            Lookup::Hit(f) => decode_hlc(&f.value),
            Lookup::NotFound | Lookup::Miss(_) | Lookup::Failed(_) => None,
        }
    }

    /// The intents of transactions on documents of the range not resolved yet, while the counts
    /// are exact (007 FR-039); `None` while they are estimated.
    pub fn unresolved_intents(&self) -> Option<u64> {
        self.counts.exact().then_some(self.intents)
    }

    /// The live documents of collection `coll` with their bytes of BSON and of keys, when the
    /// counts and their bytes are exact and no intent lies on a document of the range (007
    /// FR-039, `collStats`).
    pub fn doc_tally(&self, coll: Coll) -> Option<(u64, u64, u64)> {
        let c = &self.counts;
        (c.sized() && self.intents == 0).then(|| {
            let (bytes, keys) = c.sizes.get(&coll).copied().unwrap_or_default();
            (c.docs.get(&coll).copied().unwrap_or(0), bytes, keys)
        })
    }

    /// The counts with the entry that left them estimated (0: exact), for a recount.
    pub fn counts(&self) -> &Counts {
        &self.counts
    }

    /// `Split` (007 FR-007): the range ends at `at` and `new_range` gets its local keys, all in
    /// this entry, so every replica cuts at the same index.
    fn apply_split(
        &mut self,
        at: &[u8],
        (new_range, right_live): (GroupId, u64),
        records: &[crate::command::CopiedRecord],
        ctx: &ApplyCtx,
    ) -> Result<(), ApplyError> {
        if at <= self.start.as_slice() || at >= self.end.as_slice() || new_range == self.range {
            return Err(ApplyError(format!(
                "range {}: entry {} splits at {at:?} into range {}, outside [{:?}, {:?})",
                self.range.0, ctx.index, new_range.0, self.start, self.end
            )));
        }
        let born = crate::local_keys::split_writes(
            new_range,
            &self.end,
            self.gc_threshold,
            ctx.ts.max(self.last_mark),
            records,
        );
        let own_end = end_key(self.range);
        let parent = [self.range.0.to_be_bytes(), ctx.index.to_be_bytes()].concat();
        let parent_key = parent_key(new_range);
        // The left half keeps what the right one does not take (D-068).
        let left_live = self.live.saturating_sub(right_live);
        let (own_live_key, own_live) = (live_key(self.range), left_live.to_be_bytes());
        let (new_live_key, new_live) = (live_key(new_range), right_live.to_be_bytes());
        let (cut_key, cut) = (local_key(self.range, CUT), new_range.0.to_be_bytes());
        // Each half keeps the fences of its keys (018).
        let left_fences = crate::fence::clip(&self.fences, &self.start, at);
        let (own_fences_key, own_fences) =
            (local_key(self.range, FENCES), crate::fence::encode(&left_fences));
        let (new_fences_key, new_fences) = (
            local_key(new_range, FENCES),
            crate::fence::encode(&crate::fence::clip(&self.fences, at, &self.end)),
        );
        // Each half's documents are counted again (007 FR-039): the split does not say how many
        // of each collection go to the new range. The new range numbers its own entries from the
        // start, so its counts are estimated from its first one: marked at this range's index,
        // every recount of the new range took place "before" it and was refused until its log
        // got that far (H-004 of the native tests).
        let own_counts = self.counts_dirty_write(ctx.index);
        let (new_counts_key, new_counts) =
            (local_key(new_range, COUNTS), self.counts_bytes(&Counts::unknown(0)));
        // The new range goes on numbering its documents where this one is (009 FR-023): the
        // numbers of the documents it takes stay unique in it.
        let (new_next_key, new_next) = (next_local_key(new_range), self.next_local.to_be_bytes());
        // Each half keeps the cuts and released windows of its keys (025 FR-065); a range
        // without them writes nothing of them.
        let left_archive = self.archive.clip(&self.start, at);
        let archive_writes = match self.archive.is_empty() {
            true => Vec::new(),
            false => vec![
                (local_key(self.range, ARCHIVE), left_archive.encode()),
                (local_key(new_range, ARCHIVE), self.archive.clip(at, &self.end).encode()),
            ],
        };
        // The new range takes the pending versions of its documents and the embedding marks
        // (026 FR-044).
        let embed_writes = self.split_embed_writes(at, new_range);
        let writes: Vec<EntryWrite<'_>> = born
            .iter()
            .map(|(k, v)| EntryWrite { key: k, kind: Kind::Put, value: v })
            .chain(own_counts.iter().map(|(k, v)| EntryWrite { key: k, kind: Kind::Put, value: v }))
            .chain([
                EntryWrite { key: &new_counts_key, kind: Kind::Put, value: &new_counts },
                EntryWrite { key: &new_next_key, kind: Kind::Put, value: &new_next },
                EntryWrite { key: &own_end, kind: Kind::Put, value: at },
                EntryWrite { key: &parent_key, kind: Kind::Put, value: &parent },
                EntryWrite { key: &own_live_key, kind: Kind::Put, value: &own_live },
                EntryWrite { key: &new_live_key, kind: Kind::Put, value: &new_live },
                EntryWrite { key: &cut_key, kind: Kind::Put, value: &cut },
                EntryWrite { key: &own_fences_key, kind: Kind::Put, value: &own_fences },
                EntryWrite { key: &new_fences_key, kind: Kind::Put, value: &new_fences },
            ])
            .chain(archive_writes.iter().map(|(k, v)| EntryWrite {
                key: k,
                kind: Kind::Put,
                value: v,
            }))
            .chain(embed_writes.iter().map(|(k, kind, v)| EntryWrite {
                key: k,
                kind: *kind,
                value: v,
            }))
            .collect();
        self.write(ctx.index, ctx.ts, &writes)?;
        self.keep_embed_below(at);
        self.end = at.to_vec();
        self.end_applied = true;
        self.live = left_live;
        self.last_split = ctx.index;
        self.cut = Some(new_range);
        self.fences = left_fences;
        self.archive = Arc::new(left_archive);
        Ok(())
    }

    /// `Fence` (018): adds or lifts the write fence of `span`.
    fn apply_fence(&mut self, span: &Span, on: bool, ctx: &ApplyCtx) -> Result<(), ApplyError> {
        let fences = crate::fence::with(&self.fences, span, on);
        let (key, value) = (local_key(self.range, FENCES), crate::fence::encode(&fences));
        self.write(ctx.index, ctx.ts, &[EntryWrite { key: &key, kind: Kind::Put, value: &value }])?;
        self.fences = fences;
        Ok(())
    }

    /// The write fences of the range (018).
    pub fn fences(&self) -> &[Span] {
        &self.fences
    }

    /// `MergeFreeze` (007 FR-009): from this entry the range writes nothing until merge 0 thaws
    /// it, and no snapshot from before the freeze leaves.
    fn apply_freeze(&mut self, merge: u64, ctx: &ApplyCtx) -> Result<(), ApplyError> {
        let key = local_key(self.range, FROZEN);
        let value = merge.to_be_bytes();
        let w = match merge {
            0 => EntryWrite { key: &key, kind: Kind::Delete, value: &[] },
            _ => EntryWrite { key: &key, kind: Kind::Put, value: &value },
        };
        self.write(ctx.index, ctx.ts, &[w])?;
        self.frozen = merge;
        if merge != 0 {
            self.last_split = ctx.index;
        }
        Ok(())
    }

    /// `Merge` (007 FR-009, FR-022): the range takes `right`'s frozen state and its keys, or gives
    /// the merge up. A merge already applied or given up changes nothing.
    fn apply_merge(
        &mut self,
        right: GroupId,
        merge: u64,
        absorb: Option<&crate::command::Absorbed>,
        ctx: &ApplyCtx,
    ) -> Result<RangeOutput, ApplyError> {
        if self.merged == Some((right, merge)) {
            return Ok(RangeOutput::Merged { right, merge });
        }
        if merge <= self.abandoned {
            return Ok(RangeOutput::MergeGivenUp { right, merge });
        }
        let Some(a) = absorb else {
            let key = local_key(self.range, ABANDONED);
            let value = merge.to_be_bytes();
            let w = EntryWrite { key: &key, kind: Kind::Put, value: &value };
            self.write(ctx.index, ctx.ts, &[w])?;
            self.abandoned = merge;
            return Ok(RangeOutput::MergeGivenUp { right, merge });
        };
        if right == self.range || a.end.as_slice() <= self.end.as_slice() {
            return Err(ApplyError(format!(
                "range {}: entry {} absorbs range {} up to {:?}, not past its end {:?}",
                self.range.0, ctx.index, right.0, a.end, self.end
            )));
        }
        let gc = self.gc_threshold.max(a.gc);
        let mark = ctx.ts.max(self.last_mark).max(a.mark);
        let live = self.live.saturating_add(a.live);
        let mut writes = crate::local_keys::merge_writes(self.range, &a.end, gc, mark, &a.records);
        writes.push((live_key(self.range), live.to_be_bytes().to_vec()));
        let merged = [right.0.to_be_bytes(), merge.to_be_bytes()].concat();
        writes.push((local_key(self.range, MERGED), merged));
        let fences =
            a.fences.iter().fold(self.fences.clone(), |f, s| crate::fence::with(&f, s, true));
        writes.push((local_key(self.range, FENCES), crate::fence::encode(&fences)));
        // The higher cut of each collection and both lists of released windows (025 FR-065).
        let archive = self.archive.merged(&a.archive);
        if !archive.is_empty() {
            writes.push((local_key(self.range, ARCHIVE), archive.encode()));
        }
        // The absorbed range's documents are counted again with this range's (007 FR-039).
        writes.extend(self.counts_dirty_write(ctx.index));
        // The smaller embedding mark of each index and the right range's versions waiting for
        // their derived write (026 FR-066).
        let (embed_marks, embed_writes) = self.merge_embed_writes(&a.embed);
        writes.extend(embed_writes);
        // A build stays only if both ranges had it with the same definition.
        let unbuilt = self.merge_unbuilt(&a.embed.backfilled);
        let entries: Vec<EntryWrite<'_>> = writes
            .iter()
            .map(|(k, v)| EntryWrite { key: k, kind: Kind::Put, value: v })
            .chain(unbuilt.iter().map(|k| EntryWrite { key: k, kind: Kind::Delete, value: &[] }))
            .collect();
        self.write(ctx.index, ctx.ts, &entries)?;
        self.end.clone_from(&a.end);
        self.end_applied = true;
        (self.gc_threshold, self.last_mark, self.live) = (gc, mark, live);
        self.merged = Some((right, merge));
        self.fences = fences;
        self.archive = Arc::new(archive);
        self.last_split = ctx.index;
        self.absorb_embed(embed_marks, &a.embed);
        Ok(RangeOutput::Merged { right, merge })
    }

    /// The cold tier's cuts and released windows (025 FR-065).
    #[must_use]
    pub fn archive(&self) -> &Archive {
        &self.archive
    }

    /// `Freeze` or `Release` (025 FR-065): the new state, written to the range's local key, or
    /// nothing when it is refused.
    fn apply_archive(
        &mut self,
        next: Result<Archive, crate::archive::Refusal>,
        ctx: &ApplyCtx,
    ) -> Result<RangeOutput, ApplyError> {
        let Ok(archive) = next else { return Ok(RangeOutput::ArchiveRefused) };
        let (key, value) = (local_key(self.range, ARCHIVE), archive.encode());
        self.write(ctx.index, ctx.ts, &[EntryWrite { key: &key, kind: Kind::Put, value: &value }])?;
        self.archive = Arc::new(archive);
        Ok(RangeOutput::Applied { ts: ctx.ts })
    }

    /// Whether a document `value` of type `value_type` written at `key` is refused by a cut
    /// (025 FR-065). Asked only of a range with cuts: one without reads nothing of it.
    fn frozen_put(&self, key: &[u8], value_type: u8, value: &[u8]) -> bool {
        if value_type != teseladb_lsm::DOCUMENT_VALUE {
            return false;
        }
        teseladb_keys::stored::raw(value).is_ok_and(|doc| self.archive.refuses(key, doc))
    }

    fn decode_snapshot(&self, snap: &[u8]) -> Result<SnapState, DecodeError> {
        let mut d = Decoder::new(snap);
        let at = d.position();
        if d.u64()? != self.range.0 {
            return Err(DecodeError::InvalidValue { offset: at });
        }
        let applied = d.u64()?;
        let last_write = d.u64()?;
        let gc = Hlc { physical: d.u64()?, logical: d.u32()? };
        let mark = Hlc { physical: d.u64()?, logical: d.u32()? };
        let end = d.bytes()?.to_vec();
        let live = d.u64()?;
        let frozen = d.u64()?;
        let (right, merge) = (d.u64()?, d.u64()?);
        let merges = MergeState {
            frozen,
            merged: (right != 0).then_some((GroupId(right), merge)),
            abandoned: d.u64()?,
        };
        // Snapshots taken before core changes existed end here (007 FR-011). The intent of a
        // core change is a Group 0 index, never 0.
        let relocated = match d.remaining() {
            0 => None,
            _ => {
                let (core, intent) = (d.u16()?, d.u64()?);
                (intent != 0).then_some((core, intent))
            }
        };
        // So do those taken before the last cut was kept (A007-3-1); a range number is never 0.
        let cut = match d.remaining() {
            0 => None,
            _ => Some(d.u64()?).filter(|g| *g != 0).map(GroupId),
        };
        // And those taken before write fences existed (018).
        let fences = match d.remaining() {
            0 => Vec::new(),
            _ => crate::fence::get(&mut d)?,
        };
        // And those taken before ranges numbered their documents (009 FR-023).
        let next_local = match d.remaining() {
            0 => 0,
            _ => d.u32()?,
        };
        // And those of a range without the cold tier's cuts (025 FR-065).
        let archive = match d.remaining() {
            0 => Archive::default(),
            _ => Archive::get(&mut d)?,
        };
        // And those taken while the counts were estimated, or before they travelled (007 FR-039).
        // And the state of the derived writes of a range with indexes of levels 2 and 3 (026
        // FR-069), after the counts when they travel.
        let (mut counts, mut embed) = (None, None);
        let mut tag = SNAPSHOT_COUNTS_V1;
        while d.remaining() > 0 {
            let at = d.position();
            let next = d.u8()?;
            match next {
                SNAPSHOT_COUNTS_V1 if tag == SNAPSHOT_COUNTS_V1 => {
                    let at = d.position();
                    let read = Counts::decode(d.bytes()?)
                        .ok_or(DecodeError::InvalidValue { offset: at })?;
                    counts = read.exact().then_some(read);
                }
                SNAPSHOT_DERIVED_V1 if embed.is_none() => {
                    embed = Some(derived::Derived::get(&mut d)?)
                }
                _ => return Err(DecodeError::InvalidValue { offset: at }),
            }
            tag = next + 1;
        }
        d.finish()?;
        Ok(SnapState {
            applied,
            last_write,
            gc,
            mark,
            end,
            live,
            merges,
            relocated,
            cut,
            fences,
            next_local,
            archive,
            counts,
            embed,
        })
    }
}

impl RangeState for RangeSm {
    fn gc_threshold(&self) -> Hlc {
        RangeSm::gc_threshold(self)
    }

    fn applied_mark(&self) -> Hlc {
        self.last_mark
    }

    fn resolved(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.resolved)
    }

    fn multikey(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.multikey)
    }

    fn counts_dirty(&self) -> bool {
        !self.counts.exact()
    }

    fn shared_counts(&self) -> Option<Arc<Counts>> {
        // Counts with intents not resolved yet do not stand for the documents (007 FR-039): the
        // published view carries none, and its readers go to the documents.
        (self.counts.exact() && self.intents == 0).then(|| Arc::clone(&self.counts))
    }

    fn txn_mark(&self) -> u64 {
        self.txn_mark
    }

    fn next_local_id(&self) -> u32 {
        self.next_local
    }

    fn checksum_request(&self) -> Option<(u64, Hlc)> {
        self.checksum
    }

    fn end(&self) -> Option<&[u8]> {
        Some(&self.end)
    }

    fn frozen(&self) -> bool {
        self.frozen != 0
    }

    fn closed_mark(&self) -> Option<(Hlc, u64)> {
        self.closed
    }

    fn shared_archive(&self) -> Option<Arc<Archive>> {
        (!self.archive.is_empty()).then(|| Arc::clone(&self.archive))
    }

    fn embed_gc_intervals(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.derived_intervals()
    }

    fn embed_dropped_spans(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.dropped_intervals()
    }

    fn released_drops(&self) -> Vec<teseladb_lsm::ReleasedDrop> {
        let mut out = Vec::new();
        for f in self.archive.frozen() {
            // Only once the leader cleared the window's index entries (contract `archive.md`).
            for r in f.released.iter().filter(|r| r.indexes_cleared && r.mark <= self.gc_threshold)
            {
                // An open end is the range's own.
                let end = if r.span.1.is_empty() { self.end.clone() } else { r.span.1.clone() };
                out.push(teseladb_lsm::ReleasedDrop {
                    start: r.span.0.clone(),
                    end,
                    field: f.field.clone(),
                    low: r.low,
                    high: r.high,
                });
            }
        }
        out
    }

    fn fenced(&self, key: &[u8]) -> bool {
        crate::fence::covers(&self.fences, key)
    }
}

impl StateMachine for RangeSm {
    type Output = RangeOutput;

    const HOLDS_LOG: bool = true;

    fn halted(&self) -> bool {
        RangeSm::halted(self)
    }

    fn release_floor(&self) -> Option<u64> {
        self.lsm.borrow().release_floor(self.range)
    }

    fn read_cache_margin_ms(&self) -> Option<u64> {
        Some(crate::tscache::LEASE_MARGIN_MS)
    }

    fn apply(&mut self, payload: &[u8], ctx: &ApplyCtx) -> Result<RangeOutput, ApplyError> {
        if ctx.index <= self.in_lsm {
            self.applied = ctx.index;
            return Ok(RangeOutput::Applied { ts: ctx.ts });
        }
        let cmd = Command::decode(payload)
            .map_err(|e| ApplyError(format!("range {}: entry {}: {e}", self.range.0, ctx.index)))?;
        let touches_records = touches_records(&cmd);
        let out = match cmd {
            Command::Noop => RangeOutput::Applied { ts: ctx.ts },
            // A write that reached the log after the freeze is refused, the same on every
            // replica (007 FR-009): applying nothing of it keeps the frozen state the left range
            // takes. As an error it stopped the group on every replica, at every restart again.
            ref c if self.frozen != 0 && writes_under_freeze(c) => RangeOutput::MergeFrozen,
            Command::Write { puts, deletes, .. }
                if puts.iter().map(|p| &p.key).chain(&deletes).any(|k| self.fenced(k)) =>
            {
                RangeOutput::Fenced
            }
            // One check per entry for a range without cuts, not one per put (MQLR row 12).
            Command::Write { puts, .. }
                if !self.archive.is_empty()
                    && puts.iter().any(|p| self.frozen_put(&p.key, p.value_type, &p.value)) =>
            {
                RangeOutput::Frozen
            }
            Command::Write { puts, deletes, dedup, live_delta, docs } => {
                let counted = (live_delta, docs.as_deref());
                self.apply_write(&puts, &deletes, (dedup.as_ref(), counted), ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::PutIntents { intents, .. } if intents.iter().any(|i| self.fenced(&i.key)) => {
                RangeOutput::Fenced
            }
            Command::PutIntents { intents, .. }
                if !self.archive.is_empty()
                    && intents.iter().any(|i| match &i.op {
                        crate::intents::IntentOp::Put { value_type, value } => {
                            self.frozen_put(&i.key, *value_type, value)
                        }
                        _ => false,
                    }) =>
            {
                RangeOutput::Frozen
            }
            Command::Freeze { start, end, field, below } => {
                let next = self.archive.freeze(&(start, end), &field, below);
                self.apply_archive(next, ctx)?
            }
            Command::Release { start, end, from, to, low, high, entry, no_indexes } => {
                let part = crate::archive::Released {
                    span: (from, to),
                    low,
                    high,
                    entry,
                    mark: ctx.ts,
                    indexes_cleared: no_indexes,
                };
                let next = self.archive.release(&(start, end), part);
                self.apply_archive(next, ctx)?
            }
            Command::ClearedIndexes { start, end, from, to, low, high } => {
                let next = self.archive.clear_indexes(&(start, end), &(from, to), low, high);
                self.apply_archive(next, ctx)?
            }
            Command::Fence { start, end, on } => {
                self.apply_fence(&(start, end), on, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::DerivedWrite { body } => self.apply_derived(&body, ctx)?,
            Command::EmbedBackfill { index, definition, documents, last } => {
                self.apply_backfill(index, definition, &documents, last, ctx)?
            }
            Command::AdjustCounts { base, counts, sizes } => {
                self.apply_adjust(base, (&counts, sizes.as_deref()), ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::SetClosedTs { closed } => {
                if self.closed.is_none_or(|(c, _)| c < closed) {
                    self.closed = Some((closed, ctx.index));
                }
                self.note_closed_bound(closed, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::SetGcThreshold { ts } => {
                if ts > self.gc_threshold {
                    let key = gc_threshold_key(self.range);
                    let value = encode_hlc(ts);
                    self.write(
                        ctx.index,
                        ctx.ts,
                        &[EntryWrite { key: &key, kind: Kind::Put, value: &value }],
                    )?;
                    self.gc_threshold = ts;
                    self.retire_below_gc(ctx)?;
                }
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::ComputeChecksum { at } => {
                self.checksum = Some((ctx.index, at));
                RangeOutput::Checksum { at }
            }
            Command::Split { at, new_range, records, right_live } => {
                self.apply_split(&at, (new_range, right_live), &records, ctx)?;
                RangeOutput::Split { new_range, at: ctx.ts }
            }
            Command::SplitGenesis { parent, at_index, end } => {
                if end.as_slice() <= self.start.as_slice() {
                    return Err(ApplyError(format!(
                        "range {}: entry {} ends it at {end:?}, not past its start {:?}",
                        self.range.0, ctx.index, self.start
                    )));
                }
                let key = local_key(self.range, GENESIS);
                let mut value = parent.0.to_be_bytes().to_vec();
                value.extend_from_slice(&at_index.to_be_bytes());
                let own_end = end_key(self.range);
                self.write(
                    ctx.index,
                    ctx.ts,
                    &[
                        EntryWrite { key: &key, kind: Kind::Put, value: &value },
                        EntryWrite { key: &own_end, kind: Kind::Put, value: &end },
                    ],
                )?;
                self.end = end;
                self.end_applied = true;
                self.born = None;
                self.last_split = ctx.index;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::MergeFreeze { merge } => {
                self.apply_freeze(merge, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::Merge { right, merge, absorb } => {
                self.apply_merge(right, merge, absorb.as_ref(), ctx)?
            }
            Command::PutIntents { txn, record_key, intents } => {
                self.apply_put_intents(txn, &record_key, &intents, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::Rows { kind, changes, live_delta } => {
                self.apply_rows(&kind, &changes, live_delta, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::SequenceReserve { key, state } => {
                self.apply_sequence(&key, &state, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::EndTxn { record } | Command::PushTxn { record } => {
                self.apply_record(&record, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::ForgetRecord { txn } => {
                self.apply_forget(txn, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::ResolveIntents {
                txn: _,
                status,
                commit_ts,
                resolutions,
                live_delta,
                docs,
            } => {
                let deltas = (live_delta, docs.as_deref());
                self.apply_resolve((status, commit_ts), &resolutions, deltas, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::Relocate { core, intent } => {
                self.apply_relocate(core, intent, ctx)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
            Command::PurgeDedup { keys } => {
                let (start, end) = dedup_interval(self.range);
                if let Some(k) = keys.iter().find(|k| **k < start || **k >= end) {
                    return Err(ApplyError(format!(
                        "range {}: entry {} purges {k:?}, not one of its idempotence records",
                        self.range.0, ctx.index
                    )));
                }
                let writes: Vec<EntryWrite<'_>> = keys
                    .iter()
                    .map(|k| EntryWrite { key: k, kind: Kind::Delete, value: &[] })
                    .collect();
                self.write(ctx.index, ctx.ts, &writes)?;
                RangeOutput::Applied { ts: ctx.ts }
            }
        };
        if touches_records {
            self.txn_mark = ctx.index;
        }
        self.applied = ctx.index;
        Ok(out)
    }

    fn skip(&mut self, index: u64) {
        self.applied = index;
    }

    fn snapshot(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        // While the log replays the entries the LSM holds, the state is the one at the flushed
        // index: so is the snapshot, and the entries up to it are not applied again after it.
        e.u64(self.range.0).u64(self.applied.max(self.in_lsm)).u64(self.last_write);
        e.u64(self.gc_threshold.physical).u32(self.gc_threshold.logical);
        e.u64(self.last_mark.physical).u32(self.last_mark.logical);
        e.bytes(&self.end).u64(self.live).u64(self.frozen);
        let (right, merge) = self.merged.map_or((0, 0), |(g, m)| (g.0, m));
        e.u64(right).u64(merge).u64(self.abandoned);
        let (core, intent) = self.relocated.unwrap_or((0, 0));
        e.u16(core).u64(intent);
        e.u64(self.cut.map_or(0, |g| g.0));
        crate::fence::put(&mut e, &self.fences);
        e.u32(self.next_local);
        // Only a range with cuts writes them, or with exact counts after them: its snapshot is the
        // same as before otherwise. The cold tier's section needs range format 6 on every node and
        // the counts after it format 7 (025 FR-056, 007 FR-039): a node of 0.2.2 ends its read at
        // `next_local` and one of format 6 after the cold tier's section, each refusing any byte
        // after it, so a snapshot this replica's leader sends it during an upgrade is the one it
        // reads; it recounts. Cuts exist only once every node reads the cold tier's commands.
        let counts = self.counts.exact() && self.snapshot_counts();
        // Derived writes need command format 9 on every node, whose binaries read their section.
        let embed = !self.derived.is_empty();
        if !self.archive.is_empty() || counts || embed {
            self.archive.put(&mut e);
        }
        // Exact counts, with the intents not resolved yet, travel (007 FR-039): the replica that
        // restores the snapshot takes them for the state at its index instead of recounting.
        if counts {
            e.u8(SNAPSHOT_COUNTS_V1).bytes(&self.counts.encode_with(Some(self.intents)));
        }
        if embed {
            e.u8(SNAPSHOT_DERIVED_V1);
            self.derived.put(&mut e);
        }
        e.finish()
    }

    fn restore(&mut self, snap: &[u8]) -> Result<(), RestoreError> {
        let SnapState {
            applied,
            last_write,
            gc,
            mark,
            end,
            live,
            merges,
            relocated,
            cut,
            fences,
            next_local,
            archive,
            counts,
            embed,
        } = self
            .decode_snapshot(snap)
            .map_err(|e| RestoreError(format!("range {}: {e}", self.range.0)))?;
        let flushed = self.lsm.borrow().flushed_index(self.range);
        if flushed < last_write {
            return Err(RestoreError(format!(
                "range {}: the LSM flushed up to {flushed}, the snapshot needs {last_write}: the data arrives by ingest",
                self.range.0
            )));
        }
        // The versions waiting for their derived writes and the embedding marks are those of the
        // snapshot's index (026 FR-068, FR-069), not what this replica waited for before: the
        // snapshot carries them. One that carries none comes from a range without derived
        // writes, whose local keys hold none either.
        self.derived.reload(embed.unwrap_or_default());
        if let Some(written) = &self.written {
            written.everything();
        }
        // A snapshot may bring records: the reaper reads the range again (H-040).
        self.txn_mark = applied;
        self.applied = applied;
        self.last_write = last_write;
        // The threshold only goes up along the log: the LSM's, if higher, is that of entries past
        // the snapshot whose retirements it already holds.
        self.held_gc = RangeSm::gc_threshold(self);
        self.gc_threshold = gc;
        self.last_mark = mark;
        self.end = end;
        self.end_applied = true;
        self.live = live;
        (self.frozen, self.merged, self.abandoned) =
            (merges.frozen, merges.merged, merges.abandoned);
        self.relocated = relocated;
        // The snapshot may come from past the cut this replica waited for, which it would never
        // see then: it stops, and exports stopped.
        self.lingering.set(None);
        self.cut = cut;
        self.fences = fences;
        self.next_local = next_local;
        self.archive = Arc::new(archive);
        // The counts of the snapshot's index with its intents not resolved yet when they were
        // exact (007 FR-039); estimated from its index until a recount otherwise.
        self.intents = counts.as_ref().map_or(0, |c| c.intents);
        // The range keeps the number apart; its counts in memory carry none.
        let counts = counts.map(|c| Counts { intents: 0, ..c });
        self.counts = Arc::new(counts.unwrap_or_else(|| Counts::unknown(applied)));
        self.intents_at = 0;
        // The counts and intents come from the snapshot, at its index: every entry after it
        // changes them, whatever versions its data holds.
        self.held_mark = mark;
        // The data of a snapshot may hold multikey marks no entry this replica applied wrote
        // (010 FR-037).
        self.multikey.fetch_max(applied, std::sync::atomic::Ordering::SeqCst);
        self.recent.clear();
        self.recent_from = applied;
        // A split below the snapshot's index may be the last one: none below it leaves.
        self.last_split = applied;
        self.log_floor = applied;
        self.expects_snapshot = false;
        // The entries past the snapshot rebuild the state from it; those the LSM flushed are
        // not written to it again.
        self.in_lsm = applied;
        self.in_files = flushed;
        Ok(())
    }

    fn snapshot_floor(&self) -> u64 {
        self.last_split.max(self.log_floor)
    }

    fn wants_freeze(&self) -> bool {
        self.lsm.borrow().wants_freeze()
    }

    fn flushes_pending(&self) -> bool {
        self.lsm.borrow().has_frozen()
    }

    fn freeze(&mut self) {
        self.lsm.borrow_mut().freeze_wanted();
    }

    fn snapshots_at_freeze(&self) -> bool {
        true
    }

    fn log_floor(&self) -> u64 {
        self.log_floor
    }

    fn snapshot_state_index(&self) -> u64 {
        // While the log replays what the LSM flushed, the snapshot holds the flushed state.
        self.applied.max(self.in_lsm)
    }

    fn needs_snapshot(&self) -> bool {
        // A replica that applied an entry (as the leader of a range it founded) has its log.
        self.expects_snapshot && self.applied == 0
    }

    fn applied_index(&self) -> u64 {
        self.applied
    }

    fn has_data_for(&self, snap: &[u8]) -> bool {
        // A snapshot that does not decode goes on to `restore`, which reports it.
        match self.decode_snapshot(snap) {
            Ok(SnapState { last_write, .. }) => {
                let flushed = self.lsm.borrow().flushed_index(self.range);
                // A replica opened with nothing of the range has none of its data, not even of a
                // snapshot without writes of its own: a range born from a split holds what the
                // cut left in its parent's LSM. Only the ingest of a snapshot's data, which it
                // waits for applying nothing, moves its flushed index (007 T016).
                (flushed > 0 || !self.needs_snapshot()) && flushed >= last_write
            }
            Err(_) => true,
        }
    }

    fn data_index(&self, snap: &[u8], index: u64) -> u64 {
        // The state the snapshot holds is the one at its `applied`, past its index when it was
        // taken while the log replayed what the LSM had flushed; its last write may be there.
        self.decode_snapshot(snap).map_or(index, |s| s.applied.max(s.last_write).max(index))
    }
}

/// Whether `cmd` writes the range's documents or its transactions' records, which a range frozen
/// for a merge refuses (007 FR-009): the frozen state is what the left range takes. The range's
/// own state (its GC threshold, closed mark, checksum, counts, fences and cold tier) and the
/// merge's own commands go on.
fn writes_under_freeze(cmd: &Command) -> bool {
    match cmd {
        // Faulty variant (007 T017): a range frozen for a merge goes on taking writes.
        Command::Write { .. } => cfg!(not(teseladb_bug = "merge_without_freeze")),
        Command::PutIntents { .. }
        | Command::Rows { .. }
        | Command::SequenceReserve { .. }
        | Command::DerivedWrite { .. }
        | Command::EmbedBackfill { .. }
        | Command::EndTxn { .. }
        | Command::PushTxn { .. }
        | Command::ForgetRecord { .. }
        | Command::ResolveIntents { .. } => true,
        Command::Noop
        | Command::SetGcThreshold { .. }
        | Command::SetClosedTs { .. }
        | Command::ComputeChecksum { .. }
        | Command::PurgeDedup { .. }
        | Command::Relocate { .. }
        | Command::Split { .. }
        | Command::SplitGenesis { .. }
        | Command::MergeFreeze { .. }
        | Command::Merge { .. }
        | Command::Fence { .. }
        | Command::Freeze { .. }
        | Command::Release { .. }
        | Command::ClearedIndexes { .. }
        | Command::AdjustCounts { .. } => false,
    }
}

/// Whether `cmd` may change the transaction records (008 FR-007, H-040): a document write that
/// names none, and the commands that only touch the range's own state, do not; any other command
/// counts, so a new kind of entry is read again rather than missed.
fn touches_records(cmd: &Command) -> bool {
    match cmd {
        Command::Noop
        | Command::SetClosedTs { .. }
        | Command::SetGcThreshold { .. }
        | Command::ComputeChecksum { .. }
        | Command::AdjustCounts { .. }
        | Command::Fence { .. }
        | Command::Freeze { .. }
        | Command::Release { .. }
        | Command::DerivedWrite { .. }
        | Command::EmbedBackfill { .. }
        | Command::ClearedIndexes { .. } => false,
        Command::Write { puts, deletes, .. } => puts
            .iter()
            .map(|p| &p.key)
            .chain(deletes)
            .any(|k| k.first() == Some(&crate::intents::TXN_SPACE)),
        _ => true,
    }
}
