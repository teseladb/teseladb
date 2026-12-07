//! The embedding leader at work on a node (026 FR-065, FR-067, FR-068, FR-069, `contracts/derived-writes.md`,
//! «Líder»): a background task of a shard, with its own backend, that brings the vectors of the indexes with derived
//! writes ([`crate::embed_ranges`]) up to the versions their ranges committed.
//!
//! Each pass, for each such index, it asks the leader of every range of the index's collection for the versions
//! waiting for their order ([`ServerBackend::derived_rows`]); a range answers with them only to the embedding leader
//! of its own node, so the node that leads a range embeds its versions and no other node does. The first order of a
//! version carries the bytes of the derived writes of the version before it, which the range reads from what its
//! LSM holds in memory; a version whose block is not there waits for the next pass, once the core read it. The
//! leader reads each version's document from the range's changes since the oldest one, cuts its passages field by
//! field ([`FieldText`]), and [`EmbedLeader`] makes the orders: the texts of up to [`BATCH`] versions go to the
//! tenant's provider in document mode with its `indexingKey` ([`crate::embed_provider::embed`]), a deletion or a
//! version without text gets its «no vector» order of reason 5 without a request, and each order goes to the range's
//! leader ([`ServerBackend::derived_order`]), which answers once applied. A version leaves the range's list once its
//! last order applied, so the next pass does not ask for it again.
//!
//! A range that has not built the index's definition over its documents answers [`DerivedRow::Unbuilt`]; the
//! leader reads its live documents and proposes `EmbedBackfill` ([`backfill`]), after which they wait like any new
//! version.
//!
//! The indexes of the search read the vectors back by version ([`serve`], `read`): the range keeps no delivery for
//! them ([`teseladb_range::sm::RangeSm::set_reads_back`]).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use teseladb_changestream::changes::{Versioned, changes};
use teseladb_embed::chunk::TokenCounter;
use teseladb_embed::derived::{Passage, TermPassage};
use teseladb_embed::provider::estimate_tokens;
use teseladb_embed::provider::{IndexError, Mode, Outcome, TextResult};
use teseladb_embed::queue::QueueId;
use teseladb_hlc::Hlc;
use teseladb_range::sm::{RangeSm, StoredDerived};
use teseladb_search::definition::{Chunking, VectorField};
use teseladb_search::embed_source::{field_parts, provider_field_parts};
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::embed_health::{self, ErrorKind};
use teseladb_wire::error::{CommandError, EMBEDDING_PROVIDER_UNAVAILABLE, INTERNAL_ERROR};

use crate::backend::ServerBackend;
use crate::client_tasks::{Task, TaskStop, spawn_background};
use crate::embed_leader::{Committed, EmbedLeader, FieldText, Shape};
use crate::embed_provider::{ProviderAsk, describe};
use crate::embed_ranges::{EmbedDefinition, EmbedIndex};
use teseladb_search::indexer::sparse_texts;

/// How long the task rests between two passes.
const PASS_EVERY: Duration = Duration::from_millis(50);

/// Longest a pass waits for the ranges: one that runs out goes again at the next pass.
const PASS_LIMIT_MS: u64 = 5_000;

/// Most versions of one range a pass takes.
const PENDING_PER_RANGE: u32 = 256;

/// Most versions whose texts go in one request to the provider.
const BATCH: usize = 64;

/// Bytes of text the leader's queues hold (`--embed-queue-bytes` by default).
const QUEUE_BYTES: usize = 64 << 20;

/// What a range's leader holds of an index's derived writes, as [`serve`] gives it.
#[derive(Clone, Debug, PartialEq)]
pub enum DerivedRow {
    /// A version waiting for its order.
    Pending {
        /// The document's key.
        document: Vec<u8>,
        /// The version.
        version: Hlc,
        /// The next ordinal it waits for.
        next: u32,
        /// The bytes of the derived writes of the version before it, `None` while the range has not read them.
        retired: Option<u64>,
    },
    /// The stored passages of a version: none for a «no vector» order.
    Stored {
        /// The document's key.
        document: Vec<u8>,
        /// The version.
        version: Hlc,
        /// Its passages.
        passages: Vec<Passage>,
    },
    /// A range whose documents the index's definition was not built over (local key `14`).
    Unbuilt {
        /// The range's first key.
        start: Vec<u8>,
        /// Its end, empty for the last range.
        end: Vec<u8>,
        /// The version of the definition it built before, if any.
        built: Option<u64>,
    },
    /// A version of `read` whose stored passages need a block the range's LSM does not hold yet.
    Unread {
        /// The document's key.
        document: Vec<u8>,
        /// The version.
        version: Hlc,
    },
    /// The stored terms of a version of a `search` index's sparse fields (026 FR-095).
    StoredTerms {
        /// The document's key.
        document: Vec<u8>,
        /// The version.
        version: Hlc,
        /// Its passages with their terms.
        passages: Vec<TermPassage>,
    },
}

