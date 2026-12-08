//! The search indexes this node serves (011 FR-009, FR-010, FR-013, FR-014, FR-020, FR-022):
//! each index of the catalog has its segments, one per range of its collection, filled from a
//! time scan of the range's versions (`scan_time`, through [`Backend::range_changes`]) and kept up
//! to date with the same flow of changes the change streams read (014, D-114). A query first
//! brings the segments up to the ranges' resolved marks, so it sees every write acknowledged
//! before it, and then runs over them with the statistics of the whole index
//! ([`teseladb_search::indexer`]).
//!
//! Measured on a 9.0.4 replica set with the reference search server 1.70.6 (01-11-2026): an index
//! not yet built is `PENDING` with no `statusDetail`; a built one is `READY`, with one
//! `statusDetail` per host whose `mainIndex` carries the definition version it serves and that
//! definition completed with its defaults; a query on an index or a collection that does not exist
//! finds nothing, and `$searchMeta` then counts `{total: 0}`; a query error is the reference search
//! server's message with code 8.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_changestream::changes::{Versioned, changes};
use teseladb_exec::pipeline::search::Scored;
use teseladb_hlc::Hlc;
use teseladb_meta::catalog::{CollectionEntry, Namespace};
use teseladb_meta::indexes::{SearchIndexEntry, SearchIndexKind, SearchIndexStatus};
use teseladb_range::read::ReadConcern;
use teseladb_search::definition::{AutoEmbedField, Definition, StoredSource, VectorDefinition};
pub use teseladb_search::embed_source::EmbedTally;
use teseladb_search::embed_source::{EmbedJob, EmbedSource, Progress};
use teseladb_search::index::MemIndex;
use teseladb_search::indexer::{Found, Indexer, SegmentFile};
use teseladb_search::query::search::SearchError;
use teseladb_search::query::vector_search::{
    self, QueryCode, QueryText, VectorQuery, VectorQueryError, passages,
};
use teseladb_search::vector_indexer::VectorIndexer;

use super::query::documents_of;
use super::search_indexes::{IndexView, check_view_stages, split_definition};
use super::{Backend, DocumentEmbedder, EmbeddedQuery, QueryToEmbed, Shared, lock, views};
use crate::error::{
    BAD_VALUE, CommandError, EMBEDDING_MODEL_NOT_READY, INTERNAL_ERROR, MAX_TIME_MS_EXPIRED,
    UNKNOWN_ERROR,
};

/// The index a search stage uses when it names none.
pub const DEFAULT_INDEX: &str = "default";

/// The `$search` metadata of a document's score.
const SEARCH_SCORE: &str = "searchScore";
/// The `$vectorSearch` metadata of a document's score.
const VECTOR_SEARCH_SCORE: &str = "vectorSearchScore";
/// The metadata of a `$search` result that `searchAfter` and `searchBefore` take.
const SEQUENCE_TOKEN: &str = "searchSequenceToken";
/// The metadata of a `$search` result with the explanation of its score.
const SCORE_DETAILS: &str = "searchScoreDetails";
/// The `$meta` of a document's highlights.
const HIGHLIGHTS: &str = "searchHighlights";

/// Search queries this node answered (011 FR-026).
static QUERIES: AtomicU64 = AtomicU64::new(0);
/// Microseconds those queries took, from asking the index to its answer.
static QUERY_MICROS: AtomicU64 = AtomicU64::new(0);
/// How far behind the mark of the read the last index brought up to date was, in ms.
static INDEXER_LAG_MS: AtomicU64 = AtomicU64::new(0);
/// Whether the failpoint [`crate::failpoint::HOLD_SEARCH_INDEXER`] holds the indexer back: only a node started with
/// `enableTestCommands` answers `configureFailPoint`, and nothing else sets it (026 T104).
static INDEXER_HELD: AtomicBool = AtomicBool::new(false);

/// Holds the node's search indexer back (`held`) or lets it go; whether it was held.
pub fn hold_indexer(held: bool) -> bool {
    INDEXER_HELD.swap(held, Ordering::SeqCst)
}

/// The search metrics of the node (011 FR-026).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchMetrics {
    /// Queries answered.
    pub queries: u64,
    /// Microseconds they took.
    pub query_micros: u64,
    /// How far behind the read's mark the last index brought up to date was, in ms.
    pub indexer_lag_ms: u64,
    /// Segments of the `search` indexes this node serves.
    pub segments: u64,
    /// Segments those indexes rebuilt when their ranges split or merged.
    pub merges: u64,
    /// An estimate of the bytes the segments in memory take, of the `search` and `vectorSearch` indexes.
    pub memory_bytes: u64,
}

/// The search metrics of the node whose indexes `shared` holds.
pub fn search_metrics(shared: &Shared) -> SearchMetrics {
    let indexes = lock(shared);
    let mut m = SearchMetrics {
        queries: QUERIES.load(Ordering::Relaxed),
        query_micros: QUERY_MICROS.load(Ordering::Relaxed),
        indexer_lag_ms: INDEXER_LAG_MS.load(Ordering::Relaxed),
        ..SearchMetrics::default()
    };
    for built in indexes.search.built.values() {
        if let Segments::Search(ix) = &*built.indexer {
            m.segments += ix.segments() as u64;
            m.merges += ix.merges();
        }
        m.memory_bytes += memory_of(built);
    }
    m
}

/// The segments of an index, by its type.
#[derive(Clone, Debug)]
pub enum Segments {
    /// A `search` index.
    Search(Box<Indexer>),
    /// A `vectorSearch` index.
    Vector(Box<VectorIndexer>),
}

impl Segments {
    /// Empty segments of the same definition.
    fn emptied(&self) -> Segments {
        match self {
            Segments::Search(ix) => {
                Segments::Search(Box::new(Indexer::new(ix.definition().clone())))
            }
            Segments::Vector(ix) => {
                Segments::Vector(Box::new(VectorIndexer::new(ix.definition().clone())))
            }
        }
    }

    /// Makes the segments follow the ranges `bounds`. A `vectorSearch` index gives the core back to `backend` after
    /// each node it compacts or links (026 FR-028): a split or a merge of a range of many documents no longer holds
    /// the core while its segments change.
    fn reshape<B: Backend + ?Sized>(
        &mut self,
        bounds: &[(Vec<u8>, Vec<u8>)],
        backend: &B,
    ) -> Result<(), CommandError> {
        match self {
            Segments::Search(ix) => ix.reshape(bounds).map_err(index_error),
            Segments::Vector(ix) => ix.reshape_stepped(bounds, &mut || backend.interrupted()),
        }
    }

    /// Whether the segments follow the ranges `bounds` already, in their order: [`Segments::reshape`] would leave
    /// them as they are. No range is one segment over every key.
    fn follows(&self, bounds: &[(Vec<u8>, Vec<u8>)]) -> bool {
        let whole = [(Vec::new(), Vec::new())];
        let bounds = if bounds.is_empty() { &whole[..] } else { bounds };
        let mine: Vec<(&[u8], &[u8])> = match self {
            Segments::Search(ix) => ix.bounds().collect(),
            Segments::Vector(ix) => ix.bounds().collect(),
        };
        mine.len() == bounds.len()
            && mine.iter().zip(bounds).all(|((a, b), (s, e))| a == s && b == e)
    }

    /// Gives a `search` index the documents of its synonym collections.
    fn set_synonyms(&mut self, synonyms: &[(String, Vec<Document>)]) -> Result<(), CommandError> {
        if let Segments::Search(ix) = self {
            for (name, docs) in synonyms {
                ix.set_synonyms(name, docs).map_err(index_error)?;
            }
        }
        Ok(())
    }

    /// The models its automatic embedding fields name, each once; empty without such a field.
    fn embed_models(&self) -> Vec<String> {
        let names = match self {
            Segments::Search(ix) => ix.embed_models(),
            Segments::Vector(ix) => ix.embed_models(),
        };
        names.into_iter().map(str::to_owned).collect()
    }

    /// What its embedding jobs did since [`Segments::take_tally`].
    fn tally(&self) -> EmbedTally {
        match self {
            Segments::Search(ix) => ix.tally(),
            Segments::Vector(ix) => ix.tally(),
        }
    }

    /// What its embedding jobs did since the last call (026 FR-045).
    fn take_tally(&mut self) -> EmbedTally {
        match self {
            Segments::Search(ix) => ix.take_tally(),
            Segments::Vector(ix) => ix.take_tally(),
        }
    }

    /// Whether a segment has keys in one of `intervals`, from the segments' ranges alone: what
    /// [`Built::shipped`] would make a file over, without making it.
    fn over(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> bool {
        match self {
            Segments::Search(ix) => overlaps(intervals, ix.bounds()),
            Segments::Vector(ix) => overlaps(intervals, ix.bounds()),
        }
    }

    /// The documents the segments hold.
    fn len(&self) -> usize {
        match self {
            Segments::Search(ix) => ix.len(),
            Segments::Vector(ix) => ix.len(),
        }
    }

    /// The passages the segments hold now (026 FR-071).
    fn passages_indexed(&self) -> u64 {
        match self {
            Segments::Search(ix) => ix.passages_indexed(),
            Segments::Vector(ix) => ix.passages_indexed(),
        }
    }

    /// Documents whose passages the tenant's cap left out, which wait for room (026 FR-071).
    fn held_documents(&self) -> u64 {
        match self {
            Segments::Search(ix) => ix.held_documents(),
            Segments::Vector(ix) => ix.held_documents(),
        }
    }

    fn apply(&mut self, newest: BTreeMap<Vec<u8>, Option<Document>>) -> Result<(), CommandError> {
        match self {
            Segments::Search(ix) => ix.apply(newest).map_err(index_error),
            Segments::Vector(ix) => {
                ix.apply(newest);
                Ok(())
            }
        }
    }

    /// [`Segments::apply`], embedding the texts of the automatic embedding fields with the jobs of `source`.
    fn apply_with<S: EmbedSource>(
        &mut self,
        newest: BTreeMap<Vec<u8>, Option<Document>>,
        source: &mut S,
    ) -> Result<(), CommandError> {
        match self {
            Segments::Search(ix) => ix.apply_with(newest, source).map_err(index_error),
            Segments::Vector(ix) => {
                ix.apply_with(newest, source);
                Ok(())
            }
        }
    }
}

/// A job of a [`DocumentEmbedder`], behind its trait object.
struct BoxedJob<'m>(Box<dyn EmbedJob + 'm>);

impl EmbedJob for BoxedJob<'_> {
    fn start(&mut self) {
        self.0.start();
    }

    fn step(&mut self, text: &str, budget: u32) -> Progress {
        self.0.step(text, budget)
    }

    fn finish(&mut self, out: &mut Vec<f32>) -> bool {
        self.0.finish(out)
    }

    fn tokens(&self) -> u64 {
        self.0.tokens()
    }

    fn clipped(&self) -> bool {
        self.0.clipped()
    }

    fn count_tokens(&mut self, text: &str) -> usize {
        self.0.count_tokens(text)
    }
}

/// The [`EmbedSource`] the indexer takes from the [`DocumentEmbedder`] a backend gives.
struct Embedder<'s, 'm>(&'s mut dyn DocumentEmbedder<'m>);

impl<'m> EmbedSource for Embedder<'_, 'm> {
    type Job = BoxedJob<'m>;

    fn job(&mut self, field: &AutoEmbedField) -> BoxedJob<'m> {
        BoxedJob(self.0.job(field))
    }

    fn step_tokens(&self) -> u32 {
        self.0.step_tokens()
    }

    fn passage_cap(&self) -> Option<u64> {
        self.0.passage_cap()
    }

    fn token_room(&self) -> Option<u64> {
        self.0.token_room()
    }

    fn spent(&mut self, tokens: u64) {
        self.0.spent(tokens);
    }
}

/// The segments of one index as this node built them.
#[derive(Clone, Debug)]
pub struct Built {
    /// The collection.
    collection: u32,
    /// The collection's tenant, whose limits of the embeddings its batches keep to (026 FR-071).
    tenant: u32,
    /// The index's name.
    name: String,
    /// The definition version they serve.
    version: u32,
    /// When that definition was given, in milliseconds since the epoch.
    defined_ms: i64,
    /// That definition completed with its defaults.
    definition: Document,
    /// The segments, shared with the copies a range snapshot, a backup or the segment store makes a file of
    /// ([`ShipCopy`], F024): a copy takes them in constant time under the lock of the node's sessions, and a change
    /// copies them first if a copy still holds them ([`Built::indexer_mut`]), without that lock.
    indexer: Arc<Segments>,
    /// The mark every segment has applied the versions up to.
    applied: Hlc,
    /// The view the index was created on: its documents are the collection's through the
    /// view's stages (FR-021).
    view: Option<IndexView>,
    /// With a view, the collection's documents as stored, by key.
    stored: BTreeMap<Vec<u8>, Document>,
    /// Documents changed since the segments were last written to a file.
    pending: usize,
    /// How far behind the read's mark the segments were when last brought up to date, in ms (026 FR-045).
    lag_ms: u64,
    /// The documents written since the mark before, which that update applied.
    lag_documents: u64,
    /// The models the index pins (026 FR-017), which its automatic embedding fields embed with.
    pins: Vec<teseladb_meta::indexes::SearchModelPin>,
    /// Whether it has automatic embedding fields: only then does a batch ask the backend for an embedder (FR-047).
    embeds: bool,
    /// The index's identifier in the derived writes, when its vectors come from them (a provider's model, 026
    /// FR-065).
    derived: Option<u64>,
}

/// What the embedding of one index did on this node (026 FR-045, `contracts/options-metrics.md`): the series of its
/// index, which the server names by the collection's tenant, database and name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedIndexState {
    /// The collection.
    pub collection: u32,
    /// The index's name.
    pub index: String,
    /// The models its automatic embedding fields name, as the catalog lists them, each once.
    pub models: Vec<String>,
    /// What its jobs embedded on this node since it started serving the index.
    pub tally: EmbedTally,
    /// The passages its segments held when last given back (026 FR-071).
    pub passages_indexed: u64,
    /// How far behind the read's mark its segments were when last brought up to date, in ms.
    pub lag_ms: u64,
    /// The documents written since the update before, which that update applied.
    pub lag_documents: u64,
}

/// What the embedding of each index with automatic embedding fields did on the node whose indexes `shared` holds, in
/// the order of their identifiers.
pub fn embed_index_states(shared: &Shared) -> Vec<EmbedIndexState> {
    lock(shared).search.embedding.values().cloned().collect()
}

/// How far behind the read's mark `target` segments that applied up to `applied` are, in ms: empty segments count
/// from `defined_ms`, when the index's definition was given.
fn lag_ms(target: Hlc, applied: Hlc, defined_ms: i64) -> u64 {
    let since = applied.physical.max(u64::try_from(defined_ms).unwrap_or(0));
    target.physical.saturating_sub(since)
}

impl Built {
    /// What these segments serve.
    fn served(&self) -> Served {
        Served {
            version: self.version,
            defined_ms: self.defined_ms,
            definition: self.definition.clone(),
            pins: self.pins.clone(),
            failure: None,
        }
    }

    /// These segments as files covering the versions up to their mark (FR-012), of a finished build: `None` for an
    /// index on a view. Those of a `vectorSearch` index carry their embedded vectors (026 FR-035), which nobody embeds
    /// again; those of one without automatic embedding fields carry its documents, whose graph is linked again when
    /// the file is read, so that a restart does not read every document from the ranges again (F008).
    fn shipped(&self) -> Option<Shipped> {
        self.ship_copy().map(|copy| copy.shipped())
    }

    /// What [`Built::shipped`] makes the files of, sharing these segments: taken in constant time, so that the lock of
    /// the node's sessions is held only for that (F024). `None` for an index on a view.
    fn ship_copy(&self) -> Option<ShipCopy> {
        self.view.is_none().then(|| ShipCopy {
            collection: self.collection,
            version: self.version,
            applied: self.applied,
            indexer: Arc::clone(&self.indexer),
        })
    }

    /// The segments, to change them: copied first while a [`ShipCopy`] still holds them, which its file then keeps as
    /// they were.
    fn indexer_mut(&mut self) -> &mut Segments {
        Arc::make_mut(&mut self.indexer)
    }

    /// Gives the segments of a `search` index the documents of its synonym collections; without synonyms the segments
    /// are not changed, so a [`ShipCopy`] that holds them is not copied for it.
    fn set_synonyms(&mut self, synonyms: &[(String, Vec<Document>)]) -> Result<(), CommandError> {
        if synonyms.is_empty() || matches!(*self.indexer, Segments::Vector(_)) {
            return Ok(());
        }
        self.indexer_mut().set_synonyms(synonyms)
    }

