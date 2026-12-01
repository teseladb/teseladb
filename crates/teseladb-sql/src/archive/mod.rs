//! The cold tier as a source of rows (025 FR-064, FR-067, contracts/archive.md).
//!
//! A read of a range at a mark unites its local documents with the files of the windows it released at or below
//! that mark; the local documents of those windows are hidden by the range itself (`Archive::hides`). Without
//! `release` the archive is a copy and reads never touch it. Each file is read only for the keys of its released
//! span that the scan asks for.
//!
//! - [`files_to_read`]: the files of a range's read, from its released windows and the collection's manifest.
//! - [`prune`]: the files a statement's filter rules out by the manifest's least and greatest values.
//! - [`file`]: the files themselves: what the archive job writes ([`file::write_file`]) and checks again
//!   ([`file::check_file`]).
//! - [`job`]: what the archive job of a range's leader does next, from the replicated state alone.
//! - [`ArchiveScan`]: the operator that reads a read's files, by byte ranges, pruning row groups by their
//!   statistics and Bloom filters and pages by their index, and taking only the asked columns.

pub mod bounds;
pub mod file;
pub mod footers;
pub mod job;
mod prune;
mod scan;
pub mod union;

use teseladb_keys::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState};
use teseladb_range::archive::{Archive, Span};

pub use prune::{Bounds, prune};
pub use scan::{ArchiveScan, ArchiveScanStats, ArchiveStatistics};

/// A file a range's read takes rows from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRead {
    /// The manifest entry.
    pub entry: u64,
    /// The object's name in the store.
    pub object: String,
    /// The keys of the file this read takes: the released span clipped to the scan's.
    pub keys: Span,
    /// The window of dates of the rule's field the file holds, `[low, high)`.
    pub window: (i64, i64),
    /// The mark the file's rows were read at.
    pub file_mark: Hlc,
    /// The schema version the file was written with.
    pub schema_version: u64,
    /// The object's length in bytes.
    pub bytes: u64,
    /// The rows of the file, as its manifest entry says them; `None` when the reader does not know them. A scan
    /// answers row groups of the file from their statistics only when the row groups of its footer add up to them
    /// (never without them).
    pub rows: Option<u64>,
    /// The checksum of the file's documents, as its manifest entry says it; `None` when the reader does not know it.
    /// A scan by byte ranges cannot sum the documents it does not read, so it checks that the footer names this
    /// checksum before it gives any row: an object that is not the entry's file fails with 347 instead of giving
    /// other rows (contracts/archive.md, «Objetos»; security review R54).
    pub checksum: Option<u64>,
}

/// Why the files of a read cannot be listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveError {
    /// A released window names an entry the manifest does not have: the catalogue and the range disagree.
    MissingEntry(u64),
    /// A file could not be written or read.
    File(String),
    /// A file read again does not hold the documents written: the checksum of its documents differs.
    Checksum {
        /// The checksum the writer computed.
        expected: u64,
        /// The checksum of what the file holds.
        found: u64,
    },
}

impl std::fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingEntry(id) => write!(f, "the manifest has no entry {id}"),
            Self::File(what) => write!(f, "an archive file: {what}"),
            Self::Checksum { expected, found } => {
                write!(f, "an archive file holds documents of checksum {found}, not {expected}")
            }
        }
    }
}

impl std::error::Error for ArchiveError {}

/// The keys both `a` and `b` hold, `None` when they share none; an empty end is no end.
fn intersect(a: &Span, b: &Span) -> Option<Span> {
    let start = if a.0 >= b.0 { a.0.clone() } else { b.0.clone() };
    let end = match (a.1.is_empty(), b.1.is_empty()) {
        (true, true) => Vec::new(),
        (true, false) => b.1.clone(),
        (false, true) => a.1.clone(),
        (false, false) => a.1.clone().min(b.1.clone()),
    };
    (end.is_empty() || start < end).then_some((start, end))
}

/// The files a read at `read` of keys `scan` of a range takes rows from: those of the windows the range released at
/// or below the mark, clipped to the scan's keys, in the order the range released them; then the entries of a restored
/// backup (`foreign`) written to be released that the range did not release itself, which the original cluster
/// released before this one existed: they are read like the range's own, at any mark (FR-068). None without a rule
/// with `release`.
pub fn files_to_read(
    rule: Option<&ArchiveRule>,
    range: &Archive,
    manifest: &ArchiveState,
    read: Hlc,
    scan: &Span,
) -> Result<Vec<FileRead>, ArchiveError> {
    if !rule.is_some_and(|rule| rule.release) {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    // The faulty variant `archive_read_before_release` (025 FR-088, T159) also reads the files of windows released
    // above the mark, whose local documents the read still sees: the simulator's `sql-archive` workload gets those
    // rows twice.
    #[cfg(not(teseladb_bug = "archive_read_before_release"))]
    let released_by = |mark: Hlc| mark <= read;
    #[cfg(teseladb_bug = "archive_read_before_release")]
    let released_by = |mark: Hlc| {
        let _ = (mark, read);
        true
    };
    for frozen in range.frozen() {
        for released in frozen.released.iter().filter(|r| released_by(r.mark)) {
            let Some(keys) = intersect(&released.span, scan) else { continue };
            let entry = manifest
                .entries
                .get(&released.entry)
                .ok_or(ArchiveError::MissingEntry(released.entry))?;
            files.push(FileRead {
                entry: entry.id,
                object: entry.object.clone(),
                keys,
                window: (released.low, released.high),
                file_mark: entry.mark,
                schema_version: entry.schema_version,
                bytes: entry.bytes,
                rows: Some(entry.rows),
                // The reader that has the store checks the object (the node's: `sql_released`).
                checksum: None,
            });
        }
    }
    let foreign = manifest
        .entries
        .values()
        .filter(|e| e.foreign && e.released && !files.iter().any(|f| f.entry == e.id));
    let mut restored = Vec::new();
    for entry in foreign {
        let Some(keys) = intersect(&entry.span, scan) else { continue };
        restored.push(FileRead {
            entry: entry.id,
            object: entry.object.clone(),
            keys,
            window: entry.window,
            file_mark: entry.mark,
            schema_version: entry.schema_version,
            bytes: entry.bytes,
            rows: Some(entry.rows),
            checksum: None,
        });
    }
    files.extend(restored);
    Ok(files)
}
