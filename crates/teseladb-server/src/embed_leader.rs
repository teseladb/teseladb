//! The embedding leader of a range (026 FR-065, FR-067, FR-068, FR-069,
//! `contracts/derived-writes.md`): the node that leads a range keeps, for each search index of
//! levels 2 and 3, the committed versions without vectors in the order of their commit marks, asks
//! the provider for their vectors in batches and proposes the `DerivedWrite` orders of each
//! version, also of a version another one replaced.
//!
//! [`EmbedLeader`] holds the state and makes the orders; [`embed_batch`] asks the provider through
//! [`crate::embed_outbound`], and [`deliver`] hands the vectors of the orders the range applied to
//! the vector indexer. A version gives one passage per text: its ordinal 0, its bytes the whole
//! text. A text the provider rejects gives a «no vector» order with [`Reason::Rejected`], a
//! replaced version whose successor is already under the range's GC threshold gets one with
//! [`Reason::Replaced`] and a deletion or a version without text one with [`Reason::Deleted`],
//! both without asking for anything. The first order of a version carries the bytes of the
//! derived writes of the version it replaces, which the caller reads off the apply path (026
//! FR-066). Taking the leadership ([`EmbedLeader::assume`])
//! rebuilds the queue from the embedding mark, with the next ordinal of a version halfway, and
//! losing it ([`EmbedLeader::lose`]) drops what was in flight: an answer that comes after makes no
//! order. The key of a request is opened by the caller's `open_key` just before the request and
//! never logged.

use std::collections::BTreeMap;

use teseladb_embed::derived::{
    Content, DerivedError, DerivedWrite, Header, Passage, Reason, cut_version, digest,
};
use teseladb_embed::provider::{
    ClientConfig, IndexError, Job, KeyChoice, Mode, Outcome, TextResult,
};
use teseladb_embed::queue::{EmbedQueue, Offer, Pending, QueueId};
use teseladb_keys::Hlc;
use teseladb_range::sm::{Delivered, Delivery, DerivedReadError, RangeSm};
use teseladb_search::vector_indexer::{
    DerivedContent, DerivedVectors, PassageVector, VectorIndexer,
};

use crate::embed_outbound::{ProviderOutbound, Target};

/// The index's definition as the leader's orders carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// The version of its definition.
    pub definition: u64,
    /// The dimensions of its vectors.
    pub dims: usize,
}

/// A committed version of a document of the index's collection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    /// The document's key.
    pub document: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// The text to embed; `None` for a deletion or a version without text in the index's fields,
    /// which gets a «no vector» order of reason 5.
    pub text: Option<String>,
    /// The version that replaced it, if one did.
    pub successor: Option<Hlc>,
    /// The next ordinal the range waits for: above 0 for a version halfway.
    pub next: u32,
    /// The bytes the derived writes of the version it replaces take, as the caller read them:
    /// the first order of the version carries them (026 FR-066).
    pub retired: u64,
}

/// What the leader knows of a version in its queue besides its text.
#[derive(Clone, Copy, Debug)]
struct Known {
    successor: Option<Hlc>,
    next: u32,
    has_text: bool,
    retired: u64,
}

impl Known {
    /// The retired bytes the next order of the version carries: none once its first applied.
    fn retired_now(self) -> u64 {
        if self.next == 0 { self.retired } else { 0 }
    }
}

/// The leader's state of one queue.
#[derive(Debug)]
struct Led {
    shape: Shape,
    /// The range's GC threshold.
    gc: Hlc,
    known: BTreeMap<(Vec<u8>, Hlc), Known>,
}

/// The versions taken for one request, and the orders that need none.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// The versions whose texts go to the provider, in commit order.
    pub requests: Vec<Pending>,
    /// «No vector» orders of replaced versions under the GC threshold, to propose as they are.
    pub settled: Vec<DerivedWrite>,
}

impl Batch {
    /// The texts of the request, in the order of [`Batch::requests`].
    #[must_use]
    pub fn texts(&self) -> Vec<String> {
        self.requests.iter().map(|p| String::from_utf8_lossy(&p.text).into_owned()).collect()
    }
}

/// The embedding leader of the ranges a core leads.
#[derive(Debug)]
pub struct EmbedLeader {
    queue: EmbedQueue,
    led: BTreeMap<QueueId, Led>,
}

impl EmbedLeader {
    /// A leader whose queues share `cap` bytes, `--embed-queue-bytes`.
    #[must_use]
    pub fn new(cap: usize) -> EmbedLeader {
        EmbedLeader { queue: EmbedQueue::new(cap), led: BTreeMap::new() }
    }

