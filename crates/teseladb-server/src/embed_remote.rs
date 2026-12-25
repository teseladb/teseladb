//! Embedding on another node (026 FR-083, FR-085, 007 `peer-frames.md` 0x5F): a leader or a coordinator that runs
//! no inference threads, or does not hold the model prepared, sends the texts to a node tagged `workload=inference`
//! and keeps proposing the vectors itself.
//!
//! - [`pack`] puts in each request the texts that fit in a frame of 4 MiB and whose vectors fit in the answer; a text
//!   that does not fit alone is embedded on the leader's own threads.
//! - [`embed_on`] asks the nodes the least loaded first (the requests this node has open with each, [`Calls`]); a node
//!   that refuses (it lacks the model, or its threads are busy) gives way at once to the next, and one that does not
//!   answer within its time, or whose link drops, gives way to the next and is asked after the others for a while
//!   ([`ASIDE`]) or until it answers; with no node left, the leader's own threads embed the texts, and without them the
//!   texts stay pending in their queue (the error of those threads).
//! - [`serve_with`] is the side of the node that receives a request: the job runs on its inference pool and answers
//!   from the inference thread through a core of the node, so no reactor blocks and none runs the model.
//! - [`publish`] keeps the nodes a request may go to, from Group 0 ([`crate::node_versions::inference_view`]): tagged
//!   `workload=inference`, with inference threads, the model `READY` on them, and protocol 11 recorded, so a cluster of
//!   mixed versions never sends a frame 0x5F to a node that does not read it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use teseladb_embed::encoder::input::Role;
use teseladb_embed::encoder::job::{Embedding, TextOutput};
use teseladb_infer::exec::Cancellation;
use teseladb_io::engine::wait::Waiter;
use teseladb_io::engine::{CoreInput, CoreSender};
use teseladb_io::peer::{
    InferFrame, InferMode, InferRefusal, InferReply, InferRequest, InferResponse, InferText,
    MAX_INFER_FRAME_LEN, PeerMsg, RESPONSE_BOUND, request_bound, request_text_bound,
    response_text_bound,
};
use teseladb_types::NodeId;

use crate::embed_infer::{InferAsk, InferError, Until};
use crate::inference_pool::{self, QueueKind, Submission};
use crate::logic::NodeMsg;
use crate::statement_watch::{Waited, notified};

/// How long a leader waits for one node before it turns to the next.
const REMOTE_WAIT: Duration = Duration::from_secs(10);
/// How long a node that did not answer, or whose link dropped, is asked after the others.
const ASIDE: Duration = Duration::from_secs(30);
/// How long a node that serves a request gives its job.
const SERVE_WAIT: Duration = Duration::from_secs(30);
/// The dimensions packing assumes for a model whose dimensions it does not know.
const FALLBACK_DIMS: u32 = 4096;
/// The reason of a text a sparse model embeds, which gives no dense vector.
const SPARSE: &str = "a sparse model gives no dense vector";
/// The reason of a text a cross encoder scored: it gives a score, not a vector.
const SCORE: &str = "a cross encoder gives no dense vector";

/// How the texts of a batch go: the indexes of each request, and those of the texts embedded on the leader.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Packing {
    /// The texts of each request, in order.
    pub requests: Vec<Vec<usize>>,
    /// The texts that do not fit a request alone.
    pub alone: Vec<usize>,
}

/// The requests of `texts` with model `model` and vectors of `dimensions`: each request and its fullest answer fit in
/// [`MAX_INFER_FRAME_LEN`] with their header.
#[must_use]
pub fn pack(texts: &[String], model: &str, dimensions: u32) -> Packing {
    let fixed = request_bound(model);
    let per_answer = response_text_bound(dimensions);
    let mut packing = Packing::default();
    let mut current = Vec::new();
    let (mut asked, mut answered) = (fixed, RESPONSE_BOUND);
    for (i, text) in texts.iter().enumerate() {
        let adds = request_text_bound(text);
        if fixed + adds > MAX_INFER_FRAME_LEN || RESPONSE_BOUND + per_answer > MAX_INFER_FRAME_LEN {
            packing.alone.push(i);
            continue;
        }
        if asked + adds > MAX_INFER_FRAME_LEN || answered + per_answer > MAX_INFER_FRAME_LEN {
            packing.requests.push(std::mem::take(&mut current));
            (asked, answered) = (fixed, RESPONSE_BOUND);
        }
        current.push(i);
        asked += adds;
        answered += per_answer;
    }
    if !current.is_empty() {
        packing.requests.push(current);
    }
    packing
}

/// The core that sends the frames of the caller: that of its shard, or core 0 from an inference thread, which is no
/// shard.
fn sending_core() -> u32 {
    teseladb_io::engine::wait::this_shard().unwrap_or(0)
}

