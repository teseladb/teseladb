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
use teseladb_mql::{Filter, FilterUse, MatchContext, NoExtensions};
use teseladb_types::GroupId;

use crate::analysis::ANALYZERS_VERSION;
use crate::definition::{AutoEmbedField, VectorDefinition, VectorField};
use crate::embed_source::{EmbedJob, EmbedSource, EmbedTally, NoJob, embed_counted, text_of};
use crate::index::{DumpError, mark_name};
use crate::indexer::{Found, SegmentFile};
use crate::query::search::{SearchError, value_at};
use crate::query::vector_search::VectorQuery;
use crate::segment::data::{DocEntry, Passage, SegmentData, VectorData};
use crate::segment::file::{self, Segment as File};
use crate::segment::hnsw::{DEFAULT_M, Hnsw};
use crate::vector::{self, Quantization, Similarity};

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

/// A document of a segment: its value, its bytes for the prefilter and its node in the graphs.
#[derive(Clone, Debug)]
struct Stored {
    doc: Document,
    bytes: Vec<u8>,
    node: u32,
}

/// The graph of one vector field over a segment's nodes.
#[derive(Clone, Debug)]
struct Graph {
    path: String,
    hnsw: Hnsw,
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
}

impl Field {
    /// The vector of `doc` this field indexes, if it has a usable one; an automatic embedding
    /// field has its vectors from the embedding jobs, never from the document.
    fn vector(&self, doc: &Document) -> Option<Vec<f32>> {
        if self.auto.is_some() {
            return None;
        }
        let v = value_at(doc, &self.path).and_then(vector_of)?;
        Some(v).filter(|v| v.len() == self.dims && v.iter().all(|x| x.is_finite()))
    }

    /// An `autoEmbed` or `text` field with its dimensions known: its graph is over its path.
    fn auto(f: &AutoEmbedField) -> Option<Field> {
        let dims = usize::try_from(f.dimensions?).ok()?;
        let (similarity, quantization) = auto_space(f);
        let (path, auto) = (f.source.clone(), Some(f.clone()));
        Some(Field { path, dims, similarity, quantization, auto })
    }

    fn graph(&self, vectors: Vec<Option<Vec<f32>>>) -> Graph {
        let (dims, sim, q) = (self.dims, self.similarity, self.quantization);
        Graph { path: self.path.clone(), hnsw: Hnsw::build(dims, sim, q, DEFAULT_M, vectors) }
    }
}

/// The segment of one range `[start, end)` (an empty `end` has no upper bound).
#[derive(Clone, Debug)]
struct Segment {
    start: Vec<u8>,
    end: Vec<u8>,
    docs: BTreeMap<Vec<u8>, Stored>,
    /// The key of each node of the graphs, in the order they were linked; `None` for a
    /// tombstone, a version deleted or replaced since.
    nodes: Vec<Option<Vec<u8>>>,
    /// Tombstones among the nodes.
    dead: usize,
    graphs: Vec<Graph>,
    /// Whether the segment took documents it has not linked, and has to be built again.
    stale: bool,
    /// The embedded vectors of the documents it took from other segments, one slot per field,
    /// until it is built again: they are not embedded twice (026 FR-035).
    carried: BTreeMap<Vec<u8>, Vec<Option<Vec<f32>>>>,
    /// The embedded vectors of its live documents, of every automatic embedding field (026 FR-045).
    vectors: u64,
}