const PENDING: u8 = 0;
const STORED: u8 = 1;
const UNBUILT: u8 = 2;
const UNREAD: u8 = 3;
const STORED_TERMS: u8 = 4;

/// Puts `n` as four bytes in big-endian, the largest when it does not fit.
fn put_len(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_be_bytes());
}

fn put_hlc(out: &mut Vec<u8>, v: Hlc) {
    out.extend_from_slice(&v.physical.to_be_bytes());
    out.extend_from_slice(&v.logical.to_be_bytes());
}

/// Reads the value of a row, a field at a time.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_at_checked(N)?;
        self.0 = rest;
        head.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_be_bytes)
    }

    fn hlc(&mut self) -> Option<Hlc> {
        Some(Hlc { physical: self.u64()?, logical: self.u32()? })
    }
}

impl DerivedRow {
    /// The row's key and value in a [`crate::data_wire::RemoteReply::Rows`].
    #[must_use]
    pub fn encode(&self) -> (Vec<u8>, Vec<u8>) {
        let mut v = Vec::new();
        match self {
            DerivedRow::Pending { document, version, next, retired } => {
                v.push(PENDING);
                put_hlc(&mut v, *version);
                v.extend_from_slice(&next.to_be_bytes());
                v.push(u8::from(retired.is_some()));
                v.extend_from_slice(&retired.unwrap_or(0).to_be_bytes());
                (document.clone(), v)
            }
            DerivedRow::Stored { document, version, passages } => {
                v.push(STORED);
                put_hlc(&mut v, *version);
                v.extend_from_slice(
                    &u32::try_from(passages.len()).unwrap_or(u32::MAX).to_be_bytes(),
                );
                for p in passages {
                    for n in [p.ordinal, p.start, p.end] {
                        v.extend_from_slice(&n.to_be_bytes());
                    }
                    v.extend_from_slice(
                        &u32::try_from(p.vector.len()).unwrap_or(u32::MAX).to_be_bytes(),
                    );
                    for x in &p.vector {
                        v.extend_from_slice(&x.to_le_bytes());
                    }
                }
                (document.clone(), v)
            }
            DerivedRow::Unbuilt { start, end, built } => {
                v.push(UNBUILT);
                v.push(u8::from(built.is_some()));
                v.extend_from_slice(&built.unwrap_or(0).to_be_bytes());
                v.extend_from_slice(end);
                (start.clone(), v)
            }
            DerivedRow::Unread { document, version } => {
                v.push(UNREAD);
                put_hlc(&mut v, *version);
                (document.clone(), v)
            }
            DerivedRow::StoredTerms { document, version, passages } => {
                v.push(STORED_TERMS);
                put_hlc(&mut v, *version);
                put_len(&mut v, passages.len());
                for p in passages {
                    for n in [p.ordinal, p.start, p.end] {
                        v.extend_from_slice(&n.to_be_bytes());
                    }
                    put_len(&mut v, p.terms.len());
                    for (term, weight) in &p.terms {
                        put_len(&mut v, term.len());
                        v.extend_from_slice(term.as_bytes());
                        v.extend_from_slice(&weight.to_le_bytes());
                    }
                }
                (document.clone(), v)
            }
        }
    }

    /// The row [`DerivedRow::encode`] gave as `key` and `value`; `None` for one it does not give.
    #[must_use]
    pub fn decode(document: Vec<u8>, value: &[u8]) -> Option<DerivedRow> {
        let mut r = Reader(value);
        let row = match r.u8()? {
            PENDING => {
                let (version, next, known, retired) = (r.hlc()?, r.u32()?, r.u8()?, r.u64()?);
                let retired = (known == 1).then_some(retired);
                DerivedRow::Pending { document, version, next, retired }
            }
            STORED => {
                let (version, n) = (r.hlc()?, r.u32()?);
                let mut passages = Vec::new();
                for _ in 0..n {
                    let (ordinal, start, end, dims) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                    let vector = (0..dims)
                        .map(|_| r.take::<4>().map(f32::from_le_bytes))
                        .collect::<Option<Vec<f32>>>()?;
                    passages.push(Passage { ordinal, start, end, vector });
                }
                DerivedRow::Stored { document, version, passages }
            }
            UNBUILT => {
                let (known, built) = (r.u8()?, r.u64()?);
                let end = std::mem::take(&mut r.0).to_vec();
                DerivedRow::Unbuilt { start: document, end, built: (known == 1).then_some(built) }
            }
            UNREAD => DerivedRow::Unread { document, version: r.hlc()? },
            STORED_TERMS => {
                let (version, n) = (r.hlc()?, r.u32()?);
                let mut passages = Vec::new();
                for _ in 0..n {
                    let (ordinal, start, end, count) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                    let mut terms = Vec::new();
                    for _ in 0..count {
                        let len = usize::try_from(r.u32()?).ok()?;
                        let (term, rest) = r.0.split_at_checked(len)?;
                        r.0 = rest;
                        let term = String::from_utf8(term.to_vec()).ok()?;
                        terms.push((term, r.take::<4>().map(f32::from_le_bytes)?));
                    }
                    passages.push(TermPassage { ordinal, start, end, terms });
                }
                DerivedRow::StoredTerms { document, version, passages }
            }
            _ => return None,
        };
        r.0.is_empty().then_some(row)
    }
}

