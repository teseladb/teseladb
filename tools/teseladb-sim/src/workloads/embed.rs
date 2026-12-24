//! `embed` workload (026 T113, FR-110, SC-003): the ranges of `multirange` split and merge, change
//! leaders, restart and lose the network while writers put, change and delete documents of a
//! collection with two search indexes of level 2 (`autoEmbed` over one field), an embedding leader
//! proposes the derived writes of every committed version and searchers search the indexes with
//! text at a mark.
//!
//! - The ranges open with a catalog of the indexes ([`Catalog`]), as the server's do: each version
//!   of a document of the collection waits on every replica for its derived write.
//! - The embedding leader plays the node that leads each range (`embed_leader` of the server): it
//!   takes the versions the leader's replica waits for, reads each one's text at its version,
//!   embeds it with the index's model and proposes its orders (`RangeHost::archive`); a version
//!   that puts again the text of the one before it gets a copy of that one's vectors.
//! - The ranges keep a short history ([`HISTORY_MS`]): the GC threshold passes versions, copies
//!   among them, and a search whose mark it passed ends with the error of a read below it.
//! - A search takes a leader's mark, waits until the embedding mark of every range reaches it,
//!   reads each document's version at the mark and its stored passages at the range's leader, and
//!   answers the exact top-k by cosine.
//!
//! - An index of level 2 runs a small graph model on simulated inference threads that are slow and
//!   fail ([`inference`], 026 T330); its searches embed their text with the same model and run the
//!   code's `$rerank` over what they found, with the scores of a small cross encoder.
//! - A `search` index with an `autoEmbedSparse` field ([`SPARSE_INDEX`], 026 T351) runs a small
//!   sparse model on the same threads; its derived writes carry each version's terms, and its
//!   searches rank with the code's `sparse` operator and fuse that ranking with a vector search by
//!   the code's `$rankFusion` ([`sparse`]).
//!
//! The `embed` checker ([`crate::checkers::embed`]) looks at every replica now and then and at the
//! end, and at the end checks each search and each `$rerank` against the versions the writers
//! committed.

mod chunks;
mod graph;
mod inference;
mod provider;
mod read;
mod rerank;
mod second_pass;
mod sparse;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_embed::derived::{
    Content, DerivedWrite, Header, Passage, Reason, TermPassage, cut_version, digest,
};
use teseladb_embed::encoder::input::Role;
use teseladb_embed::static_model::kernels::RowSums;
use teseladb_hlc::Hlc;
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelCopy, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
    NodeInference,
};
use teseladb_raftlog::Completions;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::command::{Command, DedupKey, Put};
use teseladb_range::host::{Mutation, MutationError, RangeError, Reply, ReqId, WriteReq};
use teseladb_range::mutate::Outcome;
use teseladb_range::sm::{EmbedCatalog, IndexShape, RangeSm};
use teseladb_search::vector_indexer::embedded_reached;
use teseladb_types::{GroupId, Nanos, NodeId};

use crate::checkers::Violation;
use crate::checkers::embed::graph::{BROKEN_WORD, RerankLog};
use crate::checkers::embed::sparse::SparseLog;
use crate::checkers::embed::{self, Model, SearchLog, WORDS, Write};
use crate::history::History;
use crate::workloads::Workload;
use crate::workloads::multirange::{CLIENTS, MultiRangeWorkload, Profile, as_range};
use crate::world::World;

/// The space and its cuts: the documents of `multirange` and those of the collection.
const PROFILE: Profile = Profile {
    name: "embed",
    end: b"\x02",
    merges: true,
    max_ranges: 5,
    cuts: &[1],
    adverse: false,
    refreeze: false,
    restart_left: false,
};

/// The search indexes with derived writes over the collection, with their dimensions.
pub(crate) const INDEXES: [(u64, usize); 3] =
    [(1, 8), (PROVIDER_INDEX, 6), (GRAPH_INDEX, crate::checkers::embed::graph::WIDTH)];
/// The index of level 3, whose vectors come from the simulated provider (026 T200).
const PROVIDER_INDEX: u64 = 3;
/// The index of level 2 whose graph model runs on the inference threads (026 T330).
const GRAPH_INDEX: u64 = 4;
/// The `search` index with an `autoEmbedSparse` field whose sparse model of level 2 runs on the
/// inference threads (026 T351): its derived writes carry terms, not vectors.
pub(crate) const SPARSE_INDEX: u64 = 5;
/// The indexes the searchers search, in turn.
const SEARCHED: [u64; 5] = [GRAPH_INDEX, SPARSE_INDEX, 1, PROVIDER_INDEX, LEVEL1_INDEX.0];
/// The index with derived writes whose vector search a sparse search fuses with its own.
const FUSED_INDEX: u64 = 1;
/// One text in this many has the word the graph model fails.
const BROKEN_ONE_IN: u64 = 10;
/// The index of level 1, with its dimensions: the search's indexer embeds each version with the
/// static model as it indexes it, with no derived write (026 FR-025).
const LEVEL1_INDEX: (u64, usize) = (2, 4);
/// One search in this many reads at a mark between two committed versions of a document.
const BETWEEN_ONE_IN: u64 = 3;
/// The version of the model the indexes pin.
pub(crate) const MODEL_VERSION: u32 = 1;
/// The name of that model in the catalog.
const MODEL_NAME: &str = "sim/encoder";
/// The version of each index's definition.
const DEFINITION: u64 = teseladb_embed::derived::FIRST_DEFINITION;
/// Documents of the collection.
const DOCS: u64 = 8;
/// Writers of the collection; each one owns the documents of its number.
const WRITERS: u32 = 3;
/// Searchers.
const SEARCHERS: u32 = 2;
/// The client numbers past the single documents' clients of `multirange`.
const FIRST_WRITER: u32 = CLIENTS;
const FIRST_SEARCHER: u32 = FIRST_WRITER + WRITERS;
const EMBEDDER: u32 = FIRST_SEARCHER + SEARCHERS;
const SAMPLER: u32 = EMBEDDER + 1;
/// Value type of a document.
const DOC_TYPE: u8 = 1;
/// Versions of a range the embedding leader takes at once, per index.
const BATCH: usize = 8;
/// An order proposed and not applied after this long goes again.
const RESEND: Nanos = Nanos::from_millis(400);
/// How often a node without the model's copy hands a range's leadership over.
const TRANSFER_EVERY: Nanos = Nanos::from_secs(1);
/// How long a node takes to bring the model's copy from the system collection.
const COPY_FETCH: Nanos = Nanos::from_secs(3);
/// The longest the encoder takes with a text.
const MAX_EMBED_DELAY_MS: u64 = 2_000;
/// How long a run is before it owes the answers of its indexes: a node first brings the model, and they come after.
const FIRST_ANSWERS: Nanos = Nanos::from_secs(5);
/// The `maxTimeMS` of a search: past it, one whose ranges have not embedded up to its mark answers
/// the error of an indexer that lags (026 FR-042).
const MAX_TIME: Nanos = Nanos::from_secs(8);
/// Words of a document's text, past its own name: up to three passages of the indexes'
/// chunking (026 T139).
const MAX_WORDS: u64 = 40;
/// One in this many writes is a deletion.
const DELETE_ONE_IN: u64 = 6;
/// One in this many writes puts again the text of the document's last write, when that one was
/// answered and was not itself a repeat: the embedding leader proposes a copy of it (026 FR-066).
const REPEAT_ONE_IN: u64 = 4;
/// The history every range keeps (007 FR-019): short, so that the GC threshold passes versions,
/// copies among them, within a run (026 T201).
const HISTORY_MS: u64 = 6_000;
const MAJORITY: WriteConcern = WriteConcern { w: W::Majority, j: true };

