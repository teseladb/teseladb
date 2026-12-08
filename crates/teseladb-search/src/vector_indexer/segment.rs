//! The segment of one range of a `vectorSearch` index: its documents, the graph of each vector
//! field over them, the tombstones a change leaves and the compaction that drops them, and the segment
//! file it is written to and read back from (011 FR-013, 026 FR-035).

use std::collections::BTreeMap;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_keys::Hlc;
use teseladb_types::GroupId;

use super::field::{Field, Graph, Owner};
use crate::analysis::ANALYZERS_VERSION;
use crate::embed_source::{
    EmbedJob, EmbedTally, PassageVector, embed_counted, embed_passages, text_of,
};
use crate::index::{DumpError, mark_name};
use crate::query::search::value_at;
use crate::segment::data::{DocEntry, Passage, SegmentData, VectorData};
use crate::segment::file::{self, Segment as File};
use crate::segment::hnsw::{GraphParams, Hnsw};
use crate::segment::passages::{is_held, rows_of, write_held};

/// A segment drops its tombstones from its graphs once more than one node in this many is one: each
/// compaction then follows at least a third as many changes as the nodes it keeps, so renumbering
/// them costs a constant per change, and it compares only the nodes next to the tombstones.
pub(super) const TOMBSTONE_SHARE: usize = 4;

/// A document of a segment: its value, its bytes for the prefilter, its node and, in each graph,
/// the run of graph nodes that are its passages.
#[derive(Clone, Debug)]
pub(super) struct Stored {
    pub(super) doc: Document,
    pub(super) bytes: Vec<u8>,
    pub(super) node: u32,
    /// `(first, count)` of its graph nodes, one per field: one node for a `vector` field, one per
    /// passage for an automatic embedding field (026 FR-035).
    pub(super) spans: Vec<(u32, u32)>,
    /// Its embedded passages, of every automatic embedding field.
    pub(super) embedded: u64,
    /// Whether the tenant's `maxPassagesPerIndex` left passages of it out of the index: it is embedded again once
    /// the cap leaves room (026 FR-071, [`held`]).
    pub(super) held: bool,
}

/// The embedded passages of a document, one list per field (empty for a `vector` field); no list
/// at all in an index without automatic embedding fields.
pub(super) type Slots = Vec<Vec<PassageVector>>;

/// The segment of one range `[start, end)` (an empty `end` has no upper bound).
#[derive(Clone, Debug)]
pub(super) struct Segment {
    pub(super) start: Vec<u8>,
    pub(super) end: Vec<u8>,
    pub(super) docs: BTreeMap<Vec<u8>, Stored>,
    /// The key of each document node, in the order they were linked; `None` for a tombstone, a
    /// version deleted or replaced since.
    pub(super) nodes: Vec<Option<Vec<u8>>>,
    /// Tombstones among the nodes.
    pub(super) dead: usize,
    pub(super) graphs: Vec<Graph>,
    /// Whether the segment took documents it has not linked, and has to be built again.
    pub(super) stale: bool,
    /// The embedded passages of the documents it took from other segments, until it is built
    /// again: they are not embedded twice (026 FR-035).
    pub(super) carried: BTreeMap<Vec<u8>, Slots>,
    /// The embedded passages of its live documents, of every automatic embedding field (026
    /// FR-045).
    pub(super) vectors: u64,
    /// Its documents with passages the tenant's cap left out (026 FR-071).
    pub(super) held: u64,
    /// Bytes of the keys and stored bytes of its live documents, for [`VectorIndexer::memory_bytes`].
    pub(super) stored_bytes: u64,
}

impl Segment {
    pub(super) fn new(start: Vec<u8>, end: Vec<u8>, fields: &[Field]) -> Segment {
        let graphs = fields.iter().map(|f| f.graph(Vec::new(), Vec::new())).collect();
        Segment {
            start,
            end,
            docs: BTreeMap::new(),
            nodes: Vec::new(),
            dead: 0,
            graphs,
            stale: false,
            carried: BTreeMap::new(),
            vectors: 0,
            held: 0,
            stored_bytes: 0,
        }
    }