/// One open request: whom it asks, where its answer lands and whom it wakes.
struct Call {
    node: NodeId,
    /// The core whose link its frame leaves by.
    core: u32,
    waiter: Waiter,
    reply: Mutex<Option<InferReply>>,
}

/// The requests this node has open with other nodes, by number.
#[derive(Default)]
pub struct Calls {
    next: AtomicU64,
    open: Mutex<HashMap<u64, Arc<Call>>>,
    /// The nodes asked after the others, and until when.
    aside: Mutex<HashMap<NodeId, Instant>>,
}

impl Calls {
    fn open(&self, node: NodeId) -> (u64, Arc<Call>) {
        let req = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let call = Arc::new(Call {
            node,
            core: sending_core(),
            waiter: Waiter::default(),
            reply: Mutex::default(),
        });
        self.table().insert(req, Arc::clone(&call));
        (req, call)
    }

    fn close(&self, req: u64) {
        self.table().remove(&req);
    }

    fn table(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<Call>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The requests open with `node`: its load as this node sees it.
    #[must_use]
    pub fn in_flight(&self, node: NodeId) -> usize {
        self.table().values().filter(|call| call.node == node).count()
    }

    fn set_aside(&self) -> std::sync::MutexGuard<'_, HashMap<NodeId, Instant>> {
        self.aside.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Node `node` did not answer: it is asked after the others for a while.
    fn silent(&self, node: NodeId) {
        self.set_aside().insert(node, Instant::now() + ASIDE);
    }

    fn is_aside(&self, node: NodeId) -> bool {
        self.set_aside().get(&node).is_some_and(|until| Instant::now() < *until)
    }

    /// Puts `nodes` in the order they are asked: those set aside last, and the least loaded first.
    fn arrange(&self, nodes: &mut [NodeId]) {
        nodes.sort_by_cached_key(|n| (self.is_aside(*n), self.in_flight(*n)));
    }

    /// The link of core `core` to `node` dropped: what the core asked it gets no answer, and turns to another node now.
    pub fn lost(&self, node: NodeId, core: u32) {
        self.silent(node);
        for call in self.table().values().filter(|c| c.node == node && c.core == core) {
            call.waiter.notify();
        }
    }

    /// Takes the answer `r` of node `from`, which is no longer set aside: the request that waits for it wakes. An answer
    /// to a request no longer open (it came after its time) wakes nobody.
    pub fn deliver(&self, from: NodeId, r: InferResponse) {
        self.set_aside().remove(&from);
        let call = self.table().get(&r.req).map(Arc::clone);
        if let Some(call) = call {
            *call.reply.lock().unwrap_or_else(PoisonError::into_inner) = Some(r.reply);
            call.waiter.notify();
        }
    }
}

/// What sends a frame to another node.
pub trait Link: Sync {
    /// Sends `frame` to `to`; whether it left.
    fn send(&self, to: NodeId, frame: InferFrame) -> bool;
}

/// The nodes a batch may go to and how long each is waited for.
pub struct Remote<'a> {
    /// The open requests.
    pub calls: &'a Calls,
    /// The link to the other nodes.
    pub link: &'a dyn Link,
    /// The nodes that serve the model, in their order of preference when their loads tie.
    pub nodes: &'a [NodeId],
    /// The model's version.
    pub version: u32,
    /// How long one node is waited for.
    pub per_node: Duration,
}

/// The leader's own inference threads.
pub type Local<'a> = dyn Fn(Vec<String>) -> Result<Vec<TextOutput>, InferError> + 'a;

/// The vectors of `texts` with the model of `ask`, from the nodes of `remote` and, for what they do not embed, from
/// `local`.
///
/// # Errors
///
/// The error of `local` when the texts it was left fail there, and [`InferError::Ended`] when the statement that waits
/// does not go on.
pub fn embed_on(
    remote: &Remote<'_>,
    ask: &InferAsk<'_>,
    texts: Vec<String>,
    local: &Local<'_>,
) -> Result<Vec<TextOutput>, InferError> {
    let dims =
        ask.dimensions.or_else(|| model_of(&ask.sha256).map(|m| m.1)).unwrap_or(FALLBACK_DIMS);
    let packing = pack(&texts, ask.model, dims);
    let mut out: Vec<Option<TextOutput>> = vec![None; texts.len()];
    if !packing.alone.is_empty() {
        let mine = packing.alone.iter().map(|i| texts[*i].clone()).collect();
        fill(&mut out, &packing.alone, local(mine)?)?;
    }
    for indexes in &packing.requests {
        let part: Vec<String> = indexes.iter().map(|i| texts[*i].clone()).collect();
        let got = match ask_nodes(remote, ask, &part)? {
            Some(got) => got,
            None => local(part)?,
        };
        fill(&mut out, indexes, got)?;
    }
    out.into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| InferError::Job("a text of the batch was left without an answer".to_owned()))
}