/// The vectors a search index takes from `row`, the stored passages of a version; none for a waiting version.
#[must_use]
pub fn vectors_of(row: DerivedRow) -> Option<teseladb_search::vector_indexer::DerivedVectors> {
    use teseladb_search::vector_indexer::{DerivedContent, DerivedVectors, PassageVector};
    let DerivedRow::Stored { document, version, passages } = row else { return None };
    let content = match passages.is_empty() {
        true => DerivedContent::NoVector,
        false => DerivedContent::Passages(
            passages
                .into_iter()
                .map(|p| PassageVector {
                    ordinal: p.ordinal,
                    start: p.start,
                    end: p.end,
                    vector: p.vector,
                })
                .collect(),
        ),
    };
    Some(DerivedVectors { key: document, version, content })
}

/// The terms a `search` index takes from `row`, the stored terms of a version of its sparse fields (026 FR-095); a
/// «no vector» order gives the version no terms. None for a waiting version.
#[must_use]
pub fn terms_of(row: DerivedRow) -> Option<teseladb_search::indexer::DerivedTerms> {
    use teseladb_search::indexer::{DerivedTerms, TermsPassage};
    let (key, version, passages) = match row {
        DerivedRow::StoredTerms { document, version, passages } => (document, version, passages),
        DerivedRow::Stored { document, version, .. } => (document, version, Vec::new()),
        DerivedRow::Pending { .. } | DerivedRow::Unbuilt { .. } | DerivedRow::Unread { .. } => {
            return None;
        }
    };
    let passages =
        passages.into_iter().map(|p| TermsPassage { ordinal: p.ordinal, terms: p.terms }).collect();
    Some(DerivedTerms { key, version, passages })
}

/// What the leader of a range answers to [`crate::data_wire::RemoteReq::Derived`]: up to `pending` versions of
/// `index` waiting for their order, with the retired bytes of those that wait for their first one, and the stored
/// passages of the versions of `read` that have them now. A read that needs a block the LSM does not hold leaves its
/// version out; the core reads the block, and the next request finds it.
#[must_use]
pub fn serve(
    sm: &RangeSm,
    index: u64,
    pending: u32,
    read: &[(Vec<u8>, Hlc)],
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let limit = usize::try_from(pending).unwrap_or(usize::MAX);
    let waiting = sm.embed_pending(index, limit).into_iter().map(|(version, document, next)| {
        let retired = match next {
            0 => sm.derived_bytes_before(index, &document, version).ok().flatten(),
            _ => Some(0),
        };
        DerivedRow::Pending { document, version, next, retired }
    });
    let stored = read.iter().filter_map(|(document, version)| {
        let (document, version) = (document.clone(), *version);
        // The outer `None`: a block not in memory; the inner one: the version waits or has nothing.
        match sm.stored_derived(index, &document, version).ok()? {
            None => Some(DerivedRow::Unread { document, version }),
            Some(stored) => Some(match stored? {
                StoredDerived::Passages(passages) => {
                    DerivedRow::Stored { document, version, passages }
                }
                StoredDerived::Terms(passages) => {
                    DerivedRow::StoredTerms { document, version, passages }
                }
            }),
        }
    });
    // Only the embedding leader of the range's own node builds the index over its documents.
    let unbuilt = sm.embed_unbuilt(index).filter(|_| pending > 0).map(|built| {
        let (start, end) = sm.bounds();
        DerivedRow::Unbuilt { start: start.to_vec(), end: end.to_vec(), built }
    });
    waiting.chain(stored).chain(unbuilt).map(|r| r.encode()).collect()
}