impl Segment {
    fn new(start: Vec<u8>, end: Vec<u8>, fields: &[Field]) -> Segment {
        let graphs = fields.iter().map(|f| f.graph(Vec::new())).collect();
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
        }
    }

    /// The embedded vectors of the document linked at `node`, of every automatic embedding field.
    fn vectors_of(&self, fields: &[Field], node: u32) -> u64 {
        let linked = |(i, f): (usize, &Field)| f.auto.is_some() && self.linked(i, node).is_some();
        fields.iter().enumerate().filter(|&field| linked(field)).count() as u64
    }

    /// The embedded vector of field `i` of a document of this segment linked at `node`.
    fn linked(&self, i: usize, node: u32) -> Option<&Vec<f32>> {
        self.graphs.get(i)?.hnsw.vectors().get(node as usize)?.as_ref()
    }

    /// The embedded vectors of the document at `node`, one slot per field; none without an
    /// automatic embedding field.
    fn embedded_of(&self, fields: &[Field], node: u32) -> Vec<Option<Vec<f32>>> {
        if fields.iter().all(|f| f.auto.is_none()) {
            return Vec::new();
        }
        let slot = |(i, f): (usize, &Field)| f.auto.as_ref().and(self.linked(i, node)).cloned();
        fields.iter().enumerate().map(slot).collect()
    }

    /// Builds the graphs again with one node per document, in key order. The embedded vectors
    /// come from the graphs or, for a document taken from another segment, from what it carried.
    fn rebuild(&mut self, fields: &[Field]) {
        let carried = std::mem::take(&mut self.carried);
        let vector_of = |i: usize, f: &Field, key: &Vec<u8>, d: &Stored| match &f.auto {
            None => f.vector(&d.doc),
            Some(_) => match carried.get(key) {
                Some(slots) => slots.get(i).cloned().flatten(),
                None => self.linked(i, d.node).cloned(),
            },
        };
        let graphs = fields
            .iter()
            .enumerate()
            .map(|(i, f)| f.graph(self.docs.iter().map(|(k, d)| vector_of(i, f, k, d)).collect()))
            .collect();
        self.graphs = graphs;
        self.nodes = self.docs.keys().cloned().map(Some).collect();
        self.dead = 0;
        for (node, stored) in self.docs.values_mut().enumerate() {
            stored.node = node as u32;
        }
        self.stale = false;
        let auto = fields.iter().zip(&self.graphs).filter(|(f, _)| f.auto.is_some());
        self.vectors = auto.map(|(_, g)| g.hnsw.vectors().iter().flatten().count() as u64).sum();
    }

    /// Makes the node of `key`, if any, a tombstone.
    fn bury(&mut self, fields: &[Field], key: &[u8]) -> Option<Stored> {
        let old = self.docs.remove(key)?;
        // A segment that took documents counts its vectors again when it is built.
        if !self.stale {
            self.vectors = self.vectors.saturating_sub(self.vectors_of(fields, old.node));
        }
        self.nodes[old.node as usize] = None;
        self.dead += 1;
        Some(old)
    }

    /// Links `doc` as the newest version of `key`, with the vectors of its automatic embedding
    /// fields taken from `embedded` (one slot per field; empty without such a field).
    fn link(
        &mut self,
        fields: &[Field],
        key: Vec<u8>,
        doc: Document,
        embedded: &mut [Option<Vec<f32>>],
    ) {
        let node = self.nodes.len() as u32;
        for (i, (f, g)) in fields.iter().zip(&mut self.graphs).enumerate() {
            let v = match f.auto {
                None => f.vector(&doc),
                Some(_) => embedded.get_mut(i).and_then(Option::take),
            };
            self.vectors += u64::from(f.auto.is_some() && v.is_some());
            g.hnsw.push(v);
        }
        self.nodes.push(Some(key.clone()));
        let bytes = doc.to_bytes().unwrap_or_default();
        self.docs.insert(key, Stored { doc, bytes, node });
    }

    /// Builds the segment again when it took documents or has too many tombstones.
    fn settle(&mut self, fields: &[Field]) {
        if self.stale || self.dead * TOMBSTONE_SHARE > self.nodes.len() {
            self.rebuild(fields);
        }
    }

    /// This segment as a segment file covering the versions up to `mark`: its documents in key
    /// order and, for each automatic embedding field, a passage per document with a vector and
    /// the vectors (026 FR-035). A `vector` field's vectors are read again from the documents.
    fn dump(&self, fields: &[Field], mark: Hlc) -> Vec<u8> {
        let mut data = SegmentData::new(GroupId(0), &mark_name(mark), ANALYZERS_VERSION);
        for (key, stored) in &self.docs {
            data.docs.push(DocEntry { key: key.clone(), ts: mark });
            data.stored.push(Some(stored.bytes.clone()));
        }
        for (i, f) in fields.iter().enumerate().filter(|(_, f)| f.auto.is_some()) {
            let mut rows = Vec::new();
            let mut values = Vec::new();
            for (n, (key, stored)) in self.docs.iter().enumerate() {
                let v = match self.carried.get(key) {
                    Some(slots) => slots.get(i).cloned().flatten(),
                    None => self.linked(i, stored.node).cloned(),
                };
                let Some(v) = v else { continue };
                let text = text_of(value_at(&stored.doc, &f.path));
                let end = text.map_or(0, |t| u32::try_from(t.len()).unwrap_or(u32::MAX));
                rows.push(Passage { doc: n as u32, ordinal: 0, start: 0, end });
                values.push(Some(v));
            }
            if rows.is_empty() {
                continue;
            }
            let (dims, similarity, quantization) = (f.dims, f.similarity, f.quantization);
            data.vectors
                .insert(f.path.clone(), VectorData { dims, similarity, quantization, values });
            data.passages.insert(f.path.clone(), rows);
        }
        file::build(&data)
    }

    /// The segment of range `[start, end)` that file `bytes` written by [`Segment::dump`] holds,
    /// built with the vectors it carries: none is embedded again.
    fn load(
        fields: &[Field],
        (start, end): (&[u8], &[u8]),
        bytes: &[u8],
    ) -> Result<Segment, DumpError> {
        crate::index::applied_of(bytes)?;
        let data = File::open(bytes)?.to_data()?;
        let corrupt = |what: &'static str| DumpError::Corrupt(what);
        let auto = fields.iter().any(|f| f.auto.is_some());
        let mut slots: Vec<Vec<Option<Vec<f32>>>> = match auto {
            true => vec![vec![None; fields.len()]; data.docs.len()],
            false => Vec::new(),
        };
        for (i, f) in fields.iter().enumerate().filter(|(_, f)| f.auto.is_some()) {
            let (Some(rows), Some(v)) = (data.passages.get(&f.path), data.vectors.get(&f.path))
            else {
                continue;
            };
            for (row, vector) in rows.iter().zip(&v.values).filter(|(r, _)| r.ordinal == 0) {
                let slot = slots.get_mut(row.doc as usize).ok_or(corrupt("segment: passage"))?;
                slot[i].clone_from(vector);
            }
        }
        let mut s = Segment::new(start.to_vec(), end.to_vec(), fields);
        let mut slots = slots.into_iter();
        for (entry, stored) in data.docs.iter().zip(&data.stored) {
            let bytes = stored.as_deref().ok_or(corrupt("segment: stored document"))?;
            let raw = RawDoc::from_bytes(bytes).map_err(|_| corrupt("segment: stored document"))?;
            if let Some(slot) = slots.next() {
                s.carried.insert(entry.key.clone(), slot);
            }
            let stored = Stored { doc: Document::from(raw), bytes: bytes.to_vec(), node: 0 };
            s.docs.insert(entry.key.clone(), stored);
        }
        s.rebuild(fields);
        Ok(s)
    }
}

