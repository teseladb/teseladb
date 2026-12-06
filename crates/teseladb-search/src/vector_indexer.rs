//! The segments of a `vectorSearch` index, one per range of its collection (011 FR-005, FR-013,
//! FR-017): each segment keeps its range's documents and, for each vector field of the
//! definition, an HNSW graph of their vectors (T031). A change links the new versions into the
//! graphs and leaves the old ones as tombstones, which a query walks but never returns; a segment
//! whose tombstones pass a share of its nodes, or that takes documents from another range when
//! ranges split or merge, is built again whole in key order. A query searches every segment's graph (or scores every vector with `exact`), keeps the
//! documents the prefilter accepts and gives the `limit` best of all segments, with the scores
//! the reference search server gives (`crate::vector`).
//!
//! A document's vector is an array of numbers or a BSON vector (`BinData` subtype 9) of
//! `float32` or `int8`, with as many components as the field's `numDimensions`; any other value
//! is not indexed, as the reference search server leaves it out (measured 01-11-2026: a vector of 2 components in a
//! field of 3 and a string are not found).
//!
//! An `autoEmbed` or `text` field (026 FR-031) has a graph over its path like a `vector` field,
//! whose vectors [`VectorIndexer::apply_with`] takes from the embedding jobs of an
//! [`EmbedSource`] when it applies each version. Rebuilding a segment, or splitting and merging
//! ranges, keeps those vectors without embedding again (FR-035).

use std::collections::BTreeMap;

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_keys::Hlc;
use teseladb_mql::{Filter, MatchContext, NoExtensions};
use teseladb_types::GroupId;

use crate::analysis::ANALYZERS_VERSION;
use teseladb_embed::chunk::{ChunkConfig, ChunkingSpec, DEFAULT_MAX_TOKENS, MIN_MAX_TOKENS};

use crate::definition::graph::{GraphOptions, IndexingMethod};
use crate::definition::{AutoEmbedField, Chunking, VectorDefinition, VectorField};
pub use crate::embed_source::PassageVector;
use crate::embed_source::{
    EmbedJob, EmbedSource, EmbedTally, NoJob, embed_counted, embed_passages, text_of,
};
use crate::index::{DumpError, mark_name};
use crate::indexer::{Found, FoundPassage, SegmentFile};
use crate::query::search::{SearchError, value_at};
use crate::query::vector_search::VectorQuery;
use crate::query::vector_search::passages::{Candidate, Grouped, group};
use crate::segment::data::{DocEntry, Passage, SegmentData, VectorData};
use crate::segment::file::{self, Segment as File};
use crate::segment::hnsw::{DEFAULT_EF_CONSTRUCTION, DEFAULT_M, GraphParams, Hnsw};
use crate::segment::passages::{is_held, rows_of, write_held};
use crate::vector::{self, Quantization, Similarity};
use nested::{compile, element_bytes};

mod derived;
pub use derived::{DerivedContent, DerivedVectors};

/// The BSON binary subtype of a vector.
const VECTOR_SUBTYPE: u8 = 9;
/// The `dtype` byte of a vector of `float32`.
const FLOAT32: u8 = 0x27;
/// The `dtype` byte of a vector of `int8`.
const INT8: u8 = 0x03;

/// A segment is built again whole once more than one node in this many is a tombstone: each
/// rebuild then follows at least a third as many changes as the documents it links, so building
/// costs a constant number of links per change.
const TOMBSTONE_SHARE: usize = 4;

/// A document of a segment: its value, its bytes for the prefilter, its node and, in each graph,
/// the run of graph nodes that are its passages.
#[derive(Clone, Debug)]
struct Stored {
    doc: Document,
    bytes: Vec<u8>,
    node: u32,
    /// `(first, count)` of its graph nodes, one per field: one node for a `vector` field, one per
    /// passage for an automatic embedding field (026 FR-035).
    spans: Vec<(u32, u32)>,
    /// Its embedded passages, of every automatic embedding field.
    embedded: u64,
    /// Whether the tenant's `maxPassagesPerIndex` left passages of it out of the index: it is embedded again once
    /// the cap leaves room (026 FR-071, [`held`]).
    held: bool,
}

/// The graph of one vector field: a node per document of the segment for a `vector` field, a
/// node per passage for an automatic embedding field.
#[derive(Clone, Debug)]
struct Graph {
    path: String,
    hnsw: Hnsw,
    /// The document node and the passage of each graph node.
    owners: Vec<Owner>,
}

/// What a graph node stands for: the passage `ordinal` (bytes `start..end`) of the document
/// linked at `node`; ordinal 0 over no bytes for a `vector` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Owner {
    node: u32,
    ordinal: u32,
    start: u32,
    end: u32,
}

