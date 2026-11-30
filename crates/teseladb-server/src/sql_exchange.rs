//! The exchange of the native SQL over the port between nodes (025 FR-046, FR-047, FR-086, contract
//! `exchange-frames.md`).
//!
//! - [`batch_to_wire`], [`credit_to_wire`] and their inverses translate the frames of `teseladb_sqlexec::exchange`
//!   (structs, no I/O) to the port's `SqlBatch` and `SqlCredit`, which name the partition: two partitions of one
//!   exchange may run on two cores of one node. A sender cuts its rows so a frame holds at most
//!   [`MAX_FRAME_ROWS_BYTES`] of them and fits one 1 MiB frame; a larger row goes alone and the port carries it in
//!   `RaftChunk` pieces.
//! - [`Router`] says which endpoint of the node a frame is for: the receiver of a partition, the sender of a
//!   fragment, the fragment itself or the statement's coordinator. A frame that comes before its endpoint waits
//!   for it, a bounded number per statement (the connections of two cores to a node do not keep the order between
//!   them: a credit may come before the fragment that sends with it). Frames of a statement that ended are
//!   dropped.
//! - [`Inbox`] is an endpoint's mailbox on its shard: [`deliver`] (from the core's `on_peer`) posts each frame to
//!   the shard of its endpoint and wakes the engine thread that waits for it. [`send`] hands a frame to the core of
//!   the caller's shard, which writes it on its connection to the node; a frame for the node itself does not leave
//!   it. A piece of a fragment read away (025 FR-045) sends what it reads to its fragment's mailbox through a
//!   [`PiecePost`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Instant;

use teseladb_io::engine::{CoreInput, CoreSender, answer, wait};
use teseladb_io::peer::{MAX_SQL_FRAME_LEN, PeerMsg, SqlBatch, SqlBatchBody, SqlFrame};
use teseladb_sqlexec::exchange::{BatchFrame, CreditFrame};
use teseladb_types::{Bytes, NodeId};

use crate::logic::NodeMsg;
use crate::sql_fragments::PieceOut;

/// The most bytes of rows a sender puts in one frame: 1 MiB less the frame's header and the fields of `SqlBatch`
/// (statement 16, exchange, sender, partition, piece and sequence 4 each, attempt 1, two flags, the body's tag and
/// its length as a varint of at most 3 bytes; 5 of header), rounded up.
pub const MAX_FRAME_ROWS_BYTES: usize = MAX_SQL_FRAME_LEN - 64;

/// Frames of one statement that may wait for their endpoint on a node.
pub const MAX_HELD_FRAMES: usize = 4096;

/// Frames that may wait for their endpoint on a node, of all its statements together: the bound per statement does
/// not bound frames of statements whose endpoints never come (a peer's frames for a statement that does not run here).
pub const MAX_HELD_FRAMES_ON_NODE: usize = 16 * MAX_HELD_FRAMES;

/// Bytes that may wait for their endpoints on a node (rows, filters, lists of pieces, and a fixed cost per frame).
pub const MAX_HELD_BYTES_ON_NODE: usize = 256 << 20;

/// What a waiting frame costs besides its variable bytes.
const HELD_FRAME_COST: usize = 64;

/// Statements whose end a node remembers, to drop their late frames.
const ENDED_REMEMBERED: usize = 4096;

/// The node that coordinates `statement`: a coordinator numbers its statements with its node in the high 64 bits
/// (`sql_dist`, `(node << 64) | seed`).
pub fn coordinator_of(statement: u128) -> NodeId {
    NodeId(u64::try_from(statement >> 64).unwrap_or(u64::MAX))
}

/// The id of a statement that `node` coordinates, with `seed` in its low 64 bits.
pub fn statement_id(node: NodeId, seed: u64) -> u128 {
    (u128::from(node.0) << 64) | u128::from(seed)
}

