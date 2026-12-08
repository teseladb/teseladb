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

use teseladb_bson::Document;
use teseladb_keys::Hlc;

use crate::definition::{VectorDefinition, VectorField};
pub use crate::embed_source::PassageVector;
use crate::embed_source::{EmbedJob, EmbedSource, EmbedTally, Limits, NoJob};
use crate::index::DumpError;
use crate::indexer::SegmentFile;
use crate::query::search::value_at;
use field::{Field, graph_params, space};
pub(crate) use field::{auto_space, chunk_config};
use segment::{Segment, Slots, embed_field};

// What the tests of this module and its children read through `super::*`.
#[cfg(test)]
use {
    crate::query::vector_search::VectorQuery,
    crate::segment::data::{DocEntry, SegmentData, VectorData},
    crate::segment::file::{self, Segment as File},
    crate::segment::hnsw::{GraphParams, Hnsw},
    crate::vector::{Quantization, Similarity},
    field::{FLOAT32, INT8, VECTOR_SUBTYPE, vector_of},
    teseladb_bson::RawDoc,
};

mod derived;
mod field;
mod recall;
pub use recall::{Recall, RecallAsk};
mod search;
mod segment;
pub use derived::{DerivedContent, DerivedVectors, embedded_reached};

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
                        options: *graph,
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

    /// The first components the graphs of field `path` compare, when fewer than all (026 FR-093).
    #[cfg(test)]
    pub(crate) fn candidate_dims(&self, path: &str) -> Option<usize> {
        let i = self.fields.iter().position(|f| f.path == path)?;
        self.segments.first()?.graphs.get(i)?.hnsw.candidate_dims()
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

    /// What its jobs embedded since [`VectorIndexer::take_tally`], without starting the counts again.
    pub fn tally(&self) -> EmbedTally {
        self.tally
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

    /// Each segment's range `[start, end)`, in key order, as [`VectorIndexer::dump`] names its
    /// files; an empty end has no bound.
    pub fn bounds(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.segments.iter().map(|s| (s.start.as_slice(), s.end.as_slice()))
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
        self.apply_jobs::<NoJob>(changes, &mut [], Limits::steps(0));
    }

    /// [`VectorIndexer::apply`] with the vectors of the automatic embedding fields (026 FR-031):
    /// one job of `source` per such field embeds the text of each new version in steps of the
    /// source's token budget, on this core, and its vector goes to the segment. An index without
    /// such a field asks `source` for nothing (FR-047). With the tenant's `maxPassagesPerIndex` the
    /// passages past it are not embedded and count as dropped, and the source hears the tokens the
    /// batch embedded (FR-071). Once the cap leaves room, the documents it left passages of out are embedded again
    /// before the changes, with or without changes ([`VectorIndexer::held_documents`]); without changes and without
    /// room the source is not asked for a job. A batch embeds documents until it read the source's
    /// [`EmbedSource::token_room`]; the documents after wait without passages the same way, and the next batch embeds
    /// them before its own changes.
    pub fn apply_with<S: EmbedSource>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        source: &mut S,
    ) {
        if self.fields.iter().all(|f| f.auto.is_none()) {
            return self.apply(changes);
        }
        let cap = source.passage_cap();
        let changes: Vec<(Vec<u8>, Option<Document>)> = changes.into_iter().collect();
        let retries = self.retries(cap);
        if changes.is_empty() && !retries {
            return;
        }
        let mut jobs: Vec<Option<S::Job>> =
            self.fields.iter().map(|f| f.auto.as_ref().map(|a| source.job(a))).collect();
        let before = self.tally.tokens;
        let limits = Limits {
            budget: source.step_tokens(),
            cap,
            tokens_until: source.token_room().map(|r| before.saturating_add(r)),
            retry: false,
        };
        // The documents that wait go first: a later write does not take the tokens they wait for (FR-071).
        if retries {
            let waiting = self.held_versions_without(&changes);
            self.apply_jobs(waiting, &mut jobs, limits.retrying());
        }
        self.apply_jobs(changes, &mut jobs, limits);
        source.spent(self.tally.tokens.saturating_sub(before));
    }

    /// Applies `changes`, embedding the text of each automatic embedding field that has a job
    /// in `jobs` (one slot per field; empty for none), within `limits`.
    fn apply_jobs<J: EmbedJob>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        jobs: &mut [Option<J>],
        limits: Limits,
    ) {
        let Limits { budget, cap, .. } = limits;
        let fields = std::mem::take(&mut self.fields);
        // One list of passages per field, reused for every document; none without a job.
        let mut embedded: Slots =
            if jobs.is_empty() { Vec::new() } else { vec![Vec::new(); fields.len()] };
        let mut tally = self.tally;
        // The passages the index holds as the batch goes, against the cap.
        let mut live = self.passages_indexed();
        for (key, doc) in changes {
            if limits.stops(tally.tokens) {
                break;
            }
            let Some(s) = self.segment_of(&key) else { continue };
            // The old version goes with all its passages (026 FR-023).
            if let Some(old) = s.bury(&key) {
                live = live.saturating_sub(old.embedded);
            }
            let Some(doc) = doc else { continue };
            // The batch read the tokens the tenant leaves it: the document waits for a later one.
            let out_of_tokens = !limits.has_tokens(tally.tokens);
            let (mut failed, mut held) = (false, out_of_tokens);
            for ((f, job), slot) in fields.iter().zip(jobs.iter_mut()).zip(&mut embedded) {
                slot.clear();
                let Some(job) = job.as_mut().filter(|_| !out_of_tokens) else { continue };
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

    /// Builds again the segments that took documents and drops the tombstones of those that have too many.
    fn settle(&mut self) {
        for s in &mut self.segments {
            s.settle(&self.fields);
        }
    }
}

mod held;
mod nested;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod tests;
mod trace;