/// Starts the node's embedding leader over `backend` on `shard`, in the background's group; `None` when no engine
/// runs.
pub fn spawn(backend: ServerBackend, shard: u32) -> Option<Task> {
    spawn_background(shard, Box::new(move |stop: &TaskStop| run(backend, stop)))
}

fn run(mut backend: ServerBackend, stop: &TaskStop) {
    let mut leader = EmbedLeader::new(QUEUE_BYTES);
    while !stop.stopped() {
        backend.set_deadline(Some(backend.now_micros() / 1000 + PASS_LIMIT_MS));
        // A pass that fails (a range without a leader, the provider down) goes again at the next one.
        pass(&mut backend, &mut leader);
        backend.set_deadline(None);
        backend.end_operation();
        stop.pause(PASS_EVERY);
    }
}

/// One pass over every index with derived writes.
pub fn pass(backend: &mut ServerBackend, leader: &mut EmbedLeader) {
    let indexes = backend.embed_indexes();
    for (id, index) in indexes.iter() {
        if let Err(e) = embed_index(backend, leader, id, index) {
            crate::log::defer(crate::log::Pending {
                id: 0,
                msg: "the embedding leader left an index for its next pass".to_owned(),
                attr: format!("{{\"index\":{id},\"why\":{:?}}}", e.errmsg),
            });
        }
    }
}

/// The documents of the versions `from` on of `[start, end)`, by key and version: `None` for a deletion.
fn documents(
    backend: &mut ServerBackend,
    (start, end): (&[u8], &[u8]),
    from: Hlc,
) -> Result<BTreeMap<(Vec<u8>, Hlc), Option<teseladb_bson::Document>>, CommandError> {
    // Up to the node's mark, as a read at that mark: an idle range's closed marks stay behind its last writes.
    let at = backend.cluster_mark();
    let batches = backend.range_changes(start, end, from, Some(at))?;
    let versions = batches.into_iter().flat_map(|b| b.rows).map(|r| Versioned {
        key: r.key,
        ts: r.ts,
        value: r.value,
    });
    let found = changes(versions).map_err(|e| {
        CommandError::new(INTERNAL_ERROR, format!("the embedding leader read a bad meta: {e:?}"))
    })?;
    let mut out = BTreeMap::new();
    for c in found {
        let doc = match c.doc {
            Some(bytes) => {
                Some(teseladb_bson::Document::from(teseladb_bson::RawDoc::from_bytes(&bytes)?))
            }
            None => None,
        };
        out.insert((c.event.key, c.event.ts), doc);
    }
    Ok(out)
}

/// The mark just below `t`.
fn below(t: Hlc) -> Hlc {
    match (t.physical, t.logical) {
        (0, 0) => t,
        (p, 0) => Hlc { physical: p - 1, logical: u32::MAX },
        (p, l) => Hlc { physical: p, logical: l - 1 },
    }
}

/// The tokens of a text as the provider's client estimates them (`contracts/provider.md` of 026): its UTF-8 bytes
/// over three. The leader cuts the passages of a field with `chunking` with them.
struct ProviderTokens;

impl TokenCounter for ProviderTokens {
    fn count(&mut self, text: &str) -> usize {
        usize::try_from(estimate_tokens(text)).unwrap_or(usize::MAX)
    }
}

/// The texts of `doc` in the automatic embedding fields `fields` (path and `chunking`), in their order, each with
/// its passages cut field by field; none for a deletion. The fields of a provider's model (`provider`) take from
/// an array the text the reference search server embeds of it (026 FR-034).
fn texts_of(
    doc: Option<&teseladb_bson::Document>,
    fields: &[(String, Option<Chunking>)],
    provider: bool,
) -> Vec<FieldText> {
    let Some(doc) = doc else { return Vec::new() };
    fields
        .iter()
        .flat_map(|(path, chunking)| {
            if provider {
                provider_field_parts(doc, path, chunking.as_ref(), &mut ProviderTokens)
            } else {
                field_parts(doc, path, chunking.as_ref(), &mut ProviderTokens)
            }
        })
        .map(|(text, cuts)| FieldText { text: text.to_owned(), cuts })
        .collect()
}