/// The bytes a frame holds while it waits for its endpoint.
fn held_size(frame: &SqlFrame) -> usize {
    let span = |s: &teseladb_io::peer::KeySpan| s.start.len() + s.end.len();
    HELD_FRAME_COST
        + match frame {
            SqlFrame::Fragment(f) => f.spec.len() + f.pieces.iter().map(span).sum::<usize>(),
            SqlFrame::Batch(SqlBatch { body: SqlBatchBody::Rows(rows), .. }) => rows.len(),
            SqlFrame::Batch(SqlBatch { body: SqlBatchBody::Pieces(pieces), .. }) => {
                pieces.iter().map(|(_, s)| 4 + span(s)).sum()
            }
            SqlFrame::Credit { .. } => 0,
            SqlFrame::Filter { column, filter, .. } => column.len() + filter.len(),
            SqlFrame::End { reason, counters, .. } => {
                counters.len()
                    + match reason {
                        teseladb_io::peer::SqlEndReason::Error { message, .. } => message.len(),
                        _ => 0,
                    }
            }
        }
}

/// The port's frame of `frame`, of `statement`, to `partition`.
pub fn batch_to_wire(statement: u128, partition: u32, frame: &BatchFrame) -> SqlFrame {
    SqlFrame::Batch(SqlBatch {
        statement,
        exchange: frame.exchange,
        sender: frame.sender,
        partition,
        attempt: frame.attempt,
        piece: frame.chunk,
        seq: frame.seq,
        last_of_piece: frame.last_of_chunk,
        last_of_sender: frame.last_of_sender,
        body: SqlBatchBody::Rows(Bytes::copy_from_slice(&frame.bytes)),
    })
}

/// The statement, partition and frame of an `SqlBatch` with rows; `None` for the list of pieces.
pub fn batch_from_wire(batch: SqlBatch) -> Option<(u128, u32, BatchFrame)> {
    let SqlBatchBody::Rows(rows) = batch.body else {
        return None;
    };
    Some((
        batch.statement,
        batch.partition,
        BatchFrame {
            exchange: batch.exchange,
            sender: batch.sender,
            attempt: batch.attempt,
            chunk: batch.piece,
            seq: batch.seq,
            last_of_chunk: batch.last_of_piece,
            last_of_sender: batch.last_of_sender,
            bytes: rows.to_vec(),
        },
    ))
}

/// The port's frame of the credit the receiver of `partition` grants.
pub fn credit_to_wire(statement: u128, partition: u32, credit: CreditFrame) -> SqlFrame {
    SqlFrame::Credit {
        statement,
        exchange: credit.exchange,
        sender: credit.sender,
        partition,
        attempt: credit.attempt,
        bytes: credit.bytes,
    }
}

/// The statement, partition and credit of an `SqlCredit`.
pub fn credit_from_wire(frame: &SqlFrame) -> Option<(u128, u32, CreditFrame)> {
    match *frame {
        SqlFrame::Credit { statement, exchange, sender, partition, attempt, bytes } => {
            Some((statement, partition, CreditFrame { exchange, sender, attempt, bytes }))
        }
        _ => None,
    }
}

/// What on a node a frame is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endpoint {
    /// The receiver of a partition of an exchange: its batches.
    Receiver {
        /// Statement.
        statement: u128,
        /// Exchange.
        exchange: u32,
        /// Partition.
        partition: u32,
    },
    /// The sender of an exchange: the credits of its receivers.
    Sender {
        /// Statement.
        statement: u128,
        /// Exchange.
        exchange: u32,
        /// Sender.
        sender: u32,
    },
    /// A fragment: its dynamic filters and its end.
    Fragment {
        /// Statement.
        statement: u128,
        /// Fragment.
        fragment: u32,
    },
    /// The coordinator of a statement: the pieces of its fragments and their ends.
    Coordinator {
        /// Statement.
        statement: u128,
    },
}