/// A vector field of the definition.
#[derive(Clone, Debug)]
struct Field {
    path: String,
    dims: usize,
    similarity: Similarity,
    quantization: Quantization,
    /// The automatic embedding field whose text gives the vectors; none for a `vector` field.
    auto: Option<AutoEmbedField>,
    /// How its text is cut into passages, when it has `chunking` (026 FR-022).
    chunks: Option<ChunkConfig>,
    /// `maxEdges` and `numEdgeCandidates` of its `hnswOptions` (026 FR-077).
    params: GraphParams,
    /// For a `vector` field under `nestedRoot`, the path of the elements and the field's path
    /// inside each: each element is a vector of its document (026 FR-073).
    nested: Option<(String, String)>,
}

/// The graph parameters of `options`, a field's `hnswOptions` or their defaults.
fn graph_params(options: &GraphOptions) -> GraphParams {
    let o = options.hnsw_options();
    GraphParams {
        max_edges: usize::try_from(o.max_edges).unwrap_or(DEFAULT_M),
        num_edge_candidates: usize::try_from(o.num_edge_candidates)
            .unwrap_or(DEFAULT_EF_CONSTRUCTION),
        flat: options.method() == IndexingMethod::Flat,
    }
}

impl Field {
    /// The vector of `doc` this field indexes, if it has a usable one; an automatic embedding
    /// field has its vectors from the embedding jobs, never from the document.
    fn vector(&self, doc: &Document) -> Option<Vec<f32>> {
        if self.auto.is_some() {
            return None;
        }
        self.usable(value_at(doc, &self.path))
    }

    /// The vector of `value`, if it is one this field takes.
    fn usable(&self, value: Option<&Value>) -> Option<Vec<f32>> {
        let v = value.and_then(vector_of)?;
        Some(v).filter(|v| v.len() == self.dims && v.iter().all(|x| x.is_finite()))
    }

    /// The vector of each nested element of `doc`, by ordinal (026 FR-073): the elements of the
    /// array at the root, or the one document there.
    fn nested_vectors(&self, doc: &Document) -> Vec<(u32, Option<Vec<f32>>)> {
        let Some((root, sub)) = &self.nested else { return Vec::new() };
        let elements: Vec<&Value> = match value_at(doc, root) {
            Some(Value::Array(items)) => items.iter().collect(),
            Some(v @ Value::Document(_)) => vec![v],
            _ => Vec::new(),
        };
        elements
            .into_iter()
            .enumerate()
            .map(|(i, e)| {
                let v = match e {
                    Value::Document(d) => self.usable(value_at(d, sub)),
                    _ => None,
                };
                (u32::try_from(i).unwrap_or(u32::MAX), v)
            })
            .collect()
    }

    /// An `autoEmbed` or `text` field with its dimensions known: its graph is over its path.
    fn auto(f: &AutoEmbedField) -> Option<Field> {
        let dims = usize::try_from(f.dimensions?).ok()?;
        let (similarity, quantization) = auto_space(f);
        let (path, auto) = (f.source.clone(), Some(f.clone()));
        let chunks = f.chunking.as_ref().and_then(chunk_config);
        let params = graph_params(&f.graph);
        Some(Field { path, dims, similarity, quantization, auto, chunks, params, nested: None })
    }

    fn graph(&self, vectors: Vec<Option<Vec<f32>>>, owners: Vec<Owner>) -> Graph {
        let space = (self.similarity, self.quantization);
        let hnsw = Hnsw::build_with(self.dims, space, self.params, vectors);
        Graph { path: self.path.clone(), hnsw, owners }
    }
}

/// The chunker's configuration of a stored `chunking`, whose values the definition already
/// checked against the model; none when they no longer check.
pub(crate) fn chunk_config(c: &Chunking) -> Option<ChunkConfig> {
    let max = c.max_tokens.and_then(|n| usize::try_from(n).ok());
    let spec = ChunkingSpec {
        strategy: c.strategy,
        max_tokens: c.max_tokens,
        overlap_tokens: c.overlap_tokens,
        format: c.format,
    };
    spec.resolve(Some(max.unwrap_or(DEFAULT_MAX_TOKENS).max(MIN_MAX_TOKENS))).ok()
}

/// The embedded passages of a document, one list per field (empty for a `vector` field); no list
/// at all in an index without automatic embedding fields.
type Slots = Vec<Vec<PassageVector>>;