    /// An estimate of the bytes the segment takes, from counts kept as it changes: each live document twice (its
    /// value and its bytes) with its key, the nodes, and each graph with the owners of its nodes.
    pub(super) fn memory_bytes(&self) -> u64 {
        const PER_DOCUMENT: u64 = 96;
        const PER_NODE: u64 = 32;
        let owner = std::mem::size_of::<Owner>() as u64;
        let docs = 2 * self.stored_bytes + self.docs.len() as u64 * PER_DOCUMENT;
        let graphs: u64 =
            self.graphs.iter().map(|g| g.hnsw.memory_bytes() + g.owners.len() as u64 * owner).sum();
        docs + self.nodes.len() as u64 * PER_NODE + graphs
    }

    /// The embedded passages of field `i` of a document linked here as `stored`.
    pub(super) fn linked(&self, i: usize, stored: &Stored) -> Vec<PassageVector> {
        let (Some(g), Some(&(first, count))) = (self.graphs.get(i), stored.spans.get(i)) else {
            return Vec::new();
        };
        let vectors = g.hnsw.vectors();
        (first..first + count)
            .filter_map(|n| {
                let o = g.owners.get(n as usize)?;
                let vector = vectors.get(n as usize)?.clone()?;
                Some(PassageVector { ordinal: o.ordinal, start: o.start, end: o.end, vector })
            })
            .collect()
    }

    /// The embedded passages of field `i` of the document of `key`: those it carried from another
    /// segment, or those linked in this one.
    pub(super) fn passages_of(&self, i: usize, key: &[u8]) -> Vec<PassageVector> {
        match (self.carried.get(key), self.docs.get(key)) {
            (Some(slots), _) => slots.get(i).cloned().unwrap_or_default(),
            (None, Some(stored)) => self.linked(i, stored),
            (None, None) => Vec::new(),
        }
    }

    /// The embedded passages of the document of `key`, one list per field; none without an
    /// automatic embedding field.
    pub(super) fn embedded_of(&self, fields: &[Field], key: &[u8]) -> Slots {
        if fields.iter().all(|f| f.auto.is_none()) {
            return Vec::new();
        }
        let slot = |(i, f): (usize, &Field)| match f.auto {
            Some(_) => self.passages_of(i, key),
            None => Vec::new(),
        };
        fields.iter().enumerate().map(slot).collect()
    }

    /// Builds the graphs again with the documents in key order, each with its passages. The
    /// embedded passages come from the graphs or, for a document taken from another segment, from
    /// what it carried.
    pub(super) fn rebuild(&mut self, fields: &[Field]) {
        let Layout { vectors, owners, docs } = self.laid_out(fields);
        let graphs =
            fields.iter().zip(vectors.into_iter().zip(owners)).map(|(f, (v, o))| f.graph(v, o));
        self.take_layout(docs, graphs.collect());
    }

    /// The graph nodes of the documents in key order, each with its passages, as [`Segment::rebuild`] links them.
    fn laid_out(&self, fields: &[Field]) -> Layout {
        let mut layout = Layout {
            vectors: vec![Vec::new(); fields.len()],
            owners: vec![Vec::new(); fields.len()],
            docs: Vec::with_capacity(self.docs.len()),
        };
        for (node, (key, stored)) in self.docs.iter().enumerate() {
            let node = node as u32;
            let mut slot = self.embedded_of(fields, key);
            let (mut spans, mut embedded) = (Vec::with_capacity(fields.len()), 0);
            for (i, f) in fields.iter().enumerate() {
                let (vectors, owners) = (&mut layout.vectors[i], &mut layout.owners[i]);
                let first = vectors.len() as u32;
                let taken = slot.get_mut(i).map(std::mem::take).unwrap_or_default();
                embedded += push_passages(f, &stored.doc, node, taken, (vectors, owners));
                spans.push((first, vectors.len() as u32 - first));
            }
            layout.docs.push((spans, embedded));
        }
        layout
    }