impl Endpoint {
    fn statement(&self) -> u128 {
        match *self {
            Endpoint::Receiver { statement, .. }
            | Endpoint::Sender { statement, .. }
            | Endpoint::Fragment { statement, .. }
            | Endpoint::Coordinator { statement } => statement,
        }
    }
}

/// Where [`Router::route`] sends a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// To this mailbox of this shard.
    To {
        /// Shard.
        shard: u32,
        /// Mailbox.
        mailbox: u64,
    },
    /// To each of these mailboxes (the end of every fragment of a statement on the node).
    Each(Vec<(u32, u64)>),
    /// It waits for its endpoint.
    Held,
    /// Its statement ended, or too many of its frames wait already.
    Dropped,
    /// It opens a fragment: the node's fragment opener takes it.
    Open,
}

/// The endpoints of the node's statements and the frames that wait for theirs.
#[derive(Debug, Default)]
pub struct Router {
    routes: HashMap<Endpoint, (u32, u64)>,
    /// The frames waiting, by statement and endpoint.
    held: HashMap<u128, HashMap<Endpoint, Vec<(NodeId, SqlFrame)>>>,
    held_of: HashMap<u128, usize>,
    /// The statements with frames waiting, oldest first: when the node's bound is reached, the frames of the oldest
    /// go first (a statement that never came to this node does not keep its frames for ever). It may name statements
    /// that wait no more; they are skipped, and swept when they outnumber those that wait.
    held_order: VecDeque<u128>,
    /// Frames and bytes waiting, of every statement.
    held_total: usize,
    held_bytes: usize,
    ended: HashSet<u128>,
    ended_order: VecDeque<u128>,
    dropped: u64,
}

impl Router {
    /// `endpoint` reads from `mailbox` of `shard`; gives the frames that waited for it.
    pub fn register(
        &mut self,
        endpoint: Endpoint,
        shard: u32,
        mailbox: u64,
    ) -> Vec<(NodeId, SqlFrame)> {
        self.routes.insert(endpoint, (shard, mailbox));
        let statement = endpoint.statement();
        let waited = match self.held.get_mut(&statement) {
            Some(endpoints) => {
                let waited = endpoints.remove(&endpoint).unwrap_or_default();
                if endpoints.is_empty() {
                    self.held.remove(&statement);
                }
                waited
            }
            None => Vec::new(),
        };
        self.released(statement, &waited);
        waited
    }

    /// `frames` of `statement` wait no more.
    fn released(&mut self, statement: u128, frames: &[(NodeId, SqlFrame)]) {
        if frames.is_empty() {
            return;
        }
        let bytes: usize = frames.iter().map(|(_, frame)| held_size(frame)).sum();
        self.held_total = self.held_total.saturating_sub(frames.len());
        self.held_bytes = self.held_bytes.saturating_sub(bytes);
        if let Some(count) = self.held_of.get_mut(&statement) {
            *count = count.saturating_sub(frames.len());
            if *count == 0 {
                self.held_of.remove(&statement);
            }
        }
    }

    /// Drops every frame of `statement` that waits; gives how many there were.
    fn drop_held(&mut self, statement: u128) -> usize {
        let gone: Vec<(NodeId, SqlFrame)> = self
            .held
            .remove(&statement)
            .into_iter()
            .flat_map(|endpoints| endpoints.into_values())
            .flatten()
            .collect();
        self.released(statement, &gone);
        self.held_of.remove(&statement);
        gone.len()
    }

    /// Makes room for a frame of `size` bytes of `statement` under the node's bounds, dropping the frames of the
    /// statements that wait longest; `false` when the room would only come from `statement` itself.
    fn room_for(&mut self, statement: u128, size: usize) -> bool {
        let full = |router: &Router| {
            router.held_total >= MAX_HELD_FRAMES_ON_NODE
                || router.held_bytes.saturating_add(size) > MAX_HELD_BYTES_ON_NODE
        };
        while full(self) {
            let Some(oldest) = self.held_order.pop_front() else { return false };
            if oldest == statement && self.held_of.contains_key(&statement) {
                self.held_order.push_front(oldest);
                return false;
            }
            let gone = self.drop_held(oldest);
            self.dropped += gone as u64;
        }
        true
    }

