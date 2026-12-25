//! The size of an interval of keys and the key that halves it, from the memtables and the files'
//! block indexes without reading a data block (007 FR-005): a range decides whether to split, and
//! where, from this. Every version counts, so the bytes are those the interval takes on disk with
//! its retained versions; a block counts whole for the key that closes it. The values a file keeps
//! in value files (FR-034) count with its blocks, shared among them by their bytes.

use teseladb_keys::VERSION_LEN;

use crate::lsm::Lsm;
use crate::memtable::version_bytes;

/// What an interval of keys takes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntervalSize {
    /// Bytes of its versions in the memtables and of its blocks in the files.
    pub bytes: u64,
    /// The logical key that leaves about half of those bytes on each side, strictly inside the
    /// interval (`None`: every byte is on one key, or the interval is empty). Cutting there keeps
    /// every version of a key on the same side.
    pub cut: Option<Vec<u8>>,
}

fn logical(ikey: &[u8]) -> &[u8] {
    &ikey[..ikey.len().saturating_sub(VERSION_LEN)]
}

impl Lsm {
    /// A bound, never below [`Lsm::interval_size`]'s bytes, of what `[start, end)` takes: every
    /// memtable whole and every block of the files that overlap the interval, without walking a
    /// memtable nor gathering keys. A range checks its size against it every second and walks its
    /// keys only when it could be past a limit: with a full memtable the walk took about 45 ms of
    /// the core's thread, and every write of the core waited for it (H-049 of the native tests).
    #[must_use]
    pub fn interval_size_bound(&self, start: &[u8], end: &[u8]) -> u64 {
        let memtables: u64 = self.version.memtables.iter().map(|m| m.bytes()).sum();
        let files: u64 = self
            .version
            .files()
            .filter(|t| t.props.hi.as_slice() >= start && t.props.lo.as_slice() < end)
            .map(|t| t.bytes_with_values())
            .sum();
        memtables + files
    }

    /// About what `[start, end)` takes before it is compressed, for a statement that is being planned: the blocks of the
    /// files and some of the versions of the memtables, without what a memtable adds to each. It is to know what part of an
    /// interval another one is, whatever each has in files and in memory: how much it takes on the disk is
    /// [`Lsm::interval_size`].
    #[must_use]
    pub fn interval_about(&self, start: &[u8], end: &[u8]) -> u64 {
        let block = self.cfg.block_bytes as u64;
        let memtables: u64 = self.version.memtables.iter().map(|m| m.weigh(start, end)).sum();
        let files = self
            .version
            .files()
            .filter(|t| t.props.hi.as_slice() >= start && t.props.lo.as_slice() < end);
        memtables + files.map(|t| t.bytes_within(start, end, block)).sum::<u64>()
    }

    /// The logical keys strictly inside `[start, end)` where a block of a file ends, in order and once each: they cut the
    /// interval in one piece more than they are, each with about the rows of a block, without reading any. The memtables
    /// are not looked at: what they hold falls in the pieces of the files, or in the only one there is without them.
    #[must_use]
    pub fn block_cuts(&self, start: &[u8], end: &[u8]) -> Vec<Vec<u8>> {
        let mut cuts: Vec<&[u8]> = self
            .version
            .files()
            .filter(|t| t.props.hi.as_slice() >= start && t.props.lo.as_slice() < end)
            .flat_map(|t| t.index_entries().map(|(last, _)| logical(last)))
            .filter(|k| start < *k && *k < end)
            .collect();
        cuts.sort_unstable();
        cuts.dedup();
        cuts.into_iter().map(<[u8]>::to_vec).collect()
    }

    /// The size of `[start, end)` and the key that halves it.
    pub fn interval_size(&self, start: &[u8], end: &[u8]) -> IntervalSize {
        let inside = |k: &[u8]| start <= k && k < end;
        let mut pieces: Vec<(Vec<u8>, u64)> = Vec::new();
        let probe = [start, &[0; VERSION_LEN][..]].concat();
        for m in &self.version.memtables {
            let mut at = m.seek(&probe);
            while let Some((pos, key, slot)) = at {
                let k = logical(key);
                if k >= end {
                    break;
                }
                pieces.push((k.to_vec(), version_bytes(key.len(), slot.value.len())));
                at = m.next_after(pos, key);
            }
        }
        for t in self.version.files() {
            if t.props.hi.as_slice() < start || t.props.lo.as_slice() >= end {
                continue;
            }
            for (last, len) in t.index_entries_with_values() {
                let k = logical(last);
                if inside(k) {
                    pieces.push((k.to_vec(), len));
                }
            }
        }
        pieces.sort_unstable();
        let bytes: u64 = pieces.iter().map(|(_, b)| b).sum();
        let mut acc = 0;
        let mut cut = None;
        let first = pieces.first().map(|(k, _)| k.clone());
        for (k, b) in &pieces {
            if acc * 2 >= bytes && k.as_slice() > start && Some(k) != first.as_ref() {
                cut = Some(k.clone());
                break;
            }
            acc += b;
        }
        IntervalSize { bytes, cut }
    }
}
