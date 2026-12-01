//! What the archive job of a range's leader does next (025 FR-061, FR-065, contracts/archive.md, «Orden de las
//! operaciones»).
//!
//! [`next_step`] decides from the replicated state alone (the rule and the manifest of Group 0, the range's
//! [`Archive`]), so a pass is idempotent and a new leader resumes where the old one stopped:
//!
//! - a copy archives, one after the other, the windows `[low, high)` below the rule's [`cut`] that no entry covers
//!   for the range's span;
//! - a release proposes `Freeze` with the cut first (again whenever the cut rose), archives the windows below the
//!   frozen cut that no entry written to be released covers, proposes `Release` of each entry the manifest holds and
//!   the range has not released, and then removes the old copies of the windows it released;
//! - `Freeze` and `Release` wait until every node reads the range's archive commands (FR-056).
//!
//! The server runs the steps: it reads a window's documents ([`in_window`], [`bucket_in_window`]) at a committed mark
//! above the `Freeze` once no intent of the span is pending (never pushing one), cuts them into files
//! ([`split_files`]), writes and checks each (`file::write_file`, `file::check_file`) under [`object_name`], and
//! proposes `ArchiveManifestAdd`; a later pass deletes the objects no entry names ([`garbage`]).

use std::ops::Range;

use teseladb_bson::{RawDoc, RawValue};
use teseladb_keys::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState};
use teseladb_range::archive::{Archive, FIRST, Span};

/// Milliseconds of a day.
pub const DAY_MS: i64 = 86_400_000;
/// How long an object without entry waits before a pass deletes it: the job that wrote it may still propose it.
pub const GARBAGE_AGE_MS: i64 = 3_600_000;

/// What a pass of a range's archive job has to know.
#[derive(Debug, Clone)]
pub struct PassInput<'a> {
    /// The collection's rule.
    pub rule: &'a ArchiveRule,
    /// The collection's manifest.
    pub manifest: &'a ArchiveState,
    /// The range's archive state.
    pub range: &'a Archive,
    /// The keys of the collection's documents in the range.
    pub span: Span,
    /// The leader's clock, in milliseconds since the epoch.
    pub now_ms: i64,
    /// Whether every node that is not removed reads `Freeze`, `Release` and `ClearedIndexes`
    /// (`node_versions::reads_range_command`).
    pub range_reads_archive_commands: bool,
    /// Whether the collection has a secondary or a search index (a `Release` without them needs no cleaning).
    pub has_indexes: bool,
}

/// The next step of a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// Nothing to do until the cut rises.
    Nothing,
    /// A range command is needed and some node does not read it yet.
    NotEveryNodeReadsIt,
    /// Propose `Freeze` with this cut.
    Freeze {
        /// The cut.
        below: i64,
    },
    /// Read, write and check the files of this window and propose their entries.
    Archive {
        /// The window `[low, high)`.
        window: (i64, i64),
    },
    /// Propose `Release` of this entry.
    Release {
        /// The entry.
        entry: u64,
        /// Its window.
        window: (i64, i64),
        /// The collection has no index to clean.
        no_indexes: bool,
    },
    /// Propose `ArchiveManifestRemove` of a copy a released entry replaced.
    Remove {
        /// The entry.
        entry: u64,
    },
}

/// The cut of a rule of `after_seconds` at `now_ms`: the start of the UTC day of the instant `after_seconds` earlier.
pub fn cut(now_ms: i64, after_seconds: u64) -> i64 {
    let at = now_ms
        .saturating_sub(i64::try_from(after_seconds).unwrap_or(i64::MAX).saturating_mul(1000));
    at - at.rem_euclid(DAY_MS)
}

/// The end of the windows from [`FIRST`] that the entries `released` (or any, for a copy) cover without a gap for
/// `span`.
fn covered(manifest: &ArchiveState, span: &Span, released_only: bool) -> i64 {
    let mut windows: Vec<(i64, i64)> = manifest
        .entries
        .values()
        .filter(|e| &e.span == span && (!released_only || e.released))
        .map(|e| e.window)
        .collect();
    windows.sort_unstable();
    let mut end = FIRST;
    for (low, high) in windows {
        if low <= end && high > end {
            end = high;
        }
    }
    end
}

/// The next step of a pass of the job over `input`.
pub fn next_step(input: &PassInput<'_>) -> Next {
    let cut = cut(input.now_ms, input.rule.after_seconds);
    if !input.rule.release {
        let low = covered(input.manifest, &input.span, false);
        return match low < cut {
            true => Next::Archive { window: (low, cut) },
            false => Next::Nothing,
        };
    }
    if !input.range_reads_archive_commands {
        return Next::NotEveryNodeReadsIt;
    }
    let frozen = input.range.frozen().iter().find(|f| f.span == input.span);
    let below = frozen.map(|f| f.below);
    if below.is_none_or(|b| b < cut) {
        return Next::Freeze { below: cut };
    }
    let below = below.unwrap_or(cut);
    let released: Vec<u64> =
        frozen.map(|f| f.released.iter().map(|r| r.entry).collect()).unwrap_or_default();
    // An entry written to be released that the range has not released yet. Never one of a restored backup
    // (`foreign`): the original cluster released it, its documents are read from its object as they are
    // (`files_to_read`), and a `Release` the range refused would take the entry out of the manifest.
    let pending = input
        .manifest
        .entries
        .values()
        .filter(|e| !e.foreign && e.span == input.span && e.released && !released.contains(&e.id))
        .min_by_key(|e| e.window);
    if let Some(entry) = pending {
        // The range's first release starts at FIRST. Of this cluster's own entries the first one does anyway; in a
        // range restored from a backup the original's released entries cover the windows before it, which the
        // range never released, so its first own window is released from FIRST: the range then hides the local
        // copies of those windows that the backup brought, whose rows the original's objects hold.
        let first = frozen.is_none_or(|f| f.released.is_empty());
        let low = if first { FIRST } else { entry.window.0 };
        return Next::Release {
            entry: entry.id,
            window: (low, entry.window.1),
            no_indexes: !input.has_indexes,
        };
    }
    let low = covered(input.manifest, &input.span, true);
    if low < below {
        return Next::Archive { window: (low, below) };
    }
    // The copies whose window a released entry covers; a restored backup's stay as the original left them.
    let old = input
        .manifest
        .entries
        .values()
        .find(|e| !e.foreign && e.span == input.span && !e.released && e.window.1 <= low);
    match old {
        Some(entry) => Next::Remove { entry: entry.id },
        None => Next::Nothing,
    }
}