/// The key of document `k` of the collection.
pub(crate) fn text_doc(k: u64) -> Vec<u8> {
    vec![1, (k * 16 + 12) as u8]
}

/// Whether `key` is a document of the collection.
fn is_text_doc(key: &[u8]) -> bool {
    matches!(key, [1, b] if b % 16 == 12 && u64::from(b / 16) < DOCS)
}

/// Every document of the collection.
fn text_docs() -> Vec<Vec<u8>> {
    (0..DOCS).map(text_doc).collect()
}

/// The catalog of the search indexes with derived writes, as the server's ranges ask it.
pub(crate) struct Catalog {
    shapes: RefCell<BTreeMap<u64, IndexShape>>,
}

impl Catalog {
    /// The catalog of [`INDEXES`].
    pub(crate) fn new() -> Catalog {
        let shapes = INDEXES
            .iter()
            .chain([&(SPARSE_INDEX, 0)])
            .map(|(i, dims)| (*i, IndexShape { definition: DEFINITION, dims: *dims }));
        Catalog { shapes: RefCell::new(shapes.collect()) }
    }
}

impl EmbedCatalog for Catalog {
    fn shape(&self, index: u64) -> Option<IndexShape> {
        self.shapes.borrow().get(&index).copied()
    }

    fn embeds(&self, key: &[u8], _value_type: u8, _value: &[u8], out: &mut Vec<u64>) {
        self.indexes_of(key, out);
    }

    fn indexes_of(&self, key: &[u8], out: &mut Vec<u64>) {
        if is_text_doc(key) {
            out.extend(self.shapes.borrow().keys().copied());
        }
    }
}

/// Puts text `.1` on document `.0`.
struct PutText(Vec<u8>, String);

impl Mutation for PutText {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let put =
            Put { key: self.0.clone(), value_type: DOC_TYPE, value: self.1.clone().into_bytes() };
        Ok(Outcome { puts: vec![put], deletes: Vec::new(), change: Vec::new(), result: Vec::new() })
    }
}

/// Deletes document `.0`.
struct DeleteDoc(Vec<u8>);

impl Mutation for DeleteDoc {
    fn eval(&self, _: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let deletes = vec![self.0.clone()];
        Ok(Outcome { puts: Vec::new(), deletes, change: Vec::new(), result: Vec::new() })
    }
}

/// A writer's write: sent again with the same statement until a range answers it.
#[derive(Clone, Debug)]
struct Op {
    id: u64,
    key: Vec<u8>,
    /// The text it puts; `None`: a deletion.
    text: Option<String>,
    invoke: Nanos,
    sent: bool,
    /// It puts the text of the document's last write again.
    repeat: bool,
}

/// A search in progress.
#[derive(Clone, Debug)]
struct Search {
    started: Nanos,
    index: u64,
    query: String,
    mark: Hlc,
    /// The node that coordinates it: its `$rerank` runs on that node's inference threads.
    node: u32,
    /// The `numDocsToRerank` of its `$rerank` (searches of [`GRAPH_INDEX`]).
    num_docs: usize,
}

/// A document a search read, with its passages at the search's mark.
type Hit = (Vec<u8>, Vec<Passage>);

/// The text of each document a search read, at its mark.
type Texts = BTreeMap<Vec<u8>, String>;

/// A document a search of the sparse index read: key, version at the search's mark, text, terms
/// and passages of [`FUSED_INDEX`].
type SparseHit = (Vec<u8>, Hlc, String, Vec<(String, f32)>, Vec<Passage>);

/// An order of the embedding leader: range, index, document, version and first ordinal.
type OrderKey = (GroupId, u64, Vec<u8>, Hlc, u32);

/// Who waits for a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asker {
    Writer(u32),
    /// An order of the embedding leader.
    Order,
}

/// The `embed` workload.
pub struct EmbedWorkload {
    /// The chunker and tokenizer the embedding leader runs.
    chunker: chunks::LeaderChunker,
    /// The provider of the index of level 3 and the leader's requests to it.
    provider: provider::Provider,
    /// The inference threads of the index of level 2 and of the `$rerank` of its searches.
    inference: inference::Inference,
    /// The `$rerank` the searchers ran, with when each search began.
    reranks: Vec<(Nanos, RerankLog)>,
    /// Searches whose `$rerank` found no inference thread within their `maxTimeMS`
    /// (`EmbeddingInferenceUnavailable`).
    pub unavailable: u64,
    /// The node that led each range at the embedding leader's last turn: a new one drops what
    /// the old one had in flight with the provider.
    led: BTreeMap<GroupId, u32>,
    engine: MultiRangeWorkload,
    catalog: Rc<Catalog>,
    nodes: u32,
    /// Group 0's catalog of embedding models, with the copy each node announced.
    model_catalog: EmbeddingModels,
    /// When each range's leadership was last handed over by a node without the model's copy.
    transferred: BTreeMap<GroupId, Nanos>,
    /// The nodes taking the model's copy from the system collection, since when.
    fetching: BTreeMap<u32, Nanos>,
    /// The model of each index, the oracle's.
    models: BTreeMap<u64, Model>,
    pending: BTreeMap<(u32, ReqId), Asker>,
    ops: BTreeMap<u32, Op>,
    next_op: u64,
    /// The writes ranges answered.
    acked: Vec<Write>,
    /// The writes that never got an answer: key, text and when they were sent first.
    unresolved: Vec<Op>,
    /// The text of each document's last write, while that write was answered and was not a
    /// repeat: a writer may put it again.
    repeatable: BTreeMap<Vec<u8>, String>,
    /// Searches whose mark the GC threshold passed before they could answer: the ranges refuse a
    /// read below their history (007 FR-019).
    pub expired: u64,
    /// The versions the embedding leader read: committed, since a replica applied them.
    observed: BTreeSet<(Vec<u8>, Hlc, Option<String>)>,
    /// Orders proposed and when.
    proposed: BTreeMap<OrderKey, Nanos>,
    searches: BTreeMap<u32, Search>,
    /// The searches begun.
    started: usize,
    /// The searches answered, with when each began.
    logs: Vec<(Nanos, SearchLog)>,
    /// The searches of the sparse index answered, with when each began (026 T351).
    sparse_logs: Vec<(Nanos, SparseLog)>,
    /// The passages of each version of each index the replicas stored, as the searches' indexer
    /// keeps them once delivered: by index, document and version.
    held: BTreeMap<(u64, Vec<u8>, Hlc), Vec<Passage>>,
    /// Searches answered with the error of an indexer that lags, past [`MAX_TIME`].
    pub lagging: u64,
    /// Orders the ranges applied.
    pub applied: u64,
}