/// Brings index `id` up to the versions its ranges wait for.
fn embed_index(
    backend: &mut ServerBackend,
    leader: &mut EmbedLeader,
    id: u64,
    index: &EmbedIndex,
) -> Result<(), CommandError> {
    // Every partition of the collection (D-186).
    let span = (index.span.0.as_slice(), index.span.1.as_slice());
    let rows = backend.derived_rows(span, id, PENDING_PER_RANGE, &[])?;
    let mut pending = Vec::new();
    for row in rows {
        match row {
            DerivedRow::Pending { document, version, next, retired } => {
                pending.push((document, version, next, retired));
            }
            DerivedRow::Unbuilt { start, end, built } => {
                backfill(backend, id, index, (&start, &end), built)?;
            }
            DerivedRow::Stored { .. }
            | DerivedRow::StoredTerms { .. }
            | DerivedRow::Unread { .. } => {}
        }
    }
    let Some(oldest) = pending.iter().map(|p| p.1).min() else { return Ok(()) };
    let docs = documents(backend, span, below(oldest))?;
    let def = index.read().map_err(|e| CommandError::new(INTERNAL_ERROR, e))?;
    let fields: Vec<(String, Option<Chunking>)> = match &def {
        EmbedDefinition::Vector(def) => def
            .fields
            .iter()
            .filter_map(|f| match f {
                VectorField::AutoEmbed(a) => Some((a.source.clone(), a.chunking)),
                _ => None,
            })
            .collect(),
        EmbedDefinition::Search(_) => Vec::new(),
    };
    let texts = |doc: Option<&teseladb_bson::Document>| match &def {
        // A model of level 2 runs on the inference threads; the others the leader sends are a provider's.
        EmbedDefinition::Vector(_) => texts_of(doc, &fields, index.encoder.is_none()),
        // The text of each sparse field, whole: its terms are one passage (026 FR-095).
        EmbedDefinition::Search(def) => doc.map_or_else(Vec::new, |d| {
            sparse_texts(def, d).iter().map(|t| FieldText::whole(t)).collect()
        }),
    };
    // The queue takes them in commit order, the documents of one mark in key order, over every range.
    pending.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
    let committed: Vec<Committed> = pending
        .into_iter()
        .filter_map(|(document, version, next, retired)| {
            // A version the changes do not reach yet, or whose retired bytes the range has not read, waits.
            let doc = docs.get(&(document.clone(), version))?;
            let fields = texts(doc.as_ref());
            Some(Committed { document, version, fields, successor: None, next, retired: retired? })
        })
        .collect();
    let qid = QueueId { index: id, range: 0 };
    let shape = Shape { definition: index.definition, dims: index.dims };
    let zero = Hlc { physical: 0, logical: 0 };
    leader.assume(qid, shape, zero, zero, committed);
    let done = propose_all(backend, leader, qid, index);
    leader.lose(qid);
    done
}

/// The live documents of `[start, end)` at the node's mark, each with its newest version, in key order.
fn live_documents(
    backend: &mut ServerBackend,
    span: (&[u8], &[u8]),
) -> Result<Vec<(Vec<u8>, Hlc)>, CommandError> {
    let mut newest: BTreeMap<Vec<u8>, (Hlc, bool)> = BTreeMap::new();
    for ((key, version), doc) in documents(backend, span, Hlc { physical: 0, logical: 0 })? {
        let live = doc.is_some();
        newest.entry(key).and_modify(|n| *n = (*n).max((version, live))).or_insert((version, live));
    }
    Ok(newest.into_iter().filter(|(_, (_, live))| *live).map(|(k, (v, _))| (k, v)).collect())
}

/// Builds index `id` over the documents range `[start, end)` held before it, or before its definition changed
/// (`contracts/derived-writes.md`): the leader reads the range's live documents at the node's mark and proposes
/// `EmbedBackfill` in orders of up to [`BACKFILL_BYTES`], the last of which notes the build. A first build leaves
/// out the versions that already have derived writes; the queue then embeds the rest as any new version.
/// Any other build embeds every live document again.
fn backfill(
    backend: &mut ServerBackend,
    id: u64,
    index: &EmbedIndex,
    (start, end): (&[u8], &[u8]),
    built: Option<u64>,
) -> Result<(), CommandError> {
    // The part of the range that holds the index's collection.
    let from = start.max(index.span.0.as_slice());
    let to = match (end.is_empty(), index.span.1.is_empty()) {
        (true, _) => index.span.1.as_slice(),
        (false, true) => end,
        (false, false) => end.min(index.span.1.as_slice()),
    };
    let mut live = live_documents(backend, (from, to))?;
    if first_build(built, index.definition) && !live.is_empty() {
        let rows = backend.derived_rows((from, to), id, 0, &live)?;
        if rows.iter().any(|r| matches!(r, DerivedRow::Unread { .. })) {
            // The range's core reads the blocks; the next pass builds.
            return Ok(());
        }
        let stored: std::collections::BTreeSet<(Vec<u8>, Hlc)> = rows
            .into_iter()
            .filter_map(|r| match r {
                DerivedRow::Stored { document, version, .. } => Some((document, version)),
                _ => None,
            })
            .collect();
        live.retain(|d| !stored.contains(d));
    }
    let orders = backfill_orders(live);
    let last = orders.len() - 1;
    for (i, documents) in orders.into_iter().enumerate() {
        let cmd = teseladb_range::command::Command::EmbedBackfill {
            index: id,
            definition: index.definition,
            documents,
            last: i == last,
        };
        backend.archive_command(from, &cmd)?;
    }
    Ok(())
}