    /// Numbers the documents in key order with the spans and embedded passages of `docs` ([`Layout::docs`]), with
    /// `graphs` over their nodes.
    fn take_layout(&mut self, docs: Vec<(Vec<(u32, u32)>, u64)>, graphs: Vec<Graph>) {
        self.carried.clear();
        let mut total = 0u64;
        for ((node, stored), (spans, embedded)) in self.docs.values_mut().enumerate().zip(docs) {
            stored.node = node as u32;
            stored.spans = spans;
            stored.embedded = embedded;
            total += embedded;
        }
        self.held = self.docs.values().filter(|d| d.held).count() as u64;
        self.stored_bytes = self.docs.iter().map(|(k, d)| stored_size(k, d)).sum();
        self.graphs = graphs;
        self.nodes = self.docs.keys().cloned().map(Some).collect();
        self.dead = 0;
        self.stale = false;
        self.vectors = total;
    }

    /// Takes `held`, the graph of each automatic embedding field over its passages of the documents in key order (a
    /// segment file's), when each is one [`Segment::rebuild`] could have linked: no passage is linked again (026
    /// FR-028, FR-035). A `vector` field's graph is linked from the documents, as the file holds none. False, and
    /// nothing changed, when the graph of an automatic embedding field with passages is missing or differs.
    fn take_graphs(&mut self, fields: &[Field], held: Vec<Option<Hnsw>>) -> bool {
        let Layout { vectors, owners, docs } = self.laid_out(fields);
        // A field without passages has no graph in the file, and links none.
        let fit = |f: &Field, g: &Option<Hnsw>, v: &[Option<Vec<f32>>]| match g {
            Some(g) => f.auto.is_none() || f.fits(g, v),
            None => f.auto.is_none() || v.is_empty(),
        };
        if !fields.iter().zip(held.iter().zip(&vectors)).all(|(f, (g, v))| fit(f, g, v)) {
            return false;
        }
        let parts = fields.iter().zip(held).zip(vectors.into_iter().zip(owners));
        let graphs = parts.map(|((f, g), (v, o))| match g.filter(|_| f.auto.is_some()) {
            Some(hnsw) => Graph { path: f.path.clone(), hnsw, owners: o },
            None => f.graph(v, o),
        });
        self.take_layout(docs, graphs.collect());
        true
    }

    /// Drops the tombstones from the graphs, numbering the documents in key order as [`Segment::rebuild`] does: the
    /// nodes next to a dropped one take its neighbours and no passage is linked again ([`Hnsw::compaction`], 026
    /// FR-028), so the work grows with the tombstones and not with the segment. False, and nothing changed, when a
    /// graph lacks a passage of a document (one taken from another segment and not linked yet).
    fn compact(&mut self) -> bool {
        if self.stale || !self.carried.is_empty() {
            return false;
        }
        let mut orders: Vec<Vec<u32>> = vec![Vec::new(); self.graphs.len()];
        let mut owners: Vec<Vec<Owner>> = vec![Vec::new(); self.graphs.len()];
        let mut spans: Vec<Vec<(u32, u32)>> = Vec::with_capacity(self.docs.len());
        for (node, stored) in self.docs.values().enumerate() {
            let mut doc_spans = Vec::with_capacity(self.graphs.len());
            for (i, g) in self.graphs.iter().enumerate() {
                let Some(&(first, count)) = stored.spans.get(i) else { return false };
                let Some(own) = g.owners.get(first as usize..(first + count) as usize) else {
                    return false;
                };
                doc_spans.push((orders[i].len() as u32, count));
                orders[i].extend(first..first + count);
                owners[i].extend(own.iter().map(|o| Owner { node: node as u32, ..*o }));
            }
            spans.push(doc_spans);
        }
        let plans: Option<Vec<_>> =
            self.graphs.iter().zip(&orders).map(|(g, o)| g.hnsw.compaction(o)).collect();
        let Some(plans) = plans else { return false };
        for ((g, plan), own) in self.graphs.iter_mut().zip(plans).zip(owners) {
            g.hnsw.compact(plan);
            g.owners = own;
        }
        for ((node, stored), s) in self.docs.values_mut().enumerate().zip(spans) {
            stored.node = node as u32;
            stored.spans = s;
        }
        self.nodes = self.docs.keys().cloned().map(Some).collect();
        self.dead = 0;
        true
    }

