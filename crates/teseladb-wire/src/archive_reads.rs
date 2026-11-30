//! The reads of a collection whose archive rule released windows of its documents to files (025 FR-063, FR-064,
//! T157, `contracts/archive.md`).
//!
//! Once a range released a window, its local copies of the window's documents go away with the next compactions;
//! the documents live on in the files the manifest names. A read at a mark takes, for each released entry whose
//! rows were read at or below that mark, the file's documents instead of the local ones: a local document whose
//! key is in the entry's span and whose rule field lies in the entry's window is hidden (it is the same document
//! as the file's, frozen since the `Freeze` that came before the file was read), and the file's rows of the read's
//! keys are merged in, in key order. A read at the latest mark takes every released entry.
//!
//! - [`Released`]: what a read needs of a collection's manifest: the rule's field, whether its documents are
//!   the buckets of a time series, and the released entries.
//! - [`scan`]: a scan of `[start, end)` in either direction, up to a limit, over the local reads and the files
//!   of an [`ArchiveSides`].
//! - [`point`]: a read of one key: the local document first, then the files that may hold it.
//!
//! A collection without released entries never gets here: the backends ask for a [`Released`] only when the
//! catalogue has one (one flag read for every other collection).

use teseladb_hlc::Hlc;
use teseladb_meta::archive::ArchiveState;
use teseladb_meta::catalog::CollectionEntry;
use teseladb_range::archive::{Span, date_of};

use teseladb_meta::collection_types::CollectionKind;

use crate::commands::kinds::kind_of;
use crate::error::{CommandError, DATA_CORRUPTION_DETECTED, HOST_UNREACHABLE};

/// Rows of a read: `(key, value)` in the read's order.
pub type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// The rows of a file, in key order, shared by the reads that take them.
pub type FileRows = std::sync::Arc<Rows>;

/// A released entry of the manifest, as a read takes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleasedFile {
    /// The object's name in the store.
    pub object: String,
    /// The keys it covers, `[start, end)`; an empty end is no end.
    pub span: Span,
    /// The window of dates of the rule's field it holds, `[low, high)`.
    pub window: (i64, i64),
    /// The committed mark its rows were read at: a read at or above it takes the file.
    pub mark: Hlc,
}

/// What a read of a collection needs of its manifest's released entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Released {
    /// The rule's date field (a dotted path; the `timeField` of a time series).
    pub field: String,
    /// The documents are the buckets of a time series: a bucket is in a window when all its measurements are.
    pub bucketed: bool,
    /// The released entries.
    pub files: Vec<ReleasedFile>,
}

fn inside(span: &Span, key: &[u8]) -> bool {
    span.0.as_slice() <= key && (span.1.is_empty() || key < span.1.as_slice())
}

fn overlaps(span: &Span, (start, end): (&[u8], &[u8])) -> bool {
    (span.1.is_empty() || start < span.1.as_slice()) && span.0.as_slice() < end
}

impl Released {
    /// The released entries of `state`, `None` when it has none.
    #[must_use]
    pub fn of(state: &ArchiveState, bucketed: bool) -> Option<Released> {
        let files: Vec<ReleasedFile> = state
            .entries
            .values()
            .filter(|e| e.released)
            .map(|e| ReleasedFile {
                object: e.object.clone(),
                span: e.span.clone(),
                window: e.window,
                mark: e.mark,
            })
            .collect();
        (!files.is_empty()).then(|| Released { field: state.field.clone(), bucketed, files })
    }

    /// [`Released::of`] for collection `coll`, whose kind says whether its documents are buckets.
    ///
    /// # Errors
    ///
    /// The collection's options do not read.
    pub fn of_collection(
        state: &ArchiveState,
        coll: &CollectionEntry,
    ) -> Result<Option<Released>, CommandError> {
        let bucketed = matches!(kind_of(coll)?, CollectionKind::TimeSeries(_));
        Ok(Released::of(state, bucketed))
    }