    /// Leaves in the order of waiting only the statements that wait, each once, at its oldest place.
    fn sweep_order(&mut self) {
        let mut seen = HashSet::new();
        let held_of = &self.held_of;
        self.held_order
            .retain(|statement| held_of.contains_key(statement) && seen.insert(*statement));
    }

    /// `endpoint` reads no more from `mailbox` of `shard`. A route that another mailbox took since (the next attempt
    /// of a fragment retried on the same node) stays.
    pub fn unregister(&mut self, endpoint: &Endpoint, shard: u32, mailbox: u64) {
        if self.routes.get(endpoint) == Some(&(shard, mailbox)) {
            self.routes.remove(endpoint);
        }
    }

    /// The statement ended on the node: its endpoints go, the frames that waited are dropped and its late frames
    /// will be.
    pub fn forget(&mut self, statement: u128) {
        self.routes.retain(|endpoint, _| endpoint.statement() != statement);
        self.drop_held(statement);
        if self.ended.insert(statement) {
            self.ended_order.push_back(statement);
            if self.ended_order.len() > ENDED_REMEMBERED
                && let Some(old) = self.ended_order.pop_front()
            {
                self.ended.remove(&old);
            }
        }
    }

    /// Whether `statement` ended on the node: its `SqlEnd` came, or its coordinator here forgot it. A fragment that
    /// registers its endpoints after that hears no end and gets no credit: it must not run.
    pub fn has_ended(&self, statement: u128) -> bool {
        self.ended.contains(&statement)
    }

    /// Frames waiting for their endpoint.
    pub fn held_frames(&self) -> usize {
        self.held_total
    }

    /// Bytes of the frames waiting for their endpoint, with the fixed cost of each.
    pub fn held_bytes(&self) -> usize {
        self.held_bytes
    }