/// Whether the document `doc` goes into the files of `window`: its `field` (a dotted path) is a date in it. A
/// document without the field, or whose field is not a date, stays local.
pub fn in_window(doc: &[u8], field: &str, window: (i64, i64)) -> bool {
    matches!(date_at(doc, field), Some(at) if window.0 <= at && at < window.1)
}

/// The date at the dotted path `field` of `doc`.
fn date_at(doc: &[u8], field: &str) -> Option<i64> {
    let (path, last) = match field.rsplit_once('.') {
        Some((path, last)) => (Some(path), last),
        None => (None, field),
    };
    let mut doc = RawDoc::from_bytes(doc).ok()?;
    for step in path.into_iter().flat_map(|path| path.split('.')) {
        let RawValue::Document(inner) = doc.get(step)? else { return None };
        doc = inner;
    }
    match doc.get(last)? {
        RawValue::DateTime(at) => Some(at),
        _ => None,
    }
}

/// Whether a bucket of a time series goes into the files of `window`: its last measurement's `time_field`, as the
/// bucket's `control.max` says, is in it. Every window ends at or below the cut, so all the bucket's measurements are
/// below the cut, and each bucket belongs to exactly one window (the one of its last measurement), whatever window
/// its first measurement falls in.
pub fn bucket_in_window(bucket: &[u8], time_field: &str, window: (i64, i64)) -> bool {
    in_window(bucket, &frozen_field(time_field, true), window)
}

/// The field a range's `Freeze`, its hiding and its compaction look at for a rule on `field`: the field itself, and
/// for the buckets of a time series `control.max.<timeField>`, the date of a bucket's last measurement (a bucket has
/// no top-level time field). With it the range freezes, hides and drops a bucket exactly when the job archives it
/// ([`bucket_in_window`]).
pub fn frozen_field(field: &str, bucketed: bool) -> String {
    match bucketed {
        true => format!("control.max.{field}"),
        false => field.to_owned(),
    }
}

/// The documents of sizes `sizes` (in the file's order) cut into consecutive files of at most `max_bytes` each; a
/// document larger than that is a file alone.
pub fn split_files(sizes: &[u64], max_bytes: u64) -> Vec<Range<usize>> {
    let mut files = Vec::new();
    let (mut start, mut bytes) = (0, 0_u64);
    for (i, &size) in sizes.iter().enumerate() {
        if i > start && bytes + size > max_bytes {
            files.push(start..i);
            (start, bytes) = (i, 0);
        }
        bytes += size;
    }
    if start < sizes.len() {
        files.push(start..sizes.len());
    }
    files
}

/// The end of the name of an object in clear: a Parquet file any reader of the format opens.
pub const OBJECT_SUFFIX: &str = ".parquet";
/// The end of the name of an object sealed with the cluster's archive key (025 FR-066): the node's own format
/// around a Parquet file, which other readers cannot open. Objects sealed before this name existed end in
/// [`OBJECT_SUFFIX`]; the manifest keeps each object's name, so reads and deletes take either.
pub const SEALED_OBJECT_SUFFIX: &str = ".parquet.sealed";

/// Whether `name` is the name of an archive object, in clear or sealed.
pub fn is_object(name: &str) -> bool {
    name.ends_with(OBJECT_SUFFIX) || name.ends_with(SEALED_OBJECT_SUFFIX)
}

/// The name of an object: `<prefix>/<cluster>/<collection>/<range>-<mark>-<sequence>.parquet`, or
/// `….parquet.sealed` when the object is `sealed`.
pub fn object_name(
    prefix: &str,
    cluster: &str,
    collection: u32,
    (range, mark, sequence): (u64, Hlc, u32),
    sealed: bool,
) -> String {
    let suffix = if sealed { SEALED_OBJECT_SUFFIX } else { OBJECT_SUFFIX };
    let path = format!(
        "{cluster}/{collection}/{range}-{}.{}-{sequence}{suffix}",
        mark.physical, mark.logical
    );
    match prefix.trim_end_matches('/') {
        "" => path,
        prefix => format!("{prefix}/{path}"),
    }
}

/// The objects of `listed` (name, time written in milliseconds) that no entry of `manifest` names and that were
/// written at least [`GARBAGE_AGE_MS`] before `now_ms`.
pub fn garbage(listed: &[(String, i64)], manifest: &ArchiveState, now_ms: i64) -> Vec<String> {
    listed
        .iter()
        .filter(|(name, written)| {
            now_ms - written >= GARBAGE_AGE_MS
                && !manifest.entries.values().any(|e| &e.object == name)
        })
        .map(|(name, _)| name.clone())
        .collect()
}