impl EmbedWorkload {
    /// The workload over `nodes` nodes of `cores` cores.
    pub fn boxed(nodes: u32, cores: u16) -> Box<dyn Workload> {
        Box::new(EmbedWorkload::new(nodes, cores))
    }

    fn new(nodes: u32, cores: u16) -> EmbedWorkload {
        let models = INDEXES.iter().chain([&LEVEL1_INDEX]).map(|(i, dims)| {
            let model = match *i {
                PROVIDER_INDEX => {
                    Model::behind_provider(MODEL_VERSION, *dims, provider::REJECTED_PHRASE)
                }
                GRAPH_INDEX => Model::graph(MODEL_VERSION),
                _ => Model::new(MODEL_VERSION, *dims),
            };
            (*i, model)
        });
        EmbedWorkload {
            chunker: chunks::LeaderChunker::new(),
            provider: provider::Provider::new(crate::faults::ProviderFaults::NONE),
            inference: inference::Inference::new(crate::faults::InferenceFaults::NONE),
            reranks: Vec::new(),
            unavailable: 0,
            led: BTreeMap::new(),
            engine: MultiRangeWorkload::new(nodes, cores, PROFILE).with_history(HISTORY_MS),
            nodes,
            model_catalog: model_catalog(nodes),
            transferred: BTreeMap::new(),
            fetching: BTreeMap::new(),
            catalog: Rc::new(Catalog::new()),
            models: models.collect(),
            pending: BTreeMap::new(),
            ops: BTreeMap::new(),
            next_op: 1,
            acked: Vec::new(),
            unresolved: Vec::new(),
            repeatable: BTreeMap::new(),
            expired: 0,
            observed: BTreeSet::new(),
            proposed: BTreeMap::new(),
            searches: BTreeMap::new(),
            started: 0,
            logs: Vec::new(),
            sparse_logs: Vec::new(),
            held: BTreeMap::new(),
            lagging: 0,
            applied: 0,
        }
    }

    /// The version of the model's copy `node` announced.
    fn copy_version(&self, node: u32) -> u32 {
        let announced = self.model_catalog.nodes.get(&NodeId(u64::from(node) + 1));
        let copy = announced.and_then(|i| i.copies.iter().find(|c| c.name == MODEL_NAME));
        copy.map_or(MODEL_VERSION, |c| c.version)
    }

    /// The node that leads range `g`, with a host.
    fn hosted_leader(&mut self, w: &mut World, g: GroupId) -> Option<u32> {
        self.engine.leader(w, g).filter(|n| self.engine.host(*n).is_some())
    }

    /// A writer's turn: it sends its write again, or starts the next one on a document it owns.
    fn write_turn(&mut self, w: &mut World, client: u32) {
        if self.ops.get(&client).is_some_and(|op| op.sent) {
            return;
        }
        if !self.ops.contains_key(&client) {
            let owned =
                (0..DOCS).filter(|k| *k % u64::from(WRITERS) == u64::from(client - FIRST_WRITER));
            let owned: Vec<u64> = owned.collect();
            let key = text_doc(owned[w.rng.range(0, owned.len() as u64) as usize]);
            let id = self.next_op;
            self.next_op += 1;
            let again = self.repeatable.get(&key).filter(|_| w.rng.range(0, REPEAT_ONE_IN) == 0);
            let repeat = again.is_some();
            let text = match again {
                Some(t) => Some(t.clone()),
                None => (w.rng.range(0, DELETE_ONE_IN) != 0).then(|| {
                    let words: Vec<&str> = (0..w.rng.range(1, MAX_WORDS))
                        .map(|_| WORDS[w.rng.range(0, WORDS.len() as u64) as usize])
                        .collect();
                    // Now and then a word the graph model of level 2 fails (026 FR-069).
                    let broken = (w.rng.range(0, BROKEN_ONE_IN) == 0).then_some(BROKEN_WORD);
                    std::iter::once(format!("w{id}"))
                        .chain(words.into_iter().chain(broken).map(str::to_owned))
                        .collect::<Vec<_>>()
                        .join(" ")
                }),
            };
            let op = Op { id, key, text, invoke: w.now(), sent: false, repeat };
            self.ops.insert(client, op);
        }
        let op = self.ops[&client].clone();
        let Some(g) = self.engine.range_of(&op.key) else { return };
        let Some(node) = self.hosted_leader(w, g) else { return };
        let (now, wall) = MultiRangeWorkload::times(w, node);
        let core = self.engine.core();
        let m: Box<dyn Mutation> = match &op.text {
            Some(t) => Box::new(PutText(op.key.clone(), t.clone())),
            None => Box::new(DeleteDoc(op.key.clone())),
        };
        let dedup = DedupKey {
            lsid: 0x00e1_0000 + u128::from(client),
            txn_number: op.id as i64,
            stmt_id: 0,
        };
        let req = WriteReq { g, keys: vec![op.key.clone()], m, dedup: Some(dedup), wc: MAJORITY };
        let (Some(host), Some(c)) = (self.engine.host(node), w.cluster_core(node, core)) else {
            return;
        };
        let id = host.mutate(c, req, now, wall);
        self.ops.get_mut(&client).expect("inserted above").sent = true;
        self.pending.insert((node, id), Asker::Writer(client));
        self.engine.pump(w, node);
        w.settle(node, core);
    }

    /// The answer of a writer's write.
    fn write_done(&mut self, client: u32, r: Result<Reply, RangeError>) {
        let Some(op) = self.ops.get_mut(&client) else { return };
        match r {
            Ok(Reply::Mutated { ts, .. }) => {
                let op = self.ops.remove(&client).expect("found above");
                match op.text.as_ref().filter(|_| !op.repeat) {
                    Some(t) => self.repeatable.insert(op.key.clone(), t.clone()),
                    None => self.repeatable.remove(&op.key),
                };
                self.acked.push(Write { key: op.key, ts, text: op.text });
            }
            Err(RangeError::Mutation(_)) => {
                let op = self.ops.remove(&client).expect("found above");
                self.repeatable.remove(&op.key);
                self.unresolved.push(op);
            }
            _ => op.sent = false,
        }
    }