    /// What the embedding jobs of these segments did since the last call (026 FR-045). Segments whose jobs did nothing
    /// are not changed, so a [`ShipCopy`] that holds them is not copied for it.
    fn take_tally(&mut self) -> EmbedTally {
        if self.indexer.tally() == EmbedTally::default() {
            return EmbedTally::default();
        }
        self.indexer_mut().take_tally()
    }
}

/// What the embedding jobs of an index's segments did since the last note ([`Built::embed_note`]), for
/// [`SearchIndexes::note_embedding`]: taken from the segments before the lock of the node's sessions, which is held
/// only to add it.
struct EmbedNote {
    collection: u32,
    index: String,
    models: Vec<String>,
    tally: EmbedTally,
    passages_indexed: u64,
    /// The lag of the segments' last update and the documents it applied.
    lag: (u64, u64),
}

impl Built {
    /// What the embedding jobs of these segments did since the last note; `None` without automatic embedding fields.
    fn embed_note(&mut self) -> Option<EmbedNote> {
        let models = self.indexer.embed_models();
        if models.is_empty() {
            return None;
        }
        Some(EmbedNote {
            collection: self.collection,
            index: self.name.clone(),
            models,
            tally: self.take_tally(),
            passages_indexed: self.indexer.passages_indexed(),
            lag: (self.lag_ms, self.lag_documents),
        })
    }
}

/// Segments of an index as a file is made of them ([`Built::ship_copy`]): those of the index, shared, at the mark they
/// applied when taken.
#[derive(Clone, Debug)]
struct ShipCopy {
    collection: u32,
    version: u32,
    applied: Hlc,
    indexer: Arc<Segments>,
}

impl ShipCopy {
    /// The segments as files covering the versions up to their mark ([`Built::shipped`]).
    fn shipped(&self) -> Shipped {
        let files = match &*self.indexer {
            Segments::Search(ix) => ix.dump(self.applied),
            Segments::Vector(ix) => ix.dump(self.applied),
        };
        Shipped { collection: self.collection, version: self.version, files, unfinished: false }
    }
}

/// Changed documents after which the segments of an index are written again to their file.
const DUMP_EVERY: usize = 1024;

/// Where a node keeps the segments of its search indexes, one immutable file per index (FR-012):
/// the server writes them under `<dbpath>/search`; the logic only hands over the bytes, as
/// [`Shipped::encode`] makes them.
///
/// `put` and `remove` are called with the lock of the node's sessions held, so they must not
/// wait for the disk: a store may write later, in their order, as long as `get` gives what the
/// last of them left. `get` is called without that lock and may wait.
pub trait SegmentStore: Send + Sync + std::fmt::Debug {
    /// Replaces the file of index `id` with `bytes`, whole or not at all.
    fn put(&self, id: &[u8; 12], bytes: &[u8]) -> Result<(), String>;
    /// The file of index `id`, if there is one.
    fn get(&self, id: &[u8; 12]) -> Result<Option<Vec<u8>>, String>;
    /// Removes the file of index `id`; one that is not there is already removed.
    fn remove(&self, id: &[u8; 12]) -> Result<(), String>;

    /// [`SegmentStore::put`] of the bytes `make` gives, which a store may make later, off the
    /// shards, in the order of the changes, as long as `get` gives them (F012): making the file
    /// of a `vectorSearch` index compacts its graphs, seconds for a large index, which under the
    /// lock of the node's sessions on a shard stalled its reactor. This one makes them now.
    fn put_made(&self, id: &[u8; 12], make: MakeFile) -> Result<(), String> {
        self.put(id, &make())
    }

    /// Replaces graph file `graph` of index `id` with `bytes`, whole or not at all, as `put` its segment file: the
    /// records of an HNSW graph kept as data of the store (026 FR-097, [`super::search_graphs`]). The graph files
    /// describe the index's segment file: a store that keeps them removes them with each `put` and `remove` of the
    /// segment file that comes after them. A store that keeps no graph files says so.
    fn put_graph(&self, id: &[u8; 12], graph: u32, bytes: &[u8]) -> Result<(), String> {
        let _ = (id, graph, bytes);
        Err(NO_GRAPH_FILES.to_owned())
    }

    /// `len` bytes from position `offset` of graph file `graph` of index `id`, if the file is there; a range past
    /// its end is an error. It may wait, as `get`.
    fn read_graph(
        &self,
        id: &[u8; 12],
        graph: u32,
        offset: u64,
        len: usize,
    ) -> Result<Option<Vec<u8>>, String> {
        let _ = (id, graph, offset, len);
        Err(NO_GRAPH_FILES.to_owned())
    }

    /// Removes graph file `graph` of index `id`; one that is not there is already removed.
    fn remove_graph(&self, id: &[u8; 12], graph: u32) -> Result<(), String> {
        let _ = (id, graph);
        Err(NO_GRAPH_FILES.to_owned())
    }
}

/// What makes the bytes of a segment file for [`SegmentStore::put_made`].
pub type MakeFile = Box<dyn FnOnce() -> Vec<u8> + Send>;

/// The error of a [`SegmentStore`] that keeps no graph files.
pub const NO_GRAPH_FILES: &str = "this store keeps no graph files";

/// The indexes this node built, by identifier.
#[derive(Clone, Debug, Default)]
pub struct SearchIndexes {
    built: BTreeMap<[u8; 12], Built>,
    /// The indexes whose build failed on this node, with the version that failed.
    failed: BTreeMap<[u8; 12], Served>,
    /// Segment files received with the SST files of the ranges or read from the node's
    /// directory, not yet served (FR-012, FR-013); shared with the snapshots that carry them meanwhile (F024).
    received: BTreeMap<[u8; 12], Arc<Shipped>>,
    /// Where the segments of each index are written as an immutable file (FR-012).
    store: Option<std::sync::Arc<dyn SegmentStore>>,
    /// Whether a builder of the node fills new indexes outside the commands (FR-014, T040):
    /// a query then serves what is built and an index not built yet refuses it.
    background: bool,
    /// The definition each index the builder is filling for the first time will serve.
    building: BTreeMap<[u8; 12], Served>,
    /// The segments of a build whose pass ended before it did (its time ran out, a range had no
    /// leader): the next pass goes on from their mark instead of reading and embedding every
    /// document again (026 FR-032).
    unfinished: BTreeMap<[u8; 12], Built>,
    /// The indexes whose segments a query holds now, with what they serve: they are still
    /// served, so the builder does not build them again and the listing keeps their status.
    borrowed: BTreeMap<[u8; 12], Served>,
    /// Bytes the segments may take in memory: the node's part for them (012 FR-013, D-105).
    memory_limit: Option<u64>,
    /// Indexes written out of memory to keep within it.
    evicted: u64,
    /// What each index written out of memory serves; its segments wait in its file.
    out: BTreeMap<[u8; 12], Served>,
    /// What the embedding of each index with automatic embedding fields did, kept while its segments are held,
    /// written out or built again (026 FR-045).
    embedding: BTreeMap<[u8; 12], EmbedIndexState>,
    /// The mark each index's segments applied every write up to when last given back: what a SQL statement under
    /// `vector_read_at = 'indexed'` reads at (026 FR-043).
    embedded: BTreeMap<[u8; 12], Hlc>,
    /// The definition version of each index this node told Group 0 it built over an older one (026 FR-033).
    reported: BTreeMap<[u8; 12], u32>,
    /// The indexes among `received` whose file the node read from its directory at start, not one that came with a
    /// range's snapshot.
    from_disk: std::collections::BTreeSet<[u8; 12]>,
    /// The collections of whose ranges this node held none with its data at the builder's last look, since when
    /// (milliseconds of the backend's clock).
    unheld: BTreeMap<u32, u64>,
    /// The index at which the builder's last pass stopped: the next pass starts after it (F018).
    pass_stopped_at: Option<[u8; 12]>,
}

/// An estimate of the bytes `built`'s segments take: those of a `vectorSearch` index too (026 T138), whose documents
/// and graphs count against the node's part for segments like those of a `search` index.
fn memory_of(built: &Built) -> u64 {
    match &*built.indexer {
        Segments::Search(ix) => ix.memory_bytes(),
        Segments::Vector(ix) => ix.memory_bytes(),
    }
}

/// Whether `built`'s segments can leave memory for their file (012 FR-013): those with a file to come back from,
/// which [`Built::shipped`] writes. An index on a view stays.
fn can_write_out(built: &Built) -> bool {
    built.view.is_none()
}

/// The segment files of a `search` index as one node sends them to a new replica with the SST
/// files of the ranges (FR-013): the replica serves them and catches up from the mark they
/// cover instead of analyzing every document again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shipped {
    /// The collection.
    pub collection: u32,
    /// The definition version they serve.
    pub version: u32,
    /// The segments, in key order.
    pub files: Vec<SegmentFile>,
    /// Whether they are those of a build that has not ended (026 FR-032): a node that starts with such a file goes on
    /// building from its mark, and the index is not `READY` until the build ends. The file of a finished build, as
    /// every file written before this mark existed, has no such byte.
    pub unfinished: bool,
}

/// What `statusDetail` says of an index this node built: the version it serves, when it was
/// given and the definition completed.
#[derive(Clone, Debug, PartialEq)]
pub struct Served {
    /// Definition version.
    pub version: u32,
    /// When it was given, in milliseconds since the epoch.
    pub defined_ms: i64,
    /// The definition completed with its defaults.
    pub definition: Document,
    /// The models that definition pins (026 FR-017): a query's text over the segments embeds with them, also while a
    /// newer definition with other models is built (FR-033).
    pub pins: Vec<teseladb_meta::indexes::SearchModelPin>,
    /// Why building it failed: the index is then `FAILED` and cannot be queried.
    pub failure: Option<String>,
}

impl SearchIndexes {
    /// What this node serves of index `id`, or the version it failed to build.
    pub fn served(&self, id: &[u8; 12]) -> Option<Served> {
        let built = self.built.get(id).map(Built::served);
        built
            .or_else(|| self.borrowed.get(id).cloned())
            .or_else(|| self.out.get(id).cloned())
            .or_else(|| self.failed.get(id).cloned())
    }

    /// What this node serves of `entry`, a search index of the catalog, once a file read from its directory at start
    /// is taken ([`SearchIndexes::adopt`]).
    pub fn served_entry(&mut self, entry: &SearchIndexEntry) -> Option<Served> {
        self.adopt(entry);
        self.served(&entry.id)
    }

    /// Takes the file of `entry` that this node read from its directory at start as the segments of an index written
    /// out of memory (FR-012, 012 FR-013), when it holds a finished build of the definition version the catalog gives:
    /// the index is `READY` at once, the builder does not build it again, and the first operation that needs it reads
    /// the file back and applies what the ranges wrote after its mark. Before, the node served nothing until the
    /// builder had built the index again, and its queries were refused for seconds after every restart (F008). The
    /// file of a build that had not ended stays for the builder, which goes on from it (026 FR-032).
    fn adopt(&mut self, entry: &SearchIndexEntry) {
        let id = entry.id;
        let finished =
            self.received.get(&id).is_some_and(|s| !s.unfinished && s.version == entry.version);
        let served_here = self.built.contains_key(&id)
            || self.borrowed.contains_key(&id)
            || self.out.contains_key(&id);
        if !finished || served_here || self.store.is_none() || !self.from_disk.contains(&id) {
            return;
        }
        // A definition the node cannot read leaves the file to the builder, which fails the index with the reason.
        let Ok((_, definition, _)) = definition_of(entry) else { return };
        self.received.remove(&id);
        self.from_disk.remove(&id);
        let served = Served {
            version: entry.version,
            defined_ms: entry.defined_ms,
            definition,
            pins: entry.models.clone(),
            failure: None,
        };
        self.out.insert(id, served);
    }

    /// Whether the segments of index `id` are in memory (not written out to keep within the
    /// limit, nor taken by an operation).
    pub fn in_memory(&self, id: &[u8; 12]) -> bool {
        self.built.contains_key(id)
    }

    /// The definition this node is building index `id` with when it serves none yet.
    pub fn building(&self, id: &[u8; 12]) -> Option<Served> {
        self.building.get(id).cloned()
    }

    /// What this node's segments of index `id` embedded and how far behind they are (026 FR-037).
    pub fn embedding_state(&self, id: &[u8; 12]) -> Option<&EmbedIndexState> {
        self.embedding.get(id)
    }

    /// Hands the building of new indexes to a builder outside the commands (FR-014, T040).
    pub fn set_background(&mut self) {
        self.background = true;
    }

    /// Whether a builder fills new indexes outside the commands.
    pub fn has_builder(&self) -> bool {
        self.background
    }

    /// The index at which the builder's last pass stopped, if it stopped (F018).
    pub fn pass_stopped_at(&self) -> Option<[u8; 12]> {
        self.pass_stopped_at
    }

    /// Notes where the builder's pass stopped: `None` for a pass that went through every index.
    pub fn note_pass_stopped(&mut self, at: Option<[u8; 12]>) {
        self.pass_stopped_at = at;
    }

    /// Whether this node told Group 0 that it built version `version` of index `id` (026 FR-033).
    pub fn reported(&self, id: &[u8; 12], version: u32) -> bool {
        self.reported.get(id) == Some(&version)
    }

    /// This node told Group 0 that it built version `version` of index `id`.
    pub fn note_reported(&mut self, id: [u8; 12], version: u32) {
        self.reported.insert(id, version);
    }

    /// The mark the segments of index `id` on this node applied every write up to when an operation last gave them
    /// back; `None` for an index this node has not built (026 FR-043).
    pub fn embedded_mark(&self, id: &[u8; 12]) -> Option<Hlc> {
        self.embedded.get(id).copied().filter(|mark| *mark > Hlc { physical: 0, logical: 0 })
    }

    /// Forgets index `id` (dropped), and its file.
    pub fn forget(&mut self, id: &[u8; 12]) -> Result<(), String> {
        self.building.remove(id);
        self.unfinished.remove(id);
        self.built.remove(id);
        self.failed.remove(id);
        self.received.remove(id);
        self.out.remove(id);
        self.embedding.remove(id);
        self.embedded.remove(id);
        self.from_disk.remove(id);
        super::embed_health::forget(id);
        self.store.as_ref().map_or(Ok(()), |store| store.remove(id))
    }

    /// Whether this node keeps something of index `id` that it lets go of once it no longer holds the index's
    /// collection ([`SearchIndexes::release`]): segments it built (in memory, held, written out or unfinished), a
    /// failed build, or a file read from its directory at start.
    pub fn keeps(&self, id: &[u8; 12]) -> bool {
        self.built.contains_key(id)
            || self.borrowed.contains_key(id)
            || self.out.contains_key(id)
            || self.unfinished.contains_key(id)
            || self.failed.contains_key(id)
            || (self.from_disk.contains(id) && self.received.contains_key(id))
    }

    /// Notes whether this node holds, at `now_ms`, a range of collection `coll` with its data; gives whether it has
    /// held none for `after_ms` or more.
    pub fn unheld_for(&mut self, coll: u32, held: bool, now_ms: u64, after_ms: u64) -> bool {
        if held {
            self.unheld.remove(&coll);
            return false;
        }
        let since = *self.unheld.entry(coll).or_insert(now_ms);
        now_ms.saturating_sub(since) >= after_ms
    }

    /// Lets go of index `id` on a node that holds no range of its collection any longer (011 FR-013, 026 FR-035): its
    /// segments, what it serves or failed to build, its unfinished build, its embedding's state, a file read at
    /// start, and its file in the store, whose graph files go with it (026 FR-097). Its index is built again, or comes
    /// with a snapshot, if a range of the collection comes back. Segments that came with a range's snapshot stay: the
    /// snapshot may come before its replica holds the data. An index a query holds or the builder builds stays until
    /// the next look; `false` then.
    pub fn release(&mut self, id: &[u8; 12]) -> Result<bool, String> {
        if self.borrowed.contains_key(id) || self.building.contains_key(id) {
            return Ok(false);
        }
        self.unfinished.remove(id);
        self.built.remove(id);
        self.failed.remove(id);
        self.out.remove(id);
        self.embedding.remove(id);
        self.embedded.remove(id);
        if self.from_disk.remove(id) {
            self.received.remove(id);
        }
        super::embed_health::forget(id);
        self.store.as_ref().map_or(Ok(()), |store| store.remove(id)).map(|()| true)
    }

    /// Adds `note`, what the embedding jobs of the segments of index `id` did since the last time, with the lag of
    /// their last update (026 FR-045). Segments without automatic embedding fields have no note.
    fn note_embedding(&mut self, id: [u8; 12], note: Option<EmbedNote>) {
        let Some(note) = note else { return };
        let EmbedNote { collection, index, models, tally, passages_indexed, lag } = note;
        let state = self.embedding.entry(id).or_insert_with(|| EmbedIndexState {
            collection,
            index,
            models: Vec::new(),
            tally: EmbedTally::default(),
            passages_indexed: 0,
            lag_ms: 0,
            lag_documents: 0,
        });
        state.models = models;
        state.tally = state.tally.plus(tally);
        state.passages_indexed = passages_indexed;
        (state.lag_ms, state.lag_documents) = lag;
    }