/// Whether a range's build of `definition`, which had built `built` before, is a first build: the range built no
/// definition and the index is at its first one, so the derived writes the range already applied are of this
/// definition. A range that never built an index whose definition changed may hold writes of an earlier one.
fn first_build(built: Option<u64>, definition: u64) -> bool {
    built.is_none() && definition == teseladb_embed::derived::FIRST_DEFINITION
}

/// Most bytes of documents' keys and versions one `EmbedBackfill` carries.
const BACKFILL_BYTES: usize = 1 << 20;

/// Bytes a document of an `EmbedBackfill` takes besides its key: its version and its key's length.
const BACKFILL_DOCUMENT: usize = 12 + 4;

/// `documents` cut into the lists of the orders of a build, each of at most [`BACKFILL_BYTES`]; one empty list for
/// a range without documents, whose order notes the build all the same.
fn backfill_orders(documents: Vec<(Vec<u8>, Hlc)>) -> Vec<Vec<(Vec<u8>, Hlc)>> {
    let mut orders = vec![Vec::new()];
    let mut bytes = 0;
    for d in documents {
        let size = d.0.len() + BACKFILL_DOCUMENT;
        if bytes + size > BACKFILL_BYTES && orders.last().is_some_and(|o| !o.is_empty()) {
            orders.push(Vec::new());
            bytes = 0;
        }
        bytes += size;
        if let Some(o) = orders.last_mut() {
            o.push(d);
        }
    }
    orders
}

/// Proposes the orders of every version the queue `qid` holds, batch by batch.
fn propose_all(
    backend: &mut ServerBackend,
    leader: &mut EmbedLeader,
    qid: QueueId,
    index: &EmbedIndex,
) -> Result<(), CommandError> {
    loop {
        let batch = leader.next_batch(qid, BATCH);
        if batch.requests.is_empty() && batch.settled.is_empty() {
            return Ok(());
        }
        for order in &batch.settled {
            backend.derived_order(&order.header.document, order.encode())?;
            leader.proposed(qid, &order.header.document, order.header.version);
        }
        if batch.requests.is_empty() {
            continue;
        }
        if let Some(pin) = &index.encoder {
            // A model of level 2: the node's inference threads, in their queue of indexing (026 FR-084).
            let Some(made) = encoded(leader, qid, index, pin.sha256, &batch)? else {
                // The queue is full: the versions stay pending for the next pass (FR-069).
                return Ok(());
            };
            for order in &made.orders {
                backend.derived_order(&order.header.document, order.encode())?;
            }
            for p in &made.done {
                leader.proposed(qid, &p.document, p.version);
            }
            continue;
        }
        let outcome = embed_texts(backend, index, batch.texts())?;
        note_health(index.id, &outcome, backend.now_micros() / 1000);
        let orders = leader.orders(qid, &batch, &outcome).map_err(|e| {
            CommandError::new(
                EMBEDDING_PROVIDER_UNAVAILABLE,
                format!("embedding model {}: {e}", index.model),
            )
        })?;
        for order in orders {
            backend.derived_order(&order.header.document, order.encode())?;
        }
        for p in &batch.requests {
            leader.proposed(qid, &p.document, p.version);
        }
    }
}

/// How long the leader waits for the inference threads to embed one batch of an index of level 2: a batch behind a
/// long queue of queries is asked again at the next pass.
const ENCODER_BATCH_WAIT: Duration = Duration::from_secs(30);