/// Puts `got`, the outputs of the texts at `indexes`, in their places.
fn fill(
    out: &mut [Option<TextOutput>],
    indexes: &[usize],
    got: Vec<TextOutput>,
) -> Result<(), InferError> {
    if got.len() != indexes.len() {
        return Err(InferError::Job(format!("{} outputs for {} texts", got.len(), indexes.len())));
    }
    for (i, o) in indexes.iter().zip(got) {
        out[*i] = Some(o);
    }
    Ok(())
}

/// The outputs of `part` from the first node that embeds them, in the order of [`Calls::arrange`]; `None` when none did.
fn ask_nodes(
    remote: &Remote<'_>,
    ask: &InferAsk<'_>,
    part: &[String],
) -> Result<Option<Vec<TextOutput>>, InferError> {
    let mut order = remote.nodes.to_vec();
    remote.calls.arrange(&mut order);
    for node in order {
        let now = Instant::now();
        if now >= ask.deadline {
            return Ok(None);
        }
        let (req, call) = remote.calls.open(node);
        let request = InferRequest {
            req,
            model: ask.model.to_owned(),
            version: remote.version,
            sha256: ask.sha256,
            mode: match ask.role {
                Role::Query => InferMode::Query,
                Role::Document => InferMode::Document,
            },
            dimensions: ask.dimensions.unwrap_or(0),
            texts: part.to_vec(),
        };
        if !remote.link.send(node, InferFrame::Request(request)) {
            remote.calls.close(req);
            continue;
        }
        let until = (now + remote.per_node).min(ask.deadline);
        let waited = notified(ask.watch, &call.waiter, Some(until));
        remote.calls.close(req);
        match waited {
            Waited::Came(()) => {}
            Waited::Late => remote.calls.silent(node),
            Waited::Ended => return Err(InferError::Ended),
        }
        let reply = call.reply.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(InferReply::Texts(texts)) = reply
            && let Some(outputs) = outputs(texts, part.len())
        {
            return Ok(Some(outputs));
        }
    }
    Ok(None)
}

/// The outputs of an answer to `n` texts: each index once; `None` for an answer that does not say each text.
fn outputs(texts: Vec<InferText>, n: usize) -> Option<Vec<TextOutput>> {
    let mut out: Vec<Option<TextOutput>> = vec![None; n];
    for t in texts {
        let slot = out.get_mut(t.index as usize)?;
        if slot.is_some() {
            return None;
        }
        *slot = Some(TextOutput {
            result: t.result.map(Embedding::Dense),
            tokens: t.tokens as usize,
            truncated: t.truncated,
        });
    }
    out.into_iter().collect()
}

/// A job of another node's request, which no waiter abandons: its deadline stops it.
struct Never;

impl Cancellation for Never {
    fn cancelled(&self) -> bool {
        false
    }
}

/// What answers a request.
pub type Reply = Arc<dyn Fn(InferResponse) + Send + Sync>;

fn refused(req: u64, why: InferRefusal) -> InferResponse {
    InferResponse { req, reply: InferReply::Refused(why) }
}

/// Serves `req`, a request of another node, on this node's inference threads, and answers it with `reply`: at once
/// with a refusal when this node does not hold the model prepared or runs no inference threads or their queue is full,
/// otherwise from the inference thread that ran the job.
pub fn serve_with(req: InferRequest, reply: Reply) {
    let Some(prepared) = crate::embed_prepare::prepared(&req.sha256) else {
        reply(refused(req.req, InferRefusal::NoModel));
        return;
    };
    let Some(pool) = inference_pool::node_pool() else {
        reply(refused(req.req, InferRefusal::Busy));
        return;
    };
    let (number, model) = (req.req, req.model.clone());
    let (queue, role) = match req.mode {
        InferMode::Query => (QueueKind::Query, Role::Query),
        InferMode::Document => (QueueKind::Indexing, Role::Document),
    };
    let dimensions = (req.dimensions != 0).then_some(req.dimensions);
    let deadline = Instant::now() + SERVE_WAIT;
    let answer = Arc::clone(&reply);
    let job: inference_pool::InferJob = Box::new(move |run| {
        let (outcome, failure) = crate::embed_infer::run_texts(
            &prepared,
            run,
            &req.texts,
            role,
            dimensions,
            &Until(deadline),
            &Never,
        );
        answer(response(req.req, outcome));
        failure.map_or(Ok(()), Err)
    });
    // The texts of another node's request take turns under the tenant of the cluster's own work.
    if pool.submit(Submission { queue, tenant: 0, model, job }).is_err() {
        reply(refused(number, InferRefusal::Busy));
    }
}

