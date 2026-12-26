//! TeselaDB's per-core MVCC LSM (specification 004).
//!
//! One [`Lsm`] per core holds the versions of every range of the core (research R2), with no WAL
//! of its own: the Raft log of each range is the WAL, and each flush records the applied index of
//! every range it holds, so a restart replays each log from there (FR-010). Like the rest of the
//! storage it does no I/O: operations go out through [`Lsm::poll_io`] and come back through
//! [`Lsm::on_io_done`] (FR-001).
//!
//! - Versions ([`entry`]): an internal key is the logical key and its inverted HLC timestamp; a
//!   version is a [`Kind::Put`], a [`Kind::Delete`] or a [`Kind::Intent`] of 008.
//! - Writes go to memtables ([`Lsm::put`], [`Lsm::delete`], [`Lsm::put_intent`],
//!   [`Lsm::resolve_intent`], [`Lsm::delete_range`]); a full memtable is frozen and flushed into
//!   an SST file ([`sst`]) listed by the manifest.
//! - Reads ([`View::get`], [`View::scan`]) work on a fixed view and return `Miss` when a block
//!   must come from the disk first.
//!
//! ```
//! use teseladb_keys::Hlc;
//! use teseladb_lsm::{Lookup, Lsm, LsmConfig};
//! use teseladb_raftlog::MemDisk;
//! use teseladb_types::{GroupId, Nanos};
//!
//! let mut disk = MemDisk::new();
//! let (mut lsm, _) = Lsm::recover(&LsmConfig::default(), &mut disk).unwrap();
//! let at = |p| Hlc { physical: p, logical: 0 };
//! lsm.put(GroupId(1), 1, b"k", at(10), b"v").unwrap();
//! lsm.flush();
//! lsm.run_io(&mut disk, Nanos::ZERO);
//! let view = lsm.view();
//! loop {
//!     match view.get(&mut lsm, b"k", at(20)) {
//!         Lookup::Miss(_) => {
//!             lsm.run_io(&mut disk, Nanos::ZERO);
//!         }
//!         Lookup::Hit(found) => break assert_eq!(&*found.value, b"v"),
//!         other => panic!("{other:?}"),
//!     }
//! }
//! // After a restart the range's log is replayed from its flushed index.
//! let (_, flushed) = Lsm::recover(&LsmConfig::default(), &mut disk).unwrap();
//! assert_eq!(flushed[&GroupId(1)], 1);
//! ```
#![cfg_attr(coverage, feature(coverage_attribute))]
#![deny(unsafe_code)]

mod art;
mod cache;
mod candidates;
mod columnar;
pub mod columns;
mod compaction;
mod concurrent;
mod config;
mod cursor;
mod dict;
pub mod entry;
mod error;
mod gc;
mod ingest;
mod jobs;
mod lsm;
mod manifest;
mod mem_zone;
mod memtable;
mod metrics;
mod range_tombstone;
mod read;
mod read_back;
mod recovery;
mod shared;
mod size;
#[cfg(test)]
mod skiplist;
pub mod sst;
mod time_iter;
mod value_track;
mod version;

pub use cache::{BlockMemory, CACHE_KINDS};
pub use concurrent::{
    BlockNeed, SharedBackScan, SharedColumnStep, SharedLsm, SharedRead, SharedScan, SharedStep,
    SharedView, ViewCache, outside_probes, shared_cache_busy,
};
pub use config::{
    COLUMN_PIECES_ENV, Codec, Encryption, FREEZE_AT_BOUNDARY_ENV, KEEP_WRITTEN_ENV, KnownRows,
    L0_DOWN_ENV, L0_TRIGGER_ENV, LsmConfig, MEMTABLE_ENV, TRACK_VALUES_ENV,
};
pub use shared::Published;

/// The LZ4 block of `input` (FR-037), as the LSM writes it after the decompressed length: for the
/// benches that compare it with other implementations of the format.
pub fn lz4_compress_block(input: &[u8]) -> Vec<u8> {
    sst::lz4::compress_block(input)
}

/// [`lz4_compress_block`] appended to `out`, for the benches that reuse one buffer.
pub fn lz4_compress_block_into(input: &[u8], out: &mut Vec<u8>) {
    sst::lz4::compress_block_into(input, out);
}

/// What the LZ4 block `block` decompresses to, which must be `size` bytes long (FR-037); `None`
/// when it does not decompress to that.
pub fn lz4_decompress_block(block: &[u8], size: usize) -> Option<Vec<u8>> {
    sst::lz4::decompress_block(block, size).ok()
}

/// [`lz4_decompress_block`] appended to `out`; `false`, with `out` as it was, when the block does
/// not decompress to `size` bytes.
pub fn lz4_decompress_block_into(block: &[u8], size: usize, out: &mut Vec<u8>) -> bool {
    sst::lz4::decompress_block_into(block, size, out).is_ok()
}

/// First byte of the stored value of a version that only serves the history of its key (the
/// change description of 014 next to each document): it is read at its own mark, never below the
/// GC threshold, so at or below the threshold every such version goes, also the newest. Only the
/// scans by time give it: a read by key and a scan in key order read as if it were not there,
/// and flushes and compactions keep it in the history files (FR-047).
pub const HISTORY_VALUE: u8 = 5;
/// First byte of the keys whose values are raw bytes of whoever embeds the LSM (a range's own
/// records): only under the other keys is the first byte of a stored value its type.
pub const RAW_KEYS: u8 = 0;

/// Whether the version of kind `kind` with stored value `value` under logical key `key` only
/// serves the history ([`HISTORY_VALUE`]).
pub(crate) fn serves_history(key: &[u8], kind: entry::Kind, value: &[u8]) -> bool {
    kind == entry::Kind::Put
        && value.first() == Some(&HISTORY_VALUE)
        && key.first() != Some(&RAW_KEYS)
}
/// First byte of the stored value of a document of a collection (and the type of a change
/// stream's document, 014): what the zone maps summarise (FR-039).
pub const DOCUMENT_VALUE: u8 = 1;
pub use candidates::{ScanPlan, scan_plans};
pub use columnar::{ColumnChoice, ColumnStep, Columns, column_choices};
pub use compaction::CountsFrom;
pub use entry::{Kind, RangeTombstone};
pub use error::LsmError;
pub use gc::{GcTable, ReleasedDrop};
pub use ingest::FileRef;
pub use lsm::{
    Commit, Completions, EntryWrite, Lsm, MIN_CORE_CACHE, Polled, Pressure, RequestTimes,
    SHARED_CACHE_PERCENT, SPACE_AMP, SPACE_FLOOR, StepRan, VersionWrite, cache_split,
};
pub use memtable::frozen_alive_bytes;
pub use metrics::{FileSpace, LsmMetrics, SpaceUse};
pub use read::{
    Found, Item, Lookup, ReadToken, Scan, ScanBreakdown, ScanCounts, Step, scan_breakdown,
    scan_totals,
};
pub use read_back::BackScan;
pub use size::IntervalSize;
pub use teseladb_keys::columns::Pieces as ColumnPieces;
pub use time_iter::{Stop, TimeScan};
pub use version::View;