/// The orders of `batch` of index `index`, of the level-2 model of file `sha256`, from this node's inference threads
/// (026 FR-069, FR-084); `None` when their queue of indexing is full. A text the encoder gives no vector goes back to
/// its queue once and then gets «no vector», counted among the index's documents without a vector.
fn encoded(
    leader: &mut EmbedLeader,
    qid: QueueId,
    index: &EmbedIndex,
    sha256: [u8; 32],
    batch: &crate::embed_leader::Batch,
) -> Result<Option<crate::embed_leader::EncoderOrders>, CommandError> {
    use crate::embed_infer::{InferAsk, InferError};
    use teseladb_embed::encoder::job::Embedding;
    let ask = InferAsk {
        queue: crate::inference_pool::QueueKind::Indexing,
        tenant: index.tenant,
        model: &index.model,
        sha256,
        role: teseladb_embed::encoder::input::Role::Document,
        // A sparse model's output has a weight per term of its vocabulary, not dimensions to cut.
        dimensions: (!index.sparse).then(|| u32::try_from(index.dims).ok()).flatten(),
        deadline: std::time::Instant::now() + ENCODER_BATCH_WAIT,
    };
    let outputs = match crate::embed_infer::embed(&ask, batch.texts()) {
        Ok(outputs) => outputs,
        Err(InferError::QueueFull) => return Ok(None),
        Err(e) => return Err(e.into_command()),
    };
    let (made, failed) = match index.sparse {
        // The terms of a sparse model's output (026 FR-095).
        true => {
            let results: Vec<Result<Vec<(u32, f32)>, String>> = outputs
                .into_iter()
                .map(|o| match o.result {
                    Ok(Embedding::Sparse(ids)) => Ok(ids),
                    Ok(Embedding::Dense(_)) => Err("a dense model gives no terms".to_owned()),
                    Ok(Embedding::Score(_)) => Err("a cross encoder gives no terms".to_owned()),
                    Err(why) => Err(why),
                })
                .collect();
            let made = leader.encoder_term_orders(qid, batch, &results);
            (made, results.into_iter().filter_map(Result::err).collect::<Vec<String>>())
        }
        false => {
            let results: Vec<Result<Vec<f32>, String>> = outputs
                .into_iter()
                .map(|o| match o.result {
                    Ok(Embedding::Dense(v)) => Ok(v),
                    Ok(Embedding::Sparse(_)) => {
                        Err("a sparse model gives no dense vector".to_owned())
                    }
                    Ok(Embedding::Score(_)) => {
                        Err("a cross encoder gives no dense vector".to_owned())
                    }
                    Err(why) => Err(why),
                })
                .collect();
            let made = leader.encoder_orders(qid, batch, &results).map_err(|e| {
                CommandError::new(INTERNAL_ERROR, format!("embedding model {}: {e}", index.model))
            })?;
            (made, results.into_iter().filter_map(Result::err).collect())
        }
    };
    let without = made
        .orders
        .iter()
        .filter(|o| {
            o.content
                == teseladb_embed::derived::Content::NoVector(
                    teseladb_embed::derived::Reason::EncoderFailed,
                )
        })
        .count();
    embed_health::update(index.id, |h| {
        h.answered();
        if let (Some(why), true) = (failed.last(), without > 0) {
            h.refused(without as u64, why);
        }
    });
    Ok(Some(made))
}

/// The node's `--embed-provider-fail-after`, in milliseconds.
static FAIL_AFTER_MS: AtomicU64 = AtomicU64::new(30 * 60 * 1000);

/// Sets the node's `--embed-provider-fail-after`: how long an error of a whole index that retrying does not mend
/// repeats before the index turns `FAILED` (026 FR-069).
pub fn set_fail_after(period: Duration) {
    let ms = u64::try_from(period.as_millis()).unwrap_or(u64::MAX);
    FAIL_AFTER_MS.store(ms, Ordering::Relaxed);
}

/// Whether retrying may mend `e`: the provider did not answer in time, answered a 429 or a 5xx past the client's
/// retries, or the node did not send the request.
fn kind_of(e: &IndexError) -> ErrorKind {
    match e {
        IndexError::Unavailable(_) | IndexError::NotSent(_) => ErrorKind::Down,
        IndexError::Refused { .. } | IndexError::Redirect { .. } | IndexError::BadResponse(_) => {
            ErrorKind::Lasting
        }
    }
}

/// Notes in index `id`'s health what a batch of its provider gave at `now_ms` (026 FR-037, FR-069).
fn note_health(id: [u8; 12], outcome: &Outcome, now_ms: u64) {
    let fail_after = FAIL_AFTER_MS.load(Ordering::Relaxed);
    embed_health::update(id, |h| match outcome {
        Outcome::Failed(e) => h.index_error(kind_of(e), &describe(e), now_ms, fail_after),
        Outcome::Embedded { results, .. } => {
            h.answered();
            let refused: Vec<&String> = results
                .iter()
                .filter_map(|r| match r {
                    TextResult::Rejected(why) => Some(why),
                    TextResult::Vector(_) | TextResult::Score(_) => None,
                })
                .collect();
            if let Some(why) = refused.last() {
                h.refused(refused.len() as u64, why);
            }
        }
    });
}