    /// Makes the node of `key`, if any, a tombstone, with every passage of its version.
    pub(super) fn bury(&mut self, key: &[u8]) -> Option<Stored> {
        let old = self.docs.remove(key)?;
        // A segment that took documents counts its passages again when it is built.
        if !self.stale {
            self.vectors = self.vectors.saturating_sub(old.embedded);
            self.held = self.held.saturating_sub(u64::from(old.held));
            self.stored_bytes = self.stored_bytes.saturating_sub(stored_size(key, &old));
        }
        self.carried.remove(key);
        self.nodes[old.node as usize] = None;
        self.dead += 1;
        Some(old)
    }

    /// Links `doc` as the newest version of `key`, with the passages of its automatic embedding
    /// fields taken from `embedded` (one list per field; empty without such a field); `held` when the tenant's cap
    /// left some of them out.
    pub(super) fn link(
        &mut self,
        fields: &[Field],
        (key, doc): (Vec<u8>, Document),
        embedded: &mut [Vec<PassageVector>],
        held: bool,
    ) {
        let node = self.nodes.len() as u32;
        let mut spans = Vec::with_capacity(fields.len());
        let mut count = 0;
        for (i, (f, g)) in fields.iter().zip(&mut self.graphs).enumerate() {
            let first = g.owners.len() as u32;
            let taken = embedded.get_mut(i).map(std::mem::take).unwrap_or_default();
            let mut vectors = Vec::new();
            count += push_passages(f, &doc, node, taken, (&mut vectors, &mut g.owners));
            for v in vectors {
                g.hnsw.push(v);
            }
            spans.push((first, g.owners.len() as u32 - first));
        }
        self.vectors += count;
        self.held += u64::from(held);
        self.nodes.push(Some(key.clone()));
        let bytes = doc.to_bytes().unwrap_or_default();
        let stored = Stored { doc, bytes, node, spans, embedded: count, held };
        self.stored_bytes += stored_size(&key, &stored);
        self.docs.insert(key, stored);
    }

    /// Builds the segment again when it took documents, and drops its tombstones from the graphs when they pass the
    /// share of its nodes ([`Segment::compact`]).
    pub(super) fn settle(&mut self, fields: &[Field]) {
        if self.stale {
            return self.rebuild(fields);
        }
        if self.dead * TOMBSTONE_SHARE > self.nodes.len() && !self.compact() {
            self.rebuild(fields);
        }
    }