    /// Frames dropped because their statement ended or too many waited.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped
    }

    fn statement_of(frame: &SqlFrame) -> u128 {
        match frame {
            SqlFrame::Fragment(f) => f.statement,
            SqlFrame::Batch(b) => b.statement,
            SqlFrame::Credit { statement, .. }
            | SqlFrame::Filter { statement, .. }
            | SqlFrame::End { statement, .. } => *statement,
        }
    }

    /// Where `frame`, from `from`, goes. A held frame stays in the router until its endpoint registers.
    pub fn route(&mut self, from: NodeId, frame: SqlFrame) -> Route {
        let statement = Self::statement_of(&frame);
        if self.ended.contains(&statement) {
            self.dropped += 1;
            return Route::Dropped;
        }
        let coordinator = Endpoint::Coordinator { statement };
        let endpoint = match &frame {
            SqlFrame::Fragment(_) => return Route::Open,
            SqlFrame::Batch(b) => match b.body {
                SqlBatchBody::Rows(_) => {
                    Endpoint::Receiver { statement, exchange: b.exchange, partition: b.partition }
                }
                SqlBatchBody::Pieces(_) => coordinator,
            },
            SqlFrame::Credit { exchange, sender, .. } => {
                Endpoint::Sender { statement, exchange: *exchange, sender: *sender }
            }
            // The bounds of a keyed stage's partition, for its coordinator to join (025 FR-052).
            SqlFrame::Filter { fragment: crate::sql_filters::TO_COORDINATOR, .. } => coordinator,
            SqlFrame::Filter { fragment, .. } => {
                Endpoint::Fragment { statement, fragment: *fragment }
            }
            SqlFrame::End { fragment: Some(fragment), .. } => {
                // The fragment ends; its coordinator hears it; the receivers of the statement drop the chunks of
                // an attempt that was replaced.
                let endpoint = Endpoint::Fragment { statement, fragment: *fragment };
                let mut each: Vec<(u32, u64)> = self
                    .routes
                    .iter()
                    .filter(|(e, _)| {
                        **e == endpoint
                            || **e == coordinator
                            || matches!(e, Endpoint::Receiver { statement: s, .. } if *s == statement)
                    })
                    .map(|(_, &route)| route)
                    .collect();
                if each.is_empty() {
                    endpoint
                } else {
                    each.sort_unstable();
                    return Route::Each(each);
                }
            }
            SqlFrame::End { fragment: None, .. } if from != coordinator_of(statement) => {
                // Only the statement's coordinator ends all of it: its node is in the statement's id.
                self.dropped += 1;
                return Route::Dropped;
            }
            SqlFrame::End { fragment: None, .. } => {
                let each: Vec<(u32, u64)> = self
                    .routes
                    .iter()
                    .filter(|(endpoint, _)| {
                        matches!(endpoint, Endpoint::Fragment { statement: s, .. } if *s == statement)
                    })
                    .map(|(_, &route)| route)
                    .collect();
                self.forget(statement);
                return Route::Each(each);
            }
        };
        if let Some(&(shard, mailbox)) = self.routes.get(&endpoint) {
            return Route::To { shard, mailbox };
        }
        let count = self.held_of.get(&statement).copied().unwrap_or(0);
        let size = held_size(&frame);
        if count >= MAX_HELD_FRAMES || !self.room_for(statement, size) {
            self.dropped += 1;
            return Route::Dropped;
        }
        // `room_for` drops the frames of other statements only: this one's count stands.
        self.held_of.insert(statement, count + 1);
        if count == 0 {
            self.held_order.push_back(statement);
            if self.held_order.len() > 2 * self.held_of.len() + 64 {
                self.sweep_order();
            }
        }
        self.held_total += 1;
        self.held_bytes += size;
        self.held.entry(statement).or_default().entry(endpoint).or_default().push((from, frame));
        Route::Held
    }
}

/// The node's router: the core of any shard delivers to it.
static ROUTER: LazyLock<Mutex<Router>> = LazyLock::new(|| Mutex::new(Router::default()));

/// The mailboxes of the node's cores, to hand a frame to the one that sends it.
static CORES: LazyLock<Mutex<Vec<CoreSender<NodeMsg>>>> = LazyLock::new(|| Mutex::new(Vec::new()));

static NEXT_MAILBOX: AtomicU64 = AtomicU64::new(1);

/// What the exchange of the node counted (FR-086), since the node started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExchangeCounters {
    /// SQL frames received from other nodes.
    pub frames_in: u64,
    /// Bytes of rows received.
    pub bytes_in: u64,
    /// SQL frames sent to other nodes.
    pub frames_out: u64,
    /// Bytes of rows sent.
    pub bytes_out: u64,
    /// Frames dropped: of an ended statement, or over the bound of those waiting.
    pub dropped: u64,
    /// Bytes of rows handed from one core of the node to another.
    pub bytes_cores: u64,
}

static FRAMES_IN: AtomicU64 = AtomicU64::new(0);
static BYTES_IN: AtomicU64 = AtomicU64::new(0);
static FRAMES_OUT: AtomicU64 = AtomicU64::new(0);
static BYTES_OUT: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static BYTES_CORES: AtomicU64 = AtomicU64::new(0);

/// The node's counters of the exchange.
pub fn counters() -> ExchangeCounters {
    ExchangeCounters {
        frames_in: FRAMES_IN.load(Ordering::Relaxed),
        bytes_in: BYTES_IN.load(Ordering::Relaxed),
        frames_out: FRAMES_OUT.load(Ordering::Relaxed),
        bytes_out: BYTES_OUT.load(Ordering::Relaxed),
        dropped: DROPPED.load(Ordering::Relaxed),
        bytes_cores: BYTES_CORES.load(Ordering::Relaxed),
    }
}