    /// Keeps the segments in memory within `bytes` (012 FR-013): past it, the indexes not in use
    /// are written to their file and leave memory, the largest first, until the rest fit; a query
    /// that needs one reads it back. `None`: no limit.
    pub fn set_memory_limit(&mut self, bytes: Option<u64>) {
        self.memory_limit = bytes;
    }

    /// Indexes written out of memory to keep within the limit since the node started.
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Writes out of memory the indexes past the limit, except `keep` (in use).
    fn evict_over_limit(&mut self, keep: &[u8; 12]) {
        let Some(limit) = self.memory_limit else { return };
        let mut total: u64 = self.built.values().map(memory_of).sum();
        while total > limit {
            let largest = self
                .built
                .iter()
                // An index without a file to come back from stays.
                .filter(|(id, b)| *id != keep && can_write_out(b) && memory_of(b) > 0)
                .max_by_key(|(_, b)| memory_of(b))
                .map(|(id, b)| (*id, memory_of(b)));
            let Some((id, bytes)) = largest else { return };
            // An index whose file cannot be written stays: losing it would mean a rebuild.
            if self.store.is_none() || self.write_file(&id).is_err() {
                return;
            }
            let served = self.built.remove(&id).map(|b| b.served());
            self.out.extend(served.map(|s| (id, s)));
            self.evicted += 1;
            total -= bytes;
        }
    }

    /// Takes index `id` out of those written out of memory, with what it serves and the store
    /// its file comes back from ([`read_back`]), which the caller reads without the lock of the
    /// node's sessions: a read may wait for the disk.
    fn take_out(&mut self, id: &[u8; 12]) -> Option<(Served, std::sync::Arc<dyn SegmentStore>)> {
        let served = self.out.remove(id)?;
        Some((served, std::sync::Arc::clone(self.store.as_ref()?)))
    }

    /// Keeps the segments of each index in `store` from now on (FR-012).
    pub fn set_store(&mut self, store: std::sync::Arc<dyn SegmentStore>) {
        self.store = Some(store);
    }

    /// Takes a segment file the store kept before a restart, or one that came with a range's
    /// SST files, to serve its segments from the mark they cover instead of analyzing every
    /// document again (FR-012, FR-013): `false` for a damaged file, which the caller removes so
    /// that the index is built again. A file of a version this node already serves or passed is
    /// left: what the node built is at least as new.
    /// Files read before the store is set are the node's own, read from its directory at start.
    pub fn restore(&mut self, bytes: &[u8]) -> bool {
        let Ok((id, shipped)) = Shipped::decode(bytes) else { return false };
        if self.built.get(&id).is_none_or(|b| b.version < shipped.version) {
            self.received.insert(id, Arc::new(shipped));
            match self.store {
                None => self.from_disk.insert(id),
                Some(_) => self.from_disk.remove(&id),
            };
        }
        true
    }

    /// The segment files in memory that a snapshot of a range over `intervals` carries with its
    /// SST files (FR-013, 026 FR-035), each as [`Shipped::encode`] makes it: those of every index
    /// this node built, and those it received and serves no version of yet, with a segment over
    /// one of the intervals. An empty end has no bound. The files of the indexes not in memory
    /// come from the store ([`SearchIndexes::stored_over`]).
    pub fn ship_over(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Vec<Vec<u8>> {
        self.memory_over(intervals).files()
    }

    /// The segments in memory that [`SearchIndexes::ship_over`] makes files of, taken for the
    /// caller to make their files without the lock of the node's sessions and off the shards
    /// (F012): making the file of a `vectorSearch` index compacts its graphs over the live
    /// passages ([`teseladb_search::segment::hnsw::Hnsw::compacted`]), seconds for a large index
    /// with many replaced documents, which on a shard stalled its reactor. The indexes are chosen
    /// by their segments' ranges; only those over `intervals` are taken. They are shared, not
    /// copied (F024): copying a `vectorSearch` index of 30,000 documents held the lock for 325 to
    /// 1,352 ms on the nodes that sent snapshots.
    pub fn memory_over(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> InMemorySegments {
        let built = self
            .built
            .iter()
            .filter(|(_, b)| b.indexer.over(intervals))
            .filter_map(|(id, b)| Some((*id, b.ship_copy()?)))
            .collect();
        let received = self
            .received
            .iter()
            .filter(|(id, s)| !self.built.contains_key(*id) && over(intervals, &s.files))
            .map(|(id, s)| (*id, Arc::clone(s)))
            .collect();
        InMemorySegments { built, received }
    }

    /// The segment files a snapshot of a range over `intervals` takes from the node's store (026
    /// FR-035): those of the indexes whose segments are not in memory now, written out to keep
    /// within the memory part (012 FR-013) or held by an operation, whose file holds them as they
    /// were last written, whole at the mark it covers. `None` without a store or such an index.
    pub fn stored_over(&self, intervals: &[(Vec<u8>, Vec<u8>)]) -> Option<StoredSegments> {
        let store = self.store.as_ref()?;
        let elsewhere =
            |id: &&[u8; 12]| !self.built.contains_key(*id) && !self.received.contains_key(*id);
        let ids: std::collections::BTreeSet<[u8; 12]> =
            self.out.keys().chain(self.borrowed.keys()).filter(elsewhere).copied().collect();
        (!ids.is_empty()).then(|| StoredSegments {
            store: std::sync::Arc::clone(store),
            ids: ids.into_iter().collect(),
            intervals: intervals.to_vec(),
        })
    }

    /// Writes the segments of index `id` to the store, replacing its previous file.
    fn write_file(&self, id: &[u8; 12]) -> Result<(), String> {
        let (Some(store), Some(built)) = (&self.store, self.built.get(id)) else { return Ok(()) };
        put_file(store.as_ref(), *id, built, false)
    }

    /// The segment files of index `id` as this node built them, covering the versions up to
    /// the mark it applied (FR-012): `None` for an index it has not built or one on a view (see
    /// [`Built::shipped`]).
    pub fn ship(&self, id: &[u8; 12]) -> Option<Shipped> {
        self.built.get(id)?.shipped()
    }

    /// Keeps the segment files of index `id` that arrived with a range's SST files, to serve
    /// them the first time a query needs the index (FR-013).
    pub fn receive(&mut self, id: [u8; 12], shipped: Shipped) {
        self.built.remove(&id);
        self.from_disk.remove(&id);
        self.received.insert(id, Arc::new(shipped));
    }
}

/// The segment files of a range snapshot that wait in the node's store (026 FR-035, 011 FR-013): the caller reads
/// them with [`StoredSegments::read`] without the lock of the node's sessions, since a read may wait for the disk.
#[derive(Clone, Debug)]
pub struct StoredSegments {
    store: std::sync::Arc<dyn SegmentStore>,
    ids: Vec<[u8; 12]>,
    intervals: Vec<(Vec<u8>, Vec<u8>)>,
}

impl StoredSegments {
    /// The files of the indexes with a segment over the snapshot's intervals, each as
    /// [`Shipped::encode`] made it. A file gone meanwhile (its index dropped) or that cannot be
    /// read is left out: the node that receives the range builds that index from the documents.
    pub fn read(&self) -> Vec<Vec<u8>> {
        let carried = |id: &[u8; 12]| {
            let bytes = self.store.get(id).ok()??;
            let (got, shipped) = Shipped::decode(&bytes).ok()?;
            (got == *id && over(&self.intervals, &shipped.files)).then_some(bytes)
        };
        self.ids.iter().filter_map(carried).collect()
    }
}

/// Writes `built`, the segments of index `id`, to `store` as its file, of a build that has not ended when `unfinished`
/// (026 FR-032): the segments, shared ([`Built::ship_copy`], F024), go to the store, which makes the file off the
/// shards ([`SegmentStore::put_made`], F012), so the lock of the node's sessions is held only to share them. Segments
/// on a view have no file.
fn put_file(
    store: &dyn SegmentStore,
    id: [u8; 12],
    built: &Built,
    unfinished: bool,
) -> Result<(), String> {
    let Some(copy) = built.ship_copy() else { return Ok(()) };
    let make = move || Shipped { unfinished, ..copy.shipped() }.encode(&id);
    store.put_made(&id, Box::new(make))
}

/// The segment files a range snapshot or a backup over `intervals` carries (FR-013, 026 FR-035): those of the indexes
/// in memory ([`SearchIndexes::memory_over`]) and those in the node's store ([`SearchIndexes::stored_over`]), taken
/// under the lock of the node's sessions; [`SnapshotSegments::files`] makes them without it, off the shards (F012).
pub fn segments_over(shared: &Shared, intervals: &[(Vec<u8>, Vec<u8>)]) -> SnapshotSegments {
    let indexes = lock(shared);
    SnapshotSegments {
        memory: indexes.search.memory_over(intervals),
        stored: indexes.search.stored_over(intervals),
    }
}

/// The segments a range snapshot carries, as [`segments_over`] took them.
#[derive(Clone, Debug)]
pub struct SnapshotSegments {
    memory: InMemorySegments,
    stored: Option<StoredSegments>,
}

impl SnapshotSegments {
    /// Their files: those of the segments in memory, then those read from the node's store, which may wait for the
    /// disk.
    pub fn files(&self) -> Vec<Vec<u8>> {
        let mut files = self.memory.files();
        files.extend(self.stored.as_ref().map_or_else(Vec::new, StoredSegments::read));
        files
    }
}

/// The segments in memory over a range snapshot's intervals, taken under the lock of the node's
/// sessions ([`SearchIndexes::memory_over`]): [`InMemorySegments::files`] makes their files
/// without it.
#[derive(Clone, Debug)]
pub struct InMemorySegments {
    built: Vec<([u8; 12], ShipCopy)>,
    received: Vec<([u8; 12], Arc<Shipped>)>,
}

impl InMemorySegments {
    /// The files, each as [`Shipped::encode`] makes it: those of the segments this node built,
    /// then those it received.
    pub fn files(&self) -> Vec<Vec<u8>> {
        let built = self.built.iter().map(|(id, b)| b.shipped().encode(id));
        built.chain(self.received.iter().map(|(id, s)| s.encode(id))).collect()
    }
}

/// Whether one of `files` has keys in one of `intervals`; an empty end has no bound.
fn over(intervals: &[(Vec<u8>, Vec<u8>)], files: &[SegmentFile]) -> bool {
    overlaps(intervals, files.iter().map(|f| (f.start.as_slice(), f.end.as_slice())))
}

/// Whether one of the ranges `[start, end)` of `bounds` has keys in one of `intervals`; an empty
/// end has no bound.
fn overlaps<'a>(
    intervals: &[(Vec<u8>, Vec<u8>)],
    mut bounds: impl Iterator<Item = (&'a [u8], &'a [u8])>,
) -> bool {
    bounds.any(|(from, to)| {
        intervals.iter().any(|(start, end)| {
            (to.is_empty() || start.as_slice() < to) && (end.is_empty() || from < end.as_slice())
        })
    })
}

impl Shipped {
    /// The segment file of a range snapshot that carries these segments of index `id` (FR-013).
    pub fn encode(&self, id: &[u8; 12]) -> Vec<u8> {
        let mut e = teseladb_types::Encoder::new();
        e.bytes(id).u32(self.collection).u32(self.version).u32(self.files.len() as u32);
        for f in &self.files {
            e.bytes(&f.start).bytes(&f.end).bytes(&f.bytes);
        }
        if self.unfinished {
            e.u8(UNFINISHED_BUILD);
        }
        e.finish()
    }

    /// The index and segments that a file written by [`Shipped::encode`] carries.
    pub fn decode(b: &[u8]) -> Result<([u8; 12], Shipped), teseladb_types::DecodeError> {
        let mut d = teseladb_types::Decoder::new(b);
        let id: [u8; 12] = d
            .bytes()?
            .try_into()
            .map_err(|_| teseladb_types::DecodeError::InvalidValue { offset: 0 })?;
        let (collection, version, n) = (d.u32()?, d.u32()?, d.u32()?);
        let mut files = Vec::new();
        for _ in 0..n {
            let (start, end) = (d.bytes()?.to_vec(), d.bytes()?.to_vec());
            files.push(SegmentFile { start, end, bytes: d.bytes()?.to_vec() });
        }
        let unfinished = d.remaining() > 0;
        if unfinished && d.u8()? != UNFINISHED_BUILD {
            return Err(teseladb_types::DecodeError::InvalidValue { offset: d.position() - 1 });
        }
        d.finish()?;
        Ok((id, Shipped { collection, version, files, unfinished }))
    }
}

/// The byte after the segments of the file of a build that has not ended ([`Shipped::unfinished`]).
const UNFINISHED_BUILD: u8 = 1;

/// The segments of `entry` that arrived with the SST files, when they serve its
/// version and other analyzers did not make them, with the mark they cover.
fn from_received(shipped: Shipped, entry: &SearchIndexEntry) -> Option<(Segments, Hlc)> {
    // Index ids are never reused, so the files of `entry` are of its collection; only a node
    // that builds an index without a view ships its files, and a `vectorSearch` index only with
    // automatic embedding fields, whose vectors come back without embedding again (026 FR-035).
    if shipped.version != entry.version {
        return None;
    }
    let raw = split_definition(&entry.definition).ok()?.0;
    let applied = shipped
        .files
        .iter()
        .map(|f| Indexer::applied_of(&f.bytes).ok())
        .min()
        .flatten()
        .unwrap_or(Hlc { physical: 0, logical: 0 });
    let segments = match entry.kind {
        SearchIndexKind::Search => {
            let definition = search_definition(&raw).ok()?;
            Segments::Search(Box::new(Indexer::load(definition, &shipped.files).ok()?))
        }
        SearchIndexKind::VectorSearch => {
            let definition = VectorDefinition::read(&raw).ok()?;
            Segments::Vector(Box::new(VectorIndexer::load(definition, &shipped.files).ok()?))
        }
    };
    Some((segments, applied))
}

/// A query error of the reference search server: its message with code 8.
fn query_error(msg: String) -> CommandError {
    CommandError::new(UNKNOWN_ERROR, msg)
}

thread_local! {
    /// Whether the command running on this thread is an `explain`: only there may a
    /// `$vectorSearch` carry `explainOptions` (026 FR-075).
    static EXPLAINING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The error of `explainOptions` in a `$vectorSearch` that does not run under `explain`, as the
/// reference search server 1.70.6 gives it (code 8, measured in 026 T203).
const EXPLAIN_OPTIONS_OUTSIDE_EXPLAIN: &str =
    "Query must be run in explain mode, because 'explainOptions' are present.";

/// While it lives, the `$vectorSearch` stages this thread runs are an `explain`'s.
pub(crate) struct Explaining {
    before: bool,
}

impl Explaining {
    /// Marks this thread's command as an `explain` until the guard drops.
    pub(crate) fn enter() -> Explaining {
        Explaining { before: EXPLAINING.with(|e| e.replace(true)) }
    }
}

impl Drop for Explaining {
    fn drop(&mut self) {
        let before = self.before;
        EXPLAINING.with(|e| e.set(before));
    }
}

/// A `$vectorSearch` the query reader refused, with its code: the reference search server's
/// code 8, or `BadValue` for an option TeselaDB adds (026 `contracts/embed-index.md`).
fn vector_query_error(e: VectorQueryError) -> CommandError {
    match e.1 {
        QueryCode::Reference => query_error(e.0),
        QueryCode::BadValue => CommandError::new(BAD_VALUE, e.0),
    }
}

/// The empty segments of an index of the catalog and its definition completed with its
/// defaults.
fn definition_of(
    entry: &SearchIndexEntry,
) -> Result<(Segments, Document, Option<IndexView>), CommandError> {
    let (raw, view) = split_definition(&entry.definition)?;
    let (segments, completed) = match entry.kind {
        SearchIndexKind::Search => {
            let def = search_definition(&raw)?;
            let completed = def.normalized();
            (Segments::Search(Box::new(Indexer::new(def))), completed)
        }
        SearchIndexKind::VectorSearch => {
            // As stored: the catalog checked its automatic embedding fields when it was stored,
            // and a node without an embedding service would refuse them again (026 FR-030).
            let def = VectorDefinition::read(&raw).map_err(|e| query_error(e.message("")))?;
            let completed = def.normalized();
            (Segments::Vector(Box::new(VectorIndexer::new(def))), completed)
        }
    };
    Ok((segments, completed, view))
}

/// The segments of index `id` in its file of `store`, written there when the index went out of
/// memory (012 FR-013). Called without the lock of the node's sessions: the store may wait for
/// the disk.
fn read_back(store: &dyn SegmentStore, id: &[u8; 12]) -> Option<Shipped> {
    let bytes = store.get(id).ok()??;
    Shipped::decode(&bytes).ok().map(|(_, s)| s)
}

/// Brings the segments of `entry` on `coll` (of namespace `ns`) up to the read's mark and runs
/// `f` over them. Without a builder (FR-014), it first builds them when this node
/// has none for the definition version; with one, it serves what the builder built, an older
/// definition while a new one is built, and refuses an index not built yet as the reference search
/// server does while in `INITIAL_SYNC` (measured 02-11-2026, `scratchpad/lane3m/m32.js`).
/// A search waits there for the embedding mark of a provider's index (026 FR-042).
pub fn with_index<B: Backend + ?Sized, R>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    coll: &CollectionEntry,
    entry: &SearchIndexEntry,
    synonyms: &[(String, Vec<Document>)],
    f: impl FnOnce(&Segments, &BTreeMap<Vec<u8>, Document>) -> R,
) -> Result<R, CommandError> {
    let read = Read { ns, coll, entry, search: true };
    index_at(backend, shared, &read, synonyms, f)
}

/// Brings the segments of `entry` on `coll` up to the cluster's mark, building them first without a builder, as
/// [`with_index`] does, with no wait for the embedding mark: what a command that changes the index does.
///
/// # Errors
///
/// As [`with_index`].
pub fn bring_up<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    coll: &CollectionEntry,
    entry: &SearchIndexEntry,
) -> Result<(), CommandError> {
    let read = Read { ns, coll, entry, search: false };
    index_at(backend, shared, &read, &[], |_, _| ())
}