    /// This segment as a segment file covering the versions up to `mark`: its documents in key
    /// order and, for each automatic embedding field, its passages with their vectors (026
    /// FR-035). A `vector` field's vectors are read again from the documents.
    pub(super) fn dump(&self, fields: &[Field], mark: Hlc) -> Vec<u8> {
        let mut data = SegmentData::new(GroupId(0), &mark_name(mark), ANALYZERS_VERSION);
        for stored in self.docs.values() {
            data.stored.push(Some(stored.bytes.clone()));
        }
        data.docs = self.docs.keys().map(|key| DocEntry { key: key.clone(), ts: mark }).collect();
        write_held(self.docs.values().map(|d| d.held), &mut data);
        let mut held = BTreeMap::new();
        for (i, f) in fields.iter().enumerate().filter(|(_, f)| f.auto.is_some()) {
            let mut rows = Vec::new();
            let mut values = Vec::new();
            for (n, key) in self.docs.keys().enumerate() {
                for p in self.passages_of(i, key) {
                    let (ordinal, start, end) = (p.ordinal, p.start, p.end);
                    rows.push(Passage { doc: n as u32, ordinal, start, end });
                    values.push(Some(p.vector));
                }
            }
            if rows.is_empty() {
                continue;
            }
            if let Some(g) = self.graph_in_file_order(i) {
                held.insert(f.path.clone(), g);
            }
            let (dims, similarity, quantization) = (f.dims, f.similarity, f.quantization);
            if f.params != GraphParams::default() {
                data.graphs.insert(f.path.clone(), f.params);
            }
            if let Some(p) = f.candidate_dims() {
                data.candidate_dims.insert(f.path.clone(), p);
            }
            data.vectors
                .insert(f.path.clone(), VectorData { dims, similarity, quantization, values });
            data.passages.insert(f.path.clone(), rows);
        }
        file::build_with_graphs(&data, &held)
    }

    /// The graph of field `i` over the passages of the live documents, numbered as the file's passages, documents in
    /// key order and each one's passages in their order (026 FR-028, FR-035): the dump writes it instead of linking
    /// every passage again. The passages of the versions deleted or replaced since they were linked (tombstones) are
    /// dropped, and the nodes next to them take their neighbours ([`Hnsw::compacted`]). `None` when the graph lacks
    /// passages of the file (documents taken from another segment and not linked yet): the file's graph is then linked
    /// again; one whose passages without a vector the file leaves out is too ([`file::build_with_graphs`]).
    fn graph_in_file_order(&self, i: usize) -> Option<Hnsw> {
        if self.stale || !self.carried.is_empty() {
            return None;
        }
        let g = self.graphs.get(i)?;
        let mut order = Vec::with_capacity(g.owners.len());
        for stored in self.docs.values() {
            let &(first, count) = stored.spans.get(i)?;
            order.extend(first..first + count);
        }
        g.hnsw.compacted(&order)
    }

    /// The segment of range `[start, end)` that file `bytes` written by [`Segment::dump`] holds,
    /// built with the passages it carries: none is embedded again. A segment without a field's
    /// `passages` section (format version 1) has one passage per document, over its whole text.
    pub(super) fn load(
        fields: &[Field],
        (start, end): (&[u8], &[u8]),
        bytes: &[u8],
    ) -> Result<Segment, DumpError> {
        crate::index::applied_of(bytes)?;
        let file = File::open(bytes)?;
        let data = file.to_data()?;
        let corrupt = |what: &'static str| DumpError::Corrupt(what);
        let mut s = Segment::new(start.to_vec(), end.to_vec(), fields);
        let mut docs = Vec::with_capacity(data.docs.len());
        for (entry, stored) in data.docs.iter().zip(&data.stored) {
            let bytes = stored.as_deref().ok_or(corrupt("segment: stored document"))?;
            let raw = RawDoc::from_bytes(bytes).map_err(|_| corrupt("segment: stored document"))?;
            docs.push((entry.key.clone(), Document::from(raw), bytes.to_vec()));
        }
        let auto = fields.iter().any(|f| f.auto.is_some());
        let mut slots: Vec<Slots> = match auto {
            true => vec![vec![Vec::new(); fields.len()]; docs.len()],
            false => Vec::new(),
        };
        for (i, f) in fields.iter().enumerate().filter(|(_, f)| f.auto.is_some()) {
            let whole = !data.passages.contains_key(&f.path);
            for (row, vector) in rows_of(&data, &f.path) {
                let slot = slots.get_mut(row.doc as usize).ok_or(corrupt("segment: passage"))?;
                let Some(vector) = vector.clone() else { continue };
                let end = match whole {
                    true => text_len(text_of(value_at(&docs[row.doc as usize].1, &f.path))),
                    false => row.end,
                };
                let (ordinal, start) = (row.ordinal, row.start);
                slot[i].push(PassageVector { ordinal, start, end, vector });
            }
        }
        let mut slots = slots.into_iter();
        for (n, (key, doc, bytes)) in docs.into_iter().enumerate() {
            if let Some(slot) = slots.next() {
                s.carried.insert(key.clone(), slot);
            }
            let held = is_held(&data, n);
            let stored = Stored { doc, bytes, node: 0, spans: Vec::new(), embedded: 0, held };
            s.docs.insert(key, stored);
        }
        // The file's graph of each automatic embedding field, when it is the one the segment would link (a graph of
        // the first components is linked again).
        let held = fields.iter().map(|f| f.auto.as_ref().and_then(|_| file.vectors(&f.path)));
        if !s.take_graphs(fields, held.collect()) {
            s.rebuild(fields);
        }
        Ok(s)
    }
}