/// The segment of one range `[start, end)` (an empty `end` has no upper bound).
#[derive(Clone, Debug)]
struct Segment {
    start: Vec<u8>,
    end: Vec<u8>,
    docs: BTreeMap<Vec<u8>, Stored>,
    /// The key of each document node, in the order they were linked; `None` for a tombstone, a
    /// version deleted or replaced since.
    nodes: Vec<Option<Vec<u8>>>,
    /// Tombstones among the nodes.
    dead: usize,
    graphs: Vec<Graph>,
    /// Whether the segment took documents it has not linked, and has to be built again.
    stale: bool,
    /// The embedded passages of the documents it took from other segments, until it is built
    /// again: they are not embedded twice (026 FR-035).
    carried: BTreeMap<Vec<u8>, Slots>,
    /// The embedded passages of its live documents, of every automatic embedding field (026
    /// FR-045).
    vectors: u64,
    /// Its documents with passages the tenant's cap left out (026 FR-071).
    held: u64,
    /// Bytes of the keys and stored bytes of its live documents, for [`VectorIndexer::memory_bytes`].
    stored_bytes: u64,
}

impl Segment {
    fn new(start: Vec<u8>, end: Vec<u8>, fields: &[Field]) -> Segment {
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
    fn memory_bytes(&self) -> u64 {
        const PER_DOCUMENT: u64 = 96;
        const PER_NODE: u64 = 32;
        let owner = std::mem::size_of::<Owner>() as u64;
        let docs = 2 * self.stored_bytes + self.docs.len() as u64 * PER_DOCUMENT;
        let graphs: u64 =
            self.graphs.iter().map(|g| g.hnsw.memory_bytes() + g.owners.len() as u64 * owner).sum();
        docs + self.nodes.len() as u64 * PER_NODE + graphs
    }

    /// The embedded passages of field `i` of a document linked here as `stored`.
    fn linked(&self, i: usize, stored: &Stored) -> Vec<PassageVector> {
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
    fn passages_of(&self, i: usize, key: &[u8]) -> Vec<PassageVector> {
        match (self.carried.get(key), self.docs.get(key)) {
            (Some(slots), _) => slots.get(i).cloned().unwrap_or_default(),
            (None, Some(stored)) => self.linked(i, stored),
            (None, None) => Vec::new(),
        }
    }

    /// The embedded passages of the document of `key`, one list per field; none without an
    /// automatic embedding field.
    fn embedded_of(&self, fields: &[Field], key: &[u8]) -> Slots {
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
    fn rebuild(&mut self, fields: &[Field]) {
        let slots: Vec<Slots> = self.docs.keys().map(|k| self.embedded_of(fields, k)).collect();
        self.carried.clear();
        let mut vectors: Vec<Vec<Option<Vec<f32>>>> = vec![Vec::new(); fields.len()];
        let mut owners: Vec<Vec<Owner>> = vec![Vec::new(); fields.len()];
        let mut total = 0u64;
        for ((node, stored), mut slot) in self.docs.values_mut().enumerate().zip(slots) {
            let node = node as u32;
            stored.node = node;
            stored.spans.clear();
            stored.embedded = 0;
            for (i, f) in fields.iter().enumerate() {
                let first = vectors[i].len() as u32;
                let taken = slot.get_mut(i).map(std::mem::take).unwrap_or_default();
                stored.embedded +=
                    push_passages(f, &stored.doc, node, taken, (&mut vectors[i], &mut owners[i]));
                stored.spans.push((first, vectors[i].len() as u32 - first));
            }
            total += stored.embedded;
        }
        self.held = self.docs.values().filter(|d| d.held).count() as u64;
        self.stored_bytes = self.docs.iter().map(|(k, d)| stored_size(k, d)).sum();
        self.graphs = fields
            .iter()
            .zip(vectors.into_iter().zip(owners))
            .map(|(f, (v, o))| f.graph(v, o))
            .collect();
        self.nodes = self.docs.keys().cloned().map(Some).collect();
        self.dead = 0;
        self.stale = false;
        self.vectors = total;
    }

    /// Makes the node of `key`, if any, a tombstone, with every passage of its version.
    fn bury(&mut self, key: &[u8]) -> Option<Stored> {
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
    fn link(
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

    /// Builds the segment again when it took documents or has too many tombstones.
    fn settle(&mut self, fields: &[Field]) {
        if self.stale || self.dead * TOMBSTONE_SHARE > self.nodes.len() {
            self.rebuild(fields);
        }
    }

    /// This segment as a segment file covering the versions up to `mark`: its documents in key
    /// order and, for each automatic embedding field, its passages with their vectors (026
    /// FR-035). A `vector` field's vectors are read again from the documents.
    fn dump(&self, fields: &[Field], mark: Hlc) -> Vec<u8> {
        let mut data = SegmentData::new(GroupId(0), &mark_name(mark), ANALYZERS_VERSION);
        for stored in self.docs.values() {
            data.stored.push(Some(stored.bytes.clone()));
        }
        data.docs = self.docs.keys().map(|key| DocEntry { key: key.clone(), ts: mark }).collect();
        write_held(self.docs.values().map(|d| d.held), &mut data);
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
            let (dims, similarity, quantization) = (f.dims, f.similarity, f.quantization);
            if f.params != GraphParams::default() {
                data.graphs.insert(f.path.clone(), f.params);
            }
            data.vectors
                .insert(f.path.clone(), VectorData { dims, similarity, quantization, values });
            data.passages.insert(f.path.clone(), rows);
        }
        file::build(&data)
    }

    /// The segment of range `[start, end)` that file `bytes` written by [`Segment::dump`] holds,
    /// built with the passages it carries: none is embedded again. A segment without a field's
    /// `passages` section (format version 1) has one passage per document, over its whole text.
    fn load(
        fields: &[Field],
        (start, end): (&[u8], &[u8]),
        bytes: &[u8],
    ) -> Result<Segment, DumpError> {
        crate::index::applied_of(bytes)?;
        let data = File::open(bytes)?.to_data()?;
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
        s.rebuild(fields);
        Ok(s)
    }
}

/// The bytes of the key and the stored bytes of a document.
fn stored_size(key: &[u8], stored: &Stored) -> u64 {
    (key.len() + stored.bytes.len()) as u64
}

/// The bytes of a text, as a passage offset.
fn text_len(text: Option<&str>) -> u32 {
    text.map_or(0, |t| u32::try_from(t.len()).unwrap_or(u32::MAX))
}

/// The passages of automatic embedding field `f` whose value is `value`, embedded by `job` in steps of `budget`
/// tokens into `slot`, at most `room` of them: those past it count as dropped in `tally`. False when a text gave no
/// vector.
fn embed_field<J: EmbedJob>(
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
fn push_passages(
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

/// The segments of one `vectorSearch` index.
#[derive(Clone, Debug)]
pub struct VectorIndexer {
    definition: VectorDefinition,
    fields: Vec<Field>,
    segments: Vec<Segment>,
    /// What its jobs embedded since [`VectorIndexer::take_tally`] (026 FR-045).
    tally: EmbedTally,
    /// The versions and vectors of levels 2 and 3 not linked together yet (026 FR-065).
    derived: derived::DerivedState,
}

/// Whether `key` is in `[start, end)`.
fn in_range(key: &[u8], start: &[u8], end: &[u8]) -> bool {
    start <= key && (end.is_empty() || key < end)
}

/// The vector of a value, if it is one.
fn vector_of(v: &Value) -> Option<Vec<f32>> {
    match v {
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Int32(n) => Some(*n as f32),
                Value::Int64(n) => Some(*n as f32),
                Value::Double(d) => Some(*d as f32),
                _ => None,
            })
            .collect(),
        Value::Binary { subtype: VECTOR_SUBTYPE, bytes } => match bytes.as_slice() {
            [FLOAT32, 0, rest @ ..] if rest.len() % 4 == 0 => {
                Some(rest.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
            }
            [INT8, 0, rest @ ..] => Some(rest.iter().map(|b| f32::from(*b as i8)).collect()),
            _ => None,
        },
        _ => None,
    }
}

/// The parameters of a vector field of the definition.
fn space(similarity: &str, quantization: Option<&str>) -> (Similarity, Quantization) {
    (
        Similarity::by_name(similarity).unwrap_or(Similarity::Euclidean),
        quantization.and_then(Quantization::by_name).unwrap_or(Quantization::None),
    )
}

/// The similarity and quantization of the vectors of automatic embedding field `f`, its own or
/// those its quantization implies.
pub(crate) fn auto_space(f: &AutoEmbedField) -> (Similarity, Quantization) {
    let quantization = f.quantization.unwrap_or(crate::definition::Quantization::Float);
    let similarity = f.similarity.as_deref().unwrap_or(quantization.default_similarity());
    space(similarity, Some(auto_quantization(quantization)))
}

/// The segment's name of the quantization of an automatic embedding field: `float` keeps the
/// whole vector, and both binary forms keep one bit a dimension with the whole vector beside it.
fn auto_quantization(q: crate::definition::Quantization) -> &'static str {
    use crate::definition::Quantization as Q;
    match q {
        Q::Float => Quantization::None.name(),
        Q::Scalar => Quantization::Scalar.name(),
        Q::Binary | Q::BinaryNoRescore => Quantization::Binary.name(),
    }
}

impl VectorIndexer {
    /// An index of `definition` with one empty segment over every key.
    pub fn new(definition: VectorDefinition) -> VectorIndexer {
        let fields: Vec<Field> = definition
            .fields
            .iter()
            .filter_map(|f| match f {
                VectorField::Vector { path, dimensions, similarity, quantization, graph } => {
                    let (similarity, quantization) = space(similarity, quantization.as_deref());
                    let dims = usize::try_from(*dimensions).unwrap_or(0);
                    let nested = definition
                        .nested_path(path)
                        .map(|(root, sub)| (root.to_owned(), sub.to_owned()));
                    let path = path.clone();
                    let (auto, chunks, params) = (None, None, graph_params(graph));
                    Some(Field {
                        path,
                        dims,
                        similarity,
                        quantization,
                        auto,
                        chunks,
                        params,
                        nested,
                    })
                }
                VectorField::AutoEmbed(f) => Field::auto(f),
                _ => None,
            })
            .collect();
        let segments = vec![Segment::new(Vec::new(), Vec::new(), &fields)];
        let (tally, derived) = (EmbedTally::default(), derived::DerivedState::default());
        VectorIndexer { definition, fields, segments, tally, derived }
    }

    /// The definition.
    pub fn definition(&self) -> &VectorDefinition {
        &self.definition
    }

    /// The models its automatic embedding fields name, as the catalog lists them, each once in
    /// the order of the fields; empty without such a field.
    pub fn embed_models(&self) -> Vec<&str> {
        let mut models: Vec<&str> = Vec::new();
        for name in self.fields.iter().filter_map(|f| f.auto.as_ref().map(|a| a.catalog_name())) {
            if !models.contains(&name) {
                models.push(name);
            }
        }
        models
    }

    /// What its jobs embedded since the last call, which starts the counts again (026 FR-045).
    pub fn take_tally(&mut self) -> EmbedTally {
        std::mem::take(&mut self.tally)
    }

    /// The passages its segments hold now: one per embedded field value until `chunking` (026 FR-045, FR-071).
    pub fn passages_indexed(&self) -> u64 {
        self.segments.iter().map(|s| s.vectors).sum()
    }

    /// An estimate of the memory its segments take (`teseladb_search_segment_bytes`, 012 FR-013, 026 SC-008): the
    /// documents, the graphs and the passages, from counts kept as the segments change, at the same cost with any
    /// size.
    pub fn memory_bytes(&self) -> u64 {
        self.segments.iter().map(Segment::memory_bytes).sum()
    }

    /// Number of segments.
    pub fn segments(&self) -> usize {
        self.segments.len()
    }

    /// Number of documents kept.
    pub fn len(&self) -> usize {
        self.segments.iter().map(|s| s.docs.len()).sum()
    }

    /// Whether no document is kept.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Makes the segments follow the ranges `bounds` as [`crate::indexer::Indexer::reshape`]
    /// does: a segment whose range stays keeps its graphs, and one that takes documents of
    /// another range is built again.
    pub fn reshape(&mut self, bounds: &[(Vec<u8>, Vec<u8>)]) {
        let whole = [(Vec::new(), Vec::new())];
        let bounds = if bounds.is_empty() { &whole[..] } else { bounds };
        let mut old = std::mem::take(&mut self.segments);
        let mut moved = Vec::new();
        let fields = &self.fields;
        old.retain_mut(|s| {
            let stays = bounds.iter().any(|(a, b)| *a == s.start && *b == s.end);
            if !stays {
                let slots: Vec<Slots> = s.docs.keys().map(|k| s.embedded_of(fields, k)).collect();
                s.carried.clear();
                let docs = std::mem::take(&mut s.docs);
                let docs = docs.into_iter().zip(slots);
                moved.extend(docs.map(|((key, stored), slots)| (key, stored, slots)));
            }
            stays
        });
        for (start, end) in bounds {
            match old.iter().position(|s| (&s.start, &s.end) == (start, end)) {
                Some(i) => self.segments.push(old.swap_remove(i)),
                None => self.segments.push(Segment::new(start.clone(), end.clone(), &self.fields)),
            }
        }
        for (key, stored, slots) in moved {
            if let Some(s) = self.segment_of(&key) {
                if !slots.is_empty() {
                    s.carried.insert(key.clone(), slots);
                }
                s.docs.insert(key, stored);
                s.stale = true;
            }
        }
        self.settle();
    }

    /// The vector of field `path` of the document of `key`, as the segment keeps it: the
    /// document's own for a `vector` field, the embedded one of its first passage for an
    /// automatic embedding field.
    pub fn vector(&self, key: &[u8], path: &str) -> Option<&[f32]> {
        let s = self.segments.iter().find(|s| in_range(key, &s.start, &s.end))?;
        let i = self.fields.iter().position(|f| f.path == path)?;
        let stored = s.docs.get(key)?;
        if let Some(slots) = s.carried.get(key) {
            return slots.get(i)?.first().map(|p| p.vector.as_slice());
        }
        let &(first, count) = stored.spans.get(i)?;
        if count == 0 {
            return None;
        }
        s.graphs.get(i)?.hnsw.vectors().get(first as usize)?.as_deref()
    }

    /// The embedded passages of automatic embedding field `path` of the document of `key`, by
    /// ordinal (026 FR-023); none for another field or a document without them.
    pub fn passages(&self, key: &[u8], path: &str) -> Vec<PassageVector> {
        let found = self.segments.iter().find(|s| in_range(key, &s.start, &s.end));
        let i = self.fields.iter().position(|f| f.path == path && f.auto.is_some());
        match (found, i) {
            (Some(s), Some(i)) => s.passages_of(i, key),
            _ => Vec::new(),
        }
    }

    fn segment_of(&mut self, key: &[u8]) -> Option<&mut Segment> {
        self.segments.iter_mut().find(|s| in_range(key, &s.start, &s.end))
    }

    /// Every segment as an immutable file covering the versions up to `mark`, in key order, with
    /// the vectors of its automatic embedding fields (026 FR-035): what a node keeps, what a new
    /// replica receives with the SST files of the ranges and what a backup carries (011 FR-012,
    /// FR-013; 026 FR-018).
    pub fn dump(&self, mark: Hlc) -> Vec<SegmentFile> {
        let file = |s: &Segment| SegmentFile {
            start: s.start.clone(),
            end: s.end.clone(),
            bytes: s.dump(&self.fields, mark),
        };
        self.segments.iter().map(file).collect()
    }

    /// The index of `definition` that the files of [`VectorIndexer::dump`] hold, without
    /// embedding any text again; no file gives one empty segment over every key.
    pub fn load(
        definition: VectorDefinition,
        files: &[SegmentFile],
    ) -> Result<VectorIndexer, DumpError> {
        let mut ix = VectorIndexer::new(definition);
        if files.is_empty() {
            return Ok(ix);
        }
        let chained = files.windows(2).all(|w| w[0].end == w[1].start && !w[0].end.is_empty());
        if !chained {
            return Err(DumpError::Ranges);
        }
        let segments: Result<Vec<Segment>, DumpError> =
            files.iter().map(|f| Segment::load(&ix.fields, (&f.start, &f.end), &f.bytes)).collect();
        ix.segments = segments?;
        Ok(ix)
    }

    /// The mark the segment file `bytes` covers.
    pub fn applied_of(bytes: &[u8]) -> Result<Hlc, DumpError> {
        crate::index::applied_of(bytes)
    }

    /// Applies the newest version of some keys: a document replaces the key's, `None` deletes
    /// it. The new versions are linked into the graphs in the order given; an automatic
    /// embedding field gets no vector (see [`VectorIndexer::apply_with`]).
    pub fn apply(&mut self, changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>) {
        self.apply_jobs::<NoJob>(changes, &mut [], (0, None));
    }

    /// [`VectorIndexer::apply`] with the vectors of the automatic embedding fields (026 FR-031):
    /// one job of `source` per such field embeds the text of each new version in steps of the
    /// source's token budget, on this core, and its vector goes to the segment. An index without
    /// such a field asks `source` for nothing (FR-047). With the tenant's `maxPassagesPerIndex` the
    /// passages past it are not embedded and count as dropped, and the source hears the tokens the
    /// batch embedded (FR-071). Once the cap leaves room, the documents it left passages of out are embedded again
    /// after the changes, with or without changes ([`VectorIndexer::held_documents`]); without changes and without
    /// room the source is not asked for a job.
    pub fn apply_with<S: EmbedSource>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        source: &mut S,
    ) {
        if self.fields.iter().all(|f| f.auto.is_none()) {
            return self.apply(changes);
        }
        let cap = source.passage_cap();
        let mut changes = changes.into_iter().peekable();
        if changes.peek().is_none() && !self.retries(cap) {
            return;
        }
        let mut jobs: Vec<Option<S::Job>> =
            self.fields.iter().map(|f| f.auto.as_ref().map(|a| source.job(a))).collect();
        let budget = source.step_tokens();
        let before = self.tally.tokens;
        self.apply_jobs(changes, &mut jobs, (budget, cap));
        if self.retries(cap) {
            let waiting = self.held_versions();
            self.apply_jobs(waiting, &mut jobs, (budget, cap));
        }
        source.spent(self.tally.tokens.saturating_sub(before));
    }

    /// Applies `changes`, embedding the text of each automatic embedding field that has a job
    /// in `jobs` (one slot per field; empty for none), in steps of `budget` tokens, up to `cap`
    /// passages in the index.
    fn apply_jobs<J: EmbedJob>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        jobs: &mut [Option<J>],
        (budget, cap): (u32, Option<u64>),
    ) {
        let fields = std::mem::take(&mut self.fields);
        // One list of passages per field, reused for every document; none without a job.
        let mut embedded: Slots =
            if jobs.is_empty() { Vec::new() } else { vec![Vec::new(); fields.len()] };
        let mut tally = self.tally;
        // The passages the index holds as the batch goes, against the cap.
        let mut live = self.passages_indexed();
        for (key, doc) in changes {
            let Some(s) = self.segment_of(&key) else { continue };
            // The old version goes with all its passages (026 FR-023).
            if let Some(old) = s.bury(&key) {
                live = live.saturating_sub(old.embedded);
            }
            let Some(doc) = doc else { continue };
            let (mut failed, mut held) = (false, false);
            for ((f, job), slot) in fields.iter().zip(jobs.iter_mut()).zip(&mut embedded) {
                slot.clear();
                let Some(job) = job.as_mut() else { continue };
                let room = cap.map_or(usize::MAX, |c| {
                    usize::try_from(c.saturating_sub(live)).unwrap_or(usize::MAX)
                });
                let dropped = tally.passages_dropped;
                failed |=
                    !embed_field(f, job, value_at(&doc, &f.path), (budget, room), &mut tally, slot);
                // Passages left out because the index had no more room, not for the cap per document.
                held |= tally.passages_dropped > dropped && slot.len() == room;
                live = live.saturating_add(slot.len() as u64);
            }
            tally.documents_failed += u64::from(failed);
            s.link(&fields, (key, doc), &mut embedded, held);
        }
        self.tally = tally;
        self.fields = fields;
        self.settle();
    }

    /// Builds again the segments that took documents or have too many tombstones.
    fn settle(&mut self) {
        for s in &mut self.segments {
            s.settle(&self.fields);
        }
    }

    /// The documents `query` finds, best first (equal scores in key order), at most its
    /// `limit`.
    pub fn search(&self, query: &VectorQuery) -> Result<Vec<Found>, SearchError> {
        self.search_in(query, (&[], &[]), &|_| true)
    }

    /// [`VectorIndexer::search`] over the keys `[start, end)` of `span` only (an empty end has no
    /// bound), among the documents whose stored bytes `accept` takes: the search of one range of a
    /// SQL statement, whose prefilter is the statement's own (026 FR-053). The graphs skip what
    /// either leaves out as they skip what `filter` leaves out.
    pub fn search_in(
        &self,
        query: &VectorQuery,
        span: (&[u8], &[u8]),
        accept: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Vec<Found>, SearchError> {
        self.search_reached(query, span, accept, &mut None)
    }

    /// [`VectorIndexer::search_in`], with the keys of every document among the candidates put in
    /// `reached` when it is given (026 FR-075).
    fn search_reached(
        &self,
        query: &VectorQuery,
        (start, end): (&[u8], &[u8]),
        accept: &dyn Fn(&[u8]) -> bool,
        reached: &mut Option<std::collections::BTreeSet<Vec<u8>>>,
    ) -> Result<Vec<Found>, SearchError> {
        let (_, similarity, quantization) = query.check(&self.definition)?;
        let (similarity, _) = space(&similarity, quantization.as_deref());
        let filter = compile(query.filter.as_ref())?;
        let parent = compile(query.parent_filter.as_ref())?;
        let ctx = MatchContext { collation: None, ext: &NoExtensions, vars: None };
        let matches = |f: &Filter, bytes: &[u8]| {
            RawDoc::from_bytes(bytes).ok().is_some_and(|raw| f.matches(raw, &ctx).unwrap_or(false))
        };
        // Over nested elements `filter` reads the element: the document with its root replaced
        // by that element alone (026 FR-073).
        let nested =
            self.fields.iter().find(|f| f.path == query.path).and_then(|f| f.nested.as_ref());
        let mut found = Vec::new();
        let overlaps = |s: &Segment| {
            (end.is_empty() || s.start.as_slice() < end) && (s.end.is_empty() || start < &s.end[..])
        };
        for s in self.segments.iter().filter(|s| overlaps(s)) {
            let Some(graph) = s.graphs.iter().find(|g| g.path == query.path) else { continue };
            // A graph node is a passage of the document linked at its owner's node.
            let stored = |g: u32| {
                let owner = graph.owners.get(g as usize)?;
                let key = s.nodes.get(owner.node as usize)?.as_ref()?;
                s.docs.get(key).map(|d| (key, d))
            };
            let keep = |node: u32| {
                let Some((key, d)) = stored(node) else { return false };
                if !in_range(key, start, end) || !accept(&d.bytes) {
                    return false;
                }
                if parent.as_ref().is_some_and(|p| !matches(p, &d.bytes)) {
                    return false;
                }
                let Some(f) = &filter else { return true };
                match nested {
                    None => matches(f, &d.bytes),
                    Some((root, _)) => {
                        let ordinal = graph.owners.get(node as usize).map_or(0, |o| o.ordinal);
                        element_bytes(&d.doc, root, ordinal).is_some_and(|b| matches(f, &b))
                    }
                }
            };
            // Every candidate comes back, so that equal scores go in key order below whatever
            // order the nodes were linked in.
            let by_passage = nested.is_some()
                || self.fields.iter().any(|f| f.path == query.path && f.auto.is_some());
            let is_auto = self.fields.iter().any(|f| f.path == query.path && f.auto.is_some());
            let hits = match query.exact {
                true => {
                    vector::exact(graph.hnsw.vectors(), &query.vector, similarity, usize::MAX, keep)
                }
                false => candidates_by_document(graph, query, by_passage, keep),
            };
            if let Some(reached) = reached.as_mut() {
                reached.extend(hits.iter().filter_map(|h| stored(h.doc)).map(|(k, _)| k.clone()));
            }
            let candidates: Vec<Candidate<&Vec<u8>, (Owner, &Stored)>> = hits
                .iter()
                .filter_map(|h| {
                    let (key, d) = stored(h.doc)?;
                    let owner = *graph.owners.get(h.doc as usize)?;
                    Some(Candidate { doc: key, score: h.score, passage: (owner, d) })
                })
                .collect();
            // `numCandidates` and `limit` count documents (026 FR-041).
            let documents = match query.exact {
                true => usize::MAX,
                false => query.num_candidates.max(query.limit),
            };
            let mut grouped = group(candidates, documents, query.score_mode);
            grouped.truncate(query.limit);
            for Grouped { doc: key, score, best: (owner, d) } in grouped {
                let passage = is_auto.then(|| FoundPassage {
                    path: query.path.clone(),
                    ordinal: owner.ordinal,
                    start: owner.start,
                    end: owner.end,
                });
                // With `returnStoredSource` the document is what the index keeps (026 FR-076).
                let doc = match query.return_stored_source {
                    true => self.definition.stored_source.project(&d.doc),
                    false => d.doc.clone(),
                };
                found.push(Found {
                    key: key.clone(),
                    score,
                    doc,
                    token: None,
                    details: None,
                    highlights: None,
                    passage,
                });
            }
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| id_order(&a.doc, &b.doc)));
        found.truncate(query.limit);
        Ok(found)
    }
}

/// The candidate graph nodes of an approximate `query` over `graph`: `numCandidates` of them, or,
/// over the passages of an automatic embedding field, as many as give `numCandidates` documents,
/// doubling the passages asked for until they do or the graph has no more (026 FR-041).
fn candidates_by_document(
    graph: &Graph,
    query: &VectorQuery,
    by_passage: bool,
    keep: impl Fn(u32) -> bool,
) -> Vec<vector::Scored> {
    let want = query.num_candidates.max(query.limit);
    let mut asked = want;
    loop {
        let hits = graph.hnsw.candidates(&query.vector, asked, &keep);
        if !by_passage || hits.len() < asked || asked >= graph.owners.len() {
            return hits;
        }
        let documents: std::collections::BTreeSet<u32> =
            hits.iter().filter_map(|h| graph.owners.get(h.doc as usize).map(|o| o.node)).collect();
        if documents.len() >= want {
            return hits;
        }
        asked = asked.saturating_mul(2).min(graph.owners.len());
    }
}

/// The order of two documents of equal score: by `_id`, the order the reference search server reads a collection
/// in when it builds the index (measured with `tests/compat/scenarios/vector-quantization.json`:
/// `_id` 1 before 8).
fn raw_id(bytes: &[u8]) -> Option<teseladb_bson::RawValue<'_>> {
    RawDoc::from_bytes(bytes).ok().and_then(|d| d.get("_id"))
}

fn id_order(a: &Document, b: &Document) -> std::cmp::Ordering {
    let bytes = |d: &Document| {
        Document::new().with("_id", d.get("_id").cloned().unwrap_or(Value::Null)).to_bytes().ok()
    };
    let (Some(x), Some(y)) = (bytes(a), bytes(b)) else { return std::cmp::Ordering::Equal };
    match (raw_id(&x), raw_id(&y)) {
        (Some(x), Some(y)) => teseladb_bson::compare(x, y, None),
        _ => std::cmp::Ordering::Equal,
    }
}

mod held;
mod nested;
#[cfg(test)]
pub(crate) mod tests;
mod trace;