/// The index an operation reads, and whether the operation is a search, which waits for the embedding mark.
struct Read<'a> {
    ns: &'a Namespace,
    coll: &'a CollectionEntry,
    entry: &'a SearchIndexEntry,
    search: bool,
}

/// [`with_index`] for `read`.
fn index_at<B: Backend + ?Sized, R>(
    backend: &mut B,
    shared: &Shared,
    read: &Read<'_>,
    synonyms: &[(String, Vec<Document>)],
    f: impl FnOnce(&Segments, &BTreeMap<Vec<u8>, Document>) -> R,
) -> Result<R, CommandError> {
    let Read { ns, coll, entry, search } = *read;
    if !lock(shared).search.background {
        return with_built(backend, shared, read, synonyms, f);
    }
    // A file the node kept before a restart serves at once, caught up below (F008).
    lock(shared).search.adopt(entry);
    let mut built = match borrow(backend, shared, &entry.id)? {
        Some(b) => b,
        None => {
            // An index written out of memory comes back from its file (012 FR-013), read
            // without the lock; meanwhile it counts as held, so another query waits for it.
            let out = {
                let mut indexes = lock(shared);
                let out = indexes.search.take_out(&entry.id);
                if let Some((served, _)) = &out {
                    indexes.search.borrowed.insert(entry.id, served.clone());
                }
                out
            };
            let shipped = out.and_then(|(_, store)| read_back(&*store, &entry.id));
            let built = match shipped {
                Some(s) => fresh(coll, entry, Some(s), derives(backend, entry)),
                None => Err(query_error(state_message(entry, coll, ns, "INITIAL_SYNC"))),
            };
            let mut indexes = lock(shared);
            match built {
                Ok(b) => {
                    indexes.search.borrowed.insert(entry.id, b.served());
                    b
                }
                Err(e) => {
                    indexes.search.borrowed.remove(&entry.id);
                    return Err(e);
                }
            }
        }
    };
    let caught = match catch_up(backend, coll, &mut built) {
        Ok(target) if search => wait_embedded(backend, &mut built, target),
        other => other.map(drop),
    };
    let caught = caught.and_then(|()| built.set_synonyms(synonyms));
    let out = caught.map(|()| f(&built.indexer, &built.stored));
    give_back(backend, shared, entry.id, built, false)?;
    out
}

/// Builds this node's segments of `entry` on `coll` for its definition version, over the
/// documents written up to the cluster's mark when it starts (FR-014, T040): the builder's work.
/// That fixed mark is the one a query would read at, so the index is `READY` with every write
/// acknowledged before `createSearchIndexes`, also while the ranges' resolved marks (200 ms
/// behind their leaders' clocks) are still below those writes; otherwise the first query would
/// build them inside its command. While it runs, the index shows `BUILDING` and queries keep the
/// version served before; a document the definition cannot analyze leaves it `FAILED`.
pub fn build_index<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    coll: &CollectionEntry,
    entry: &SearchIndexEntry,
) -> Result<(), CommandError> {
    let (unfinished, received) = {
        let mut indexes = lock(shared);
        let unfinished = indexes.search.unfinished.remove(&entry.id);
        (unfinished, indexes.search.received.remove(&entry.id))
    };
    // Copied only if a snapshot still carries it, without the lock.
    let received = received.map(Arc::unwrap_or_clone);
    // A file that came after the unfinished build (a range's snapshot) is newer than it.
    let mut built = match (unfinished, received) {
        (Some(b), None) if b.version == entry.version => b,
        (_, received) => fresh(coll, entry, received, derives(backend, entry))?,
    };
    let serving = built.served();
    lock(shared).search.building.insert(entry.id, serving);
    let mut progress = BuildProgress::default();
    let caught = catch_up_with(backend, coll, &mut built, &mut |b| progress.note(shared, entry, b));
    lock(shared).search.building.remove(&entry.id);
    if let Err(e) = caught {
        fail(shared, entry, built, &e);
        return Err(e);
    }
    give_back(backend, shared, entry.id, built, true)
}

/// Whether this node holds, with its data, a replica of a range of `coll` (026 FR-035): the builder builds the
/// collection's search indexes only then. A node that joins gets the segments of the indexes with the snapshot of
/// each range it is given, and goes on from their mark; one that built before would read every document from the
/// leaders and embed it again.
pub fn holds_collection<B: Backend + ?Sized>(backend: &mut B, coll: &CollectionEntry) -> bool {
    let (start, end) = documents_of(coll);
    let spans = super::partition_spans(backend, &start, &end).unwrap_or_else(|| vec![(start, end)]);
    spans.iter().any(|(start, end)| backend.holds_data_in(start, end))
}

/// Whether this node knows the ranges of `coll` and holds none of them with its data (011 FR-013, 026 FR-035): its
/// replicas left (moved away, removed, the node drained). A node that does not know the ranges yet (starting, its
/// routing table not whole: [`Backend::route_entries`] gives it only once it covers every key) has not left.
pub fn left_collection<B: Backend + ?Sized>(backend: &mut B, coll: &CollectionEntry) -> bool {
    !holds_collection(backend, coll) && backend.route_entries().is_ok_and(|r| !r.is_empty())
}

/// What an initial build leaves as it goes (026 FR-032, 011 FR-008): after each window of changes, its embedding's
/// progress for `$listSearchIndexes`, and its segments in their file each time the documents applied since the last
/// write reach [`DUMP_EVERY`] and the documents that write held. A restart in the middle then takes the file and goes
/// on from its mark instead of starting over, and the writes cost at most twice the last one in all.
#[derive(Debug, Default)]
struct BuildProgress {
    /// Documents the segments held when last written.
    written: usize,
}

impl BuildProgress {
    fn note(
        &mut self,
        shared: &Shared,
        entry: &SearchIndexEntry,
        built: &mut Built,
    ) -> Result<(), CommandError> {
        let note = built.embed_note();
        let mut indexes = lock(shared);
        let search = &mut indexes.search;
        search.note_embedding(entry.id, note);
        if built.pending < DUMP_EVERY.max(self.written) {
            return Ok(());
        }
        let Some(store) = &search.store else { return Ok(()) };
        if built.view.is_some() {
            return Ok(());
        }
        // The build has not ended: a restart goes on from this file and the index is not `READY` yet.
        put_file(store.as_ref(), entry.id, built, true).map_err(|e| {
            CommandError::new(INTERNAL_ERROR, format!("cannot write a search segment: {e}"))
        })?;
        built.pending = 0;
        self.written = built.indexer.len();
        Ok(())
    }
}

/// The segments of index `id` that this node built, taken out while one
/// operation uses them: an operation that finds them taken waits for them, no longer than its
/// `maxTimeMS`. `None` when there are none.
fn borrow<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    id: &[u8; 12],
) -> Result<Option<Built>, CommandError> {
    loop {
        if let Some(taken) = take(shared, id) {
            return Ok(taken);
        }
        if !backend.pause() {
            return Err(CommandError::new(MAX_TIME_MS_EXPIRED, "operation exceeded time limit"));
        }
    }
}

/// The segments of index `id`, taken out and marked as held (`Some(None)` when there are none);
/// `None` while another operation holds them.
fn take(shared: &Shared, id: &[u8; 12]) -> Option<Option<Built>> {
    let mut indexes = lock(shared);
    let search = &mut indexes.search;
    // Index ids are never reused: the segments of `id` are of `coll`.
    if let Some(b) = search.built.remove(id) {
        search.borrowed.insert(*id, b.served());
        return Some(Some(b));
    }
    (!search.borrowed.contains_key(id)).then_some(None)
}

/// Puts `built` back as the segments of index `id`, unless a newer version was built meanwhile;
/// writes its file when `dump` or when enough documents changed. The file is made off the shard
/// ([`Backend::off_shard`]) and without the lock of the node's sessions: made on the core, the
/// file of a search index of 30,000 documents held it for 30 ms, and writing it grows with the
/// index (026 FR-028). Meanwhile an operation that needs the index waits for it, as for one that
/// another operation holds.
fn give_back<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    id: [u8; 12],
    built: Built,
    dump: bool,
) -> Result<(), CommandError> {
    give_back_with(shared, (id, built, dump), &mut |work| backend.off_shard(work))
}

/// Runs work off the shard and returns once it ended ([`Backend::off_shard`]).
type OffShard<'a> = dyn FnMut(Box<dyn FnOnce() + Send>) + 'a;

/// [`give_back`] of segments `built` of index `id`, writing their file when `dump`, with `off` running the work
/// that makes the file.
fn give_back_with(
    shared: &Shared,
    (id, mut built, dump): ([u8; 12], Built, bool),
    off: &mut OffShard<'_>,
) -> Result<(), CommandError> {
    let dump = dump || built.pending >= DUMP_EVERY;
    if dump {
        built.pending = 0;
    }
    let with_store = dump && lock(shared).search.store.is_some();
    let (mut built, file) = match with_store {
        true => file_off_shard(off, id, built)?,
        false => (built, None),
    };
    let note = built.embed_note();
    let mut indexes = lock(shared);
    let search = &mut indexes.search;
    search.note_embedding(id, note);
    // The builder's newer version leaves the mark of a query that holds the older one.
    if search.borrowed.get(&id).is_some_and(|s| s.version == built.version) {
        search.borrowed.remove(&id);
    }
    if search.built.get(&id).is_some_and(|b| b.version > built.version) {
        return Ok(());
    }
    if search.failed.get(&id).is_some_and(|f| f.version <= built.version) {
        search.failed.remove(&id);
    }
    search.embedded.insert(id, embedded_through(&built));
    search.built.insert(id, built);
    // The bytes were made off the shard above; the store takes them as any other file it is given to make
    // ([`SegmentStore::put_made`], F012), in the order of the changes and without waiting for the disk.
    if let (Some(store), Some(file)) = (&search.store, file) {
        store.put_made(&id, Box::new(move || file)).map_err(|e| {
            CommandError::new(INTERNAL_ERROR, format!("cannot write a search segment: {e}"))
        })?;
    }
    // Past the memory for segments, the indexes not in use go to their files (012 FR-013).
    search.evict_over_limit(&id);
    Ok(())
}

/// The file of `built`, the segments of index `id`, made by `off` off the shard, with `built` given back: `None` for
/// segments without a file ([`Built::shipped`]). An error when the work did not end (it panicked or the engine
/// stopped): the segments went with it, and the next pass of the builder builds the index again.
fn file_off_shard(
    off: &mut OffShard<'_>,
    id: [u8; 12],
    built: Built,
) -> Result<(Built, Option<Vec<u8>>), CommandError> {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let out = std::sync::Arc::clone(&slot);
    off(Box::new(move || {
        let file = built.shipped().map(|s| s.encode(&id));
        *out.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((built, file));
    }));
    let made = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    made.ok_or_else(|| {
        CommandError::new(
            INTERNAL_ERROR,
            "cannot write a search segment: the work that made it did not end",
        )
    })
}

/// New segments of `entry` on `coll`: those `received` (a file kept before a restart or shipped
/// with a range) when they serve its version, empty ones otherwise.
fn fresh(
    coll: &CollectionEntry,
    entry: &SearchIndexEntry,
    received: Option<Shipped>,
    derived: bool,
) -> Result<Built, CommandError> {
    let (indexer, definition, view) = definition_of(entry)?;
    let shipped = received.and_then(|r| from_received(r, entry));
    let (indexer, applied) = shipped.unwrap_or((indexer, Hlc { physical: 0, logical: 0 }));
    // The terms of a `search` index's sparse fields come from derived writes; only its dense fields embed here.
    let embeds = match &indexer {
        Segments::Search(ix) => ix.has_dense_fields(),
        Segments::Vector(ix) => !ix.embed_models().is_empty(),
    };
    Ok(Built {
        collection: coll.id,
        tenant: coll.tenant,
        name: entry.name.clone(),
        version: entry.version,
        defined_ms: entry.defined_ms,
        definition,
        applied,
        view,
        indexer: Arc::new(indexer),
        stored: BTreeMap::new(),
        pending: 0,
        lag_ms: 0,
        lag_documents: 0,
        pins: entry.models.clone(),
        embeds,
        derived: derived.then(|| entry.derived_index()),
    })
}

/// Whether the vectors of `entry` come from derived writes (026 FR-065, FR-084): its models are a provider's, or of
/// level 2 in the catalog `backend` reads, which only an index pinning a model of the catalog asks for; a `search`
/// index takes the terms of a sparse model of level 2 from them (FR-095).
fn derives<B: Backend + ?Sized>(backend: &mut B, entry: &SearchIndexEntry) -> bool {
    if entry.derives() {
        return true;
    }
    !entry.models.is_empty() && backend.embed_models().is_ok_and(|v| entry.derives_in(&v.models))
}

/// Records that building `built` failed with `e` when a document cannot be analyzed: the index
/// is `FAILED` (measured: `replication failed (action=drop): minGram must be greater than zero`).
fn fail(shared: &Shared, entry: &SearchIndexEntry, mut built: Built, e: &CommandError) {
    // What it embedded before the failure counts too.
    let note = built.embed_note();
    lock(shared).search.note_embedding(entry.id, note);
    if e.code != UNKNOWN_ERROR {
        // The pass ended before the build (its time ran out, a range had no leader): the next
        // one goes on from what this one applied. Its segments are whole up to their mark.
        lock(shared).search.unfinished.insert(entry.id, built);
        return;
    }
    let failed = Served {
        version: built.version,
        defined_ms: built.defined_ms,
        definition: built.definition,
        pins: built.pins,
        failure: Some(format!("replication failed (action=drop): {}", e.errmsg)),
    };
    lock(shared).search.failed.insert(entry.id, failed);
}

/// [`with_index`] without a builder: builds the segments in the command when this node has
/// none for the definition version.
fn with_built<B: Backend + ?Sized, R>(
    backend: &mut B,
    shared: &Shared,
    read: &Read<'_>,
    synonyms: &[(String, Vec<Document>)],
    f: impl FnOnce(&Segments, &BTreeMap<Vec<u8>, Document>) -> R,
) -> Result<R, CommandError> {
    let Read { coll, entry, search, .. } = *read;
    let (taken, received, out) = {
        let mut indexes = lock(shared);
        let taken = indexes.search.built.remove(&entry.id);
        let received = indexes.search.received.remove(&entry.id);
        let out = match (&taken, &received) {
            (None, None) => indexes.search.take_out(&entry.id),
            _ => None,
        };
        (taken, received, out)
    };
    // An index written out of memory comes back from its file (012 FR-013), read without the
    // lock.
    let received = received
        .map(Arc::unwrap_or_clone)
        .or_else(|| out.and_then(|(_, store)| read_back(&*store, &entry.id)));
    let (mut built, fresh_build) = match taken {
        Some(b) if b.version == entry.version => (b, false),
        _ => (fresh(coll, entry, received, derives(backend, entry))?, true),
    };
    let target = match catch_up(backend, coll, &mut built) {
        Ok(target) => target,
        Err(e) => {
            match fresh_build {
                true => fail(shared, entry, built, &e),
                false => {
                    let note = built.embed_note();
                    lock(shared).search.note_embedding(entry.id, note);
                }
            }
            return Err(e);
        }
    };
    // A search past its time waiting for vectors leaves the segments built (026 FR-042).
    if search && let Err(e) = wait_embedded(backend, &mut built, target) {
        give_back(backend, shared, entry.id, built, fresh_build)?;
        return Err(e);
    }
    let out = built.set_synonyms(synonyms).map(|()| f(&built.indexer, &built.stored));
    give_back(backend, shared, entry.id, built, fresh_build)?;
    out
}