    /// The embedding leader's turn: for each range, the versions its leader's replica waits for
    /// get their orders.
    fn embed_turn(&mut self, w: &mut World) {
        for node in 0..self.nodes {
            let lacks = !self.model_catalog.holds_ready_copies(NodeId(u64::from(node) + 1));
            if lacks && w.nodes[node as usize].alive {
                self.fetch_copy(w.now(), node);
            }
        }
        self.inference.collect(w.now());
        for g in self.engine.ranges() {
            let Some(node) = self.hosted_leader(w, g) else { continue };
            // A new leader drops what the old one had in flight with the provider
            // (`derived-writes.md`, «Líder»).
            if self.led.insert(g, node).is_some_and(|before| before != node) {
                self.provider.forget(g);
                self.inference.forget(g);
            }
            // A node without the whole copy of every ready model leads no range (026 FR-014):
            // its leadership goes to the next node while it takes the copy from the system
            // collection.
            if !self.model_catalog.holds_ready_copies(NodeId(u64::from(node) + 1)) {
                let to = (0..self.nodes).map(|i| (node + 1 + i) % self.nodes).find(|n| {
                    *n != node
                        && w.nodes[*n as usize].alive
                        && self.model_catalog.holds_ready_copies(NodeId(u64::from(*n) + 1))
                });
                let now = w.now();
                let due = self
                    .transferred
                    .get(&g)
                    .is_none_or(|at| now.saturating_since(*at) >= TRANSFER_EVERY);
                if let (Some(to), true) = (to, due)
                    && let Some(c) = w.cluster_core(node, self.engine.core())
                {
                    c.transfer_leader(g, NodeId(u64::from(to) + 1));
                    self.transferred.insert(g, now);
                }
                continue;
            }
            let orders = self.orders_of(w, node, g);
            let core = self.engine.core();
            for (key, body) in orders {
                let now = w.now();
                if self.proposed.get(&key).is_some_and(|at| now.saturating_since(*at) < RESEND) {
                    continue;
                }
                let (local, _) = MultiRangeWorkload::times(w, node);
                let (Some(host), Some(c)) = (self.engine.host(node), w.cluster_core(node, core))
                else {
                    break;
                };
                let id = host.archive(c, g, Command::DerivedWrite { body }, local);
                self.proposed.insert(key, now);
                self.pending.insert((node, id), Asker::Order);
            }
            self.engine.pump(w, node);
            w.settle(node, core);
        }
    }

    /// `node`, alive and without a whole copy of the indexes' model at `now`, takes it from the
    /// system collection (026 FR-014): [`COPY_FETCH`] after the first turn that found it without
    /// one, it announces the copy of the model's version.
    fn fetch_copy(&mut self, now: Nanos, node: u32) {
        let since = *self.fetching.entry(node).or_insert(now);
        if now.saturating_since(since) < COPY_FETCH {
            return;
        }
        let version = MODEL_VERSION;
        let copy = ModelCopy { name: MODEL_NAME.into(), version, sha256: model_sha(version) };
        let inference =
            NodeInference { copies: BTreeSet::from([copy]), ..NodeInference::default() };
        self.model_catalog.announce(NodeId(u64::from(node) + 1), inference);
        self.fetching.remove(&node);
    }

    /// The orders of the versions range `g` waits for on `node`, each with its key in
    /// [`EmbedWorkload::proposed`].
    fn orders_of(&mut self, w: &mut World, node: u32, g: GroupId) -> Vec<(OrderKey, Vec<u8>)> {
        let core = self.engine.core();
        let wall = w.wall_ms(node);
        let now = w.now();
        let rng = &mut w.rng;
        let c = &mut w.nodes[node as usize].cores[core as usize];
        let (Some(cluster), Some(lsm)) = (c.cluster.as_deref(), c.lsm.clone()) else {
            return Vec::new();
        };
        let Some(sm) = cluster.state_machine(g).and_then(as_range) else { return Vec::new() };
        let io = &mut read::Io { disk: &mut c.disk, done: &mut c.lsm_done };
        let gc = sm.gc_threshold();
        let mut out = Vec::new();
        for (index, dims) in INDEXES.into_iter().chain([(SPARSE_INDEX, 0)]) {
            // The node embeds with the copy of the model it has (026 FR-014).
            let model = &Model::new(self.copy_version(node), dims);
            let waiting: BTreeSet<(Hlc, Vec<u8>)> =
                sm.embed_pending(index, usize::MAX).into_iter().map(|(v, d, _)| (v, d)).collect();
            // The versions of the graph index that go to the inference threads as one job.
            let mut to_infer = Vec::new();
            for (version, document, next) in sm.embed_pending(index, BATCH) {
                // The encoder takes its time with some texts: their vectors come after searches
                // at marks past them began. The provider and the inference threads have delays of
                // their own.
                let delay = embed_delay_ms(&document, version);
                let own_delays = matches!(index, PROVIDER_INDEX | GRAPH_INDEX | SPARSE_INDEX);
                if !own_delays && wall < version.physical + delay {
                    continue;
                }
                let Ok(Some(retired)) = sm.derived_bytes_before(index, &document, version) else {
                    continue;
                };
                let Ok(found) = read::read_at(&lsm, io, &document, version) else { continue };
                let text = match found {
                    Some((ts, v)) if ts == version => {
                        Some(String::from_utf8_lossy(&v).into_owned())
                    }
                    // A version the GC collapsed into a later one: no read reaches it.
                    Some(_) if version <= gc => {
                        let header = header_of(index, &document, version, b"");
                        let order = DerivedWrite::no_vector(header, Reason::Replaced, retired);
                        out.push(((g, index, document.clone(), version, 0), order.encode()));
                        continue;
                    }
                    _ => None,
                };
                self.observed.insert((document.clone(), version, text.clone()));
                let header =
                    header_of(index, &document, version, text.as_deref().unwrap_or("").as_bytes());
                let written = text.as_deref().filter(|t| !t.is_empty());
                // A version that puts again the text of the one just before it, whose derived
                // write applied, gets a copy of that one's vectors (026 FR-066,
                // `derived-writes.md`). Not under the GC threshold: there the one before it has its
                // successor under the threshold, and its order is a «no vector» (it was replaced).
                if let Some(t) = written.filter(|_| next == 0 && version > gc) {
                    let before = read::read_at(&lsm, io, &document, just_below(version));
                    let origin = before.ok().flatten().filter(|(from, v)| {
                        v.as_slice() == t.as_bytes()
                            && !waiting.contains(&(*from, document.clone()))
                    });
                    if let Some((from, _)) = origin {
                        let order = DerivedWrite::copy(header, from, retired);
                        out.push(((g, index, document.clone(), version, 0), order.encode()));
                        continue;
                    }
                }
                let passages = match (index, written) {
                    (PROVIDER_INDEX, Some(t)) => {
                        let key = (g, index, document.clone(), version);
                        let windows = self.chunker.windows(t);
                        let texts: Vec<&str> =
                            windows.iter().map(|(s, e)| &t[*s as usize..*e as usize]).collect();
                        let provider_model = &self.models[&PROVIDER_INDEX];
                        match self.provider.poll(&key, &texts, provider_model, now, rng) {
                            provider::Poll::Wait => continue,
                            provider::Poll::Rejected => {
                                let order =
                                    DerivedWrite::no_vector(header, Reason::Rejected, retired);
                                out.push((
                                    (g, index, document.clone(), version, 0),
                                    order.encode(),
                                ));
                                continue;
                            }
                            provider::Poll::Vectors(v) => provider_passages(&windows, v),
                        }
                    }
                    // The sparse field's whole text is one passage of terms (026 FR-095).
                    (SPARSE_INDEX, Some(t)) => {
                        let key = (g, index, document.clone(), version);
                        let Some(results) = self.inference.take(&key) else {
                            if !self.inference.in_flight(&key) {
                                to_infer.push((key, vec![t.to_owned()]));
                            }
                            continue;
                        };
                        let Some(terms) = results.first().and_then(graph::terms) else {
                            // A job without the text's terms goes again.
                            continue;
                        };
                        let end = u32::try_from(t.len()).unwrap_or(u32::MAX);
                        let passage = TermPassage { ordinal: 0, start: 0, end, terms };
                        let order = DerivedWrite {
                            header,
                            first: 0,
                            last: true,
                            retired,
                            content: Content::Terms(vec![passage]),
                        };
                        out.push(((g, index, document.clone(), version, 0), order.encode()));
                        continue;
                    }
                    (GRAPH_INDEX, Some(t)) => {
                        let key = (g, index, document.clone(), version);
                        let windows = self.chunker.windows(t);
                        let Some(results) = self.inference.take(&key) else {
                            if !self.inference.in_flight(&key) {
                                let texts = windows
                                    .iter()
                                    .map(|(s, e)| t[*s as usize..*e as usize].to_owned());
                                to_infer.push((key, texts.collect()));
                            }
                            continue;
                        };
                        let vectors: Option<Vec<Vec<f32>>> =
                            results.iter().map(|r| graph::dense(r).cloned()).collect();
                        match vectors {
                            Some(v) => provider_passages(&windows, v),
                            // The model failed a text: tried again, then «no vector» (FR-069).
                            None if self.inference.text_failed(&key) => None,
                            None => continue,
                        }
                    }
                    _ => self.chunker.passages(model, text.as_deref(), RowSums::detect()),
                };
                let orders = match (written, passages) {
                    (None, _) => vec![DerivedWrite::no_vector(header, Reason::Deleted, retired)],
                    (Some(_), None) => {
                        vec![DerivedWrite::no_vector(header, Reason::EncoderFailed, retired)]
                    }
                    (Some(_), Some(p)) => match cut_version(&header, dims, p, retired) {
                        Ok(orders) => orders,
                        Err(_) => continue,
                    },
                };
                for o in orders.into_iter().filter(|o| next == 0 || o.first >= next) {
                    out.push(((g, index, document.clone(), version, o.first), o.encode()));
                }
            }
            self.inference.submit(node, (g, index), to_infer, now, rng);
        }
        out
    }

