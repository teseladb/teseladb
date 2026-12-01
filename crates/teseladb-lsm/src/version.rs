//! Versions and views (FR-017).
//!
//! A version is the set of memtables and files at one moment: the active memtable first, then
//! the frozen ones from the newest, then level 0 from the newest file and the deeper levels, each
//! sorted by key without overlaps. A [`View`] holds a version with a reference count; a file
//! leaves the disk only when no version holds it any more.
//!
//! The order of the sources is the order of precedence when two of them have the same internal
//! key (a version applied again after a restart, or a `Retract` over its intent): the earlier
//! source wins. Data only moves down, and level 0 always goes to level 1 whole, so an older copy
//! is never above a newer one.

use std::sync::Arc;

use teseladb_keys::Hlc;

use crate::memtable::Memtable;
use crate::sst::reader::Table;

/// Memtables and files at one moment.
#[derive(Debug)]
pub(crate) struct Version {
    /// The active memtable, then the frozen ones from the newest.
    pub(crate) memtables: Vec<Arc<Memtable>>,
    /// Level 0 from the newest file, then levels 1 and down sorted by key.
    pub(crate) levels: Vec<Vec<Arc<Table>>>,
    /// What its files answer, kept from the first time each is asked.
    kept: Kept,
}

/// The answers about a version's files that its LSM asks at every step without a job, kept from
/// the first time: a version's files do not change once the LSM takes it, and walking every
/// file's value files again for each was 1.6 % of a node's CPU (one-node load, profile n2bp).
#[derive(Debug, Default)]
struct Kept {
    sparse: std::sync::OnceLock<Vec<u64>>,
    files_bytes: std::sync::OnceLock<u64>,
}