    /// The released entries of the collection whose documents hold `key`, as `catalog` has them; `None` for a key
    /// outside the documents of a collection, or of one without released entries.
    ///
    /// # Errors
    ///
    /// The collection's options do not read.
    pub fn of_key(
        catalog: &teseladb_meta::catalog::Catalog,
        key: &[u8],
    ) -> Result<Option<Released>, CommandError> {
        if !teseladb_keys::space::in_documents(key) {
            return Ok(None);
        }
        let Some(number) = teseladb_keys::space::collection_id_of(key) else { return Ok(None) };
        let Some((_, coll)) = catalog.by_number(number) else { return Ok(None) };
        match catalog.archive_of(coll.id) {
            Some(state) if state.has_released() => Released::of_collection(state, coll),
            Some(_) | None => Ok(None),
        }
    }

    /// The entries a read at `read` takes (`None`: the latest mark, which takes them all).
    pub fn visible(&self, read: Option<Hlc>) -> impl Iterator<Item = &ReleasedFile> {
        self.files.iter().filter(move |f| read.is_none_or(|r| f.mark <= r))
    }

    /// Whether the stored document `doc` lies in `window`, as the archive job chose what went into a file.
    #[must_use]
    pub fn holds(&self, doc: &[u8], window: (i64, i64)) -> bool {
        let Ok(raw) = teseladb_keys::stored::raw(doc) else { return false };
        let within = |at: i64| window.0 <= at && at < window.1;
        if self.bucketed {
            let min = date_of(raw, &format!("control.min.{}", self.field));
            let max = date_of(raw, &format!("control.max.{}", self.field));
            return matches!((min, max), (Some(min), Some(max)) if within(min) && within(max));
        }
        date_of(raw, &self.field).is_some_and(within)
    }

    /// Whether a read at `read` hides the local document `doc` at `key`: a file it takes holds it.
    #[must_use]
    pub fn hides(&self, key: &[u8], doc: &[u8], read: Option<Hlc>) -> bool {
        self.visible(read).any(|f| inside(&f.span, key) && self.holds(doc, f.window))
    }

    /// Whether a read at `read` of `[start, end)` takes any file.
    #[must_use]
    pub fn touches(&self, (start, end): (&[u8], &[u8]), read: Option<Hlc>) -> bool {
        self.visible(read).any(|f| overlaps(&f.span, (start, end)))
    }
}

/// The two sides of a read of a collection with released windows.
pub trait ArchiveSides {
    /// The local stored documents of `[start, end)`, at most `limit`, in key order or from the last key down.
    ///
    /// # Errors
    ///
    /// As the backend's scan.
    fn local(
        &mut self,
        span: (&[u8], &[u8]),
        limit: usize,
        backward: bool,
    ) -> Result<Rows, CommandError>;

    /// The rows of `file` in key order.
    ///
    /// # Errors
    ///
    /// [`unreachable_store`] when the store does not answer, [`damaged_file`] when the object does not read.
    fn file_rows(&mut self, file: &ReleasedFile) -> Result<FileRows, CommandError>;
}

/// The retryable error of a read that needs a file the store does not give (FR-063): `HostUnreachable`, which
/// drivers retry, with what failed and never a credential.
#[must_use]
pub fn unreachable_store(object: &str, why: &str) -> CommandError {
    CommandError::new(
        HOST_UNREACHABLE,
        format!("the archive store did not give the file {object}: {why}"),
    )
}

/// The error of a read whose file does not read: `DataCorruptionDetected`.
#[must_use]
pub fn damaged_file(object: &str, why: &str) -> CommandError {
    CommandError::new(
        DATA_CORRUPTION_DETECTED,
        format!("the archive file {object} is damaged: {why}"),
    )
}

/// The key right after `key`.
fn after(key: &[u8]) -> Vec<u8> {
    let mut next = Vec::with_capacity(key.len() + 1);
    next.extend_from_slice(key);
    next.push(0);
    next
}