/// Applies to `built` what the ranges of its collection wrote after its mark, once every range
/// reaches the read's mark (the cluster's mark without a read mark: the builder's fixed mark); gives that mark.
fn catch_up<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    built: &mut Built,
) -> Result<Hlc, CommandError> {
    catch_up_with(backend, coll, built, &mut |_| Ok(()))
}

/// [`catch_up`], handing `built` to `progress` after each window of changes it applies.
fn catch_up_with<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    built: &mut Built,
    progress: &mut dyn FnMut(&mut Built) -> Result<(), CommandError>,
) -> Result<Hlc, CommandError> {
    // Every partition of the collection (025 FR-045): its documents are under the keys of each partition, and the
    // first partition alone left the documents written to the others out of the index.
    let (start, end) = documents_of(coll);
    let spans = super::partition_spans(backend, &start, &end).unwrap_or_else(|| vec![(start, end)]);
    if behind_history(built.applied, history_floor(backend)?) {
        // The ranges may have dropped the deletions after the mark: start over from a scan of
        // what they hold now (T049).
        built.indexer = Arc::new(built.indexer.emptied());
        built.applied = Hlc { physical: 0, logical: 0 };
        built.stored.clear();
    }
    // The search waits until every range's segments reach the read's mark, its
    // `search_applied_ts` (FR-010), no longer than the command's `maxTimeMS`. Each read of a
    // range's changes goes at most a window past `from` (014 FR-004): the segments apply what
    // they read and read again from there, so a range far behind gets there too. The read names
    // the search's mark: a leader whose closed marks are behind it, 200 ms or more behind its
    // clock, reads up to the mark as a read at that mark, and the search does not wait for them.
    let target = backend.read_mark().map_or_else(|| backend.cluster_mark(), |m| m.at);
    let lag = target.physical.saturating_sub(built.applied.physical);
    INDEXER_LAG_MS.store(lag, Ordering::Relaxed);
    // The lag of this index's embedding (026 FR-045): how far behind it is, and the documents it applies now; once
    // it reaches the mark, what is still not embedded ([`settled_lag`]).
    built.lag_ms = lag_ms(target, built.applied, built.defined_ms);
    built.lag_documents = 0;
    loop {
        let before = built.applied;
        // Held back by a test's failpoint: the segments apply nothing until it lets go or the time runs out.
        if INDEXER_HELD.load(Ordering::Relaxed) {
            if !backend.pause() {
                return Err(CommandError::new(
                    MAX_TIME_MS_EXPIRED,
                    "operation exceeded time limit",
                ));
            }
            continue;
        }
        let mut ranges = Vec::new();
        for (start, end) in &spans {
            ranges.extend(backend.range_changes(start, end, built.applied, Some(target))?);
        }
        let reached = segments_reached(ranges.iter().map(|r| r.resolved), target);
        let applied = apply_changes(backend, built, ranges)?;
        built.lag_documents = built.lag_documents.saturating_add(applied);
        if reached {
            (built.lag_ms, built.lag_documents) = settled_lag(built, target);
        }
        progress(built)?;
        if reached {
            return Ok(target);
        }
        if built.applied == before && !backend.pause() {
            return Err(CommandError::new(MAX_TIME_MS_EXPIRED, "operation exceeded time limit"));
        }
    }
}

/// Asks the ranges for the vectors of the versions the documents of `ix`, the segments of provider index `index`,
/// wait for, and links those that came (026 FR-065).
fn read_derived<B: Backend + ?Sized>(
    backend: &mut B,
    index: u64,
    ix: &mut teseladb_search::vector_indexer::VectorIndexer,
) -> Result<(), CommandError> {
    let wanted = ix.waiting_versions();
    if let (Some((first, _)), Some((last, _))) = (wanted.first(), wanted.last()) {
        let end = [last.as_slice(), &[0]].concat();
        let got = backend.derived_vectors((first, &end), index, &wanted)?;
        ix.apply_derived(got);
    }
    Ok(())
}

/// Waits until the segments of a provider's index hold the vectors of every version up to `target`, the read's
/// mark: the index's embedding mark reached it on every range (026 FR-042). Only the index the search reads waits;
/// the other indexes of the ranges never look at its mark (FR-044). Past the command's `maxTimeMS` it fails as a
/// search whose index is behind its read (011 FR-010).
fn wait_embedded<B: Backend + ?Sized>(
    backend: &mut B,
    built: &mut Built,
    target: Hlc,
) -> Result<(), CommandError> {
    let Some(index) = built.derived else { return Ok(()) };
    let mut waited = Ok(());
    while !teseladb_search::vector_indexer::embedded_reached(oldest_waiting(&built.indexer), target)
    {
        if !backend.pause() {
            waited = Err(CommandError::new(MAX_TIME_MS_EXPIRED, "operation exceeded time limit"));
            break;
        }
        if let Err(e) = read_derived_of(backend, index, built.indexer_mut()) {
            waited = Err(e);
            break;
        }
    }
    // The lag of a provider's index counts from what it embedded, not from what it applied (026 FR-045): it rises
    // while the provider is down.
    let waiting = match &*built.indexer {
        Segments::Vector(ix) => ix.waiting_versions().len(),
        Segments::Search(ix) => ix.waiting_terms().len(),
    } as u64;
    built.lag_ms = lag_ms(target, embedded_through(built), built.defined_ms);
    built.lag_documents = built.lag_documents.max(waiting);
    waited
}

/// The oldest version the segments `indexer` wait for the vectors or terms of.
fn oldest_waiting(indexer: &Segments) -> Option<Hlc> {
    match indexer {
        Segments::Vector(ix) => ix.oldest_waiting(),
        Segments::Search(ix) => ix.oldest_waiting_terms(),
    }
}

/// Reads back what the derived writes of index `index` hold for the versions the segments `indexer` wait for: the
/// vectors of a `vectorSearch` index, the terms of a `search` index's sparse fields (026 FR-095).
fn read_derived_of<B: Backend + ?Sized>(
    backend: &mut B,
    index: u64,
    indexer: &mut Segments,
) -> Result<(), CommandError> {
    match indexer {
        Segments::Vector(ix) => read_derived(backend, index, ix),
        Segments::Search(ix) => read_terms(backend, index, ix),
    }
}

/// Asks the ranges for the terms of the versions the documents of `ix`, the segments of `search` index `index`, wait
/// for, and gives them to their fields (026 FR-095).
fn read_terms<B: Backend + ?Sized>(
    backend: &mut B,
    index: u64,
    ix: &mut Indexer,
) -> Result<(), CommandError> {
    let wanted = ix.waiting_terms();
    if let (Some((first, _)), Some((last, _))) = (wanted.first(), wanted.last()) {
        let end = [last.as_slice(), &[0]].concat();
        let got = backend.derived_terms((first, &end), index, &wanted)?;
        ix.apply_terms(got);
    }
    Ok(())
}

/// The mark the segments of `built` hold every vector up to: below the oldest version a document still waits for
/// the vectors of, at most the mark they applied (026 FR-043).
fn embedded_through(built: &Built) -> Hlc {
    let waiting = match &built.derived {
        Some(_) => oldest_waiting(&built.indexer),
        None => None,
    };
    match waiting {
        Some(v) if v <= built.applied => just_below(v),
        _ => built.applied,
    }
}

/// The lag of segments `built` that applied every version up to `target` (026 FR-045): the time from the mark they
/// hold every vector up to, and the documents still without their vectors, those that wait for room under the
/// tenant's cap or for the vectors or terms of their version. Nothing once everything is embedded.
fn settled_lag(built: &Built, target: Hlc) -> (u64, u64) {
    let waiting = match (&built.derived, &*built.indexer) {
        (None, _) => 0,
        (Some(_), Segments::Vector(ix)) => ix.waiting_versions().len(),
        (Some(_), Segments::Search(ix)) => ix.waiting_terms().len(),
    } as u64;
    let documents = built.indexer.held_documents().saturating_add(waiting);
    (lag_ms(target, embedded_through(built), built.defined_ms), documents)
}

/// The mark right below `v`.
fn just_below(v: Hlc) -> Hlc {
    match v.logical {
        0 => Hlc { physical: v.physical.saturating_sub(1), logical: u32::MAX },
        l => Hlc { physical: v.physical, logical: l - 1 },
    }
}

/// Applies to `built` the changes `ranges` read, up to the lowest mark they resolved; gives the number of documents
/// it applied.
fn apply_changes<B: Backend + ?Sized>(
    backend: &mut B,
    built: &mut Built,
    ranges: Vec<super::RangeBatch>,
) -> Result<u64, CommandError> {
    let bounds: Vec<(Vec<u8>, Vec<u8>)> =
        ranges.iter().map(|r| (r.start.clone(), r.end.clone())).collect();
    let resolved = ranges.iter().map(|r| r.resolved).min().unwrap_or(built.applied);
    let resolved = resolved.max(built.applied);
    let versions = ranges
        .into_iter()
        .flat_map(|r| r.rows)
        .filter(|r| r.ts <= resolved)
        .map(|r| Versioned { key: r.key, ts: r.ts, value: r.value });
    let found = changes(versions).map_err(|e| {
        CommandError::new(INTERNAL_ERROR, format!("a search index read a bad meta: {e:?}"))
    })?;
    // In the merge order, so the newest version of each key stays.
    let mut newest: BTreeMap<Vec<u8>, Option<Document>> = BTreeMap::new();
    let mut marks: BTreeMap<Vec<u8>, Hlc> = BTreeMap::new();
    for c in found {
        // A window holds thousands of documents: the core runs its other work between two of them once the engine
        // asks for it (026 FR-028, 023 FR-044).
        backend.interrupted()?;
        let doc = match c.doc {
            Some(bytes) => Some(Document::from(RawDoc::from_bytes(&bytes)?)),
            None => None,
        };
        if built.derived.is_some() {
            marks.insert(c.event.key.clone(), c.event.ts);
        }
        newest.insert(c.event.key, doc);
    }
    if let Some(view) = &built.view {
        // The stages a search view may have read no other collection: no database is needed.
        newest = through_view(backend, "", view, newest, &mut built.stored)?;
    }
    // Segments that already follow the ranges are not changed, nor copied while a snapshot holds them (F024).
    if !built.indexer.follows(&bounds) {
        built.indexer_mut().reshape(&bounds, &*backend)?;
    }
    let applied = newest.len();
    built.pending += applied;
    if let (Some(index), Segments::Vector(_)) = (built.derived, &*built.indexer)
        && let Segments::Vector(ix) = Arc::make_mut(&mut built.indexer)
    {
        // The vectors of a provider's index come from the ranges' derived writes (026 FR-065), read back by version
        // for the documents that wait for them; nothing is embedded here.
        ix.set_passage_cap(backend.passage_cap(built.tenant));
        let zero = Hlc { physical: 0, logical: 0 };
        let versions = newest.into_iter().map(|(k, doc)| {
            let at = marks.get(&k).copied().unwrap_or(zero);
            (k, at, doc)
        });
        ix.apply_versions(versions);
        read_derived(backend, index, ix)?;
        built.applied = resolved;
        return Ok(applied as u64);
    }
    // The terms of a `search` index's sparse fields come from the ranges' derived writes (026 FR-095): each version
    // with text in one waits for them by its version; its dense fields embed here as below.
    let mut pins = std::borrow::Cow::Borrowed(built.pins.as_slice());
    if let (Some(_), Segments::Search(_)) = (built.derived, &*built.indexer)
        && let Segments::Search(ix) = Arc::make_mut(&mut built.indexer)
    {
        let zero = Hlc { physical: 0, logical: 0 };
        for (k, doc) in &newest {
            ix.note_version(k, marks.get(k).copied().unwrap_or(zero), doc.as_ref());
        }
        let sparse = ix.sparse_models();
        pins = pins.iter().filter(|p| !sparse.contains(&p.name.as_str())).cloned().collect();
    }
    // Documents the tenant's cap left passages of out wait for room, also when nothing changed (026 FR-071).
    let waiting = if built.embeds { built.indexer.held_documents() } else { 0 };
    if built.embeds && (applied > 0 || waiting > 0) {
        // The texts of its automatic embedding fields are embedded as each version is applied (026 FR-028, FR-031),
        // with the tables of the models the index pins; nothing goes to the log.
        let indexer = Arc::make_mut(&mut built.indexer);
        let mut batch = Some(newest);
        let embedded = backend.embed_documents(built.tenant, &pins, &mut |embedder| {
            let newest = batch.take().unwrap_or_default();
            match embedder {
                Some(e) => indexer.apply_with(newest, &mut Embedder(e)),
                None => indexer.apply(newest),
            }
        });
        match embedded {
            // Only documents that wait, and the model's copy not held yet: they wait for a later update.
            Err(e) if applied == 0 && e.code == EMBEDDING_MODEL_NOT_READY => {}
            other => other?,
        }
        // The documents embedded again changed the segments as much as new versions.
        let indexed_again = waiting.saturating_sub(built.indexer.held_documents());
        built.pending += usize::try_from(indexed_again).unwrap_or(usize::MAX);
    } else if !newest.is_empty() {
        // No change leaves the segments as they are (both indexers' `apply` of nothing settles what the last change
        // already settled), and does not copy them while a snapshot holds them (F024).
        built.indexer_mut().apply(newest)?;
    }
    if let (Some(index), Segments::Search(_)) = (built.derived, &*built.indexer)
        && let Segments::Search(ix) = Arc::make_mut(&mut built.indexer)
    {
        read_terms(backend, index, ix)?;
    }
    built.applied = resolved;
    Ok(applied as u64)
}

/// Whether segments that read every range up to the marks `resolved` reach a search's mark
/// `target` (FR-010): every range has to.
pub fn segments_reached(resolved: impl IntoIterator<Item = Hlc>, target: Hlc) -> bool {
    // Faulty variant (011 T018): the search answers with what its segments hold, and the
    // `search` workload finds an answer below its mark.
    #[cfg(teseladb_bug = "search_without_wait")]
    return {
        let _ = (resolved.into_iter().count(), target);
        true
    };
    #[cfg(not(teseladb_bug = "search_without_wait"))]
    resolved.into_iter().all(|r| r >= target)
}

/// The oldest mark whose versions the ranges still keep: the wall clock less the history
/// retention (`teselaHistoryRetention`, D-020); the GC threshold of every range is at or below it.
fn history_floor<B: Backend + ?Sized>(backend: &mut B) -> Result<u64, CommandError> {
    let params = backend.cluster_parameters()?;
    let stored = params.get(super::parameters::HISTORY_RETENTION).map(Vec::as_slice);
    let retention = super::parameters::history_retention_ms(stored);
    Ok(backend.wall_ms().saturating_sub(retention))
}

/// Whether segments that applied the versions up to `applied` can no longer catch up: the GC
/// may have dropped a deletion above their mark, so reading the changes would keep a document
/// that no longer exists. Segments that applied nothing scan the whole state anyway.
pub(crate) fn behind_history(applied: Hlc, floor_ms: u64) -> bool {
    applied.physical != 0 && applied.physical < floor_ms
}

/// The changed documents of an index on a view: each one through the view's stages (`None`
/// when its `$match` leaves it out), the stored ones kept in `stored`.
fn through_view<B: Backend + ?Sized>(
    backend: &mut B,
    db: &str,
    view: &IndexView,
    newest: BTreeMap<Vec<u8>, Option<Document>>,
    stored: &mut BTreeMap<Vec<u8>, Document>,
) -> Result<BTreeMap<Vec<u8>, Option<Document>>, CommandError> {
    let mut out = BTreeMap::new();
    for (key, doc) in newest {
        let seen = match doc {
            Some(d) => {
                stored.insert(key.clone(), d.clone());
                super::aggregate::run_stages(backend, db, &view.stages, vec![d])?.into_iter().next()
            }
            None => {
                stored.remove(&key);
                None
            }
        };
        out.insert(key, seen);
    }
    Ok(out)
}

/// A document the index cannot analyze.
fn index_error(e: teseladb_search::index::IndexError) -> CommandError {
    query_error(teseladb_search::query::search::SearchError::from(e).0)
}