fn rows_len(frame: &SqlFrame) -> u64 {
    match frame {
        SqlFrame::Batch(SqlBatch { body: SqlBatchBody::Rows(rows), .. }) => rows.len() as u64,
        _ => 0,
    }
}

fn router() -> std::sync::MutexGuard<'static, Router> {
    ROUTER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The cores of the node, in core order: the core of each shard sends that shard's frames.
pub fn set_cores(cores: &[CoreSender<NodeMsg>]) {
    *CORES.lock().unwrap_or_else(PoisonError::into_inner) = cores.to_vec();
}

/// What opens the fragments that arrive (`SqlFragment`): set by the node's fragment runner.
pub type Opener = fn(NodeId, SqlFrame);

static OPENER: Mutex<Option<Opener>> = Mutex::new(None);

/// The function that takes the `SqlFragment` frames that arrive.
pub fn set_opener(opener: Opener) {
    *OPENER.lock().unwrap_or_else(PoisonError::into_inner) = Some(opener);
}

/// Takes `frame` from node `from`: called by the core that read it from its connection, so its bytes crossed
/// between nodes.
pub fn deliver(from: NodeId, frame: SqlFrame) {
    FRAMES_IN.fetch_add(1, Ordering::Relaxed);
    BYTES_IN.fetch_add(rows_len(&frame), Ordering::Relaxed);
    route_here(from, frame);
}