    /// A searcher's turn: it starts a search at a leader's mark, or answers the one it has once
    /// every range embedded up to its mark.
    fn search_turn(&mut self, w: &mut World, client: u32) {
        let Some(s) = self.searches.get(&client).cloned() else {
            let Some(g) = self.engine.range_of(&text_doc(0)) else { return };
            let Some(node) = self.hosted_leader(w, g) else { return };
            let local = w.local(node);
            let core = self.engine.core();
            let Some(c) = w.cluster_core(node, core) else { return };
            // The leader's clock now, which the search waits for, or the mark its range closed,
            // which a read at an older cluster time takes.
            let (now, closed) = (c.read_mark(local), c.closed(g).map(|(m, _)| m));
            let Some(mark) = (if w.rng.chance(0.5) { now } else { closed }) else { return };
            // Now and then the search reads at a mark between two committed versions of a
            // document (026 T200), which a replica answers with the first one's vectors.
            let between = w.rng.range(0, BETWEEN_ONE_IN) == 0;
            let mark = match between.then(|| self.between_versions(w)).flatten() {
                Some(m) => m,
                None => mark,
            };
            // The searches go round the indexes, those with a stage of their own first: a run
            // answers a handful of searches, and each index gets its share (026 T351).
            let index = SEARCHED[self.started % SEARCHED.len()];
            self.started += 1;
            let words =
                (0..w.rng.range(1, 3)).map(|_| WORDS[w.rng.range(0, WORDS.len() as u64) as usize]);
            let query = words.collect::<Vec<_>>().join(" ");
            let num_docs = w.rng.range(1, embed::LIMIT as u64 + 1) as usize;
            let search = Search { started: w.now(), index, query, mark, node, num_docs };
            self.searches.insert(client, search);
            return;
        };
        // A range refuses a read below its history (007 FR-019): the search ends with that error.
        if s.mark < history_floor(w, self.engine.core()) {
            self.end_search(client);
            self.expired += 1;
            return;
        }
        if s.index == SPARSE_INDEX {
            self.sparse_turn(w, client, &s);
            return;
        }
        let Some((query, docs, texts)) = self.answer(w, &s) else {
            // Past its `maxTimeMS` the search answers the error of 011 for an indexer that lags
            // (026 FR-042): no range it touches embedded up to its mark in time.
            if w.now().saturating_since(s.started) > MAX_TIME {
                self.end_search(client);
                self.lagging += 1;
            }
            return;
        };
        let held = docs.iter().map(|(k, p)| (k.as_slice(), p.as_slice()));
        let log = SearchLog {
            index: s.index,
            mark: s.mark,
            query: s.query.clone(),
            found: embed::exact_search(&query, held),
            second_pass: None,
        };
        // The searches of the graph index rerank what they found with the cross encoder, on the
        // inference threads of the node that coordinates them (026 T330).
        if s.index == GRAPH_INDEX {
            let alive = |n: u32| w.nodes[n as usize].alive;
            let node = (0..self.nodes).map(|i| (s.node + i) % self.nodes).find(|n| alive(*n));
            let ask =
                rerank::Ask { client, node: node.unwrap_or(s.node), search: &s, texts: &texts };
            let deadline = s.started + MAX_TIME;
            match rerank::step(
                &mut self.inference,
                &ask,
                &log.found,
                deadline,
                (w.now(), &mut w.rng),
            ) {
                rerank::Step::Wait => return,
                rerank::Step::Unavailable => {
                    self.end_search(client);
                    self.unavailable += 1;
                    return;
                }
                rerank::Step::Done(r) => self.reranks.push((s.started, r)),
            }
        }
        self.end_search(client);
        // The same passages through the graphs with a second pass (026 T351).
        for (shape, name) in second_pass::SHAPES {
            let found = second_pass::search(shape, &query, &docs);
            let log = SearchLog { found, second_pass: Some(name), ..log.clone() };
            self.logs.push((s.started, log));
        }
        self.logs.push((s.started, log));
    }

    /// A searcher's turn with search `s` of the sparse index (026 T351): once every document's
    /// range embedded up to its mark the terms and the vectors of the index it fuses with, the
    /// `sparse` operator ranks the versions at the mark with their terms, the vector search ranks
    /// them by their passages, and `$rankFusion` fuses both.
    fn sparse_turn(&mut self, w: &mut World, client: u32, s: &Search) {
        let Some(docs) = self.sparse_answer(w, s) else {
            if w.now().saturating_since(s.started) > MAX_TIME {
                self.end_search(client);
                self.lagging += 1;
            }
            return;
        };
        self.end_search(client);
        let read: Vec<sparse::Read> = docs
            .iter()
            .map(|(k, v, t, terms, _)| (k.clone(), *v, t.clone(), terms.clone()))
            .collect();
        let found = sparse::rank(&read, &s.query);
        let vector = match self.models[&FUSED_INDEX].embed(&s.query, RowSums::detect()) {
            Some(q) => {
                embed::exact_search(&q, docs.iter().map(|d| (d.0.as_slice(), d.4.as_slice())))
            }
            None => Vec::new(),
        };
        let fused = sparse::fuse(&s.query, &found, &vector);
        let log = SparseLog { mark: s.mark, query: s.query.clone(), found, vector, fused };
        self.sparse_logs.push((s.started, log));
    }

