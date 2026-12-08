//! The segments of a search index, one per range of its collection (011 FR-009, FR-013, FR-015,
//! FR-016): each range's documents are analyzed into their own segment, a split hands them to
//! the segments of the new ranges and a merge joins them. With more than one segment a query runs
//! in two steps: the statistics of every segment are added first and each segment scores with
//! them, so the scores are those of one index with all the documents, as the reference search server gives them on a
//! replica set; with one segment the first step is left out.
//!
//! An `autoEmbed` or `autoEmbedVector` field of the mappings (026 FR-031) keeps in each segment
//! the vector of its text, which [`Indexer::apply_with`] takes from the embedding jobs of an
//! [`EmbedSource`] when it applies each version; splitting and merging ranges hands the vectors
//! to the new segments without embedding again (FR-035).

use std::collections::{BTreeMap, BTreeSet};

use teseladb_bson::{Document, Value};

use crate::analysis::ANALYZERS_VERSION;
use crate::definition::{AutoEmbedField, Definition, FieldMapping, Mapping, join};
use crate::embed_source::{
    EmbedJob, EmbedSource, EmbedTally, Limits, NoJob, PassageVector, embed_counted, embed_passages,
    text_of,
};
pub use crate::index::DumpError;
use crate::index::sparse::sparse_fields;
use crate::index::{Contents, IndexError, MemIndex, Stats};
use crate::query::search::{self, SearchError, value_at};
use teseladb_keys::Hlc;

/// The segment of one range `[start, end)` (an empty `end` has no upper bound).
#[derive(Clone, Debug)]
struct Segment {
    start: Vec<u8>,
    end: Vec<u8>,
    index: MemIndex,
}

/// A document a query found, with its score.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Key of the document.
    pub key: Vec<u8>,
    /// Score, a 32-bit float as the reference search server gives it.
    pub score: f32,
    /// The document as the index has it.
    pub doc: Document,
    /// Its `searchSequenceToken`, for `searchAfter` and `searchBefore` (none from
    /// `$vectorSearch`).
    pub token: Option<String>,
    /// The explanation of its score, when the query asks for `scoreDetails`.
    pub details: Option<crate::index::Explanation>,
    /// Its highlights, when the query asks for `highlight`.
    pub highlights: Option<teseladb_bson::Value>,
    /// Its best passage, when `$vectorSearch` reads an automatic embedding field (026 FR-041).
    pub passage: Option<FoundPassage>,
}

/// The passage of a document that scored it (026 FR-041): where its text is in the document, for
/// `{$meta: "vectorSearchPassage"}`, which reads the text from the document itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundPassage {
    /// The path of the field.
    pub path: String,
    /// Its ordinal; for `array`, the element's index.
    pub ordinal: u32,
    /// First byte in the field's value (in the element, for `array`).
    pub start: u32,
    /// Byte after the last.
    pub end: u32,
}

/// A segment written as an immutable file (FR-012): its range `[start, end)` and the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentFile {
    /// First key of the range.
    pub start: Vec<u8>,
    /// Key after the range (empty: no upper bound).
    pub end: Vec<u8>,
    /// The file.
    pub bytes: Vec<u8>,
}

/// Whether the ranges of `files` follow one another in key order without overlapping, as the segments of an index
/// are: one after the other over the ranges of a collection, with gaps between the spans of a collection with
/// partitions (025 FR-045), which hold keys of other collections (F018).
pub(crate) fn in_key_order(files: &[SegmentFile]) -> bool {
    files
        .windows(2)
        .all(|w| !w[0].end.is_empty() && w[0].start < w[0].end && w[0].end <= w[1].start)
}