/// The name of the index a search stage names: `index` or [`DEFAULT_INDEX`].
fn index_name(spec: &Document) -> Result<String, CommandError> {
    match spec.get("index") {
        None => Ok(DEFAULT_INDEX.to_owned()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(query_error("\"index\" must be a string".to_owned())),
    }
}

/// The documents of `$search`, `$searchMeta` or `$vectorSearch` on `ns` with `spec`.
pub fn source<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    stage: &str,
    spec: &Document,
) -> Result<Vec<Scored>, CommandError> {
    let mut r = ranked(backend, shared, ns, (stage, spec), None)?;
    let n = r.metas.len();
    let docs = documents(&mut r, 0, n);
    Ok(docs.into_iter().zip(r.metas).map(|(doc, meta)| Scored { doc, meta }).collect())
}

/// The results of a search stage, with the documents of a `$search` still to read from its
/// index (011 FR-031): each result's metadata, in order.
pub struct Ranked {
    /// Each result's metadata for `$meta`.
    pub metas: Vec<BTreeMap<String, Value>>,
    reads: Reads,
}

/// Where the documents of a [`Ranked`] come from.
enum Reads {
    /// Read already.
    Read(Vec<Option<Document>>),
    /// Held from the index, read when a stage asks for them.
    Index(Box<IndexReads>),
}

/// The documents of the results of a `$search`, as the index held them when it matched them (011 FR-031): shared
/// with the index, so that nothing is copied until a stage reads them, and the version each result matched whatever
/// the index applies in between. Reading them again from the index later gave a document deleted since as `{}` and
/// a document changed since in its new version, which the query did not match (F009 and F010 of the probador).
struct IndexReads {
    docs: Vec<Option<Arc<Document>>>,
    /// The index's `storedSource`, with `returnStoredSource: true`.
    projection: Option<StoredSource>,
}

impl Ranked {
    /// Results whose documents are read already.
    fn read(found: Vec<Scored>) -> Ranked {
        let (docs, metas): (Vec<Document>, Vec<_>) =
            found.into_iter().map(|s| (s.doc, s.meta)).unzip();
        Ranked { metas, reads: Reads::Read(docs.into_iter().map(Some).collect()) }
    }
}

/// The results of a search stage `(stage, spec)` on `ns` without reading the documents of a
/// `$search`; with `limit`, the `$search` may give only its first `limit` results (FR-030).
pub fn ranked<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    (stage, spec): (&str, &Document),
    limit: Option<usize>,
) -> Result<Ranked, CommandError> {
    let start = backend.now_micros();
    let out = answer(backend, shared, ns, (stage, spec), limit);
    QUERIES.fetch_add(1, Ordering::Relaxed);
    QUERY_MICROS.fetch_add(backend.now_micros().saturating_sub(start), Ordering::Relaxed);
    out
}

/// The documents of results `from..to` of `r`, each read once, as the index held them when it matched them: as the
/// collection was when the index read it, or as the index keeps it on a view; projected by the index's
/// `storedSource` with `returnStoredSource: true`.
#[must_use]
pub fn documents(r: &mut Ranked, from: usize, to: usize) -> Vec<Document> {
    match &mut r.reads {
        Reads::Read(docs) => {
            docs[from..to].iter_mut().map(|d| d.take().unwrap_or_default()).collect()
        }
        Reads::Index(reads) => {
            let IndexReads { docs, projection } = &mut **reads;
            docs[from..to]
                .iter_mut()
                .map(|d| {
                    let doc = d.take().map(Arc::unwrap_or_clone).unwrap_or_default();
                    match projection {
                        Some(p) => p.project(&doc),
                        None => doc,
                    }
                })
                .collect()
        }
    }
}

/// What [`ranked`] answers.
fn answer<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    (stage, spec): (&str, &Document),
    limit: Option<usize>,
) -> Result<Ranked, CommandError> {
    if stage == "$vectorSearch" {
        return vector_source(backend, shared, ns, spec).map(Ranked::read);
    }
    let name = index_name(spec)?;
    let meta_only = stage == "$searchMeta";
    // Without the collection even `$searchMeta` gives nothing (measured).
    let Some((coll, view)) = target(backend, ns, !meta_only)? else {
        return Ok(Ranked::read(Vec::new()));
    };
    let entry = backend.search_indexes(coll.id)?.into_iter().find(|e| e.name == name);
    let entry = match entry {
        None => return Ok(Ranked::read(missing(meta_only))),
        // The reference search server reads the query before it finds the index is of the other
        // type.
        Some(e) if e.kind == SearchIndexKind::VectorSearch => {
            let empty = MemIndex::new(dynamic_definition()?);
            teseladb_search::query::search::run(&empty, spec).map_err(|e| query_error(e.0))?;
            return Err(query_error(vector_search::not_search(&name).0));
        }
        Some(e) if !serves(&e, view.as_deref())? => return Ok(Ranked::read(missing(meta_only))),
        Some(e) => e,
    };
    let failed = lock(shared).search.served(&entry.id);
    if failed.is_some_and(|s| s.version == entry.version && s.failure.is_some()) {
        return Err(query_error(state_message(&entry, &coll, ns, "FAILED")));
    }
    let embedded = embedded_spec(backend, shared, &entry, spec)?;
    let spec = embedded.as_ref().unwrap_or(spec);
    let synonyms = synonym_documents(backend, ns, &entry)?;
    let on_view = view.is_some();
    let stored_source = matches!(spec.get("returnStoredSource"), Some(Value::Boolean(true)));
    let found = with_index(backend, shared, ns, &coll, &entry, &synonyms, |ix, stored| {
        match (ix, meta_only) {
            (Segments::Search(ix), true) => ix.meta(spec).map(|d| Ranked::read(vec![plain(d)])),
            (Segments::Search(ix), false) => ix.rank(spec, limit).map(|mut found| {
                // The text of a passage is read from the document (026 FR-041), which
                // `rank` leaves out.
                for f in found.iter_mut().filter(|f| f.passage.is_some()) {
                    f.doc = ix.document_of(&f.key).cloned().unwrap_or_default();
                }
                // Each result's document is held as the index has it now, the version the query matched.
                let docs = found
                    .iter()
                    .map(|f| match (!on_view).then(|| stored.get(&f.key)).flatten() {
                        Some(kept) => Some(Arc::new(kept.clone())),
                        None => ix.held_document_of(&f.key),
                    })
                    .collect();
                let projection = stored_source.then(|| ix.definition().stored_source.clone());
                let metas = scored(found, SEARCH_SCORE).into_iter().map(|s| s.meta).collect();
                Ranked { metas, reads: Reads::Index(Box::new(IndexReads { docs, projection })) }
            }),
            (Segments::Vector(_), _) => Err(vector_search::not_search(&name)),
        }
    })?;
    found.map_err(|e| query_error(e.0))
}

/// The documents of the collection of each synonym mapping of `search` index `entry`, in the
/// database of `ns`, read at the query's mark (an absent collection has none).
fn synonym_documents<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    entry: &SearchIndexEntry,
) -> Result<Vec<(String, Vec<Document>)>, CommandError> {
    let (raw, _) = split_definition(&entry.definition)?;
    let def = search_definition(&raw)?;
    let mut out = Vec::new();
    for s in &def.synonyms {
        let source = Namespace { db: ns.db.clone(), coll: s.collection.clone() };
        let docs = super::aggregate::read_through(backend, &source, &[], None, ReadConcern::Local)?;
        out.push((s.name.clone(), docs));
    }
    Ok(out)
}

/// The error of a query on an index in `state` (measured: `FAILED` after a failed build,
/// `INITIAL_SYNC` while the first build runs).
fn state_message(
    entry: &SearchIndexEntry,
    coll: &CollectionEntry,
    ns: &Namespace,
    state: &str,
) -> String {
    let id: String = entry.id.iter().map(|b| format!("{b:02x}")).collect();
    let u: String = coll.uuid.iter().map(|b| format!("{b:02x}")).collect();
    let uuid = format!("{}-{}-{}-{}-{}", &u[..8], &u[8..12], &u[12..16], &u[16..20], &u[20..]);
    format!(
        "cannot query search index {id} (index {} collection {} ({uuid}) in database {}) while in \
         state {state}",
        entry.name, ns.coll, ns.db
    )
}

/// What a search stage finds without an index: nothing, and `$searchMeta` counts no document.
fn missing(meta_only: bool) -> Vec<Scored> {
    match meta_only {
        true => vec![plain(teseladb_search::query::search::count_document(true, 0))],
        false => Vec::new(),
    }
}

/// The collection of `ns` (through its views) and, when `ns` is a view with stages, its name;
/// `check` refuses the stages a search index cannot follow (FR-021). `None` when there is no
/// collection.
fn target<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    check: bool,
) -> Result<Option<(CollectionEntry, Option<String>)>, CommandError> {
    let (coll_ns, view) = match views::resolve(backend, ns)? {
        Some(v) if v.pipeline.is_empty() => {
            (Namespace { db: ns.db.clone(), coll: v.collection }, None)
        }
        Some(v) => {
            if check {
                check_view_stages(&v.pipeline)?;
            }
            (Namespace { db: ns.db.clone(), coll: v.collection }, Some(ns.coll.clone()))
        }
        None => (ns.clone(), None),
    };
    Ok(backend.collection(&coll_ns)?.map(|c| (c, view)))
}

/// Whether index `entry` serves a query on view `view` (`None`: on the collection, which any
/// index serves): measured on 9.0.4, an index created on another view finds nothing.
fn serves(entry: &SearchIndexEntry, view: Option<&str>) -> Result<bool, CommandError> {
    let Some(view) = view else { return Ok(true) };
    let (_, made_on) = split_definition(&entry.definition)?;
    Ok(made_on.is_some_and(|v| v.name == view))
}

/// The documents found as the query reads them: through the index's view when the query is on
/// that view, else as the collection stores them.
fn as_read(found: Vec<Found>, stored: &BTreeMap<Vec<u8>, Document>, on_view: bool) -> Vec<Found> {
    if on_view || stored.is_empty() {
        return found;
    }
    found
        .into_iter()
        .map(|mut f| {
            // Every key the index found is in `stored`.
            let doc = stored.get(&f.key).cloned();
            f.doc = doc.unwrap_or(std::mem::take(&mut f.doc));
            f
        })
        .collect()
}

/// The definition `{mappings: {dynamic: true}}`, to read a query with no index of its type.
fn dynamic_definition() -> Result<Definition, CommandError> {
    search_definition(&Document::new().with("mappings", Document::new().with("dynamic", true)))
}

/// The `search` definition `raw` of the catalog, as stored: the catalog of models checked its
/// automatic embedding fields when it was stored, and a node without that catalog at hand would
/// refuse them again (026 FR-030).
fn search_definition(raw: &Document) -> Result<Definition, CommandError> {
    Definition::read(raw).map_err(|e| query_error(e.message("")))
}

/// The documents of `$vectorSearch` on `ns` with `spec`: the reference search server reads the
/// query first, then a missing index or collection finds nothing and an index of type `search`
/// refuses it.
fn vector_source<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    spec: &Document,
) -> Result<Vec<Scored>, CommandError> {
    let mut query = VectorQuery::parse(spec).map_err(vector_query_error)?;
    if spec.get(vector_search::EXPLAIN_OPTIONS).is_some() && !EXPLAINING.with(std::cell::Cell::get)
    {
        return Err(query_error(EXPLAIN_OPTIONS_OUTSIDE_EXPLAIN.to_owned()));
    }
    let Some((coll, view, entry)) = vector_index(backend, ns, &query)? else {
        return Ok(Vec::new());
    };
    if let Some(text) = &query.text {
        // The text is embedded once here, with the model the index pins for the field it reads,
        // and the vector goes to the ranges with the query (026 FR-039, 011 FR-017).
        let (definition, pins) = query_side(Some(shared), &entry)?;
        let field = text_field(&definition, &query)?;
        query.vector = embed_text(backend, &pins, &field, text)?.vector;
    }
    // With `returnStoredSource` the documents are the index's, as its own view gave them (026
    // FR-076): the collection's are not read.
    let on_view = view.is_some() || query.return_stored_source;
    let found = with_index(backend, shared, ns, &coll, &entry, &[], |ix, stored| match ix {
        Segments::Vector(ix) => {
            ix.search(&query).map(|f| scored(as_read(f, stored, on_view), VECTOR_SEARCH_SCORE))
        }
        Segments::Search(_) => Err(vector_search::not_vector(&query.path)),
    })?;
    found.map_err(|e: SearchError| query_error(e.0))
}

/// The keys `[start, end)` of one range; an empty end has no bound.
pub type KeySpan<'a> = (&'a [u8], &'a [u8]);

/// The keys of the documents `vectorSearch` index `spec.index` of `ns` finds nearest to the vector of `spec`, a
/// `$vectorSearch` stage's specification, among the keys of `span` and the documents `accept` takes by their stored
/// bytes, best first, at most its `limit`: the
/// search of one range of a SQL statement (026 FR-053). The segments are brought up to the read's mark first, as for
/// `$vectorSearch` (FR-042: no longer than the backend's deadline). An index that is gone, or of type `search`, fails:
/// the statement was planned with an index this node no longer serves.
///
/// # Errors
///
/// The index's own, a missing index (`IndexNotFound`), the wait past its deadline (`MaxTimeMSExpired`).
pub fn vector_keys<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    spec: &Document,
    (span, accept): (KeySpan<'_>, &dyn Fn(&[u8]) -> bool),
) -> Result<Vec<Vec<u8>>, CommandError> {
    let query = &VectorQuery::parse(spec).map_err(vector_query_error)?;
    let missing = || {
        CommandError::new(
            crate::error::INDEX_NOT_FOUND,
            format!("no vector search index {} on {}.{}", query.index, ns.db, ns.coll),
        )
    };
    let Some((coll, view, entry)) = vector_index(backend, ns, query)? else {
        return Err(missing());
    };
    if view.is_some() {
        return Err(missing());
    }
    let found = with_index(backend, shared, ns, &coll, &entry, &[], |ix, _| match ix {
        Segments::Vector(ix) => ix.search_in(query, span, accept),
        Segments::Search(_) => Err(vector_search::not_vector(&query.path)),
    })?;
    let found = found.map_err(|e: SearchError| query_error(e.0))?;
    Ok(found.into_iter().map(|f| f.key).collect())
}

/// Whether this node can query search index `entry` now: it serves the latest definition and its build did not fail,
/// as `listSearchIndexes` shows `READY`. The catalogue keeps the status a definition was given with, which the build
/// does not change. The rule by which a SQL statement chooses a vector index, and by which a range searches it (026
/// FR-053).
pub fn is_ready(shared: &Shared, entry: &SearchIndexEntry) -> bool {
    let served = lock(shared).search.served_entry(entry);
    entry.status == SearchIndexStatus::Ready
        || served.is_some_and(|s| s.version == entry.version && s.failure.is_none())
}

/// The keys [`vector_keys`] gives for a range of a SQL statement, or `None` when this node cannot query the index the
/// statement chose: dropped since, or not `READY` here (another index of the same name, still building, or a node
/// that has not built it). The range is then ranked by the exact distance, which gives the same rows (026 FR-053,
/// F019): a statement never fails because of an index it did not name.
///
/// # Errors
///
/// What [`vector_keys`] fails with on an index that is still `READY` after the failure.
pub fn vector_keys_if_ready<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    spec: &Document,
    range: (KeySpan<'_>, &dyn Fn(&[u8]) -> bool),
) -> Result<Option<Vec<Vec<u8>>>, CommandError> {
    let query = VectorQuery::parse(spec).map_err(vector_query_error)?;
    if !ready_vector_index(backend, shared, ns, &query.index)? {
        return Ok(None);
    }
    match vector_keys(backend, shared, ns, spec, range) {
        Ok(keys) => Ok(Some(keys)),
        // Dropped, or another index of its name, between the look above and the search.
        Err(e) => match ready_vector_index(backend, shared, ns, &query.index)? {
            true => Err(e),
            false => Ok(None),
        },
    }
}

/// Whether `ns` has a `vectorSearch` index `name` this node can query now ([`is_ready`]).
fn ready_vector_index<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    name: &str,
) -> Result<bool, CommandError> {
    let Some(coll) = backend.collection(ns)? else { return Ok(false) };
    let entry = backend.search_indexes(coll.id)?.into_iter().find(|e| e.name == name);
    Ok(entry.is_some_and(|e| e.kind == SearchIndexKind::VectorSearch && is_ready(shared, &e)))
}