    /// Each document's version at the mark of search `s` with its text, its terms and its passages
    /// of [`FUSED_INDEX`], once a replica of its range embedded both indexes up to the mark.
    fn sparse_answer(&mut self, w: &mut World, s: &Search) -> Option<Vec<SparseHit>> {
        let mut out = Vec::new();
        for key in text_docs() {
            let g = self.engine.range_of(&key)?;
            let found =
                (0..w.nodes.len() as u32).find_map(|n| self.read_sparse(w, (n, g), s, &key))?;
            out.extend(found);
        }
        Some(out)
    }

    /// Document `key`'s version at the mark of search `s` on replica `(node, g)`, as
    /// [`EmbedWorkload::read_one`] reads it, with its terms and its passages of [`FUSED_INDEX`].
    fn read_sparse(
        &mut self,
        w: &mut World,
        (node, g): (u32, GroupId),
        s: &Search,
        key: &[u8],
    ) -> Option<Option<SparseHit>> {
        let core = self.engine.core();
        let n = &mut w.nodes[node as usize];
        let c = n.alive.then_some(&mut n.cores[core as usize])?;
        let (Some(cluster), Some(lsm)) = (c.cluster.as_deref(), c.lsm.clone()) else { return None };
        // A replica waiting for a snapshot's data serves nothing (D-067).
        if cluster.awaited_snapshot(g).is_some() {
            return None;
        }
        let (closed, at) = cluster.closed(g)?;
        let sm = cluster.state_machine(g).and_then(as_range)?;
        let (start, end) = sm.bounds();
        let inside = start <= key && (end.is_empty() || key < end);
        let applied = teseladb_multiraft::StateMachine::applied_index(sm) >= at;
        let reached = |index| {
            let waiting = sm.embed_pending(index, usize::MAX);
            embedded_reached(waiting.first().map(|(v, _, _)| *v), s.mark)
        };
        if !inside || !applied || closed < s.mark || !reached(SPARSE_INDEX) || !reached(FUSED_INDEX)
        {
            return None;
        }
        let io = &mut read::Io { disk: &mut c.disk, done: &mut c.lsm_done };
        let Some((ts, value)) = read::read_at(&lsm, io, key, s.mark).ok()? else {
            return Some(None);
        };
        let text = String::from_utf8_lossy(&value).into_owned();
        let stored = read::terms_at(sm, &lsm, io, (SPARSE_INDEX, key, ts)).ok()??;
        let terms = stored?.into_iter().next().map(|p| p.terms).unwrap_or_default();
        let passages = read::passages_at(sm, &lsm, io, (FUSED_INDEX, key, ts)).ok()???;
        Some(Some((key.to_vec(), ts, text, terms, passages)))
    }

    /// A mark just below a committed version of a document that replaced another one answered
    /// before it: a search there reads the replaced version. Drawn among the answered writes.
    fn between_versions(&self, w: &mut World) -> Option<Hlc> {
        let floor = history_floor(w, self.engine.core());
        let pairs: Vec<Hlc> = self
            .acked
            .iter()
            .filter(|b| just_below(b.ts) >= floor)
            .filter(|b| self.acked.iter().any(|a| a.key == b.key && a.ts < b.ts))
            .map(|b| b.ts)
            .collect();
        let at = *pairs.get(w.rng.range(0, pairs.len().max(1) as u64) as usize)?;
        Some(just_below(at))
    }

    /// Searcher `client`'s search ends: its `$rerank` job, if any, goes too.
    fn end_search(&mut self, client: u32) {
        self.searches.remove(&client);
        self.inference.drop_rerank(client);
    }

    /// The query's vector of search `s`, the passages of each document at its mark and its text
    /// there, once every document's range embedded up to its mark at its leader. The graph index
    /// embeds the query with the code's encoder, as a node does.
    fn answer(&mut self, w: &mut World, s: &Search) -> Option<(Vec<f32>, Vec<Hit>, Texts)> {
        let query = match s.index {
            GRAPH_INDEX => {
                let out = graph::Models::get().embed(&[&s.query], Role::Query);
                graph::dense(out.first()?)?.clone()
            }
            _ => self.models[&s.index].embed(&s.query, RowSums::detect())?,
        };
        let mut docs: Vec<(Vec<u8>, Vec<Passage>)> = Vec::new();
        let mut texts = Texts::new();
        for key in text_docs() {
            let g = self.engine.range_of(&key)?;
            let found =
                (0..w.nodes.len() as u32).find_map(|n| self.read_one(w, (n, g), s, &key))?;
            if let Some((passages, text)) = found {
                texts.insert(key.clone(), text);
                docs.push((key, passages));
            }
        }
        Some((query, docs, texts))
    }

    /// The passages of document `key`'s version at the mark of search `s` on replica `(node, g)`:
    /// `None` when that replica cannot answer yet; `Some(None)` when the document has no version
    /// there. The replica answers once it heard a closed mark at or above the search's and applied
    /// up to its entry (007 FR-012: no write at or below it comes after), and its embedding mark
    /// reached the search's.
    fn read_one(
        &mut self,
        w: &mut World,
        (node, g): (u32, GroupId),
        s: &Search,
        key: &[u8],
    ) -> Option<Option<(Vec<Passage>, String)>> {
        let core = self.engine.core();
        let n = &mut w.nodes[node as usize];
        let c = n.alive.then_some(&mut n.cores[core as usize])?;
        let (Some(cluster), Some(lsm)) = (c.cluster.as_deref(), c.lsm.clone()) else { return None };
        // A replica waiting for a snapshot's data serves nothing (D-067).
        if cluster.awaited_snapshot(g).is_some() {
            return None;
        }
        let (closed, at) = cluster.closed(g)?;
        let sm = cluster.state_machine(g).and_then(as_range)?;
        let (start, end) = sm.bounds();
        let inside = start <= key && (end.is_empty() || key < end);
        let applied = teseladb_multiraft::StateMachine::applied_index(sm) >= at;
        let waiting = sm.embed_pending(s.index, usize::MAX);
        let oldest = waiting.first().map(|(v, _, _)| *v);
        if !inside || !applied || closed < s.mark || !embedded_reached(oldest, s.mark) {
            return None;
        }
        let io = &mut read::Io { disk: &mut c.disk, done: &mut c.lsm_done };
        let Some((ts, value)) = read::read_at(&lsm, io, key, s.mark).ok()? else {
            return Some(None);
        };
        let text = String::from_utf8_lossy(&value).into_owned();
        // Level 1: the indexer embeds the version it reads with the static model, cut by the
        // index's chunking, and waits for no derived write (026 FR-025).
        if s.index == LEVEL1_INDEX.0 {
            let model = &self.models[&s.index];
            let passages = self.chunker.passages(model, Some(&text), RowSums::detect());
            return Some(Some((passages.unwrap_or_default(), text)));
        }
        // A version still waiting for its vectors: the index keeps the one it linked before, as
        // the vector indexer does (026 FR-068).
        if waiting.iter().any(|(v, d, _)| *v == ts && d == key) {
            let linked = self.held.range(
                (s.index, key.to_vec(), Hlc { physical: 0, logical: 0 })
                    ..(s.index, key.to_vec(), ts),
            );
            return Some(linked.last().map(|(_, p)| (p.clone(), text)));
        }
        let id = (s.index, key.to_vec(), ts);
        let passages = match self.held.get(&id) {
            Some(p) => p.clone(),
            None => read::passages_at(sm, &lsm, io, (s.index, key, ts)).ok()???,
        };
        self.held.entry(id).or_insert_with(|| passages.clone());
        Some(Some((passages, text)))
    }