/// The segments of one index.
#[derive(Clone, Debug)]
pub struct Indexer {
    definition: Definition,
    segments: Vec<Segment>,
    /// Segments rebuilt by [`Indexer::reshape`].
    merges: u64,
    /// The documents of each synonym mapping's collection, as last read (T036).
    synonyms: std::collections::BTreeMap<String, Vec<Document>>,
    /// The automatic embedding fields of the mappings.
    embedded: Vec<Embedded>,
    /// What its jobs embedded since [`Indexer::take_tally`] (026 FR-045).
    tally: EmbedTally,
    /// The keys of the documents with field values the tenant's `maxPassagesPerIndex` left out, which are embedded
    /// again once the cap leaves room (026 FR-071): a node that applied them under a cap since raised or taken away
    /// does not keep the index short for good.
    held: BTreeSet<Vec<u8>>,
    /// The `autoEmbedSparse` fields of the mappings, by the path a query names (026 FR-095).
    sparse: Vec<(String, AutoEmbedField)>,
    /// The version of each document with text in an `autoEmbedSparse` field, and whether it waits for its terms.
    sparse_versions: BTreeMap<Vec<u8>, (Hlc, bool)>,
}

/// An automatic embedding field of the mappings: the path a query names and the field, whose
/// `source` is the path of its text.
#[derive(Clone, Debug)]
pub(crate) struct Embedded {
    pub(crate) path: String,
    pub(crate) field: AutoEmbedField,
    pub(crate) dims: usize,
}

/// The automatic embedding fields of `m` under `prefix` whose dimensions are known, into `out`.
pub(crate) fn embedded_fields(m: &Mapping, prefix: &str, out: &mut Vec<Embedded>) {
    for (name, types) in &m.fields {
        let path = join(prefix, name);
        for t in types {
            match t {
                FieldMapping::AutoEmbed(f) => {
                    let Some(dims) = f.dimensions.and_then(|d| usize::try_from(d).ok()) else {
                        continue;
                    };
                    let mut field = f.clone();
                    if field.source.is_empty() {
                        field.source = path.clone();
                    }
                    out.push(Embedded { path: path.clone(), field, dims });
                }
                FieldMapping::Document(inner) => embedded_fields(inner, &path, out),
                _ => {}
            }
        }
    }
}

/// The passages of automatic embedding field `e` whose value is `value`, embedded by `job` in steps
/// of `budget` tokens, at most `room` of them (026 FR-022, FR-071): those its `chunking` cuts, or
/// one over the whole text without it. Those past `room` count as dropped in `tally`. False when a
/// text gave no vector.
fn embed_value<J: EmbedJob>(
    e: &Embedded,
    job: &mut J,
    value: Option<&Value>,
    (budget, room): (u32, usize),
    tally: &mut EmbedTally,
) -> (bool, Vec<PassageVector>) {
    let mut out = Vec::new();
    if let Some(config) = e.field.chunking.as_ref().and_then(crate::vector_indexer::chunk_config) {
        let ok = embed_passages(job, value, (&config, room), (budget, e.dims), tally, &mut out);
        return (ok, out);
    }
    let Some(text) = text_of(value) else { return (true, out) };
    if room == 0 {
        tally.passages_dropped = tally.passages_dropped.saturating_add(1);
        return (true, out);
    }
    let Some(vector) = embed_counted(job, text, budget, e.dims, tally) else { return (false, out) };
    let end = u32::try_from(text.len()).unwrap_or(u32::MAX);
    out.push(PassageVector { ordinal: 0, start: 0, end, vector });
    (true, out)
}

/// Whether `key` is in `[start, end)`.
fn in_range(key: &[u8], start: &[u8], end: &[u8]) -> bool {
    start <= key && (end.is_empty() || key < end)
}

impl Indexer {
    /// An index of `definition` with one empty segment over every key.
    pub fn new(definition: Definition) -> Indexer {
        let index = MemIndex::new(definition.clone());
        let mut embedded = Vec::new();
        embedded_fields(&definition.mappings, "", &mut embedded);
        let mut sparse = Vec::new();
        sparse_fields(&definition.mappings, "", &mut sparse);
        Indexer {
            sparse,
            sparse_versions: BTreeMap::new(),
            definition,
            segments: vec![Segment { start: Vec::new(), end: Vec::new(), index }],
            merges: 0,
            synonyms: std::collections::BTreeMap::new(),
            embedded,
            tally: EmbedTally::default(),
            held: BTreeSet::new(),
        }
    }

    /// The definition of the index.
    pub fn definition(&self) -> &Definition {
        &self.definition
    }