/// The answer of a job: each text's vector or reason, or the refusal of a job that failed whole (its deadline, the
/// dimensions), so the leader turns to another node or to its own threads.
fn response(req: u64, outcome: Result<Vec<TextOutput>, String>) -> InferResponse {
    let Ok(outputs) = outcome else { return refused(req, InferRefusal::Busy) };
    let texts = outputs
        .into_iter()
        .enumerate()
        .map(|(i, o)| InferText {
            index: u32::try_from(i).unwrap_or(u32::MAX),
            tokens: u32::try_from(o.tokens).unwrap_or(u32::MAX),
            truncated: o.truncated,
            result: match o.result {
                Ok(Embedding::Dense(v)) => Ok(v),
                Ok(Embedding::Sparse(_)) => Err(SPARSE.to_owned()),
                Ok(Embedding::Score(_)) => Err(SCORE.to_owned()),
                Err(why) => Err(why),
            },
        })
        .collect();
    InferResponse { req, reply: InferReply::Texts(texts) }
}

/// The nodes a request may go to, from Group 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InferenceView {
    /// Each node and the SHA-256 of the models it serves.
    pub nodes: Vec<(NodeId, BTreeSet<[u8; 32]>)>,
    /// The version and dimensions of each `READY` model, by SHA-256.
    pub models: BTreeMap<[u8; 32], (u32, u32)>,
}

static VIEW: Mutex<Option<Arc<InferenceView>>> = Mutex::new(None);
static CALLS: LazyLock<Calls> = LazyLock::new(Calls::default);

/// Keeps `view` as the nodes requests go to.
pub fn publish(view: InferenceView) {
    let mut held = VIEW.lock().unwrap_or_else(PoisonError::into_inner);
    if held.as_deref() != Some(&view) {
        *held = Some(Arc::new(view));
    }
}

fn view() -> Arc<InferenceView> {
    VIEW.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default()
}

/// The version and dimensions of the model of file `sha256`, as the view knows it.
fn model_of(sha256: &[u8; 32]) -> Option<(u32, u32)> {
    view().models.get(sha256).copied()
}

/// The mailboxes of the node's cores, to hand a frame to the one that sends it.
static CORES: LazyLock<Mutex<Vec<CoreSender<NodeMsg>>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// The cores of the node, in core order: the core of each shard sends that shard's frames.
pub fn set_cores(cores: &[CoreSender<NodeMsg>]) {
    *CORES.lock().unwrap_or_else(PoisonError::into_inner) = cores.to_vec();
}

/// Sends `msg` to node `to` through the core of [`sending_core`], which writes it on its connection; whether a core
/// took it.
fn send_peer(to: NodeId, msg: PeerMsg) -> bool {
    let core = sending_core() as usize;
    let cores = CORES.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(sender) = cores.get(core).or_else(|| cores.first()) else {
        return false;
    };
    sender.send(CoreInput::App(NodeMsg::ToPeer(to, msg))).is_ok()
}

/// The link of the node: a frame goes to a core of the node, which writes it on its connection.
struct PeerLink;

impl Link for PeerLink {
    fn send(&self, to: NodeId, frame: InferFrame) -> bool {
        send_peer(to, PeerMsg::Infer(frame))
    }
}

/// The vectors of `texts` with the model of `ask` from the nodes that serve it, then from this node's threads.
///
/// # Errors
///
/// [`InferError`] of this node's threads, when no node embedded the texts.
pub fn embed_elsewhere(
    ask: &InferAsk<'_>,
    texts: Vec<String>,
) -> Result<Vec<TextOutput>, InferError> {
    let local = |t: Vec<String>| crate::embed_infer::embed_here(ask, t);
    let v = view();
    let nodes: Vec<NodeId> = v
        .nodes
        .iter()
        .filter(|(_, models)| models.contains(&ask.sha256))
        .map(|(n, _)| *n)
        .collect();
    if nodes.is_empty() {
        return local(texts);
    }
    let version = v.models.get(&ask.sha256).map_or(0, |m| m.0);
    let remote =
        Remote { calls: &CALLS, link: &PeerLink, nodes: &nodes, version, per_node: REMOTE_WAIT };
    embed_on(&remote, ask, texts, &local)
}

/// Takes `frame` from node `from`: a request runs on this node's inference threads and its answer goes back to
/// `from`; an answer wakes the request that waits for it.
pub fn deliver(from: NodeId, frame: InferFrame) {
    match frame {
        InferFrame::Request(req) => serve_with(
            req,
            Arc::new(move |r| {
                send_peer(from, PeerMsg::Infer(InferFrame::Response(r)));
            }),
        ),
        InferFrame::Response(r) => CALLS.deliver(from, r),
    }
}

/// The link of core `core` of this node to `node` is down.
pub fn unreachable(node: NodeId, core: u16) {
    CALLS.lost(node, u32::from(core));
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