/// The segments of one `vectorSearch` index.
#[derive(Clone, Debug)]
pub struct VectorIndexer {
    definition: VectorDefinition,
    fields: Vec<Field>,
    segments: Vec<Segment>,
    /// What its jobs embedded since [`VectorIndexer::take_tally`] (026 FR-045).
    tally: EmbedTally,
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
                VectorField::Vector { path, dimensions, similarity, quantization } => {
                    let (similarity, quantization) = space(similarity, quantization.as_deref());
                    let dims = usize::try_from(*dimensions).unwrap_or(0);
                    Some(Field { path: path.clone(), dims, similarity, quantization, auto: None })
                }
                VectorField::AutoEmbed(f) => Field::auto(f),
                _ => None,
            })
            .collect();
        let segments = vec![Segment::new(Vec::new(), Vec::new(), &fields)];
        VectorIndexer { definition, fields, segments, tally: EmbedTally::default() }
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
                let docs = std::mem::take(&mut s.docs);
                let mut carried = std::mem::take(&mut s.carried);
                moved.extend(docs.into_iter().map(|(key, stored)| {
                    let slots = match carried.remove(&key) {
                        Some(slots) => slots,
                        None => s.embedded_of(fields, stored.node),
                    };
                    (key, stored, slots)
                }));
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
    /// document's own for a `vector` field, the embedded one for an automatic embedding field.
    pub fn vector(&self, key: &[u8], path: &str) -> Option<&[f32]> {
        let s = self.segments.iter().find(|s| in_range(key, &s.start, &s.end))?;
        let i = self.fields.iter().position(|f| f.path == path)?;
        let stored = s.docs.get(key)?;
        let v = match s.carried.get(key) {
            Some(slots) => slots.get(i)?.as_ref(),
            None => s.linked(i, stored.node),
        };
        v.map(Vec::as_slice)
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
        self.apply_jobs::<NoJob>(changes, &mut [], 0);
    }

    /// [`VectorIndexer::apply`] with the vectors of the automatic embedding fields (026 FR-031):
    /// one job of `source` per such field embeds the text of each new version in steps of the
    /// source's token budget, on this core, and its vector goes to the segment. An index without
    /// such a field asks `source` for nothing (FR-047).
    pub fn apply_with<S: EmbedSource>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        source: &mut S,
    ) {
        if self.fields.iter().all(|f| f.auto.is_none()) {
            return self.apply(changes);
        }
        let mut jobs: Vec<Option<S::Job>> =
            self.fields.iter().map(|f| f.auto.as_ref().map(|a| source.job(a))).collect();
        let budget = source.step_tokens();
        self.apply_jobs(changes, &mut jobs, budget);
    }

    /// Applies `changes`, embedding the text of each automatic embedding field that has a job
    /// in `jobs` (one slot per field; empty for none).
    fn apply_jobs<J: EmbedJob>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        jobs: &mut [Option<J>],
        budget: u32,
    ) {
        let fields = std::mem::take(&mut self.fields);
        // One slot per field, reused for every document; none without a job.
        let mut embedded: Vec<Option<Vec<f32>>> =
            if jobs.is_empty() { Vec::new() } else { vec![None; fields.len()] };
        let mut tally = self.tally;
        for (key, doc) in changes {
            let Some(s) = self.segment_of(&key) else { continue };
            s.bury(&fields, &key);
            let Some(doc) = doc else { continue };
            let mut failed = false;
            for ((f, job), slot) in fields.iter().zip(jobs.iter_mut()).zip(&mut embedded) {
                *slot = job.as_mut().and_then(|job| {
                    let text = text_of(value_at(&doc, &f.path))?;
                    let v = embed_counted(job, text, budget, f.dims, &mut tally);
                    failed |= v.is_none();
                    v
                });
            }
            tally.documents_failed += u64::from(failed);
            s.link(&fields, key, doc, &mut embedded);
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
        (start, end): (&[u8], &[u8]),
        accept: &dyn Fn(&[u8]) -> bool,
    ) -> Result<Vec<Found>, SearchError> {
        let (_, similarity, quantization) = query.check(&self.definition)?;
        let (similarity, _) = space(&similarity, quantization.as_deref());
        let filter = match &query.filter {
            None => None,
            Some(f) => {
                let bytes = f.to_bytes().map_err(|e| SearchError(format!("{e:?}")))?;
                let raw = RawDoc::from_bytes(&bytes).map_err(|e| SearchError(format!("{e:?}")))?;
                Some(Filter::parse(raw, FilterUse::Query).map_err(|e| SearchError(e.message))?)
            }
        };
        let ctx = MatchContext { collation: None, ext: &NoExtensions, vars: None };
        let mut found = Vec::new();
        let overlaps = |s: &Segment| {
            (end.is_empty() || s.start.as_slice() < end) && (s.end.is_empty() || start < &s.end[..])
        };
        for s in self.segments.iter().filter(|s| overlaps(s)) {
            let Some(graph) = s.graphs.iter().find(|g| g.path == query.path) else { continue };
            let stored = |node: u32| {
                let key = s.nodes.get(node as usize)?.as_ref()?;
                s.docs.get(key).map(|d| (key, d))
            };
            let keep = |node: u32| match (&filter, stored(node)) {
                (_, Some((key, d))) if !in_range(key, start, end) || !accept(&d.bytes) => false,
                (None, Some(_)) => true,
                (Some(f), Some((_, d))) => RawDoc::from_bytes(&d.bytes)
                    .ok()
                    .is_some_and(|raw| f.matches(raw, &ctx).unwrap_or(false)),
                (_, None) => false,
            };
            // Every candidate comes back, so that equal scores go in key order below whatever
            // order the nodes were linked in.
            let hits = match query.exact {
                true => {
                    vector::exact(graph.hnsw.vectors(), &query.vector, similarity, usize::MAX, keep)
                }
                false => {
                    let candidates = query.num_candidates.max(query.limit);
                    graph.hnsw.candidates(&query.vector, candidates, keep)
                }
            };
            let mut hits: Vec<(f32, &Vec<u8>, &Stored)> =
                hits.iter().filter_map(|h| stored(h.doc).map(|(k, d)| (h.score, k, d))).collect();
            hits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)));
            hits.truncate(query.limit);
            for (score, key, d) in hits {
                found.push(Found {
                    key: key.clone(),
                    score,
                    doc: d.doc.clone(),
                    token: None,
                    details: None,
                    highlights: None,
                });
            }
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| id_order(&a.doc, &b.doc)));
        found.truncate(query.limit);
        Ok(found)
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

#[cfg(test)]
mod tests;