/// The provider's answer for `texts` of `index`, in document mode with the provider's `indexingKey`.
fn embed_texts(
    backend: &mut ServerBackend,
    index: &EmbedIndex,
    texts: Vec<String>,
) -> Result<Outcome, CommandError> {
    let view = backend.embed_models()?;
    let Some(config) = view.providers.with_model(index.tenant, &index.model) else {
        return Err(CommandError::new(
            EMBEDDING_PROVIDER_UNAVAILABLE,
            format!("embedding model {} has no provider in its tenant", index.model),
        ));
    };
    let ask = ProviderAsk {
        tenant: index.tenant,
        config,
        model: &index.model,
        dimensions: u32::try_from(index.dims).unwrap_or(0),
        mode: Mode::Document,
    };
    let rings = backend.provider_rings();
    crate::embed_providers::take_for(backend, rings.as_ref(), config)?;
    let keys = rings.as_ref().map(|r| &r.keys);
    let deadline = Some(Duration::from_millis(u64::from(config.timeout_ms)));
    Ok(match crate::embed_provider::embed(keys, &ask, texts, deadline) {
        Ok(results) => Outcome::Embedded { results, tokens: 0 },
        Err(e) => Outcome::Failed(e),
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// A row reads back as it was written, and a value with bytes past it is none.
    #[test]
    fn a_row_reads_back_as_written() {
        let v = Hlc { physical: 7, logical: 2 };
        let rows = [
            DerivedRow::Pending { document: vec![1], version: v, next: 0, retired: Some(40) },
            DerivedRow::Pending { document: vec![2], version: v, next: 3, retired: None },
            DerivedRow::Stored {
                document: vec![3],
                version: v,
                passages: vec![Passage { ordinal: 0, start: 0, end: 4, vector: vec![0.5, -1.0] }],
            },
            DerivedRow::StoredTerms {
                document: vec![5],
                version: v,
                passages: vec![TermPassage {
                    ordinal: 1,
                    start: 2,
                    end: 9,
                    terms: vec![("7".to_owned(), 1.5), ("ñu".to_owned(), 0.25)],
                }],
            },
        ];
        for row in rows {
            let (key, mut value) = row.encode();
            assert_eq!(DerivedRow::decode(key.clone(), &value), Some(row));
            value.push(0);
            assert_eq!(DerivedRow::decode(key, &value), None);
        }
        let unbuilt = DerivedRow::Unbuilt { start: vec![1], end: vec![9], built: Some(2) };
        let (key, value) = unbuilt.encode();
        assert_eq!(DerivedRow::decode(key, &value), Some(unbuilt));
        let unread = DerivedRow::Unread { document: vec![4], version: v };
        let (key, value) = unread.encode();
        assert_eq!(DerivedRow::decode(key, &value), Some(unread));
        // 026 T345 (FR-095): stored terms become the terms of their version, a «no vector» order none.
        let terms = TermPassage { ordinal: 0, start: 0, end: 4, terms: vec![("7".into(), 2.0)] };
        let row = DerivedRow::StoredTerms { document: vec![6], version: v, passages: vec![terms] };
        let got = terms_of(row).expect("the terms of a version");
        assert_eq!((got.key, got.version), (vec![6], v));
        assert_eq!(got.passages[0].terms, vec![("7".to_owned(), 2.0)]);
        let none = DerivedRow::Stored { document: vec![6], version: v, passages: vec![] };
        assert!(terms_of(none).expect("a version without terms").passages.is_empty());
        assert!(terms_of(DerivedRow::Unread { document: vec![6], version: v }).is_none());
        assert_eq!(below(v), Hlc { physical: 7, logical: 1 });
        assert_eq!(below(Hlc { physical: 7, logical: 0 }), Hlc { physical: 6, logical: u32::MAX });
    }

    /// A build goes in orders of at most 1 MiB of keys and versions, and a range without documents gets one empty
    /// order, which notes the build.
    #[test]
    fn a_build_is_cut_into_orders_of_at_most_one_mib() {
        assert_eq!(backfill_orders(Vec::new()), vec![Vec::new()]);
        let v = Hlc { physical: 1, logical: 0 };
        let key = vec![7u8; 1000];
        let per = BACKFILL_BYTES / (key.len() + BACKFILL_DOCUMENT);
        let orders = backfill_orders(vec![(key, v); per + 1]);
        let sizes: Vec<usize> = orders.iter().map(Vec::len).collect();
        assert_eq!(sizes, vec![per, 1]);
    }

    /// Only a range that built nothing, of an index at its first definition, keeps the versions it already embedded
    /// out of the build: after a change of definition its derived writes may be of the earlier one.
    #[test]
    fn only_a_build_of_the_first_definition_in_a_range_that_built_none_is_a_first_build() {
        let first = teseladb_embed::derived::FIRST_DEFINITION;
        assert!(first_build(None, first));
        assert!(!first_build(None, first + 1), "a changed definition the range never built");
        assert!(!first_build(Some(first), first + 1), "a rebuild");
    }
}
