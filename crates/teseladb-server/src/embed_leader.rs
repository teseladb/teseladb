//! The embedding leader of a range (026 FR-065, FR-067, FR-068, FR-069,
//! `contracts/derived-writes.md`): the node that leads a range keeps, for each search index of
//! levels 2 and 3, the committed versions without vectors in the order of their commit marks, asks
//! the provider for their vectors in batches and proposes the `DerivedWrite` orders of each
//! version, also of a version another one replaced.
//!
//! [`EmbedLeader`] holds the state and makes the orders; [`embed_batch`] asks the provider through
//! [`crate::embed_outbound`], and [`deliver`] hands the vectors of the orders the range applied to
//! the vector indexer. A version gives its passages field by field in the order the definition
//! names its automatic embedding fields ([`FieldText`]), each passage a text of the request, with
//! ordinals across the fields and its bytes within its own field's value; its orders take at most
//! 1 MiB of passages each. A text the encoder fails with is embedded again once
//! ([`EmbedLeader::encoder_failed`]) and then gives «no vector» with [`Reason::EncoderFailed`].
//! A text the provider rejects gives a «no vector» order with [`Reason::Rejected`], a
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
    Content, DerivedError, DerivedWrite, Header, Passage, Reason, TermPassage, cut_version, digest,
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

/// The value of one automatic embedding field of a version, with its passages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldText {
    /// The field's text.
    pub text: String,
    /// The bytes of each passage within the text, as the field's `chunking` cuts it; empty for a
    /// field without `chunking`, whose passage is the whole text.
    pub cuts: Vec<(u32, u32)>,
}

impl FieldText {
    /// A field without `chunking`: one passage, the whole text, none when it is empty.
    #[must_use]
    pub fn whole(text: &str) -> FieldText {
        FieldText { text: text.to_owned(), cuts: Vec::new() }
    }

    /// The bytes of each passage of the field within its text.
    fn spans(&self) -> Vec<(u32, u32)> {
        match (self.cuts.is_empty(), self.text.is_empty()) {
            (false, _) => self.cuts.clone(),
            (true, true) => Vec::new(),
            (true, false) => vec![(0, u32::try_from(self.text.len()).unwrap_or(u32::MAX))],
        }
    }
}

/// Times the leader asks the encoder for the texts of a version before it proposes «no vector»
/// for it (`derived-writes.md`, «Líder»): once, and once again.
const ENCODER_TRIES: u32 = 2;

/// What separates the texts of two fields in a version's queued text, whose digest the orders
/// carry: a byte no text of a field has.
const FIELD_SEPARATOR: u8 = 0;

/// A committed version of a document of the index's collection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    /// The document's key.
    pub document: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// The values of the index's automatic embedding fields, in the order the definition names
    /// them; a version without a passage in any of them, or a deletion, gets a «no vector» order
    /// of reason 5.
    pub fields: Vec<FieldText>,
    /// The version that replaced it, if one did.
    pub successor: Option<Hlc>,
    /// The next ordinal the range waits for: above 0 for a version halfway.
    pub next: u32,
    /// The bytes the derived writes of the version it replaces take, as the caller read them:
    /// the first order of the version carries them (026 FR-066).
    pub retired: u64,
}

/// One passage of a version: its text and its bytes within its field's value.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Piece {
    text: String,
    start: u32,
    end: u32,
}

/// The passages of `fields`, field by field in the order the definition names them.
fn pieces_of(fields: &[FieldText]) -> Vec<Piece> {
    let one = |f: &FieldText, (start, end): (u32, u32)| {
        let text = f.text.get(start as usize..end as usize).unwrap_or_default().to_owned();
        Piece { text, start, end }
    };
    fields.iter().flat_map(|f| f.spans().into_iter().map(move |s| one(f, s))).collect()
}

/// What the leader knows of a version in its queue besides its text.
#[derive(Clone, Debug)]
struct Known {
    successor: Option<Hlc>,
    next: u32,
    pieces: Vec<Piece>,
    retired: u64,
    /// Times the encoder failed with the version's texts.
    failures: u32,
}