#[cfg(test)]
thread_local! {
    /// The times this thread walked a version's files for [`Version::sparse_values`].
    static SPARSE_WALKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl Version {
    /// An empty version with `levels` levels below level 0.
    pub(crate) fn empty(levels: usize) -> Version {
        Version {
            memtables: vec![Arc::new(Memtable::default())],
            levels: vec![Vec::new(); levels + 1],
            kept: Kept::default(),
        }
    }

    /// Every file in order of precedence.
    pub(crate) fn tables(&self) -> impl Iterator<Item = &Arc<Table>> {
        self.levels.iter().flatten()
    }

    /// Up to `pieces - 1` logical keys inside `(start, end)`, in order, that cut the interval into
    /// pieces of about as many data blocks of the file that has the most of them there (012
    /// FR-039): where a scan of the interval may be shared among several readers. None when
    /// that file has fewer blocks there than pieces. A cut is the first key after the last one
    /// of a block, so every version of a key stays in one piece.
    /// The bytes of the data blocks of every file that may hold a version of a logical key in
    /// `[start, end)`: what a read of the interval may have to read (025 FR-045).
    pub(crate) fn bytes_over(&self, start: &[u8], end: &[u8]) -> u64 {
        self.tables().map(|t| t.bytes_over(start, end)).sum()
    }

    pub(crate) fn cuts(&self, start: &[u8], end: &[u8], pieces: usize) -> Vec<Vec<u8>> {
        self.cuts_of(start, end, pieces, false)
    }

    /// [`Version::cuts`], except that when the widest file has fewer blocks in the interval than `pieces` (the
    /// interval's bytes spread over many files, as a load of small flushes leaves them) it is cut at each of its
    /// blocks: as many pieces as that file can give, not one (025 FR-045, the pieces of a SQL fragment).
    pub(crate) fn cuts_at_most(&self, start: &[u8], end: &[u8], pieces: usize) -> Vec<Vec<u8>> {
        self.cuts_of(start, end, pieces, true)
    }

    fn cuts_of(&self, start: &[u8], end: &[u8], pieces: usize, at_most: bool) -> Vec<Vec<u8>> {
        // The file with the most blocks in the interval sets the cuts.
        let widest =
            self.tables().map(|t| (t.blocks_over(start, end), t)).max_by_key(|(b, _)| b.len());
        let Some((blocks, t)) = widest else { return Vec::new() };
        let pieces = if at_most { pieces.min(blocks.len()) } else { pieces };
        if pieces < 2 || blocks.len() < pieces {
            return Vec::new();
        }
        let mut cuts: Vec<Vec<u8>> = Vec::with_capacity(pieces - 1);
        for i in 1..pieces {
            let last = t.block_span(blocks.start + i * blocks.len() / pieces).0;
            let cut = [last, &[0]].concat();
            let inside = start < cut.as_slice() && cut.as_slice() < end;
            if inside && cuts.last().is_none_or(|c| *c < cut) {
                cuts.push(cut);
            }
        }
        cuts
    }

    /// Every file with its history file right after it (FR-031), in order of precedence: what a
    /// read of every version, a compaction or a count of bytes walks.
    pub(crate) fn files(&self) -> impl Iterator<Item = &Arc<Table>> {
        self.tables().flat_map(with_history)
    }

    /// The files a read at mark `read` looks at, in order of precedence: every file, and the
    /// history file of those whose highest mark is above the read's (FR-031). At or above that
    /// mark the read sees, of each key with versions in the history file, the value or the
    /// deletion its file has of it, or something newer, and none of the older ones.
    pub(crate) fn files_at(&self, read: Hlc) -> impl Iterator<Item = &Arc<Table>> {
        self.tables().flat_map(move |t| with_history_at(t, read))
    }

    /// The files that may hold versions of `key`, in order of precedence: every file of level 0
    /// whose keys cover it, then in each deeper level the file whose keys cover it, found by a
    /// binary search (a compaction cuts files only between keys; were a key's versions in two,
    /// both would come). A point read
    /// looking at every file of a large LSM spent its time comparing keys (H-051 of the native
    /// tests).
    pub(crate) fn tables_for<'a>(&'a self, key: &'a [u8]) -> impl Iterator<Item = &'a Arc<Table>> {
        let covers =
            move |t: &&Arc<Table>| t.props.lo.as_slice() <= key && key <= t.props.hi.as_slice();
        let level0 = self.levels.first().into_iter().flatten().filter(covers);
        let deeper = self.levels.iter().skip(1).flat_map(move |level| {
            let first = level.partition_point(|t| t.props.hi.as_slice() < key);
            level[first..].iter().take_while(move |t| t.props.lo.as_slice() <= key)
        });
        level0.chain(deeper)
    }

    /// The value files the files point to, by number, each once (FR-034).
    pub(crate) fn value_files(&self) -> std::collections::BTreeMap<u64, Arc<Table>> {
        self.files().flat_map(|f| f.values.iter()).map(|v| (v.number, v.clone())).collect()
    }

    /// The bytes of each value file that the references of the files keep alive (FR-034).
    pub(crate) fn live_values(&self) -> std::collections::BTreeMap<u64, u64> {
        let mut live = std::collections::BTreeMap::new();
        for f in self.files() {
            for (v, bytes) in f.values.iter().zip(&f.props.values) {
                *live.entry(v.number).or_insert(0) += bytes;
            }
        }
        live
    }

    /// The value files whose live bytes are under half of their values, by number (FR-034).
    /// Asked of a version whose files are all in place: the answer is kept.
    pub(crate) fn sparse_values(&self) -> &[u64] {
        self.kept.sparse.get_or_init(|| {
            #[cfg(test)]
            SPARSE_WALKS.with(|n| n.set(n.get() + 1));
            let live = self.live_values();
            let sparse =
                |f: &&Arc<Table>| 2 * live.get(&f.number).copied().unwrap_or(0) < f.data_bytes();
            self.value_files().values().filter(sparse).map(|f| f.number).collect()
        })
    }

    /// Bytes of every file, the value files included (FR-034). Asked of a version whose files
    /// are all in place: the answer is kept.
    pub(crate) fn files_bytes(&self) -> u64 {
        *self.kept.files_bytes.get_or_init(|| {
            let values: u64 = self.value_files().values().map(|v| v.size).sum();
            self.levels.iter().flatten().map(|t| t.bytes()).sum::<u64>() + values
        })
    }

    /// Files of `level` that touch `[lo, hi]`.
    pub(crate) fn overlapping(&self, level: usize, lo: &[u8], hi: &[u8]) -> Vec<Arc<Table>> {
        self.levels[level]
            .iter()
            .filter(|t| t.props.lo.as_slice() <= hi && lo <= t.props.hi.as_slice())
            .cloned()
            .collect()
    }

    /// A copy with the same memtables and files, for the next version: what this one answered
    /// about its files is not the copy's.
    pub(crate) fn clone_shallow(&self) -> Version {
        Version {
            memtables: self.memtables.clone(),
            levels: self.levels.clone(),
            kept: Kept::default(),
        }
    }
}

/// A file and its history file.
fn with_history(t: &Arc<Table>) -> impl Iterator<Item = &Arc<Table>> {
    std::iter::once(t).chain(t.history.as_ref())
}

/// A file and, for a read at `read` below its highest mark, its history file.
fn with_history_at(t: &Arc<Table>, read: Hlc) -> impl Iterator<Item = &Arc<Table>> {
    std::iter::once(t).chain(t.history.as_ref().filter(|_| read < t.props.max_ts))
}

/// A fixed view for reads: what was there when it was taken stays readable while it lives.
#[derive(Clone, Debug)]
pub struct View {
    pub(crate) version: Arc<Version>,
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn what_a_version_s_files_answer_is_asked_of_them_once() {
        // The LSM asks at every step without a job; the copy for the next version asks again.
        let v = Version::empty(6);
        let before = SPARSE_WALKS.with(std::cell::Cell::get);
        assert!(v.sparse_values().is_empty() && v.sparse_values().is_empty());
        assert_eq!((v.files_bytes(), v.files_bytes()), (0, 0));
        assert_eq!(SPARSE_WALKS.with(std::cell::Cell::get), before + 1);
        let next = v.clone_shallow();
        assert!(next.sparse_values().is_empty());
        assert_eq!(SPARSE_WALKS.with(std::cell::Cell::get), before + 2);
    }

    #[test]
    fn an_empty_version_has_one_memtable_and_no_files() {
        let v = Version::empty(6);
        assert_eq!(v.memtables.len(), 1);
        assert_eq!(v.levels.len(), 7);
        assert_eq!(v.tables().count(), 0);
        assert!(v.overlapping(1, b"a", b"z").is_empty());
        let c = v.clone_shallow();
        assert!(Arc::ptr_eq(&c.memtables[0], &v.memtables[0]));
    }
}