    /// The models its automatic embedding fields name, as the catalog lists them, each once in
    /// the order of the fields; empty without such a field.
    pub fn embed_models(&self) -> Vec<&str> {
        let mut models: Vec<&str> = Vec::new();
        let dense = self.embedded.iter().map(|e| e.field.catalog_name());
        for name in dense.chain(self.sparse.iter().map(|(_, f)| f.catalog_name())) {
            if !models.contains(&name) {
                models.push(name);
            }
        }
        models
    }

    /// What its jobs embedded since [`Indexer::take_tally`], without starting the counts again.
    pub fn tally(&self) -> EmbedTally {
        self.tally
    }

    /// What its jobs embedded since the last call, which starts the counts again (026 FR-045).
    pub fn take_tally(&mut self) -> EmbedTally {
        std::mem::take(&mut self.tally)
    }

    /// Documents with field values the tenant's cap left out, which wait for room (026 FR-071).
    pub fn held_documents(&self) -> u64 {
        self.held.len() as u64
    }

    /// The passages its segments hold now: one per embedded field value until `chunking` (026 FR-045, FR-071).
    pub fn passages_indexed(&self) -> u64 {
        self.segments.iter().map(|s| s.index.embedded_count()).sum()
    }

    /// The version of the analyzers that make the terms of every segment: each replica analyzes
    /// the documents itself, and replicas of one version make the same segments (FR-011).
    pub fn analyzers_version(&self) -> u32 {
        ANALYZERS_VERSION
    }

    /// Each segment's range and contents, in key order.
    pub fn contents(&self) -> Vec<(Vec<u8>, Vec<u8>, Contents)> {
        self.segments.iter().map(|s| (s.start.clone(), s.end.clone(), s.index.contents())).collect()
    }

    /// Number of segments.
    pub fn segments(&self) -> usize {
        self.segments.len()
    }

    /// Each segment's range `[start, end)`, in key order, as [`Indexer::dump`] names its files;
    /// an empty end has no bound.
    pub fn bounds(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.segments.iter().map(|s| (s.start.as_slice(), s.end.as_slice()))
    }

    /// Number of documents indexed.
    pub fn len(&self) -> usize {
        self.segments.iter().map(|s| s.index.len()).sum()
    }

    /// Whether no document is indexed.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The segments rebuilt since the index was made: those whose range split or merged with
    /// another, whose documents went to the segments of the new ranges (011 FR-026).
    pub fn merges(&self) -> u64 {
        self.merges
    }

