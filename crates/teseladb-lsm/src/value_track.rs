//! Where the separated values of a core's newest flushed versions are (FR-052): the value file
//! and the block of each, by key, so that the block caches let go of a value's block once a
//! flush writes a newer version of its key.
//!
//! A value file holds one version in each data block (FR-034) and stays in the version while a
//! history file points to it, the whole history window. A document rewritten over and over
//! leaves a block for each of its versions there, and without this every one of them stayed in
//! the cache that long: 782 MiB of the 2,277 a node held live after the one-node load, for
//! 30 MiB of documents (002 run d33f).
//!
//! The track is what the flushes of this process wrote: after a restart it is empty, and so is
//! the cache. It holds up to [`MOST_KEYS`] keys and forgets the oldest past that, whose blocks
//! then stay in the cache until their file goes, as every block did before.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use teseladb_keys::Hlc;

/// The most keys a core tracks.
pub(crate) const MOST_KEYS: usize = 1 << 16;

/// A separated value in a level file: its value file, its block there and its version's mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) file: u64,
    pub(crate) block: u32,
    pub(crate) ts: Hlc,
}

/// The track of a core.
#[derive(Debug)]
pub(crate) struct ValueTrack {
    /// The separated values of each key that may still be the one a read of today wants: the
    /// newest value flushed and the intents over it.
    by_key: HashMap<Vec<u8>, Vec<Place>>,
    /// The keys in the order they joined, the oldest first; a key that left stays here until
    /// its turn comes.
    joined: VecDeque<Vec<u8>>,
    /// The blocks no read of today wants any more, until the caches are told.
    dropped: Vec<(u64, u32)>,
    most: usize,
}

impl Default for ValueTrack {
    fn default() -> ValueTrack {
        ValueTrack::holding(MOST_KEYS)
    }
}

/// The track a core shares with its flush jobs, which write their files away from the core. A flush job takes it
/// while it writes, and the core once after each flush, to take what the flush left to drop: no operation of a
/// client does. It is the one lock of this crate (`LOCK_FILES` of `scripts/check-deps.sh`).
#[derive(Clone, Debug, Default)]
pub(crate) struct SharedTrack(Arc<Mutex<ValueTrack>>);

impl SharedTrack {
    /// The track, for the one that holds it now. A job that panicked while it held it leaves the track as it
    /// was: what it tracks is advice for the caches.
    pub(crate) fn lock(&self) -> MutexGuard<'_, ValueTrack> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ValueTrack {
    /// A track of up to `most` keys.
    pub(crate) fn holding(most: usize) -> ValueTrack {
        ValueTrack { by_key: HashMap::new(), joined: VecDeque::new(), dropped: Vec::new(), most }
    }

    /// Whether it tracks no key: a flush then asks it nothing for the versions it writes.
    pub(crate) fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    /// A flush wrote a value or a deletion of `key` at `ts` in its level file: the values
    /// tracked under it are no longer what a read of today wants.
    pub(crate) fn newer(&mut self, key: &[u8], ts: Hlc) {
        let Some(places) = self.by_key.get_mut(key) else { return };
        places.retain(|p| {
            let stays = p.ts >= ts;
            if !stays {
                self.dropped.push((p.file, p.block));
            }
            stays
        });
        if places.is_empty() {
            self.by_key.remove(key);
        }
    }

    /// A flush or a compaction left the separated value of the version of `key` at `at.ts` in
    /// `at`. The same version tracked elsewhere, which a collection of its value file wrote
    /// again, leaves its old block.
    pub(crate) fn place(&mut self, key: &[u8], at: Place) {
        if let Some(places) = self.by_key.get_mut(key) {
            if let Some(old) = places.iter_mut().find(|p| p.ts == at.ts) {
                if (old.file, old.block) != (at.file, at.block) {
                    self.dropped.push((old.file, old.block));
                }
                *old = at;
            } else {
                places.push(at);
            }
            return;
        }
        while self.by_key.len() >= self.most {
            let Some(oldest) = self.joined.pop_front() else { break };
            self.by_key.remove(&oldest);
        }
        self.by_key.insert(key.to_vec(), vec![at]);
        self.joined.push_back(key.to_vec());
        // Keys that left on their own are passed over once they are most of the queue.
        if self.joined.len() > 2 * self.most.max(self.by_key.len()) {
            self.joined.retain(|k| self.by_key.contains_key(k));
        }
    }

    /// The blocks that stopped being wanted since the last call, as (value file, block).
    pub(crate) fn take_dropped(&mut self) -> Vec<(u64, u32)> {
        std::mem::take(&mut self.dropped)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn at(file: u64, block: u32, ts: u64) -> Place {
        Place { file, block, ts: Hlc { physical: ts, logical: 0 } }
    }

    fn mark(ts: u64) -> Hlc {
        Hlc { physical: ts, logical: 0 }
    }

    #[test]
    fn a_newer_version_drops_the_values_under_it_and_keeps_those_above() {
        let mut t = ValueTrack::default();
        assert!(t.is_empty());
        t.place(b"k", at(7, 0, 10));
        // An intent over it is tracked beside it.
        t.place(b"k", at(8, 3, 20));
        assert!(t.take_dropped().is_empty());
        // A version between the two drops the one under it alone.
        t.newer(b"k", mark(15));
        assert_eq!(t.take_dropped(), vec![(7, 0)]);
        t.newer(b"k", mark(30));
        assert_eq!(t.take_dropped(), vec![(8, 3)]);
        assert!(t.is_empty());
        // A key it does not track asks nothing of it.
        t.newer(b"other", mark(40));
        assert!(t.take_dropped().is_empty());
    }

    #[test]
    fn the_same_version_written_again_leaves_its_old_block() {
        let mut t = ValueTrack::default();
        t.place(b"k", at(7, 2, 10));
        t.place(b"k", at(9, 0, 10));
        assert_eq!(t.take_dropped(), vec![(7, 2)]);
        t.place(b"k", at(9, 0, 10));
        assert!(t.take_dropped().is_empty());
        t.newer(b"k", mark(11));
        assert_eq!(t.take_dropped(), vec![(9, 0)]);
    }

    #[test]
    fn past_its_most_keys_it_forgets_the_oldest_without_dropping_its_block() {
        let mut t = ValueTrack::holding(2);
        t.place(b"a", at(1, 0, 1));
        t.place(b"b", at(1, 1, 1));
        t.place(b"c", at(1, 2, 1));
        assert!(t.take_dropped().is_empty());
        // `a` was forgotten: a newer version of it drops nothing.
        t.newer(b"a", mark(5));
        assert!(t.take_dropped().is_empty());
        t.newer(b"b", mark(5));
        assert_eq!(t.take_dropped(), vec![(1, 1)]);
        // Keys that come and go do not grow what it keeps.
        for i in 0..100u32 {
            let key = i.to_be_bytes();
            t.place(&key, at(2, i, 1));
            t.newer(&key, mark(2));
        }
        assert!(t.joined.len() <= 8, "{} keys queued", t.joined.len());
    }
}