    /// The `embed` checker over every replica now; the first violation goes to the world.
    fn sample(&mut self, w: &mut World) -> Result<(), Violation> {
        let indexes: Vec<u64> = INDEXES.iter().map(|(i, _)| *i).collect();
        // The committed versions: the writes answered and the versions the leader read.
        let committed: Vec<(Vec<u8>, Hlc)> = self
            .acked
            .iter()
            .map(|a| (a.key.clone(), a.ts))
            .chain(self.observed.iter().map(|(k, ts, _)| (k.clone(), *ts)))
            .collect();
        let docs = text_docs();
        let views = read::replica_views(w, self.engine.core(), &indexes, (&docs, &committed))
            .map_err(|e| Violation::safety(embed::NAME, e))?;
        views.iter().try_for_each(|v| embed::check_replica(&self.models[&v.index], v))?;
        let sparse = read::sparse_views(w, self.engine.core(), SPARSE_INDEX, (&docs, &committed))
            .map_err(|e| Violation::safety(embed::NAME, e))?;
        sparse.iter().try_for_each(embed::sparse::check_sparse_replica)?;
        // What the replicas stored, the oracle's by now, is what the searches' indexer links.
        for v in &views {
            for s in &v.stored {
                if let Some(p) = &s.passages {
                    self.held
                        .entry((v.index, s.document.clone(), s.version))
                        .or_insert_with(|| p.clone());
                }
            }
        }
        Ok(())
    }

    /// Hands the answers the hosts gave to who waits for them.
    fn drain(&mut self, w: &mut World) {
        let _ = w;
        while !self.engine.foreign.is_empty() {
            for (node, req, r) in std::mem::take(&mut self.engine.foreign) {
                match self.pending.remove(&(node, req)) {
                    Some(Asker::Writer(client)) => self.write_done(client, r),
                    Some(Asker::Order) if matches!(r, Ok(Reply::Fenced { .. })) => {
                        self.applied += 1
                    }
                    Some(Asker::Order) | None => {}
                }
            }
        }
    }

    /// The `embed` checker over the searches: the committed versions are the writes answered and
    /// the versions the embedding leader read; a search that began after a write without an answer
    /// is left out.
    fn check_searches(&self) -> Result<(), Violation> {
        let mut writes = self.acked.clone();
        for (key, ts, text) in &self.observed {
            let w = Write { key: key.clone(), ts: *ts, text: text.clone() };
            if !writes.contains(&w) {
                writes.push(w);
            }
        }
        let seen = |op: &Op| {
            let id = format!("w{} ", op.id);
            op.text.is_some()
                && self.observed.iter().any(|(k, _, t)| {
                    *k == op.key && t.as_deref().is_some_and(|t| t.starts_with(&id))
                })
        };
        let open: Vec<&Op> =
            self.unresolved.iter().chain(self.ops.values()).filter(|op| !seen(op)).collect();
        let first_open = open.iter().map(|op| op.invoke).min();
        let before_open = |started: &Nanos| first_open.is_none_or(|t| *started < t);
        let logs: Vec<SearchLog> =
            self.logs.iter().filter(|(s, _)| before_open(s)).map(|(_, l)| l.clone()).collect();
        let reranks: Vec<RerankLog> =
            self.reranks.iter().filter(|(s, _)| before_open(s)).map(|(_, l)| l.clone()).collect();
        embed::graph::check_reranks(&writes, &reranks)?;
        let sparse: Vec<SparseLog> = self
            .sparse_logs
            .iter()
            .filter(|(s, _)| before_open(s))
            .map(|(_, l)| l.clone())
            .collect();
        // The vector search beside each sparse one: the oracle's top-k of the index it fuses with.
        let model = &self.models[&FUSED_INDEX];
        let vector = |log: &SparseLog| {
            let Some(q) = model.oracle(&log.query) else { return Vec::new() };
            let held: Vec<(&[u8], Vec<Passage>)> = embed::visible_at(&writes, log.mark)
                .into_iter()
                .map(|(k, t)| (k, embed::expected_passages(model, Some(t))))
                .collect();
            embed::exact_search(&q, held.iter().map(|(k, p)| (*k, p.as_slice())))
        };
        embed::sparse::check_sparse_searches(&writes, &sparse, vector)?;
        // A run shorter than a search's wait answers none, and a search whose ranges did not
        // embed up to its mark within its `maxTimeMS` answers the error of 011: every search
        // answered, with nothing to judge.
        if logs.is_empty() {
            return Ok(());
        }
        embed::check_searches(&self.models, &writes, &logs)
    }
}

/// The highest GC threshold of the open replicas of `core`: below it some range refuses a read.
fn history_floor(w: &World, core: u16) -> Hlc {
    let zero = Hlc { physical: 0, logical: 0 };
    let replicas = w.nodes.iter().filter(|n| n.alive).filter_map(|n| {
        let cluster = n.cores[core as usize].cluster.as_deref()?;
        let sms = cluster.group_ids().into_iter().filter_map(|g| cluster.state_machine(g));
        sms.filter_map(as_range).map(RangeSm::gc_threshold).max()
    });
    replicas.max().unwrap_or(zero)
}

/// The mark just below `t` (a committed version is never at mark zero).
fn just_below(t: Hlc) -> Hlc {
    match (t.physical, t.logical) {
        (p, 0) => Hlc { physical: p.saturating_sub(1), logical: u32::MAX },
        (p, l) => Hlc { physical: p, logical: l - 1 },
    }
}

/// How long the encoder takes with `version` of `document`: none for most versions, up to
/// [`MAX_EMBED_DELAY_MS`] for one in eight.
fn embed_delay_ms(document: &[u8], version: Hlc) -> u64 {
    let h = document.iter().fold(version.physical ^ u64::from(version.logical), |h, b| {
        h.wrapping_mul(0x100_0000_01b3) ^ u64::from(*b)
    });
    if h % 8 == 0 { (h >> 8) % MAX_EMBED_DELAY_MS } else { 0 }
}

/// The passages of `windows` with the provider's vectors, one per window; `None` when a window
/// has no vector (a text without a word of the model).
fn provider_passages(windows: &[(u32, u32)], vectors: Vec<Vec<f32>>) -> Option<Vec<Passage>> {
    windows
        .iter()
        .zip(vectors)
        .enumerate()
        .map(|(i, ((start, end), vector))| {
            (!vector.is_empty()).then_some(Passage {
                ordinal: i as u32,
                start: *start,
                end: *end,
                vector,
            })
        })
        .collect()
}

/// The SHA-256 of the file of the model's `version`.
fn model_sha(version: u32) -> [u8; 32] {
    teseladb_embed::derived::digest(&version.to_be_bytes())
}