/// Hands `frame` to the endpoints of this node it is for.
fn route_here(from: NodeId, frame: SqlFrame) {
    let route = router().route(from, frame.clone());
    match route {
        Route::To { shard, mailbox } => post(shard, mailbox, from, frame),
        Route::Each(each) => {
            for (shard, mailbox) in each {
                post(shard, mailbox, from, frame.clone());
            }
        }
        Route::Open => {
            let opener = *OPENER.lock().unwrap_or_else(PoisonError::into_inner);
            match opener {
                Some(open) => open(from, frame),
                None => {
                    DROPPED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Route::Dropped => {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        Route::Held => {}
    }
}

/// Sends `frame` from node `me` to node `to`. A frame for `me` is handed here, without crossing between nodes; one
/// for another node goes to the core of the caller's shard (or core 0), which writes it on its connection.
pub fn send(me: NodeId, to: NodeId, frame: SqlFrame) -> bool {
    if to == me {
        route_here(me, frame);
        return true;
    }
    let bytes = rows_len(&frame);
    let core = wait::this_shard().unwrap_or(0) as usize;
    let cores = CORES.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(sender) = cores.get(core).or_else(|| cores.first()) else {
        return false;
    };
    let sent = sender.send(CoreInput::App(NodeMsg::SqlOut(to, PeerMsg::Sql(frame)))).is_ok();
    if sent {
        FRAMES_OUT.fetch_add(1, Ordering::Relaxed);
        BYTES_OUT.fetch_add(bytes, Ordering::Relaxed);
    }
    sent
}

/// The statement ended on this node: its endpoints and the frames that wait for them go.
pub fn forget(statement: u128) {
    router().forget(statement);
}

/// Whether `statement` ended on this node ([`Router::has_ended`]): a fragment or a partition asks it once it listens
/// on its endpoints, since an end that came while it was being opened reached none of them.
pub fn has_ended(statement: u128) -> bool {
    router().has_ended(statement)
}

/// Frames one mailbox may hold before its reader takes them.
pub const MAX_MAILBOX_FRAMES: usize = 65_536;

/// Bytes one mailbox may hold before its reader takes them (counted as the router counts waiting frames).
pub const MAX_MAILBOX_BYTES: usize = 256 << 20;

/// The frames of one mailbox, bounded: a reader that falls behind (or peers that send past their credit faster than it
/// reads) makes it overflow rather than grow without bound. Once it overflowed it takes no more frames, and its
/// reader ends its statement with [`mailbox_overflow`].
#[derive(Debug, Default)]
pub struct MailboxQueue {
    frames: VecDeque<(NodeId, SqlFrame)>,
    bytes: usize,
    overflowed: bool,
}

impl MailboxQueue {
    /// Takes `frame` from `from`; `false` when the queue is full (it overflowed, now or before) and drops it.
    pub fn push(&mut self, from: NodeId, frame: SqlFrame) -> bool {
        let size = held_size(&frame);
        if self.overflowed
            || self.frames.len() >= MAX_MAILBOX_FRAMES
            || self.bytes.saturating_add(size) > MAX_MAILBOX_BYTES
        {
            self.overflowed = true;
            return false;
        }
        self.bytes += size;
        self.frames.push_back((from, frame));
        true
    }

    /// The oldest frame.
    pub fn pop(&mut self) -> Option<(NodeId, SqlFrame)> {
        let (from, frame) = self.frames.pop_front()?;
        self.bytes = self.bytes.saturating_sub(held_size(&frame));
        Some((from, frame))
    }

    /// Whether a frame was dropped because the queue was full.
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// Frames and bytes it holds.
    pub fn held(&self) -> (usize, usize) {
        (self.frames.len(), self.bytes)
    }
}

/// The error a statement ends with when one of its mailboxes overflowed: its frames are no longer all there.
pub fn mailbox_overflow() -> teseladb_sqlplan::common::SqlError {
    teseladb_sqlexec::error::exceeded_memory_limit(format!(
        "a mailbox of the statement's exchange passed {MAX_MAILBOX_FRAMES} frames or {MAX_MAILBOX_BYTES} bytes"
    ))
}

#[derive(Default)]
struct Mailbox {
    frames: MailboxQueue,
    /// What the pieces of its fragment read away gave (025 FR-045), as they came.
    pieces: VecDeque<PieceOut>,
    waiter: Option<answer::Sender<()>>,
}

impl Mailbox {
    fn wake(&mut self) {
        if let Some(waiter) = self.waiter.take() {
            // A send fails only when the waiter is gone (its statement ended): nobody is left to wake.
            let _ = waiter.send(());
        }
    }
}

/// Where the thread that reads a piece of a fragment away (a fold thread or another reactor) sends what it reads:
/// the fragment's mailbox on its shard.
#[derive(Debug, Clone, Copy)]
pub struct PiecePost {
    shard: u32,
    mailbox: u64,
}

impl PiecePost {
    /// Sends `out` to the fragment, from any thread: `false` once no engine runs. A fragment that ended has no
    /// mailbox, and `out` is dropped on its shard.
    pub fn post(&self, out: PieceOut) -> bool {
        let mailbox = self.mailbox;
        wait::post(
            self.shard,
            Box::new(move || {
                MAILBOXES.with(|boxes| {
                    if let Some(mailbox) = boxes.borrow_mut().get_mut(&mailbox) {
                        mailbox.pieces.push_back(out);
                        mailbox.wake();
                    }
                });
            }),
        )
    }

    /// The shard of the fragment.
    pub fn shard(&self) -> u32 {
        self.shard
    }
}

thread_local! {
    static MAILBOXES: RefCell<HashMap<u64, Mailbox>> = RefCell::new(HashMap::new());
}

fn post(shard: u32, mailbox: u64, from: NodeId, frame: SqlFrame) {
    // The rows cross between cores when the mailbox is on another shard than the thread that hands them.
    let crossing = if wait::this_shard() == Some(shard) { 0 } else { rows_len(&frame) };
    let posted = wait::post(
        shard,
        Box::new(move || {
            MAILBOXES.with(|boxes| {
                if let Some(mailbox) = boxes.borrow_mut().get_mut(&mailbox) {
                    if !mailbox.frames.push(from, frame) {
                        DROPPED.fetch_add(1, Ordering::Relaxed);
                    }
                    // Woken also on an overflow: its reader ends the statement.
                    mailbox.wake();
                }
            });
        }),
    );
    if posted {
        BYTES_CORES.fetch_add(crossing, Ordering::Relaxed);
    } else {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// The mailbox of a statement's endpoints on the shard of the engine thread that opened it. Dropped, its endpoints
/// read no more.
#[derive(Debug)]
pub struct Inbox {
    id: u64,
    shard: u32,
    endpoints: Vec<Endpoint>,
}

impl Inbox {
    /// A mailbox on the caller's shard.
    ///
    /// # Errors
    ///
    /// When the caller is not an engine thread.
    pub fn open() -> std::io::Result<Inbox> {
        let shard = wait::this_shard()
            .ok_or_else(|| std::io::Error::other("an SQL inbox opens in an engine thread"))?;
        let id = NEXT_MAILBOX.fetch_add(1, Ordering::Relaxed);
        MAILBOXES.with(|boxes| boxes.borrow_mut().insert(id, Mailbox::default()));
        Ok(Inbox { id, shard, endpoints: Vec::new() })
    }

    /// The frames for `endpoint` come here, those that waited for it first.
    pub fn listen(&mut self, endpoint: Endpoint) {
        self.endpoints.push(endpoint);
        let waited = router().register(endpoint, self.shard, self.id);
        MAILBOXES.with(|boxes| {
            if let Some(mailbox) = boxes.borrow_mut().get_mut(&self.id) {
                for (from, frame) in waited {
                    mailbox.frames.push(from, frame);
                }
            }
        });
    }

    /// The next frame, if one is here.
    pub fn try_recv(&self) -> Option<(NodeId, SqlFrame)> {
        MAILBOXES.with(|boxes| boxes.borrow_mut().get_mut(&self.id)?.frames.pop())
    }

    /// Whether the mailbox overflowed ([`MailboxQueue`]): its reader ends the statement with [`mailbox_overflow`].
    pub fn overflowed(&self) -> bool {
        MAILBOXES.with(|boxes| boxes.borrow().get(&self.id).is_some_and(|m| m.frames.overflowed()))
    }

    /// Where the pieces of this mailbox's fragment read away send what they read.
    pub fn piece_post(&self) -> PiecePost {
        PiecePost { shard: self.shard, mailbox: self.id }
    }

    /// What a piece read away gave next, if anything is here.
    pub fn try_piece(&self) -> Option<PieceOut> {
        MAILBOXES.with(|boxes| boxes.borrow_mut().get_mut(&self.id)?.pieces.pop_front())
    }

    fn has_pieces(&self) -> bool {
        MAILBOXES.with(|boxes| boxes.borrow().get(&self.id).is_some_and(|m| !m.pieces.is_empty()))
    }

    /// The next frame, waiting for it until `deadline` (the engine thread parks meanwhile). `None` also once a
    /// piece read away gave something ([`Inbox::try_piece`]), and once the mailbox overflowed ([`Inbox::overflowed`]).
    pub fn recv_until(&self, deadline: Instant) -> Option<(NodeId, SqlFrame)> {
        loop {
            if let Some(frame) = self.try_recv() {
                return Some(frame);
            }
            if self.has_pieces() || self.overflowed() {
                return None;
            }
            let (tx, rx) = answer::channel::<()>();
            MAILBOXES.with(|boxes| {
                if let Some(mailbox) = boxes.borrow_mut().get_mut(&self.id) {
                    mailbox.waiter = Some(tx);
                }
            });
            if rx.recv_deadline(deadline).is_err() {
                return self.try_recv();
            }
        }
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        {
            let mut router = router();
            for endpoint in &self.endpoints {
                router.unregister(endpoint, self.shard, self.id);
            }
        }
        MAILBOXES.with(|boxes| boxes.borrow_mut().remove(&self.id));
    }
}
