//! The queue of documents waiting for their vectors, rebuilt from the embedding mark (026 FR-069).
//!
//! The leader of a range keeps, for each search index of levels 2 and 3, the committed versions
//! whose derived write it has not proposed yet, in the order of their commit marks
//! (`contracts/derived-writes.md`). A version stays in the queue when another replaces it, since
//! it needs its own vector. Every queue of a core shares one cap of bytes, `--embed-queue-bytes`:
//! a queue that would pass it stops taking versions and refuses every later one, so that nothing
//! is taken out of order, and once there is room again [`EmbedQueue::resume`] gives the mark of
//! the last version it took, past which the leader reads the committed versions again from the
//! range. Nothing of the queue survives a restart: it opens again at the embedding mark the range
//! keeps. Losing the leadership closes it, with what was in flight.

use std::collections::{BTreeMap, VecDeque};

pub use teseladb_keys::Hlc;

/// Bytes a version counts in the queue besides its document's key and its text: its entry.
pub const ITEM_OVERHEAD: usize = 64;

/// The queue of one search index in one range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QueueId {
    /// The search index.
    pub index: u64,
    /// The range.
    pub range: u64,
}

/// A committed version waiting for its vectors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// The document's key.
    pub document: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// The text to embed.
    pub text: Vec<u8>,
}

impl Pending {
    fn bytes(&self) -> usize {
        self.document.len() + self.text.len() + ITEM_OVERHEAD
    }
}

/// What [`EmbedQueue::offer`] did with a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// It waits in the queue.
    Taken,
    /// It is at or below the last version the queue took: already there, or past.
    Seen,
    /// It does not fit, or the queue already stopped: the leader stops reading the log for this
    /// queue until [`EmbedQueue::resume`] gives a mark.
    Full,
    /// The queue is not open: the node is not the range's leader, or the index is gone.
    Closed,
}

#[derive(Debug)]
struct Queue {
    /// Versions waiting, in commit order.
    waiting: VecDeque<Pending>,
    /// Versions taken for a request, by document and version, with their bytes.
    in_flight: BTreeMap<(Vec<u8>, Hlc), usize>,
    /// The mark of the last version the queue took: the embedding mark when it opened.
    read_to: Hlc,
    /// The document of the last version the queue took at `read_to`: one entry writes several documents at one
    /// mark, each a version of its own, offered in key order. `None` when the queue opened at `read_to`, whose
    /// versions are all embedded.
    read_doc: Option<Vec<u8>>,
    /// It refused a version for lack of room, and takes none until it resumes.
    stopped: bool,
}

/// The queues of a core, under one cap of bytes.
#[derive(Debug)]
pub struct EmbedQueue {
    cap: usize,
    used: usize,
    queues: BTreeMap<QueueId, Queue>,
}

impl EmbedQueue {
    /// Empty queues under `cap` bytes, `--embed-queue-bytes`.
    #[must_use]
    pub fn new(cap: usize) -> EmbedQueue {
        EmbedQueue { cap, used: 0, queues: BTreeMap::new() }
    }

    /// Bytes the core's queues hold, the versions in flight included.
    #[must_use]
    pub fn used(&self) -> usize {
        self.used
    }

    /// Opens queue `id` at the embedding `mark` of its range: when the node becomes the range's
    /// leader, and after a restart. A queue already open starts over.
    pub fn open(&mut self, id: QueueId, mark: Hlc) {
        self.close(id);
        let queue = Queue {
            waiting: VecDeque::new(),
            in_flight: BTreeMap::new(),
            read_to: mark,
            read_doc: None,
            stopped: false,
        };
        self.queues.insert(id, queue);
    }

    /// Closes queue `id` with what was in flight: the node lost the range's leadership.
    pub fn close(&mut self, id: QueueId) {
        if let Some(q) = self.queues.remove(&id) {
            let held: usize = q.waiting.iter().map(Pending::bytes).sum::<usize>()
                + q.in_flight.values().sum::<usize>();
            self.used -= held;
        }
    }

    /// Closes the queues of `index` in every range: the index was dropped.
    pub fn drop_index(&mut self, index: u64) {
        let ids: Vec<QueueId> =
            self.queues.keys().filter(|id| id.index == index).copied().collect();
        for id in ids {
            self.close(id);
        }
    }

    /// Offers the next committed version of queue `id`, in commit order, and the documents of one
    /// mark in key order. A version bigger than the cap goes in when every queue of the core is
    /// empty.
    pub fn offer(&mut self, id: QueueId, pending: Pending) -> Offer {
        let (used, cap) = (self.used, self.cap);
        let Some(q) = self.queues.get_mut(&id) else {
            return Offer::Closed;
        };
        let seen = match &q.read_doc {
            _ if pending.version < q.read_to => true,
            Some(doc) if pending.version == q.read_to => pending.document <= *doc,
            None => pending.version == q.read_to,
            Some(_) => false,
        };
        if seen {
            return Offer::Seen;
        }
        let bytes = pending.bytes();
        if q.stopped || (used > 0 && used + bytes > cap) {
            q.stopped = true;
            return Offer::Full;
        }
        q.read_to = pending.version;
        q.read_doc = Some(pending.document.clone());
        q.waiting.push_back(pending);
        self.used += bytes;
        Offer::Taken
    }

    /// Takes up to `n` versions of queue `id` for a request, in commit order: they keep their
    /// bytes until [`EmbedQueue::done`].
    pub fn take(&mut self, id: QueueId, n: usize) -> Vec<Pending> {
        let Some(q) = self.queues.get_mut(&id) else {
            return Vec::new();
        };
        let count = n.min(q.waiting.len());
        let out: Vec<Pending> = q.waiting.drain(..count).collect();
        for p in &out {
            q.in_flight.insert((p.document.clone(), p.version), p.bytes());
        }
        out
    }

    /// Version `pending`, in flight, is asked for again: it goes back to the head of its queue
    /// with its bytes, before the versions after it. One not in flight changes nothing.
    pub fn retry(&mut self, id: QueueId, pending: Pending) {
        let Some(q) = self.queues.get_mut(&id) else {
            return;
        };
        let key = (pending.document.clone(), pending.version);
        if q.in_flight.remove(&key).is_some() {
            q.waiting.push_front(pending);
        }
    }

    /// The derived write of version `version` of `document` was proposed: its bytes go. An
    /// answer for a closed queue, or for a version not in flight, changes nothing.
    pub fn done(&mut self, id: QueueId, document: &[u8], version: Hlc) {
        let Some(q) = self.queues.get_mut(&id) else {
            return;
        };
        if let Some(bytes) = q.in_flight.remove(&(document.to_vec(), version)) {
            self.used -= bytes;
        }
    }

    /// For a queue that stopped, once the core's queues have room again: the mark of the last
    /// version it took, from which the leader reads the committed versions of the range again: the
    /// documents at that mark it did not take yet are offered again, those it took are seen.
    /// `None` while there is no room, or if the queue did not stop.
    pub fn resume(&mut self, id: QueueId) -> Option<Hlc> {
        if self.used >= self.cap {
            return None;
        }
        let q = self.queues.get_mut(&id).filter(|q| q.stopped)?;
        q.stopped = false;
        Some(q.read_to)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