/// The catalog of models of `nodes` nodes: the indexes' model, loaded and ready, whose copy every
/// node announced at its version but the last node, which holds another version of it until it
/// takes the right one (026 FR-014).
fn model_catalog(nodes: u32) -> EmbeddingModels {
    let sha = model_sha;
    let entry = ModelEntry {
        name: MODEL_NAME.into(),
        version: MODEL_VERSION,
        level: ModelLevel::Encoder,
        kind: ModelKind::Embedding,
        executor: "static".into(),
        architecture: Vec::new(),
        sha256: sha(MODEL_VERSION),
        dimensions: 8,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: 0,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: String::new(),
        origin: String::new(),
        source: ModelSource::Custom,
        state: ModelState::Ready,
        pinned_by: BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    };
    let mut m = EmbeddingModels::default();
    m.models.insert(entry.key(), entry);
    for n in 0..nodes {
        let version = if n + 1 == nodes { MODEL_VERSION + 1 } else { MODEL_VERSION };
        let copy = ModelCopy { name: MODEL_NAME.into(), version, sha256: sha(version) };
        let inference =
            NodeInference { copies: BTreeSet::from([copy]), ..NodeInference::default() };
        m.announce(NodeId(u64::from(n) + 1), inference);
    }
    m
}

/// The header of an order of `index` for `version` of `document`, whose embedded value is `value`.
fn header_of(index: u64, document: &[u8], version: Hlc, value: &[u8]) -> Header {
    Header {
        index,
        definition: DEFINITION,
        document: document.to_vec(),
        version,
        digest: digest(value),
    }
}

impl Workload for EmbedWorkload {
    fn name(&self) -> &'static str {
        PROFILE.name
    }

    fn cluster(&self) -> bool {
        true
    }

    fn start(&mut self, w: &mut World) {
        w.embed_catalog = Some(self.catalog.clone());
        w.embed_indexes = INDEXES.iter().map(|(i, _)| *i).chain([SPARSE_INDEX]).collect();
        self.provider = provider::Provider::new(w.provider_faults);
        self.inference = inference::Inference::new(w.inference_faults);
        self.engine.start(w);
        for client in FIRST_WRITER..=SAMPLER {
            MultiRangeWorkload::next_turn(w, client);
        }
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        match client {
            c if c < CLIENTS => self.engine.on_client(w, c),
            c if c < FIRST_SEARCHER => self.write_turn(w, c),
            c if c < EMBEDDER => self.search_turn(w, c),
            EMBEDDER => self.embed_turn(w),
            _ => {
                if let Err(v) = self.sample(w) {
                    w.violation.get_or_insert(v);
                }
            }
        }
        if client >= CLIENTS {
            MultiRangeWorkload::next_turn(w, client);
        }
        self.drain(w);
    }

    fn on_completions(&mut self, w: &mut World, node: u32, core: u16, c: Completions) {
        self.engine.on_completions(w, node, core, c);
        self.drain(w);
    }

    fn on_crash(&mut self, w: &mut World, node: u32) {
        self.engine.on_crash(w, node);
        self.inference.crash(node);
        self.drain(w);
        let lost: Vec<Asker> =
            self.pending.iter().filter(|((n, _), _)| *n == node).map(|(_, a)| *a).collect();
        self.pending.retain(|(n, _), _| *n != node);
        for asker in lost {
            if let Asker::Writer(client) = asker {
                self.write_done(client, Err(RangeError::Unavailable));
            }
        }
    }

    fn on_restart(&mut self, w: &mut World, node: u32) -> Result<(), Violation> {
        self.engine.on_restart(w, node)
    }

    fn on_heal(&mut self, w: &mut World) {
        self.engine.on_heal(w);
    }

    fn history(&self) -> Option<&History> {
        self.engine.history()
    }

    fn finish(&mut self, w: &mut World) -> Result<(), Violation> {
        self.engine.finish(w)?;
        self.sample(w)?;
        if self.applied == 0 {
            return Err(Violation::liveness(embed::NAME, "no derived write applied"));
        }
        // Without faults the inference threads never fail: the graph index answers searches and
        // reranks what they found (026 T330). A run shorter than what the index takes to be there owes none.
        let owed = w.now() >= FIRST_ANSWERS && w.inference_faults.failed == 0.0;
        if owed && self.reranks.is_empty() {
            return Err(Violation::liveness(embed::NAME, "no $rerank answered"));
        }
        // And the sparse index answers searches with their fusion (026 T351).
        if owed && self.sparse_logs.is_empty() {
            return Err(Violation::liveness(embed::NAME, "no sparse search answered"));
        }
        self.check_searches()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_names_the_indexes_with_derived_writes_for_the_collections_documents_only() {
        let c = Catalog::new();
        let mut out = Vec::new();
        c.indexes_of(&text_doc(3), &mut out);
        // Levels 2 (the static, the graph and the sparse model) and 3 have derived writes; level 1
        // (index 2) has none.
        assert_eq!(out, vec![1, PROVIDER_INDEX, GRAPH_INDEX, SPARSE_INDEX]);
        out.clear();
        c.indexes_of(&crate::workloads::multirange::doc(3), &mut out);
        c.embeds(&[1, 12 + 16 * DOCS as u8], 1, b"", &mut out);
        assert!(out.is_empty());
        let level3 = Some(IndexShape { definition: DEFINITION, dims: 6 });
        assert_eq!(c.shape(PROVIDER_INDEX), level3);
        assert_eq!(c.shape(LEVEL1_INDEX.0), None);
        assert_eq!(c.shape(9), None);
    }

    /// Seed 1 with a slow encoder: the last node held another version of the model and never took
    /// the right one, so with another node lost no range had a leader that could embed. A node
    /// without the copy takes it from the system collection (026 FR-014).
    #[test]
    fn a_node_without_the_models_copy_takes_it_after_a_while() {
        let mut wl = EmbedWorkload::new(3, 1);
        let last = NodeId(3);
        assert!(!wl.model_catalog.holds_ready_copies(last));
        assert_eq!(wl.copy_version(2), MODEL_VERSION + 1);
        let start = Nanos::from_millis(500);
        wl.fetch_copy(start, 2);
        assert!(!wl.model_catalog.holds_ready_copies(last), "the copy takes its time");
        wl.fetch_copy(start + COPY_FETCH, 2);
        assert!(wl.model_catalog.holds_ready_copies(last));
        assert_eq!(wl.copy_version(2), MODEL_VERSION, "it embeds with the right version");
    }

    #[test]
    fn the_leaders_passages_are_the_oracles() {
        let m = Model::new(MODEL_VERSION, 8);
        let leader = chunks::LeaderChunker::new();
        let passages = |t: &str| leader.passages(&m, Some(t), RowSums::detect());
        let p = passages("w1 rio lago").expect("a vector");
        assert_eq!(p, embed::expected_passages(&m, Some("w1 rio lago")));
        assert_eq!(passages("w2"), None);
        // Texts of one, two and three passages, cut where the oracle cuts them on its own.
        for n in [15, 16, 17, 28, 29, 40] {
            let words: Vec<&str> = (0..n).map(|i| WORDS[(i * 7) % WORDS.len()]).collect();
            let text = format!("w9 {}", words.join(" "));
            let p = passages(&text).expect("vectors");
            assert_eq!(p, embed::expected_passages(&m, Some(&text)), "{n} words");
        }
        let at = |p| Hlc { physical: p, logical: 0 };
        assert!(embedded_reached(Some(at(4)), at(3)) && embedded_reached(None, at(3)));
        assert!(!embedded_reached(Some(at(3)), at(3)));
    }
}