/// The graph nodes of a segment's documents in key order, by field, before they are linked or taken.
struct Layout {
    /// The vector of each node.
    vectors: Vec<Vec<Option<Vec<f32>>>>,
    /// What each node stands for.
    owners: Vec<Vec<Owner>>,
    /// Per document, its `(first, count)` of nodes in each field and its embedded passages.
    docs: Vec<(Vec<(u32, u32)>, u64)>,
}

/// The bytes of the key and the stored bytes of a document.
pub(super) fn stored_size(key: &[u8], stored: &Stored) -> u64 {
    (key.len() + stored.bytes.len()) as u64
}

/// The bytes of a text, as a passage offset.
pub(super) fn text_len(text: Option<&str>) -> u32 {
    text.map_or(0, |t| u32::try_from(t.len()).unwrap_or(u32::MAX))
}

/// The passages of automatic embedding field `f` whose value is `value`, embedded by `job` in steps of `budget`
/// tokens into `slot`, at most `room` of them: those past it count as dropped in `tally`. False when a text gave no
/// vector.
pub(super) fn embed_field<J: EmbedJob>(
    f: &Field,
    job: &mut J,
    value: Option<&Value>,
    (budget, room): (u32, usize),
    tally: &mut EmbedTally,
    slot: &mut Vec<PassageVector>,
) -> bool {
    if let Some(config) = &f.chunks {
        return embed_passages(job, value, (config, room), (budget, f.dims), tally, slot);
    }
    let Some(text) = text_of(value) else { return true };
    if room == 0 {
        tally.passages_dropped = tally.passages_dropped.saturating_add(1);
        return true;
    }
    match embed_counted(job, text, budget, f.dims, tally) {
        Some(vector) => {
            slot.push(PassageVector { ordinal: 0, start: 0, end: text_len(Some(text)), vector });
            true
        }
        None => false,
    }
}

/// Adds the graph nodes of field `f` of document `doc`, linked at `node`, to `vectors` and
/// `owners`: the document's own vector for a `vector` field, or one node per embedded passage of
/// `passages`. Gives the passages added.
pub(super) fn push_passages(
    f: &Field,
    doc: &Document,
    node: u32,
    passages: Vec<PassageVector>,
    (vectors, owners): (&mut Vec<Option<Vec<f32>>>, &mut Vec<Owner>),
) -> u64 {
    if f.nested.is_some() {
        // One node per nested element with a vector; the passages count stays the embedded ones.
        for (ordinal, v) in f.nested_vectors(doc).into_iter().filter(|(_, v)| v.is_some()) {
            owners.push(Owner { node, ordinal, start: 0, end: 0 });
            vectors.push(v);
        }
        return 0;
    }
    if f.auto.is_none() {
        vectors.push(f.vector(doc));
        owners.push(Owner { node, ordinal: 0, start: 0, end: 0 });
        return 0;
    }
    let count = passages.len() as u64;
    for p in passages {
        owners.push(Owner { node, ordinal: p.ordinal, start: p.start, end: p.end });
        vectors.push(Some(p.vector));
    }
    count
}