/// The rows of the files a read at `read` takes in `[start, end)`, in key order, each key once.
fn file_part(
    sides: &mut dyn ArchiveSides,
    released: &Released,
    read: Option<Hlc>,
    (start, end): (&[u8], &[u8]),
) -> Result<Rows, CommandError> {
    let mut out: Rows = Vec::new();
    let files: Vec<&ReleasedFile> =
        released.visible(read).filter(|f| overlaps(&f.span, (start, end))).collect();
    for file in files {
        let rows = sides.file_rows(file)?;
        let from = rows.partition_point(|(k, _)| k.as_slice() < start);
        let part = rows[from..]
            .iter()
            .take_while(|(k, _)| k.as_slice() < end)
            .filter(|(k, _)| inside(&file.span, k));
        out.extend(part.cloned());
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

/// Merges `local` and `files`, both in the read's order, into `out`; a key in both is the local one.
fn merge_into(out: &mut Rows, local: Rows, files: Rows, backward: bool) {
    let mut files = files.into_iter().peekable();
    for row in local {
        while let Some(f) = files.next_if(|f| if backward { f.0 > row.0 } else { f.0 < row.0 }) {
            out.push(f);
        }
        files.next_if(|f| f.0 == row.0);
        out.push(row);
    }
    out.extend(files);
}

/// A scan at `read` of `[start, end)`, at most `limit` rows in key order (or from the last key down with
/// `backward`): the local documents the files do not hold, and the files' documents, merged.
///
/// The local side is read a part at a time: what a part gives decides how far its keys are complete, and the
/// files' rows up to there join it, until the limit is reached or the local side ends.
///
/// # Errors
///
/// The local read's errors, and the files' ([`ArchiveSides::file_rows`]).
pub fn scan(
    sides: &mut dyn ArchiveSides,
    released: &Released,
    read: Option<Hlc>,
    (start, end, limit): (&[u8], &[u8], usize),
    backward: bool,
) -> Result<Rows, CommandError> {
    if !released.touches((start, end), read) {
        return sides.local((start, end), limit, backward);
    }
    // A scan of one key (a read by `_id`) is a point read: the files only without a local document.
    if limit > 0 && end.len() == start.len() + 1 && end.starts_with(start) && end.ends_with(&[0]) {
        let found = point(sides, released, read, start)?;
        return Ok(found.map(|doc| (start.to_vec(), doc)).into_iter().collect());
    }
    let mut out: Rows = Vec::new();
    let (mut low, mut high) = (start.to_vec(), end.to_vec());
    while limit > 0 && low < high {
        let part = sides.local((&low, &high), limit, backward)?;
        let ended = part.len() < limit;
        // The keys the part is complete for: all that is left once it ended, else up to its last key.
        let (from, to) = match (ended, backward, part.last()) {
            (false, false, Some((k, _))) => (low.clone(), after(k)),
            (false, true, Some((k, _))) => (k.clone(), high.clone()),
            _ => (low.clone(), high.clone()),
        };
        let mut files = file_part(sides, released, read, (&from, &to))?;
        if backward {
            files.reverse();
        }
        let kept: Rows = part.into_iter().filter(|(k, d)| !released.hides(k, d, read)).collect();
        merge_into(&mut out, kept, files, backward);
        if ended || out.len() >= limit {
            break;
        }
        (low, high) = match backward {
            false => (to, high),
            true => (low, from),
        };
    }
    out.truncate(limit);
    Ok(out)
}

/// A read at `read` of the document at `key`: the local one when the files do not hold it, else the one of the
/// files that hold it, the first file read only when the local side has none.
///
/// # Errors
///
/// As [`scan`].
pub fn point(
    sides: &mut dyn ArchiveSides,
    released: &Released,
    read: Option<Hlc>,
    key: &[u8],
) -> Result<Option<Vec<u8>>, CommandError> {
    let end = after(key);
    let local = sides.local((key, &end), 1, false)?.pop();
    if let Some((k, doc)) = local
        && !released.hides(&k, &doc, read)
    {
        return Ok(Some(doc));
    }
    let files: Vec<&ReleasedFile> =
        released.visible(read).filter(|f| inside(&f.span, key)).collect();
    for file in files {
        let rows = sides.file_rows(file)?;
        if let Ok(at) = rows.binary_search_by(|(k, _)| k.as_slice().cmp(key)) {
            return Ok(Some(rows[at].1.clone()));
        }
    }
    Ok(None)
}