    /// An estimate of the memory the segments take: their documents, terms and positions.
    pub fn memory_bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.index.memory_bytes()).sum()
    }

    /// Makes the segments follow the ranges `bounds` (each `[start, end)`, in key order; none
    /// means one range over every key): a segment whose range stays is kept, and the documents
    /// of the others go to the segments of the new ranges (FR-013).
    pub fn reshape(&mut self, bounds: &[(Vec<u8>, Vec<u8>)]) -> Result<(), IndexError> {
        let whole = [(Vec::new(), Vec::new())];
        let bounds = if bounds.is_empty() { &whole[..] } else { bounds };
        let mut old: Vec<Segment> = std::mem::take(&mut self.segments);
        let mut moved: Vec<(Vec<u8>, Document)> = Vec::new();
        // The embedded vectors of the documents that move, by key and path: they are not
        // embedded again (026 FR-035).
        let mut vectors: Vec<(Vec<u8>, String, Vec<PassageVector>)> = Vec::new();
        // Their terms of the `autoEmbedSparse` fields, likewise (026 FR-095).
        let mut terms: Vec<(Vec<u8>, String, Vec<(String, f32)>)> = Vec::new();
        let before = old.len();
        let embedded = &self.embedded;
        let sparse = &self.sparse;
        old.retain(|s| {
            let stays = bounds.iter().any(|(a, b)| *a == s.start && *b == s.end);
            if !stays {
                for (k, d) in s.index.entries() {
                    for e in embedded {
                        if let Some(v) = s.index.embedded_passages(k, &e.path) {
                            vectors.push((k.to_vec(), e.path.clone(), v.to_vec()));
                        }
                    }
                    for (path, _) in sparse {
                        if let Some(t) = s.index.terms_of(k, path) {
                            terms.push((k.to_vec(), path.clone(), t.to_vec()));
                        }
                    }
                    moved.push((k.to_vec(), d.clone()));
                }
            }
            stays
        });
        self.merges += (before - old.len()) as u64;
        for (start, end) in bounds {
            match old.iter().position(|s| (&s.start, &s.end) == (start, end)) {
                Some(i) => self.segments.push(old.swap_remove(i)),
                None => self.segments.push(Segment {
                    start: start.clone(),
                    end: end.clone(),
                    index: self.empty_segment()?,
                }),
            }
        }
        for (key, doc) in moved {
            if let Some(s) = self.segment_of(&key) {
                s.index.put(&key, &doc)?;
            }
        }
        for (key, path, v) in vectors {
            if let Some(s) = self.segments.iter_mut().find(|s| in_range(&key, &s.start, &s.end)) {
                s.index.put_embedded(&key, &path, v);
            }
        }
        for (key, path, t) in terms {
            if let Some(s) = self.segment_of(&key) {
                s.index.put_terms(&key, &path, t);
            }
        }
        self.refresh_stats();
        Ok(())
    }

    /// The vector of the automatic embedding field at `path` of the document of `key`, as its
    /// segment keeps it.
    pub fn embedded_vector(&self, key: &[u8], path: &str) -> Option<&[f32]> {
        self.segments.iter().find_map(|s| s.index.embedded_vector(key, path))
    }

    /// An empty segment with the synonyms read so far.
    fn empty_segment(&self) -> Result<MemIndex, IndexError> {
        let mut index = MemIndex::new(self.definition.clone());
        for (name, docs) in &self.synonyms {
            index.set_synonyms(name, docs)?;
        }
        Ok(index)
    }

    /// Gives every segment the documents `docs` of the collection of synonym mapping `name`,
    /// when they changed since the last read (the reload of 011 FR-006).
    pub fn set_synonyms(&mut self, name: &str, docs: &[Document]) -> Result<(), IndexError> {
        if self.synonyms.get(name).is_some_and(|d| d.as_slice() == docs) {
            return Ok(());
        }
        for s in &mut self.segments {
            s.index.set_synonyms(name, docs)?;
        }
        self.synonyms.insert(name.to_owned(), docs.to_vec());
        Ok(())
    }

    /// Every segment as an immutable file covering the versions up to `mark`, in key order: what
    /// a node keeps and what a new replica receives with the SST files of the ranges (FR-012,
    /// FR-013).
    pub fn dump(&self, mark: Hlc) -> Vec<SegmentFile> {
        let held = |key: &[u8]| self.held.contains(key);
        let file = |s: &Segment| SegmentFile {
            start: s.start.clone(),
            end: s.end.clone(),
            bytes: s.index.dump_held(mark, &held),
        };
        self.segments.iter().map(file).collect()
    }

    /// The index of `definition` that the files of [`Indexer::dump`] hold, without analyzing the
    /// documents again; no file gives one empty segment over every key.
    pub fn load(definition: Definition, files: &[SegmentFile]) -> Result<Indexer, DumpError> {
        if files.is_empty() {
            return Ok(Indexer::new(definition));
        }
        if !in_key_order(files) {
            return Err(DumpError::Ranges);
        }
        let mut segments = Vec::with_capacity(files.len());
        let mut held = BTreeSet::new();
        for f in files {
            let (index, waiting) = MemIndex::load_held(definition.clone(), &f.bytes)?;
            held.extend(waiting);
            segments.push(Segment { start: f.start.clone(), end: f.end.clone(), index });
        }
        let synonyms = std::collections::BTreeMap::new();
        let mut embedded = Vec::new();
        embedded_fields(&definition.mappings, "", &mut embedded);
        let tally = EmbedTally::default();
        let mut sparse = Vec::new();
        sparse_fields(&definition.mappings, "", &mut sparse);
        let sparse_versions = BTreeMap::new();
        let mut ix = Indexer {
            definition,
            segments,
            merges: 0,
            synonyms,
            embedded,
            tally,
            held,
            sparse,
            sparse_versions,
        };
        ix.refresh_stats();
        Ok(ix)
    }

    /// The mark the segment file `bytes` covers.
    pub fn applied_of(bytes: &[u8]) -> Result<Hlc, DumpError> {
        crate::index::applied_of(bytes)
    }

    /// The segment whose range holds `key`.
    fn segment_of(&mut self, key: &[u8]) -> Option<&mut Segment> {
        self.segments.iter_mut().find(|s| in_range(key, &s.start, &s.end))
    }

    /// Applies the newest version of some keys: a document replaces the key's, `None` deletes
    /// it. An automatic embedding field gets no vector (see [`Indexer::apply_with`]).
    pub fn apply(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
    ) -> Result<(), IndexError> {
        self.apply_jobs::<NoJob>(changes, &mut [], Limits::steps(0))
    }

    /// [`Indexer::apply`] with the vectors of the automatic embedding fields (026 FR-031): one
    /// job of `source` per such field embeds the text of each new version in steps of the
    /// source's token budget, on this core, and its vector goes to the segment. An index without
    /// such a field asks `source` for nothing (FR-047). With the tenant's `maxPassagesPerIndex` the
    /// texts past it are not embedded and count as dropped, and the source hears the tokens the
    /// batch embedded (FR-071). Once the cap leaves room, the documents it left values of out are embedded again
    /// before the changes, with or without changes ([`Indexer::held_documents`]); without changes and without room
    /// the source is not asked for a job. A batch embeds documents until it read the source's
    /// [`EmbedSource::token_room`]; the documents after are indexed by their text and wait the same way, and the next
    /// batch embeds them before its own changes.
    pub fn apply_with<S: EmbedSource>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        source: &mut S,
    ) -> Result<(), IndexError> {
        if self.embedded.is_empty() {
            return self.apply(changes);
        }
        let cap = source.passage_cap();
        let changes: Vec<(Vec<u8>, Option<Document>)> = changes.into_iter().collect();
        let retries = self.retries(cap);
        if changes.is_empty() && !retries {
            return Ok(());
        }
        let mut jobs: Vec<S::Job> = self.embedded.iter().map(|e| source.job(&e.field)).collect();
        let before = self.tally.tokens;
        let limits = Limits {
            budget: source.step_tokens(),
            cap,
            tokens_until: source.token_room().map(|r| before.saturating_add(r)),
            retry: false,
        };
        // The documents that wait go first: a later write does not take the tokens they wait for (FR-071).
        let mut outcome = Ok(());
        if retries {
            let waiting = self.held_versions_without(&changes);
            outcome = self.apply_jobs(waiting, &mut jobs, limits.retrying());
        }
        let applied = self.apply_jobs(changes, &mut jobs, limits);
        source.spent(self.tally.tokens.saturating_sub(before));
        outcome.and(applied)
    }

    /// The documents that wait, as changes that apply their versions again, without those `changes` gives a new
    /// version or deletes: their old version would spend tokens for vectors the batch replaces.
    fn held_versions_without(
        &self,
        changes: &[(Vec<u8>, Option<Document>)],
    ) -> Vec<(Vec<u8>, Option<Document>)> {
        let changed: std::collections::HashSet<&[u8]> =
            changes.iter().map(|(key, _)| key.as_slice()).collect();
        (self.held.iter())
            .filter(|key| !changed.contains(key.as_slice()))
            .map(|key| (key.clone(), self.document_of(key).cloned()))
            .collect()
    }

    /// Whether the documents that wait are embedded again in a batch whose cap is `cap`: some wait and the index has
    /// room for more passages. A batch without tokens left does not try them (see [`Limits::has_tokens`]).
    fn retries(&self, cap: Option<u64>) -> bool {
        !self.held.is_empty() && cap.is_none_or(|c| self.passages_indexed() < c)
    }

    /// Applies `changes`, embedding the text of the automatic embedding field `i` with `jobs[i]`
    /// (none for no job), within `limits`.
    fn apply_jobs<J: EmbedJob>(
        &mut self,
        changes: impl IntoIterator<Item = (Vec<u8>, Option<Document>)>,
        jobs: &mut [J],
        limits: Limits,
    ) -> Result<(), IndexError> {
        let Limits { budget, cap, .. } = limits;
        let mut outcome = Ok(());
        let embedded = std::mem::take(&mut self.embedded);
        let mut tally = self.tally;
        // The passages the index holds as the batch goes, against the cap.
        let mut live = self.passages_indexed();
        for (key, doc) in changes {
            if limits.stops(tally.tokens) {
                break;
            }
            let Some(s) = self.segment_of(&key) else { continue };
            // Faulty variant (011 T018): a key the segment holds keeps its old version, and the
            // `search` workload finds a document the query no longer selects or one it misses.
            #[cfg(teseladb_bug = "indexer_skips_version")]
            if doc.is_some() && s.index.document_of(&key).is_some() {
                continue;
            }
            // The passages of this document alone: counting every passage of the segment for each change made a
            // window cost its changes times what the index held (0.2 s with 30,000 passages, 026 FR-028).
            let had = s.index.embedded_count_of(&key);
            // Whether the cap leaves values of the new version out: it waits for room.
            let mut left_out = false;
            match doc {
                Some(d) => match s.index.put(&key, &d) {
                    Ok(()) => {
                        // The old version's vectors went with it.
                        live = live
                            .saturating_sub(had.saturating_sub(s.index.embedded_count_of(&key)));
                        // The batch read the tokens the tenant leaves it: the document waits for a later one.
                        if !limits.has_tokens(tally.tokens) {
                            self.held.insert(key);
                            continue;
                        }
                        let mut failed = false;
                        for (e, job) in embedded.iter().zip(jobs.iter_mut()) {
                            let room = cap.map_or(usize::MAX, |c| {
                                usize::try_from(c.saturating_sub(live)).unwrap_or(usize::MAX)
                            });
                            let dropped = tally.passages_dropped;
                            let value = value_at(&d, &e.field.source);
                            let (ok, passages) =
                                embed_value(e, job, value, (budget, room), &mut tally);
                            failed |= !ok;
                            // Passages left out because the index had no more room, not for the
                            // cap per document.
                            left_out |= tally.passages_dropped > dropped && passages.len() == room;
                            live = live.saturating_add(passages.len() as u64);
                            s.index.put_embedded(&key, &e.path, passages);
                        }
                        tally.documents_failed += u64::from(failed);
                    }
                    Err(e) => {
                        s.index.delete(&key);
                        outcome = Err(e);
                    }
                },
                None => {
                    s.index.delete(&key);
                    live = live.saturating_sub(had.saturating_sub(s.index.embedded_count_of(&key)));
                }
            }
            match left_out {
                true => self.held.insert(key),
                false => self.held.remove(&key),
            };
        }
        self.embedded = embedded;
        self.tally = tally;
        self.refresh_stats();
        outcome
    }

    /// Gives every segment the statistics of all of them when there are several.
    fn refresh_stats(&mut self) {
        // Faulty variant (011 T018): each segment scores with its own statistics only, and the
        // `search` workload's scores differ from those of one segment over every document.
        #[cfg(teseladb_bug = "local_only_stats")]
        let global: Option<Stats> = None;
        #[cfg(not(teseladb_bug = "local_only_stats"))]
        let global = (self.segments.len() > 1).then(|| {
            self.segments.iter().fold(Stats::default(), |acc, s| acc.plus(&s.index.stats()))
        });
        // The elements of `embeddedDocuments` paths, which a query builds from each segment's
        // documents, score likewise with those of every segment.
        let mut elements: BTreeMap<String, Stats> = BTreeMap::new();
        if global.is_some() {
            for s in &self.segments {
                for (path, st) in search::element_stats(&s.index) {
                    let sum = elements.remove(&path).unwrap_or_default().plus(&st);
                    elements.insert(path, sum);
                }
            }
        }
        for s in &mut self.segments {
            s.index.set_global(global.clone());
            s.index.set_element_global(elements.clone());
        }
    }

    /// The documents `spec` selects in the order of its `sort` (best first without one; equal
    /// documents in key order), after or before its `searchAfter` or `searchBefore` token.
    pub fn search(&self, spec: &Document) -> Result<Vec<Found>, SearchError> {
        let mut found = self.rank(spec, None)?;
        for f in &mut found {
            f.doc = self.document_of(&f.key).cloned().unwrap_or_default();
        }
        Ok(found)
    }

    /// The document of `key`, as the index has it.
    pub fn document_of(&self, key: &[u8]) -> Option<&Document> {
        self.segments.iter().find_map(|s| s.index.document_of(key))
    }

    /// The document of `key` as the index has it now, shared: a hit keeps the version the query matched while the
    /// index applies newer ones, until a stage reads it (FR-031).
    pub fn held_document_of(&self, key: &[u8]) -> Option<std::sync::Arc<Document>> {
        self.segments.iter().find_map(|s| s.index.held_document_of(key))
    }

    /// [`Indexer::search`] without the documents, which [`Indexer::document_of`] reads when a
    /// stage asks for them (FR-031). With `limit`, and a `spec` whose first documents are its
    /// best ([`search::top_applies`]), only the first `limit`: each segment gives its best
    /// `limit` ([`search::run_top`], scored with the statistics of every segment) and the best
    /// of those stay (FR-030).
    pub fn rank(&self, spec: &Document, limit: Option<usize>) -> Result<Vec<Found>, SearchError> {
        let mut found = Vec::new();
        let details = search::wants_details(spec);
        let top = limit.filter(|_| search::top_applies(spec));
        // `sort` reads the documents; without it the order is by score and key.
        let sorted = spec.get("sort").is_some();
        let cuts = self.knn_cuts(spec)?;
        for s in &self.segments {
            let hits = match top {
                Some(k) => search::run_top_cut(&s.index, spec, k, &cuts)?,
                None => search::run_cut(&s.index, spec, &cuts)?,
            };
            let mut explained = if details {
                let keys: Vec<Vec<u8>> = hits.iter().map(|h| h.key.clone()).collect();
                search::explain_cut(&s.index, spec, &keys, &cuts)?.into_iter().collect()
            } else {
                std::collections::BTreeMap::new()
            };
            for hit in hits {
                if let Some(doc) = s.index.document_of(&hit.key) {
                    let doc = if sorted { doc.clone() } else { Document::new() };
                    let details = explained.remove(&hit.key);
                    found.push(Found {
                        doc,
                        key: hit.key,
                        score: hit.score,
                        token: None,
                        details,
                        highlights: None,
                        passage: None,
                    });
                }
            }
        }
        let mut found = crate::query::paginate::arrange(found, spec, &self.definition)?;
        if let Some(k) = top {
            found.truncate(k);
        }
        if sorted {
            found.iter_mut().for_each(|f| f.doc = Document::new());
        }
        // The best passage of the first `vectorSearch` operator over an automatic embedding field,
        // for `{$meta: "vectorSearchPassage"}` (026 FR-041), as `$vectorSearch` gives it.
        if let Some((path, query)) = search::first_vector_query(spec) {
            for f in &mut found {
                f.passage = self
                    .segments
                    .iter()
                    .find_map(|s| search::best_passage(&s.index, (&path, &query), &f.key));
            }
        }
        // Only the documents of the final result are highlighted (FR-015).
        if spec.get("highlight").is_some() {
            for f in &mut found {
                let Some(s) = self.segments.iter().find(|s| s.index.document_of(&f.key).is_some())
                else {
                    continue;
                };
                f.highlights = search::highlights(&s.index, spec, &f.key)?;
            }
        }
        Ok(found)
    }

    /// The document of `$searchMeta` for `spec`: the count and the facets over every segment,
    /// each segment counting its documents and the counts added up (FR-015).
    pub fn meta(&self, spec: &Document) -> Result<Document, SearchError> {
        let mut partial = search::facet::Partial::default();
        let cuts = self.knn_cuts(spec)?;
        for s in &self.segments {
            partial = partial.plus(&search::meta_partial_cut(&s.index, spec, &cuts)?);
        }
        let first = &self.segments[0].index;
        search::meta_finish(first, spec, &partial)
    }

    /// Where the `vectorSearch` operators of `spec` end their `limit` nearest documents over every segment (F011):
    /// each segment then keeps only its documents among those, and not its own `limit` nearest.
    fn knn_cuts(&self, spec: &Document) -> Result<search::KnnCuts, SearchError> {
        let segments: Vec<&MemIndex> = self.segments.iter().map(|s| &s.index).collect();
        search::knn_cuts(&segments, spec)
    }
}

mod sparse;
pub use sparse::{DerivedTerms, TermsPassage, sparse_texts};

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod sparse_tests;

#[cfg(test)]
mod passage_tests;