/// The path a query of `vectorSearch` index `index` of `ns` reads: with `text`, the source of its first `autoEmbed`
/// field, or its first `vector` field when it has none; without, its first `vector` field (026 FR-054). Empty for a
/// missing collection or index, or one of type `search`: the query then finds nothing or fails as `$vectorSearch`.
pub fn vector_path<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    index: &str,
    text: bool,
) -> Result<String, CommandError> {
    use teseladb_search::definition::VectorField;
    let Some(coll) = backend.collection(ns)? else { return Ok(String::new()) };
    let entry = backend.search_indexes(coll.id)?.into_iter().find(|e| e.name == index);
    let Some(entry) = entry.filter(|e| e.kind == SearchIndexKind::VectorSearch) else {
        return Ok(String::new());
    };
    let (raw, _) = split_definition(&entry.definition)?;
    let def = VectorDefinition::read(&raw).map_err(|e| query_error(e.message("")))?;
    let vector = def.fields.iter().find_map(|f| match f {
        VectorField::Vector { path, .. } => Some(path.clone()),
        _ => None,
    });
    let auto = def.fields.iter().find_map(|f| match f {
        VectorField::AutoEmbed(a) => Some(a.source.clone()),
        _ => None,
    });
    let path = if text { auto.or(vector) } else { vector };
    Ok(path.unwrap_or_default())
}

/// The mark this node's segments of `vectorSearch` index `index` of `ns` applied every write up to, when it served
/// them last: what a SQL statement under `vector_read_at = 'indexed'` reads at (026 FR-043). `None` without the
/// collection, the index, or segments this node built.
pub fn embedded_mark<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    index: &str,
) -> Option<Hlc> {
    let coll = backend.collection(ns).ok()??;
    let entry = backend.search_indexes(coll.id).ok()?.into_iter().find(|e| e.name == index)?;
    lock(shared).search.embedded_mark(&entry.id)
}

/// The index `$vectorSearch` `query` reads on `ns`, with its collection and the view the query
/// runs on: `None` when the collection or the index is missing, or the index serves another view
/// (the query finds nothing); an index of type `search` refuses it.
fn vector_index<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    query: &VectorQuery,
) -> Result<Option<(CollectionEntry, Option<String>, SearchIndexEntry)>, CommandError> {
    let Some((coll, view)) = target(backend, ns, true)? else { return Ok(None) };
    let entry = backend.search_indexes(coll.id)?.into_iter().find(|e| e.name == query.index);
    let Some(entry) = entry else { return Ok(None) };
    if entry.kind == SearchIndexKind::Search {
        return Err(query_error(vector_search::not_vector(&query.path).0));
    }
    if !serves(&entry, view.as_deref())? {
        return Ok(None);
    }
    Ok(Some((coll, view, entry)))
}

/// The vector of query text `text` over `field`, with the models `pins`, for the command's tenant.
pub(super) fn embed_text<B: Backend + ?Sized>(
    backend: &mut B,
    pins: &[teseladb_meta::indexes::SearchModelPin],
    field: &AutoEmbedField,
    text: &QueryText,
) -> Result<EmbeddedQuery, CommandError> {
    let ask = QueryToEmbed { tenant: backend.tenant(), pins, field, text };
    backend.embed_query(&ask)
}

/// The definition, as stored, and the models a query's text over index `entry` embeds with: on a node whose builder
/// fills the indexes (`shared`), those of the older version its segments still serve while a newer definition is
/// built (026 FR-033), since the query reads those segments; otherwise the catalog's latest.
fn query_side(
    shared: Option<&Shared>,
    entry: &SearchIndexEntry,
) -> Result<(Document, Vec<teseladb_meta::indexes::SearchModelPin>), CommandError> {
    let older = shared.and_then(|shared| {
        let indexes = lock(shared);
        let served = indexes.search.served(&entry.id);
        served.filter(|s| {
            indexes.search.has_builder() && s.failure.is_none() && s.version != entry.version
        })
    });
    if let Some(s) = older {
        return Ok((s.definition, s.pins));
    }
    let (raw, _) = split_definition(&entry.definition)?;
    Ok((raw, entry.models.clone()))
}

/// `$search` `spec` over index `entry` with the text of each of its `vectorSearch` operators
/// embedded once here and put in its place as its query vector, so that every range scores the
/// same vector (026 FR-039, 011 FR-017); `spec` itself when it has no text to embed.
fn embedded_spec<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    entry: &SearchIndexEntry,
    spec: &Document,
) -> Result<Option<Document>, CommandError> {
    // A search without query text reads no definition here and embeds nothing.
    if !has_query_text(spec) {
        return Ok(None);
    }
    let (raw, pins) = query_side(Some(shared), entry)?;
    let def = search_definition(&raw)?;
    let texts = teseladb_search::query::search::query_texts(&def, spec);
    let sparse = teseladb_search::query::search::sparse_queries(&def, spec);
    if texts.is_empty() && sparse.is_empty() {
        return Ok(None);
    }
    let mut vectors = Vec::with_capacity(texts.len());
    for t in &texts {
        vectors.push(embed_text(backend, &pins, &t.field, &t.text)?.vector);
    }
    let spec = teseladb_search::query::search::with_query_vectors(&def, spec, &vectors);
    // The text of a `sparse` operator turns into the weights of its tokens here, once, from the model file's table
    // (026 FR-095): every range scores the same weights.
    let mut weights = Vec::with_capacity(sparse.len());
    for q in &sparse {
        let text = QueryText { text: q.text.clone(), model: None };
        let ask =
            QueryToEmbed { tenant: backend.tenant(), pins: &pins, field: &q.field, text: &text };
        weights.push(backend.sparse_query(&ask)?);
    }
    Ok(Some(teseladb_search::query::search::with_query_weights(&def, &spec, &weights)))
}

/// Whether `doc` has a `vectorSearch` or `sparse` operator with `query`, at any depth.
fn has_query_text(doc: &Document) -> bool {
    fn in_value(v: &Value) -> bool {
        match v {
            Value::Document(d) => has_query_text(d),
            Value::Array(items) => items.iter().any(in_value),
            _ => false,
        }
    }
    doc.iter().any(|(k, v)| match v {
        Value::Document(d)
            if (k == "vectorSearch" || k == "sparse") && d.get("query").is_some() =>
        {
            true
        }
        other => in_value(other),
    })
}

/// The automatic embedding field of vector definition `raw` whose text a query with text reads (026 FR-038).
fn text_field(raw: &Document, query: &VectorQuery) -> Result<AutoEmbedField, CommandError> {
    let def = VectorDefinition::read(raw).map_err(|e| query_error(e.message("")))?;
    query.text_field(&def).cloned().map_err(|e| query_error(e.0))
}

/// What `explain` shows of the embedding of the query text of `$vectorSearch` `spec` on `ns` (026
/// FR-046, 010 `contracts/explain-format.md`): `{model}`, the catalog's model of the field the
/// text reads, and with `run` (`executionStats` or `allPlansExecution`) the text embedded once
/// more, as the query embeds it, with `millis` (the time it took), `cacheHit` and
/// `passagesScored`, one `{range, passages}` per range of the index. Without `run` the text is
/// not embedded: no provider receives it and no token is spent. `None` for a query without text,
/// or one the run finds nothing for or refuses with its own error.
///
/// Until the passages of phase 2 (026 T131, T134) score passages instead of documents, no range
/// has a passage to count: `passagesScored` is empty.
pub fn explained_embedding<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    spec: &Document,
    run: bool,
) -> Result<Option<Document>, CommandError> {
    let Ok(query) = VectorQuery::parse(spec) else { return Ok(None) };
    let Some(text) = &query.text else { return Ok(None) };
    let Some((_, _, entry)) = vector_index(backend, ns, &query).ok().flatten() else {
        return Ok(None);
    };
    let (definition, pins) = query_side(None, &entry)?;
    let Ok(field) = text_field(&definition, &query) else { return Ok(None) };
    let mut shown = Document::new().with("model", field.catalog_name());
    if run {
        let start = backend.now_micros();
        let embedded = embed_text(backend, &pins, &field, text)?;
        let millis = backend.now_micros().saturating_sub(start) / 1000;
        shown.push("millis", Value::Int64(i64::try_from(millis).unwrap_or(i64::MAX)));
        shown.push("cacheHit", embedded.cache_hit);
        shown.push("passagesScored", Value::Array(Vec::new()));
    }
    Ok(Some(shown))
}

/// What `explain` shows as `vectorTracing` for `$vectorSearch` `spec` on `ns` (026 FR-075): one
/// document per `_id` of `explainOptions.traceDocumentIds`, from the search run again as the query
/// runs it (its text embedded again). `None` without ids, or when the query finds no index.
pub fn explained_trace<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    ns: &Namespace,
    spec: &Document,
) -> Result<Option<Value>, CommandError> {
    let mut query = VectorQuery::parse(spec).map_err(vector_query_error)?;
    if query.trace_ids.is_empty() {
        return Ok(None);
    }
    let Some((coll, _, entry)) = vector_index(backend, ns, &query)? else { return Ok(None) };
    if let Some(text) = &query.text {
        let (definition, pins) = query_side(Some(shared), &entry)?;
        let field = text_field(&definition, &query)?;
        query.vector = embed_text(backend, &pins, &field, text)?.vector;
    }
    let traced = with_index(backend, shared, ns, &coll, &entry, &[], |ix, _| match ix {
        Segments::Vector(ix) => ix.trace(&query),
        Segments::Search(_) => Err(vector_search::not_vector(&query.path)),
    })?;
    let traced = traced.map_err(|e: SearchError| query_error(e.0))?;
    Ok(Some(Value::Array(traced.into_iter().map(Value::Document).collect())))
}

/// The documents found, with their score as metadata `name` and their sequence token.
fn scored(found: Vec<Found>, name: &str) -> Vec<Scored> {
    found
        .into_iter()
        .map(|f| {
            let score = Value::Double(f64::from(f.score));
            let mut meta = BTreeMap::from([(name.to_owned(), score)]);
            if let Some(t) = f.token {
                meta.insert(SEQUENCE_TOKEN.to_owned(), Value::String(t));
            }
            if let Some(d) = f.details {
                meta.insert(SCORE_DETAILS.to_owned(), Value::Document(d.to_document()));
            }
            if let Some(h) = f.highlights {
                meta.insert(HIGHLIGHTS.to_owned(), h);
            }
            // The best passage, its text read from the document as the query reads it (026 FR-041).
            if let Some(p) = &f.passage {
                let passage = Value::Document(passages::passage_meta(&f.doc, p));
                meta.insert(passages::VECTOR_SEARCH_PASSAGE.to_owned(), passage);
            }
            Scored { doc: f.doc, meta }
        })
        .collect()
}

/// A document without metadata.
fn plain(doc: Document) -> Scored {
    Scored { doc, meta: BTreeMap::new() }
}

/// The `statusDetail` of an index that this node serves: its host and the version it serves.
pub fn status_detail(host: u64, served: &Served) -> Document {
    let (status, queryable) = match served.failure {
        Some(_) => ("FAILED", false),
        None => ("READY", true),
    };
    detail(host, served, status, queryable)
}

/// The `statusDetail` of an index whose first build runs on this node (measured,
/// `scratchpad/lane3m/m32.js`): `BUILDING` and not queryable, with the definition it builds.
pub fn building_detail(host: u64, building: &Served) -> Document {
    detail(host, building, "BUILDING", false)
}