    /// Bytes its queues hold, the versions in flight included.
    #[must_use]
    pub fn used(&self) -> usize {
        self.queue.used()
    }

    /// The node took the leadership of queue `id`: the queue starts over at the embedding `mark`
    /// with the committed versions past it, in commit order, and the range's GC threshold `gc`.
    /// Gives what the queue did with the last one: [`Offer::Full`] once it is full.
    pub fn assume(
        &mut self,
        id: QueueId,
        shape: Shape,
        mark: Hlc,
        gc: Hlc,
        committed: impl IntoIterator<Item = Committed>,
    ) -> Offer {
        self.queue.open(id, mark);
        self.led.insert(id, Led { shape, gc, known: BTreeMap::new() });
        let mut last = Offer::Taken;
        for c in committed {
            last = self.offer(id, c);
            if last == Offer::Full {
                break;
            }
        }
        last
    }

    /// Offers the next committed version of queue `id`, in commit order.
    pub fn offer(&mut self, id: QueueId, c: Committed) -> Offer {
        let Committed { document, version, text, successor, next, retired } = c;
        let has_text = text.is_some();
        let text = text.map(String::into_bytes).unwrap_or_default();
        let pending = Pending { document: document.clone(), version, text };
        let got = self.queue.offer(id, pending);
        if got == Offer::Taken
            && let Some(led) = self.led.get_mut(&id)
        {
            led.known.insert((document, version), Known { successor, next, has_text, retired });
        }
        got
    }

    /// Version `version` of `document`, still waiting, was replaced by `successor`.
    pub fn replaced(&mut self, id: QueueId, document: &[u8], version: Hlc, successor: Hlc) {
        let known =
            self.led.get_mut(&id).and_then(|l| l.known.get_mut(&(document.to_vec(), version)));
        if let Some(k) = known {
            k.successor = Some(successor);
        }
    }

    /// The range's GC threshold moved to `gc`.
    pub fn set_gc(&mut self, id: QueueId, gc: Hlc) {
        if let Some(led) = self.led.get_mut(&id) {
            led.gc = led.gc.max(gc);
        }
    }

    /// The node lost the leadership of queue `id`: what was queued or in flight goes.
    pub fn lose(&mut self, id: QueueId) {
        self.queue.close(id);
        self.led.remove(&id);
    }

    /// Takes up to `n` versions of queue `id` in commit order: the ones to ask the provider for,
    /// and the «no vector» orders of the replaced versions whose successor is under the GC
    /// threshold and of the deletions and versions without text, which ask for nothing either.
    pub fn next_batch(&mut self, id: QueueId, n: usize) -> Batch {
        let taken = self.queue.take(id, n);
        let Some(led) = self.led.get(&id) else {
            return Batch { requests: Vec::new(), settled: Vec::new() };
        };
        let (mut requests, mut settled) = (Vec::new(), Vec::new());
        for p in taken {
            let Some(known) = led.known.get(&(p.document.clone(), p.version)).copied() else {
                requests.push(p);
                continue;
            };
            let under_gc = known.successor.is_some_and(|s| s <= led.gc);
            let reason = match (known.has_text, under_gc) {
                (false, _) => Some(Reason::Deleted),
                (true, true) => Some(Reason::Replaced),
                (true, false) => None,
            };
            match reason {
                Some(reason) => {
                    let header = header_of(id, led.shape, &p);
                    settled.push(DerivedWrite::no_vector(header, reason, known.retired_now()));
                }
                None => requests.push(p),
            }
        }
        Batch { requests, settled }
    }

    /// The orders of `batch` once the provider answered with `outcome`, in commit order: the
    /// passages of each version from the ordinal its range waits for, in orders of at most 1 MiB,
    /// or «no vector» for a rejected text. None once the leadership is lost.
    ///
    /// # Errors
    ///
    /// The provider failed for the whole index, or a vector has other dimensions than the index:
    /// the versions stay in flight until the leadership is taken again.
    pub fn orders(
        &mut self,
        id: QueueId,
        batch: &Batch,
        outcome: &Outcome,
    ) -> Result<Vec<DerivedWrite>, LeaderError> {
        let Some(led) = self.led.get(&id) else { return Ok(Vec::new()) };
        let results = match outcome {
            Outcome::Embedded { results, .. } => results,
            Outcome::Failed(e) => return Err(LeaderError::Provider(e.clone())),
        };
        let mut out = Vec::new();
        for (p, result) in batch.requests.iter().zip(results) {
            let header = header_of(id, led.shape, p);
            let known = led.known.get(&(p.document.clone(), p.version)).copied();
            let next = known.map_or(0, |k| k.next);
            let retired = known.map_or(0, Known::retired_now);
            match result {
                TextResult::Rejected(_) => {
                    out.push(DerivedWrite::no_vector(header, Reason::Rejected, retired));
                }
                TextResult::Vector(vector) => {
                    let end = u32::try_from(p.text.len()).unwrap_or(u32::MAX);
                    let passage = Passage { ordinal: 0, start: 0, end, vector: vector.clone() };
                    let dims = led.shape.dims;
                    out.extend(passage_orders(header, dims, vec![passage], next, retired)?);
                }
            }
        }
        Ok(out)
    }