impl Known {
    /// The retired bytes the next order of the version carries: none once its first applied.
    fn retired_now(&self) -> u64 {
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
    /// The passages of each version of [`Batch::requests`], in its order.
    pieces: Vec<Vec<Piece>>,
}

impl Batch {
    /// The texts of the request: the passages of each version of [`Batch::requests`] in its
    /// order, field by field.
    #[must_use]
    pub fn texts(&self) -> Vec<String> {
        self.pieces.iter().flatten().map(|p| p.text.clone()).collect()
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
        let Committed { document, version, fields, successor, next, retired } = c;
        let pieces = pieces_of(&fields);
        let texts: Vec<&[u8]> = fields.iter().map(|f| f.text.as_bytes()).collect();
        let text = texts.join(&FIELD_SEPARATOR);
        let pending = Pending { document: document.clone(), version, text };
        let got = self.queue.offer(id, pending);
        if got == Offer::Taken
            && let Some(led) = self.led.get_mut(&id)
        {
            let known = Known { successor, next, pieces, retired, failures: 0 };
            led.known.insert((document, version), known);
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
        let mut batch = Batch { requests: Vec::new(), settled: Vec::new(), pieces: Vec::new() };
        let Some(led) = self.led.get(&id) else { return batch };
        for p in taken {
            let Some(known) = led.known.get(&(p.document.clone(), p.version)) else {
                // Every version the queue gives was offered here; one it did not is asked for as
                // a single passage, its whole text.
                let text = String::from_utf8_lossy(&p.text).into_owned();
                batch.pieces.push(pieces_of(&[FieldText::whole(&text)]));
                batch.requests.push(p);
                continue;
            };
            let under_gc = known.successor.is_some_and(|s| s <= led.gc);
            let reason = match (known.pieces.is_empty(), under_gc) {
                (true, _) => Some(Reason::Deleted),
                (false, true) => Some(Reason::Replaced),
                (false, false) => None,
            };
            match reason {
                Some(reason) => {
                    let header = header_of(id, led.shape, &p);
                    let order = DerivedWrite::no_vector(header, reason, known.retired_now());
                    batch.settled.push(order);
                }
                None => {
                    batch.pieces.push(known.pieces.clone());
                    batch.requests.push(p);
                }
            }
        }
        batch
    }

    /// The encoder failed with the texts of `pending`, in flight (`derived-writes.md`, «Líder»):
    /// the first time the version goes back to the head of its queue to be embedded again and
    /// this gives nothing; the second time it gives the version's «no vector» order.
    pub fn encoder_failed(&mut self, id: QueueId, pending: &Pending) -> Option<DerivedWrite> {
        let led = self.led.get_mut(&id)?;
        let known = led.known.get_mut(&(pending.document.clone(), pending.version))?;
        known.failures += 1;
        if known.failures < ENCODER_TRIES {
            self.queue.retry(id, pending.clone());
            return None;
        }
        let header = header_of(id, led.shape, pending);
        Some(DerivedWrite::no_vector(header, Reason::EncoderFailed, known.retired_now()))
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
        let mut results = results.iter();
        for (p, pieces) in batch.requests.iter().zip(&batch.pieces) {
            let header = header_of(id, led.shape, p);
            let known = led.known.get(&(p.document.clone(), p.version));
            let next = known.map_or(0, |k| k.next);
            let retired = known.map_or(0, Known::retired_now);
            let mine: Vec<&TextResult> = results.by_ref().take(pieces.len()).collect();
            let vectors: Option<Vec<&Vec<f32>>> = mine
                .iter()
                .map(|r| match r {
                    TextResult::Vector(v) => Some(v),
                    TextResult::Rejected(_) | TextResult::Score(_) => None,
                })
                .collect();
            // A version with a passage the provider rejects stays without vectors.
            let Some(vectors) = vectors.filter(|v| v.len() == pieces.len()) else {
                out.push(DerivedWrite::no_vector(header, Reason::Rejected, retired));
                continue;
            };
            let passages = pieces
                .iter()
                .zip(vectors)
                .zip(0u32..)
                .map(|((piece, vector), ordinal)| Passage {
                    ordinal,
                    start: piece.start,
                    end: piece.end,
                    vector: vector.clone(),
                })
                .collect();
            out.extend(passage_orders(header, led.shape.dims, passages, next, retired)?);
        }
        Ok(out)
    }

    /// The orders of `batch` once the inference threads gave `results`, one per text of [`Batch::texts`] in its order
    /// (026 FR-069, FR-084): the passages of each version whose every text has a vector, and for a version with a text
    /// the encoder gave none [`EmbedLeader::encoder_failed`]: the first time it goes back to its queue, in
    /// [`EncoderOrders::retried`], and the second it gets its «no vector» order.
    ///
    /// # Errors
    ///
    /// A vector has other dimensions than the index.
    pub fn encoder_orders(
        &mut self,
        id: QueueId,
        batch: &Batch,
        results: &[Result<Vec<f32>, String>],
    ) -> Result<EncoderOrders, LeaderError> {
        let mut out = EncoderOrders::default();
        let mut whole = Batch { requests: Vec::new(), settled: Vec::new(), pieces: Vec::new() };
        let mut vectors = Vec::new();
        let mut at = 0;
        for (p, pieces) in batch.requests.iter().zip(&batch.pieces) {
            let mine = results.get(at..at + pieces.len()).unwrap_or_default();
            at += pieces.len();
            let all: Option<Vec<&Vec<f32>>> = mine.iter().map(|r| r.as_ref().ok()).collect();
            match all.filter(|v| v.len() == pieces.len()) {
                Some(all) => {
                    vectors.extend(all.into_iter().map(|v| TextResult::Vector(v.clone())));
                    whole.requests.push(p.clone());
                    whole.pieces.push(pieces.clone());
                }
                None => match self.encoder_failed(id, p) {
                    Some(order) => {
                        out.orders.push(order);
                        out.done.push(p.clone());
                    }
                    None => out.retried.push(p.clone()),
                },
            }
        }
        let outcome = Outcome::Embedded { results: vectors, tokens: 0 };
        out.orders.extend(self.orders(id, &whole, &outcome)?);
        out.done.extend(whole.requests);
        Ok(out)
    }

    /// The orders of `batch` of an index of a sparse model once the inference threads gave `results`, the ids and
    /// weights of each text of [`Batch::texts`] in its order (026 FR-065, FR-095): the terms of each passage of a
    /// version whose every text has them, named by [`teseladb_embed::sparse::expanded`], in orders of at most
    /// [`TERM_ORDER_BYTES`]; a version with a text the encoder gave none goes as in [`EmbedLeader::encoder_orders`].
    pub fn encoder_term_orders(
        &mut self,
        id: QueueId,
        batch: &Batch,
        results: &[Result<Vec<(u32, f32)>, String>],
    ) -> EncoderOrders {
        let mut out = EncoderOrders::default();
        let mut at = 0;
        for (p, pieces) in batch.requests.iter().zip(&batch.pieces) {
            let mine = results.get(at..at + pieces.len()).unwrap_or_default();
            at += pieces.len();
            let all: Option<Vec<&Vec<(u32, f32)>>> = mine.iter().map(|r| r.as_ref().ok()).collect();
            let Some(all) = all.filter(|v| v.len() == pieces.len()) else {
                match self.encoder_failed(id, p) {
                    Some(order) => {
                        out.orders.push(order);
                        out.done.push(p.clone());
                    }
                    None => out.retried.push(p.clone()),
                }
                continue;
            };
            let Some(led) = self.led.get(&id) else { return out };
            let header = header_of(id, led.shape, p);
            let known = led.known.get(&(p.document.clone(), p.version));
            let (next, retired) = known.map_or((0, 0), |k| (k.next, k.retired_now()));
            let passages = pieces
                .iter()
                .zip(all)
                .zip(0u32..)
                .map(|((piece, ids), ordinal)| TermPassage {
                    ordinal,
                    start: piece.start,
                    end: piece.end,
                    terms: teseladb_embed::sparse::expanded(ids),
                })
                .filter(|t| t.ordinal >= next)
                .collect();
            out.orders.extend(term_orders(header, passages, next, retired));
            out.done.push(p.clone());
        }
        out
    }

    /// The order of version `version` of `document` was proposed: it leaves the queue.
    pub fn proposed(&mut self, id: QueueId, document: &[u8], version: Hlc) {
        self.queue.done(id, document, version);
        if let Some(led) = self.led.get_mut(&id) {
            led.known.remove(&(document.to_vec(), version));
        }
    }
}

/// What [`EmbedLeader::encoder_orders`] made of a batch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EncoderOrders {
    /// The orders to propose.
    pub orders: Vec<DerivedWrite>,
    /// The versions whose orders those are, which leave the queue once proposed.
    pub done: Vec<Pending>,
    /// The versions back at the head of their queue after a first failure of the encoder.
    pub retried: Vec<Pending>,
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

/// Most bytes of terms one order of terms carries, besides its first passage.
pub const TERM_ORDER_BYTES: usize = 1 << 20;

/// The bytes a passage of terms takes in an order: its ordinal, bytes and count, and each term with its weight.
fn term_bytes(p: &TermPassage) -> usize {
    16 + p.terms.iter().map(|(t, _)| t.len() + 8).sum::<usize>()
}

/// The orders of a version's terms `passages`, those from ordinal `next` on, in orders of at most
/// [`TERM_ORDER_BYTES`] (one passage at least each); the first carries the `retired` bytes, and a version with
/// nothing left gets its last order without passages.
fn term_orders(
    header: Header,
    passages: Vec<TermPassage>,
    next: u32,
    retired: u64,
) -> Vec<DerivedWrite> {
    let mut cut: Vec<Vec<TermPassage>> = Vec::new();
    let mut bytes = 0;
    for p in passages {
        let size = term_bytes(&p);
        match cut.last_mut() {
            Some(order) if bytes + size <= TERM_ORDER_BYTES => order.push(p),
            _ => {
                bytes = 0;
                cut.push(vec![p]);
            }
        }
        bytes += size;
    }
    if cut.is_empty() {
        let content = Content::Terms(Vec::new());
        return vec![DerivedWrite { header, first: next, last: true, retired, content }];
    }
    let last = cut.len() - 1;
    cut.into_iter()
        .enumerate()
        .map(|(i, order)| DerivedWrite {
            header: header.clone(),
            first: order.first().map_or(next, |p| p.ordinal),
            last: i == last,
            retired: if i == 0 { retired } else { 0 },
            content: Content::Terms(order),
        })
        .collect()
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