fn detail(host: u64, served: &Served, status: &str, queryable: bool) -> Document {
    // `createdAt` keeps whole seconds (measured).
    let created = served.defined_ms - served.defined_ms.rem_euclid(1000);
    let version = Document::new()
        .with("version", i32::try_from(served.version).unwrap_or(i32::MAX))
        .with("createdAt", Value::DateTime(created));
    let mut main = Document::new()
        .with("status", status)
        .with("queryable", queryable)
        .with("definitionVersion", version)
        .with("definition", served.definition.clone());
    if let Some(message) = &served.failure {
        main.push("message", message.as_str());
    }
    Document::new()
        .with("hostname", format!("{host:024x}"))
        .with("status", status)
        .with("queryable", queryable)
        .with("mainIndex", main)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// [`super::give_back`] with the work that makes the file run at once, as a backend without threads other than
    /// its shard's runs it.
    fn give_back(
        shared: &Shared,
        id: [u8; 12],
        built: Built,
        dump: bool,
    ) -> Result<(), CommandError> {
        give_back_with(shared, (id, built, dump), &mut |work: Box<dyn FnOnce() + Send>| work())
    }

    /// A definition of the catalog that no longer parses is the reference search server's error
    /// (code 8), for both kinds of index.
    #[test]
    fn a_stored_definition_that_does_not_parse_is_a_query_error() {
        for kind in [SearchIndexKind::Search, SearchIndexKind::VectorSearch] {
            let e = SearchIndexEntry {
                id: [7; 12],
                collection: 1,
                name: "default".to_owned(),
                kind,
                definition: Document::new().with("mappings", 5).to_bytes().expect("bytes"),
                status: SearchIndexStatus::Ready,
                version: 0,
                defined_ms: 0,
                models: Vec::new(),
            };
            let err = definition_of(&e).expect_err("refused");
            assert_eq!(err.code, UNKNOWN_ERROR, "{kind:?}");
        }
    }

    /// The segments of a vector index of version `version` over collection 1.
    fn built(version: u32) -> Built {
        let field = Document::new()
            .with("type", "vector")
            .with("path", "v")
            .with("numDimensions", 2)
            .with("similarity", "euclidean");
        let raw = Document::new().with("fields", Value::Array(vec![Value::Document(field)]));
        let def = VectorDefinition::parse(&raw).expect("valid");
        Built {
            collection: 1,
            tenant: 0,
            name: "plain".to_owned(),
            version,
            defined_ms: 0,
            definition: def.normalized(),
            indexer: Arc::new(Segments::Vector(Box::new(VectorIndexer::new(def)))),
            applied: Hlc { physical: 0, logical: 0 },
            view: None,
            stored: BTreeMap::new(),
            pending: 0,
            lag_ms: 0,
            lag_documents: 0,
            pins: Vec::new(),
            embeds: false,
            derived: None,
        }
    }

    /// An index a query holds is still served: the builder's pass does not build it again from
    /// zero (it did, and on a node under load built a 300-vector index twice), and
    /// `listSearchIndexes` keeps showing it `READY` instead of the catalog's status.
    #[test]
    fn an_index_a_query_holds_is_still_served() {
        let shared = Shared::default();
        let id = [3; 12];
        lock(&shared).search.built.insert(id, built(0));
        assert_eq!(lock(&shared).search.served(&id).map(|s| s.version), Some(0));
        let held = take(&shared, &id).expect("free").expect("built");
        assert!(!lock(&shared).search.in_memory(&id));
        assert!(take(&shared, &id).is_none(), "a second operation waits for it");
        assert_eq!(lock(&shared).search.served(&id).map(|s| s.version), Some(0));
        // The builder gives back a newer version while the query holds the old one: the query's
        // mark stays until it gives back its own, which then gives way to the newer one.
        give_back(&shared, id, built(1), false).expect("given back");
        assert!(lock(&shared).search.borrowed.contains_key(&id));
        give_back(&shared, id, held, false).expect("given back");
        assert!(lock(&shared).search.borrowed.is_empty());
        assert_eq!(lock(&shared).search.served(&id).map(|s| s.version), Some(1));
        assert!(take(&shared, &[4; 12]).expect("free").is_none(), "an index never built");
    }

    /// A job that reads one token a word and gives a vector of 2 components with the number of words.
    struct Words(u64);

    impl teseladb_search::embed_source::EmbedJob for Words {
        fn start(&mut self) {
            self.0 = 0;
        }
        fn step(&mut self, text: &str, _: u32) -> teseladb_search::embed_source::Progress {
            self.0 = text.split_whitespace().count() as u64;
            teseladb_search::embed_source::Progress::Done
        }
        fn finish(&mut self, out: &mut Vec<f32>) -> bool {
            out.clear();
            out.extend([self.0 as f32; 2]);
            self.0 > 0
        }
        fn tokens(&self) -> u64 {
            self.0
        }
    }

    struct WordsSource;

    impl teseladb_search::embed_source::EmbedSource for WordsSource {
        type Job = Words;
        fn job(&mut self, _: &AutoEmbedField) -> Words {
            Words(0)
        }
        fn step_tokens(&self) -> u32 {
            64
        }
    }

    /// A source whose batches embed at most 5 tokens.
    struct RoomSource;

    impl teseladb_search::embed_source::EmbedSource for RoomSource {
        type Job = Words;
        fn job(&mut self, _: &AutoEmbedField) -> Words {
            Words(0)
        }
        fn step_tokens(&self) -> u32 {
            64
        }
        fn token_room(&self) -> Option<u64> {
            Some(5)
        }
    }

    /// 026 FR-071: the source the indexer takes from a backend's embedder keeps the tokens a batch may embed.
    #[test]
    fn the_indexer_sees_the_token_room_of_the_backend() {
        let mut source = RoomSource;
        let embedder: &mut dyn DocumentEmbedder<'_> = &mut source;
        assert_eq!(EmbedSource::token_room(&Embedder(embedder)), Some(5));
        let mut words = WordsSource;
        assert_eq!(EmbedSource::token_room(&Embedder(&mut words)), None);
    }

    /// The segments of an index named `semantic` with an `autoEmbed` field over `body` of the static model, over
    /// collection 1.
    fn auto_built() -> Built {
        Built {
            name: "semantic".to_owned(),
            indexer: Arc::new(Segments::Vector(Box::new(VectorIndexer::new(auto_definition())))),
            ..built(0)
        }
    }

    /// The definition of [`auto_built`]'s index.
    fn auto_definition() -> VectorDefinition {
        use teseladb_search::definition::{
            CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
            TYPE_AUTO_EMBED,
        };
        let model = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
        let auto = Document::new()
            .with("type", TYPE_AUTO_EMBED)
            .with("path", "body")
            .with("model", model)
            .with("modality", MODALITY_TEXT)
            .with("numDimensions", 2);
        let models = [CatalogModel {
            name: model.to_owned(),
            level: ModelLevel::Static,
            kind: ModelKind::Embedding,
            state: ModelState::Ready,
            dimensions: 2,
            matryoshka_dimensions: Vec::new(),
            max_tokens: None,
            normalized: true,
        }];
        let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
        let raw = Document::new().with("fields", Value::Array(vec![Value::Document(auto)]));
        VectorDefinition::parse_with(&raw, &ctx).expect("valid")
    }

    /// Segment files kept in memory, as the server keeps them in `<dbpath>/search`.
    #[derive(Debug, Default)]
    struct Files(std::sync::Mutex<BTreeMap<[u8; 12], Vec<u8>>>);

    impl SegmentStore for Files {
        fn put(&self, id: &[u8; 12], bytes: &[u8]) -> Result<(), String> {
            self.0.lock().expect("files").insert(*id, bytes.to_vec());
            Ok(())
        }
        fn get(&self, id: &[u8; 12]) -> Result<Option<Vec<u8>>, String> {
            Ok(self.0.lock().expect("files").get(id).cloned())
        }
        fn remove(&self, id: &[u8; 12]) -> Result<(), String> {
            self.0.lock().expect("files").remove(id);
            Ok(())
        }
    }

    /// F012: the segments a range snapshot carries are chosen by their ranges and copied, without making their files
    /// under the lock; the copies make the same files as the segments in memory.
    #[test]
    fn the_segments_over_a_snapshot_are_chosen_by_their_ranges_and_copied() {
        let shared = Shared::default();
        let id = [9; 12];
        let mut b = auto_built();
        let Segments::Vector(ix) = b.indexer_mut() else { panic!("a vector index") };
        ix.reshape(&[(b"a".to_vec(), b"c".to_vec())]);
        give_back(&shared, id, b, false).expect("given back");
        let apart = [(b"x".to_vec(), b"z".to_vec())];
        assert!(lock(&shared).search.memory_over(&apart).files().is_empty(), "no segment over it");
        let across = [(b"b".to_vec(), b"x".to_vec())];
        let copies = lock(&shared).search.memory_over(&across);
        let in_memory = lock(&shared).search.ship(&id).expect("built").encode(&id);
        assert_eq!(copies.files(), vec![in_memory]);
        assert_eq!(lock(&shared).search.ship_over(&across), copies.files());
    }

    /// Documents of the large index of the test of F024: copying its segments takes far longer than
    /// [`super::super::lock_wait::NOTE_FROM_MS`].
    const LARGE: u32 = 30_000;
    /// Components of the vectors of that index, as in the probe's repro.
    const DIMS: u16 = 64;
    /// The most a snapshot may hold the lock of the node's sessions for: taking a handle to the segments costs
    /// microseconds, and copying those of the index above held it for 68 ms on a Mac.
    const HOLD_BOUND: std::time::Duration = std::time::Duration::from_millis(10);

    /// F024: a range snapshot of a node with a large index in memory takes the lock of the node's sessions only to
    /// take hold of the index's segments; their copy and their files are made without it. The nodes that sent
    /// snapshots to a node that came back copied every segment under the lock and held it for 325 to 1,352 ms, and the
    /// shards that waited for it silenced their links. The segments taken stay as they were when the index changes
    /// afterwards.
    #[test]
    fn a_snapshot_takes_the_segments_of_a_large_index_without_holding_the_lock() {
        use super::super::lock_wait::{self, LockWait};
        use std::sync::atomic::{AtomicBool, Ordering};
        static NOTED: std::sync::Mutex<Vec<LockWait>> = std::sync::Mutex::new(Vec::new());
        fn note(wait: LockWait) {
            NOTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(wait);
        }
        fn now_ms() -> u64 {
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        }
        let _ = lock_wait::set(note, now_ms);
        let shared = Shared::default();
        let id = [11; 12];
        let field = Document::new()
            .with("type", "vector")
            .with("path", "v")
            .with("numDimensions", i32::from(DIMS))
            .with("similarity", "cosine");
        let raw = Document::new().with("fields", Value::Array(vec![Value::Document(field)]));
        let def = VectorDefinition::parse(&raw).expect("valid");
        let mut b = Built {
            definition: def.normalized(),
            indexer: Arc::new(Segments::Vector(Box::new(VectorIndexer::new(def)))),
            ..built(0)
        };
        // Vectors as the probe's repro writes them: 64 components that differ from document to document.
        let doc = |i: u32| {
            let component =
                |c: u16| Value::Double(f64::from((i * 31 + u32::from(c) * 17) % 199) - 99.0);
            let v = Value::Array((0..DIMS).map(component).collect());
            Document::new().with("v", v).with("text", "uno dos tres cuatro cinco seis siete ocho")
        };
        let docs = (0..LARGE).map(|i| (i.to_be_bytes().to_vec(), Some(doc(i)))).collect();
        b.indexer_mut().apply(docs).expect("applied");
        give_back(&shared, id, b, false).expect("given back");
        let before = lock(&shared).search.ship(&id).expect("built").encode(&id);
        let all = [(Vec::new(), Vec::new())];

        // Another core takes the lock over and over while the snapshot takes the segments.
        let done = AtomicBool::new(false);
        let (taken, held) = std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    drop(lock(&shared));
                    std::thread::yield_now();
                }
            });
            let started = std::time::Instant::now();
            let taken = segments_over(&shared, &all);
            let held = started.elapsed();
            done.store(true, Ordering::Relaxed);
            (taken, held)
        });
        let noted: Vec<LockWait> = NOTED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|w| w.waiter.file() == file!())
            .copied()
            .collect();
        assert!(noted.is_empty(), "the other core waited for the lock: {noted:?}");
        assert!(held < HOLD_BOUND, "the lock was held for {held:?}");

        // The index changes after the snapshot took its segments: the snapshot's files stay those of before.
        let mut b = take(&shared, &id).expect("free").expect("built");
        let change = BTreeMap::from([(LARGE.to_be_bytes().to_vec(), Some(doc(LARGE)))]);
        b.indexer_mut().apply(change).expect("applied");
        give_back(&shared, id, b, false).expect("given back");
        assert_eq!(taken.files(), vec![before.clone()]);
        assert_ne!(lock(&shared).search.ship(&id).expect("built").encode(&id), before);
    }

    /// A store that keeps the makers of its files instead of running them, to see what runs under the lock.
    #[derive(Default)]
    struct Deferred {
        made_by_caller: std::sync::atomic::AtomicUsize,
        makers: std::sync::Mutex<Vec<([u8; 12], MakeFile)>>,
    }

    impl std::fmt::Debug for Deferred {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Deferred")
        }
    }

    impl SegmentStore for Deferred {
        fn put(&self, _: &[u8; 12], _: &[u8]) -> Result<(), String> {
            self.made_by_caller.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
        fn put_made(&self, id: &[u8; 12], make: MakeFile) -> Result<(), String> {
            self.makers.lock().expect("makers").push((*id, make));
            Ok(())
        }
        fn get(&self, _: &[u8; 12]) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }
        fn remove(&self, _: &[u8; 12]) -> Result<(), String> {
            Ok(())
        }
    }

    /// F012: the file of an index given back with many changed documents is made by the store, off the shards, not
    /// under the lock of the node's sessions by the command or the builder that gave it back (their shard stalled up to
    /// 440 ms on the compaction of its graphs); the store gets the same bytes.
    #[test]
    fn the_file_of_an_index_given_back_is_made_by_the_store() {
        let shared = Shared::default();
        let store = std::sync::Arc::new(Deferred::default());
        lock(&shared).search.set_store(store.clone());
        let id = [10; 12];
        let mut b = Built { embeds: true, ..auto_built() };
        embed_into(&mut b, &[(1, "gato negro"), (2, "perro")]);
        give_back(&shared, id, b, true).expect("given back");
        assert_eq!(
            store.made_by_caller.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "made under the lock"
        );
        let makers = std::mem::take(&mut *store.makers.lock().expect("makers"));
        assert_eq!(makers.len(), 1);
        let in_memory = lock(&shared).search.ship(&id).expect("built").encode(&id);
        let (got, make) = makers.into_iter().next().expect("one");
        assert_eq!((got, make()), (id, in_memory));
    }

    /// 026 FR-035: a range snapshot taken while a query holds the segments of an index with automatic embedding
    /// fields carries the index's file from the node's store, whole at the mark it was written at; the node that
    /// receives it loads the vectors without embedding any text. Once the query gives the segments back they travel
    /// from memory again.
    #[test]
    fn a_snapshot_carries_the_file_of_an_index_a_query_holds() {
        let shared = Shared::default();
        lock(&shared).search.set_store(std::sync::Arc::new(Files::default()));
        let id = [8; 12];
        let mut b = Built { embeds: true, ..auto_built() };
        embed_into(&mut b, &[(1, "gato negro"), (2, "perro")]);
        give_back(&shared, id, b, true).expect("given back and written");
        let all = [(Vec::new(), Vec::new())];
        let written = lock(&shared).search.ship_over(&all);
        assert_eq!(written.len(), 1);

        let held = take(&shared, &id).expect("free").expect("built");
        assert!(lock(&shared).search.ship_over(&all).is_empty(), "not in memory");
        let stored = lock(&shared).search.stored_over(&all).expect("held, with a file");
        assert_eq!(stored.read(), written, "the file as it was written");

        let (got, shipped) = Shipped::decode(&written[0]).expect("a segment file");
        assert_eq!(got, id);
        let mut loaded = Segments::Vector(Box::new(
            VectorIndexer::load(auto_definition(), &shipped.files).expect("load"),
        ));
        assert_eq!(loaded.passages_indexed(), 2);
        assert_eq!(loaded.take_tally().passages, 0, "the vectors came with the file");

        give_back(&shared, id, held, false).expect("given back");
        assert!(lock(&shared).search.stored_over(&all).is_none());
        assert_eq!(lock(&shared).search.ship_over(&all), written);
    }

    /// 011 FR-013, 026 FR-035: a node that has held no range of a collection for a while lets go of what it kept of
    /// the collection's indexes, segments and files (the store takes the graph files with them): those it built, and a
    /// file it read from its directory at start. Segments that came with a range's snapshot stay, and an index a query
    /// holds waits for the next look.
    #[test]
    fn a_node_that_left_a_collection_lets_go_of_its_segments_and_files() {
        let shared = Shared::default();
        let files = std::sync::Arc::new(Files::default());
        let (read_at_start, snapshot, built_here) = ([1; 12], [2; 12], [3; 12]);
        let shipped = Shipped { collection: 1, version: 0, files: Vec::new(), unfinished: false };
        assert!(lock(&shared).search.restore(&shipped.encode(&read_at_start)));
        files.put(&read_at_start, &shipped.encode(&read_at_start)).expect("on disk");
        lock(&shared).search.set_store(files.clone());
        assert!(lock(&shared).search.restore(&shipped.encode(&snapshot)));
        give_back(&shared, built_here, Built { embeds: true, ..auto_built() }, true)
            .expect("given back and written");
        assert!(files.get(&built_here).expect("read").is_some());
        {
            let indexes = lock(&shared);
            assert!(indexes.search.keeps(&read_at_start));
            assert!(
                !indexes.search.keeps(&snapshot),
                "it may come before its replica holds the data"
            );
            assert!(indexes.search.keeps(&built_here));
        }

        // The clock: held again starts it over.
        let mut indexes = lock(&shared);
        assert!(!indexes.search.unheld_for(1, false, 1_000, 2_000));
        assert!(!indexes.search.unheld_for(1, false, 2_999, 2_000));
        assert!(indexes.search.unheld_for(1, false, 3_000, 2_000));
        assert!(!indexes.search.unheld_for(1, true, 3_100, 2_000));
        assert!(!indexes.search.unheld_for(1, false, 5_000, 2_000));
        drop(indexes);

        let held = take(&shared, &built_here).expect("free").expect("built");
        assert_eq!(lock(&shared).search.release(&built_here), Ok(false), "a query holds it");
        give_back(&shared, built_here, held, false).expect("given back");
        let mut indexes = lock(&shared);
        assert_eq!(indexes.search.release(&built_here), Ok(true));
        assert_eq!(indexes.search.release(&read_at_start), Ok(true));
        assert!(!indexes.search.keeps(&built_here) && !indexes.search.keeps(&read_at_start));
        assert_eq!(indexes.search.served(&built_here), None);
        assert!(!indexes.search.received.contains_key(&read_at_start));
        assert!(indexes.search.received.contains_key(&snapshot));
        assert!(indexes.search.embedding_state(&built_here).is_none());
        drop(indexes);
        assert!(files.0.lock().expect("files").is_empty());
    }

    fn embed_into(built: &mut Built, texts: &[(u8, &str)]) {
        let Segments::Vector(ix) = built.indexer_mut() else { panic!("a vector index") };
        let docs = texts.iter().map(|(k, t)| (vec![*k], Some(Document::new().with("body", *t))));
        ix.apply_with(docs, &mut WordsSource);
    }

    /// 026 FR-045: what the embedding of each index did reaches the node's metrics each time its segments are given
    /// back, added up over the operations that used them, with the index's collection, name and models and the lag it
    /// had when last brought up to date. An index without automatic embedding fields has none, and a dropped index
    /// leaves.
    #[test]
    fn each_index_keeps_what_its_embedding_did() {
        let shared = Shared::default();
        let id = [5; 12];
        let mut b = auto_built();
        embed_into(&mut b, &[(1, "gato negro"), (2, "   ")]);
        (b.lag_ms, b.lag_documents) = (1_500, 2);
        give_back(&shared, id, b, false).expect("given back");
        let mut b = take(&shared, &id).expect("free").expect("built");
        embed_into(&mut b, &[(3, "perro")]);
        give_back(&shared, id, b, false).expect("given back");
        give_back(&shared, [6; 12], built(0), false).expect("given back");
        let states = embed_index_states(&shared);
        let want = EmbedIndexState {
            collection: 1,
            index: "semantic".to_owned(),
            models: vec![teseladb_names::MODEL_STATIC_MULTILINGUAL_1.to_owned()],
            tally: teseladb_search::embed_source::EmbedTally {
                tokens: 3,
                passages: 2,
                documents_failed: 1,
                ..teseladb_search::embed_source::EmbedTally::default()
            },
            passages_indexed: 2,
            lag_ms: 1_500,
            lag_documents: 2,
        };
        assert_eq!(states, [want]);
        lock(&shared).search.forget(&id).expect("forgotten");
        assert!(embed_index_states(&shared).is_empty());
    }

    /// The lag of an index brought up to date: from the mark its segments applied, or from when its definition was
    /// given for segments that start empty, to the mark of the read.
    #[test]
    fn the_lag_counts_from_the_applied_mark_or_the_definition() {
        let at = |physical| Hlc { physical, logical: 0 };
        assert_eq!(lag_ms(at(9_000), at(7_500), 1_000), 1_500);
        assert_eq!(
            lag_ms(at(9_000), at(0), 8_000),
            1_000,
            "empty segments count from the definition"
        );
        assert_eq!(lag_ms(at(9_000), at(9_500), 0), 0);
        assert_eq!(lag_ms(at(9_000), at(0), -5), 9_000);
    }

    #[test]
    fn segments_behind_the_history_floor_start_over() {
        let at = |physical| Hlc { physical, logical: 0 };
        assert!(!behind_history(at(0), 5_000));
        assert!(behind_history(at(4_999), 5_000));
        assert!(!behind_history(at(5_000), 5_000));
        assert!(!behind_history(at(9_000), 5_000));
    }
}