    /// The order of version `version` of `document` was proposed: it leaves the queue.
    pub fn proposed(&mut self, id: QueueId, document: &[u8], version: Hlc) {
        self.queue.done(id, document, version);
        if let Some(led) = self.led.get_mut(&id) {
            led.known.remove(&(document.to_vec(), version));
        }
    }
}

/// The header of the orders of `p` in queue `id`.
fn header_of(id: QueueId, shape: Shape, p: &Pending) -> Header {
    Header {
        index: id.index,
        definition: shape.definition,
        document: p.document.clone(),
        version: p.version,
        digest: digest(&p.text),
    }
}

/// The orders of a version's `passages` from ordinal `next` on: those before it were applied
/// already. A version with nothing left past `next` gets its last order without passages. The
/// first order carries the `retired` bytes.
fn passage_orders(
    header: Header,
    dims: usize,
    passages: Vec<Passage>,
    next: u32,
    retired: u64,
) -> Result<Vec<DerivedWrite>, LeaderError> {
    let missing: Vec<Passage> = passages.into_iter().filter(|p| p.ordinal >= next).collect();
    if missing.is_empty() && next > 0 {
        let content = Content::Passages(vec![]);
        let last = DerivedWrite { header, first: next, last: true, retired, content };
        return Ok(vec![last]);
    }
    cut_version(&header, dims, missing, retired).map_err(LeaderError::Order)
}

/// Why the leader made no orders for a batch.
#[derive(Clone, Debug, PartialEq)]
pub enum LeaderError {
    /// The provider failed for the whole index.
    Provider(IndexError),
    /// The orders could not be made: a vector with other dimensions than the index.
    Order(DerivedError),
}

impl std::fmt::Display for LeaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LeaderError::Provider(e) => write!(f, "the provider failed: {e:?}"),
            LeaderError::Order(e) => write!(f, "the orders of a version: {e:?}"),
        }
    }
}

impl std::error::Error for LeaderError {}

/// Asks the provider of `target` for the vectors of `texts` with the client `config`, each request
/// with the key `open_key` opens; runs on the shard that awaits it.
pub fn embed_batch(
    outbound: ProviderOutbound,
    target: Target,
    open_key: impl Fn(KeyChoice) -> Result<Vec<u8>, String> + 'static,
    config: ClientConfig,
    texts: Vec<String>,
) -> teseladb::engine::core::future::Future<Outcome> {
    let job = Job::new(config, Mode::Document, texts, None);
    crate::embed_outbound::embed(outbound, target, open_key, job)
}

/// The vectors a vector index takes from a delivery of the range; `None` for the terms of an
/// `autoEmbedSparse` field, which a vector index does not hold.
#[must_use]
pub fn vectors_of(d: Delivery) -> Option<DerivedVectors> {
    let content = match d.delivered {
        Delivered::Passages(p) => DerivedContent::Passages(
            p.into_iter()
                .map(|p| PassageVector {
                    ordinal: p.ordinal,
                    start: p.start,
                    end: p.end,
                    vector: p.vector,
                })
                .collect(),
        ),
        Delivered::Copy(from) => DerivedContent::Copy(from),
        Delivered::NoVector(_) => DerivedContent::NoVector,
        Delivered::Terms(_) => return None,
    };
    Some(DerivedVectors { key: d.document, version: d.version, content })
}

/// Hands the vectors of the orders `sm` applied to the vector indexers `indexer` gives by index;
/// the deliveries no vector indexer takes (an index gone, or terms) come back.
///
/// # Errors
///
/// The range could not read back the earlier orders of a version.
pub fn deliver<'a>(
    sm: &mut RangeSm,
    mut indexer: impl FnMut(u64) -> Option<&'a mut VectorIndexer>,
) -> Result<Vec<Delivery>, DerivedReadError> {
    let mut left = Vec::new();
    for d in sm.take_derived()? {
        let index = d.index;
        match (indexer(index), matches!(d.delivered, Delivered::Terms(_))) {
            (Some(ix), false) => ix.apply_derived(vectors_of(d)),
            _ => left.push(d),
        }
    }
    Ok(left)
}
