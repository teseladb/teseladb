//! The ranges of a core (FR-007 to FR-010, plan «Camino de una escritura»): one host per core,
//! sans-I/O, beside its `MultiRaftCore` and its LSM. On the leader of a range it keeps the
//! latches and the read cache of the term, which starts 250 ms above the node's clock when the
//! replica wins the term (FR-005).
//!
//! A write takes the latches of its documents, reads their current versions in the LSM, and is
//! evaluated inside `MultiRaftCore::propose_at` at its own mark, above the reads of its keys; it is
//! answered at the point its write concern asks for and frees its latches once applied. A read
//! asks the core to confirm the leadership (lease or ReadIndex), then waits for the latches it has
//! to, enters the read cache and reads the LSM at its mark. The LSM's release floor reaches the
//! log through the state machine (`RangeSm::release_floor`). The embedder runs the core's and the
//! LSM's I/O and passes the core's results to [`RangeHost::on_done`].

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use teseladb_stages::Stage;

use teseladb_hlc::Hlc;
use teseladb_lsm::{Kind, Lsm, Pressure, Step};
use teseladb_multiraft::{Done, MultiRaftCore, NodeClock, OpError, OpId, ProposeAt, StateMachine};
use teseladb_raft::Role;
use teseladb_types::{GroupId, Nanos, NodeId};

use crate::ack::{AckWhen, WriteConcern, ack_when, acked};
use crate::changed::ChangedScan;
use crate::checksum::{CHECKSUM_EVERY_MS, Computer, Rebuild, Report, Tally};
use crate::command::{Command, DedupKey, Put};
use crate::dedup;
use crate::gc::{Periodic, Round};
use crate::latch::{LatchId, Latches, ReadWait, WaitFor};
use crate::metrics::{Counters, RangeMetrics};
use crate::mutate::{Outcome, Refused, evaluate};
use crate::push::{ReadFault, ScanState, TxnView, Window, read_visible};
use crate::read::{ReadConcern, admit_own_read, admit_read};
use crate::sm::{RangeState, dedup_key};
use crate::tscache::TsCache;

mod archive;
mod barrier;
mod by_columns;
mod closed;
mod feed;
mod fence;
mod joint;
mod merge;
mod points;
mod purge;
mod recount;
mod rows;
pub use rows::{LEAVING, LostRows};
mod split;
mod txn;
mod waiting;
mod write;

pub use barrier::BarrierReq;
pub use by_columns::{RowsScan, next_key, values_of};
pub use feed::{ChangesReq, STREAM_HOLD};
pub use fence::FenceOutcome;
pub use joint::{JOINT_WAIT, JoinRefusal, JoinReq};
pub use merge::MergeSource;
pub use split::SplitDone;
pub use txn::{
    CONTINUES, FIND_BATCH, FIND_STRETCH, TxnOp, TxnReq, continues, intent_checks, last_activity,
};

use points::Points;

/// The lowest mark.
const ZERO: Hlc = Hlc { physical: 0, logical: 0 };
/// The newest mark: a write reads the current versions at it.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };
/// How long after the last tally of reads served outside the core a range's group is kept awake
/// (005 FR-028): one second, as the tallies come every 64 reads or 10 ms.
pub const READS_KEEP_AWAKE: Nanos = Nanos::from_millis(1_000);

/// How long a published view serves reads on other threads before the core checks the lease and
/// the clock rule again (005 FR-028): a core polls far more often. It stays under the 250 ms
/// a new leader's read cache starts above the clock (`LEASE_MARGIN_MS`).
pub const VIEW_SPAN: Nanos = Nanos::from_millis(50);
/// How long after a reader last asked for closed marks ([`crate::view::RangeViews::ask_closed`])
/// the core keeps closing its idle ranges at the clock when it publishes their views (025
/// FR-023). A statement asks every time it looks at the views, so a statement in a loop keeps
/// them closed; a node with no statement stops reading the clock and the last indexes for its
/// views after this span (FR-084).
pub const CLOSED_DEMAND_SPAN: Nanos = Nanos::from_millis(10_000);
/// How far ahead of this node's clock a client's mark may be: twice the most two clocks of the
/// cluster differ (D-004). A mark further ahead comes from a clock outside the cluster's rule,
/// and waiting for it would hold the read for that long.
const FUTURE_READ_MS: u64 = 2 * crate::tscache::LEASE_MARGIN_MS;
/// Intervals the read cache of a leader holds.
const CACHE_INTERVALS: usize = 4096;

/// A request to the host.
pub type ReqId = u64;

/// A mutation of the layer above (contract `range-client-api.md`).
pub trait Mutation {
    /// The new versions, index changes and change description, from the current versions of
    /// the write's documents and its mark.
    fn eval(&self, current: &[Option<(u8, &[u8])>], ts: Hlc) -> Result<Outcome, MutationError>;

    /// [`Mutation::eval`] knowing the keys `current` is for: the write's own keys, then those
    /// [`Mutation::reads`] asked for.
    fn eval_with(
        &self,
        _keys: &[Vec<u8>],
        current: &[Option<(u8, &[u8])>],
        ts: Hlc,
    ) -> Result<Outcome, MutationError> {
        self.eval(current, ts)
    }

    /// Keys `outcome` writes whose current versions the evaluation has to see (009 FR-004: the
    /// entries of a unique index). The leader adds the ones it did not read to the write's keys,
    /// latches and reads them, and evaluates again.
    fn reads(&self, _outcome: &Outcome) -> Vec<Vec<u8>> {
        Vec::new()
    }

    /// Whether the write removes the documents of a collection that is gone from the catalog (a drop's purge):
    /// the collection's release cut and released windows do not apply to it (025 FR-065, FR-068). Without this a
    /// purge never saw the local copies of released documents (hidden from writes) and found them again at every
    /// scan, and a document below the cut refused the drop.
    fn purges(&self) -> bool {
        false
    }
}

/// A mutation the layer above refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutationError(pub String);

/// The start of the refusal of a mutation whose outcome reaches a key of another range: the
/// layer above writes it as a transaction across ranges (008, 009 FR-003).
pub const CROSSES_RANGES: &str = "the write reaches a key of another range";

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RangeError {
    /// This replica does not lead the range (`hint`: the known leader, 0 if none).
    NotLeader {
        /// Known leader.
        hint: NodeId,
    },
    /// No answer within the deadline.
    Timeout,
    /// The LSM or the proposal queue is full.
    Overloaded,
    /// The range does not cover the key (007), or it is not on this core.
    OutOfRange,
    /// `w` asks for more replicas than the range has.
    Unsatisfiable,
    /// The write does not fit in one entry of 64 MiB (FR-023).
    TooLarge,
    /// The range stopped, or left the host while a transaction's request was proposed: whether
    /// it was applied is unknown.
    Unavailable,
    /// The read's mark is below the range's GC threshold: its versions may be gone (the reference
    /// server's `SnapshotTooOld`, 239).
    SnapshotTooOld,
    /// A version inside the read's uncertainty window, at this mark (008 FR-008): the read goes
    /// again at or above it.
    ReadUncertain {
        /// The version's mark.
        ts: Hlc,
    },
    /// The mutation failed.
    Mutation(MutationError),
    /// A transaction's write found a version newer than its read mark (008 FR-002): the reference
    /// server's `WriteConflict` (112).
    WriteConflict,
    /// A write found another transaction's intent (008 FR-002): its owner, to push or wait for.
    IntentConflict(crate::intents::IntentOwner),
    /// A read at mark `at` found intents of transactions it knows nothing about (008 FR-003): the
    /// reader pushes their owners above `at`, learns their states and reads again at `at` with
    /// them.
    ReadIntent {
        /// Each transaction, its record and the first key that holds an intent of it: one at least
        /// and [`OWNERS`](crate::push::OWNERS) at most.
        owners: Vec<crate::intents::IntentOwner>,
        /// The read's mark.
        at: Hlc,
    },
    /// The transaction's record is aborted, or never began: the reference server's
    /// `NoSuchTransaction` (251).
    NoSuchTransaction,
    /// A write fence holds a key of the write (018 FR-002): a resharding is in its critical
    /// section, and nothing was written. The caller reads the catalog again and retries.
    Fenced,
    /// A write outside a transaction found a key that a transaction holding its writes until the
    /// commit has locked (008 FR-022): nothing was written, and it waits for the lock, as it
    /// waits for an intent's owner.
    KeyLocked,
    /// The statement is in doubt after a change of leader: the leader of a barrier does not hold
    /// one of its entries with its term (FR-036), a write applied in a term that ended waits for
    /// copies no follower counts, or the range left the host while a write was proposed (F025).
    EntryLost,
    /// The write would take more memory on the range's core than the core has room for: it is
    /// refused before it starts (the reference server's `ExceededMemoryLimit`, 146).
    ExceededMemory {
        /// Bytes it would take, estimated.
        needed: u64,
        /// Bytes the core has room for.
        free: u64,
    },
}

/// A write: its range, the documents it changes, the mutation, its idempotence record and its
/// write concern.
pub struct WriteReq {
    /// Range.
    pub g: GroupId,
    /// Keys of the documents (their latches are taken before reading them).
    pub keys: Vec<Vec<u8>>,
    /// The mutation.
    pub m: Box<dyn Mutation>,
    /// The statement of a retryable write (FR-011).
    pub dedup: Option<DedupKey>,
    /// Write concern.
    pub wc: WriteConcern,
}

/// A deletion of one document (FR-017): its range, its key, its idempotence record and its write
/// concern. The answer's `result` is `[1]` if a version was deleted and `[0]` if there was none.
pub struct DeleteReq {
    /// Range.
    pub g: GroupId,
    /// Key of the document.
    pub key: Vec<u8>,
    /// The statement of a retryable write (FR-011).
    pub dedup: Option<DedupKey>,
    /// Write concern.
    pub wc: WriteConcern,
}

/// The mutation of a [`DeleteReq`]: a tombstone over the current version, nothing without one.
struct DeleteDoc(Vec<u8>);

impl Mutation for DeleteDoc {
    fn eval(&self, current: &[Option<(u8, &[u8])>], _: Hlc) -> Result<Outcome, MutationError> {
        let found = current.first().is_some_and(Option::is_some);
        Ok(Outcome {
            puts: Vec::new(),
            deletes: if found { vec![self.0.clone()] } else { Vec::new() },
            change: Vec::new(),
            result: vec![u8::from(found)],
        })
    }
}

/// A request's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// A write, with its mark (`operationTime`), its change description and what the driver gets
    /// back. A retry of a recorded statement gets the original mark and result, and no change.
    Mutated {
        /// Mark of the write.
        ts: Hlc,
        /// Description of the change.
        change: Vec<u8>,
        /// The mutation's result.
        result: Vec<u8>,
        /// The entry of the write in the range's log (FR-036); `None` for an answer without
        /// one: a retry answered from its record, or a write that changes nothing (FR-026).
        entry: Option<crate::ack::EntryId>,
    },
    /// A barrier's entries are confirmed at its write concern (FR-036).
    Barrier,
    /// A read at mark `ts`: the visible version (`(value type, value)`).
    Value {
        /// Mark of the read.
        ts: Hlc,
        /// The visible version.
        value: Option<(u8, Vec<u8>)>,
    },
    /// A scan: the visible documents in key order.
    Batch(Vec<Row>),
    /// A scan that took columns (010 FR-033) or whose reader keeps some documents (010 FR-027):
    /// its rows and its batches of documents as columns, in key order, with the documents the
    /// reader's filter ruled out between them counted and not given.
    Pieces(Vec<crate::push::Piece>),
    /// What a program made of the rows of a scan (032 FR-008).
    Pushed(crate::pushdown::Page),
    /// The rows of SQL that changed since a mark (032 `Kv::changes`); `None` when the range no longer has the history from
    /// it on, or it is above the mark of the read.
    Changed(Option<crate::changed::ChangedPage>),
    /// A transaction's intents written, or resolved, at mark `ts` (008).
    Intents {
        /// Mark of the entry.
        ts: Hlc,
    },
    /// A transaction's intents written at mark `ts` and applied on the leader: the answer to
    /// intents asked with the range's majority, whose transaction then commits without asking
    /// whether they were applied (008 FR-021, D-192).
    IntentsApplied {
        /// Mark of the entry.
        ts: Hlc,
    },
    /// A transaction's record after `EndTxn` or `PushTxn` (008).
    Record(crate::intents::TxnRecord),
    /// The answer to a request of the rows of SQL (033).
    Rows(Box<crate::rows::RowReply>),
    /// What a change stream reads of the range (014): the versions of `(from, to]`, `to` at or
    /// below the closed mark, and the oldest intent pending there.
    Changes {
        /// The versions and deletions.
        rows: Vec<crate::changes::Versioned>,
        /// The end of the interval read.
        to: Hlc,
        /// The mark of the oldest pending intent.
        oldest_intent: Option<Hlc>,
    },
    /// A `Fence` applied at mark `ts` (018): every write of the span the range took before it
    /// is at or below it.
    Fenced {
        /// Mark of the entry.
        ts: Hlc,
    },
}

pub(crate) struct Leader {
    pub(crate) term: u64,
    /// The last index of its log when it took the term (the term's `Noop` and every entry of
    /// earlier terms): nothing is proposed before the range applied it, because an entry of an
    /// earlier term may still change the documents, its latches went with that term, and its mark
    /// reaches the clock only when it is applied.
    ready: u64,
    latches: Latches,
    /// The locks of the transactions that hold their writes until the commit (008 FR-022).
    pub(crate) locks: crate::locks::LockTable,
    /// What it keeps for the rows of SQL (033).
    rows: rows::LeaderRows,
    cache: TsCache,
    /// The round of purging idempotence records (FR-011).
    purge: Purge,
    /// The newest `txnNumber` of each session it wrote for (FR-011).
    pub(crate) newest_txns: crate::dedup::NewestTxns,
    /// The round of raising the GC threshold (FR-013).
    pub(crate) gc: Round,
    /// The round of checksums (FR-014) and the tally of the last one.
    pub(crate) check: Round,
    pub(crate) tally: Option<Tally>,
    /// The split it carries out (007).
    split: split::SplitJob,
    /// Its part of a merge (007).
    merge: merge::MergeJob,
    /// The load it serves, for a split by load (007 FR-006).
    load: crate::load::Load,
    /// When it closes its next mark, and when it next writes one in the log (007 FR-012).
    close_at: Nanos,
    log_close_at: Nanos,
    /// The next local identifier it gives a new document (009 FR-023): past the ones of the
    /// writes it proposed and the range has not applied yet.
    next_local: u32,
    /// Until when change streams read the range: it closes marks 200 ms behind its clock till
    /// then (014 FR-004).
    pub(crate) streams_until: Nanos,
    /// The highest mark it closed, with the last index of its log then: a mark closed with the
    /// longer lag never goes below it, and the range reads at it once it applied that index.
    pub(crate) last_closed: (Hlc, u64),
    /// The spans of the fences it proposed and the range has not applied yet (018).
    pub(crate) fencing: Vec<crate::fence::Span>,
    /// The spans of the `Freeze`s it proposed and the range has not applied yet: their writes
    /// wait (025 FR-065).
    pub(crate) freezing: Vec<crate::fence::Span>,
    /// Its recount of the live documents of each collection (007 FR-039).
    recount: recount::RecountJob,
    /// When the reads served outside the core last reported a tally of this range (005 FR-028).
    read_outside_at: Option<Nanos>,
    /// The highest entry of its log whose write it answered to its client, noted before the
    /// answer leaves (005 FR-031): a scan outside the core that begins afterwards reads a view
    /// that applied it.
    pub(crate) answered: Arc<AtomicU64>,
    /// The transactional entries it proposed and the range has not applied, oldest first: the index each took in
    /// the log and its mark (005 FR-044). A view lacks them, and serves no command's mark at or above the first.
    pub(crate) txn_pending: std::collections::VecDeque<(u64, Hlc)>,
    /// How many transactional entries it set out to propose, raised before each takes its mark: a view published
    /// with none pending holds every one at or below a command's mark while the count stands where the view saw it
    /// ([`crate::view::RangeView::holds_transactions_at`]).
    pub(crate) txn_proposed: Arc<AtomicU64>,
    /// Whether the views it published still stand (005 FR-028): withdrawn when a cut takes keys
    /// from the range and when this state goes.
    pub(crate) standing: crate::view::Standing,
}

impl Leader {
    /// Whether the range applied every entry of the terms before this one: until then nothing is
    /// proposed, because those entries may carry marks above the leader's clock (FR-004).
    pub(crate) fn caught_up<S: StateMachine>(&self, core: &MultiRaftCore<S>, g: GroupId) -> bool {
        core.status(g).is_some_and(|st| st.applied >= self.ready)
    }

    /// Its round `kind`.
    pub(crate) fn round(&mut self, kind: Periodic) -> &mut Round {
        match kind {
            Periodic::Gc => &mut self.gc,
            Periodic::Checksum => &mut self.check,
        }
    }
}

/// Where a leader's purge round is.
enum Purge {
    /// The next round starts at this cluster time (ms), from this record key (`None`: the first).
    Idle(u64, Option<Vec<u8>>),
    /// Looking for the expired records.
    Scanning(Box<dedup::PurgeScan>),
    /// Waiting for the latches of the records found; where the next round starts.
    Latching(Vec<Vec<u8>>, Option<Vec<u8>>),
    /// Its `PurgeDedup` is proposed (a [`Req::Purge`] waits for it); where the next round starts.
    Proposed(Option<Vec<u8>>),
}

/// A proposed `PurgeDedup`: its latch goes when the core answers.
pub(crate) struct PurgeReq {
    g: GroupId,
    term: u64,
    latch: LatchId,
    index: u64,
}

/// A proposed `SetGcThreshold` or `ComputeChecksum`.
pub(crate) struct RoundReq {
    pub(crate) g: GroupId,
    pub(crate) term: u64,
    pub(crate) kind: Periodic,
}

pub(crate) struct Range {
    pub(crate) start: Vec<u8>,
    pub(crate) end: Vec<u8>,
    pub(crate) leader: Option<Leader>,
    /// This replica's checksums (FR-014).
    pub(crate) sum: Computer,
    /// What it counts for FR-022.
    pub(crate) counters: Counters,
    /// Born from a split and its `SplitGenesis` not proposed yet: its parent and the parent's
    /// `Split` (007).
    genesis: Option<(GroupId, u64)>,
    /// Frozen for a merge (007): it serves nothing.
    frozen: bool,
}

enum MutState {
    /// Waiting for the latches of its documents.
    Latch,
    /// Holding them, reading the current versions.
    Read(LatchId),
    /// Proposed (its operation is in `RangeHost::ops`).
    Proposed(Proposal),
    /// Answered with what the replica holds, as a compare that does not match or the record of a
    /// transaction: it goes only once the replica confirms it still leads, as a read does (005
    /// FR-009; its operation is in `RangeHost::ops`).
    Answer(Box<Result<Reply, RangeError>>),
}

/// A proposed write: at `ts`, entry `index`; once applied it may still wait for the copies its
/// write concern asks for.
struct Proposal {
    latch: LatchId,
    ts: Hlc,
    change: Vec<u8>,
    result: Vec<u8>,
    /// The leader's term and the entry's index.
    term: u64,
    index: u64,
    replied: bool,
    applied: bool,
    /// When it was proposed (FR-022).
    proposed_at: Nanos,
    /// The answer of a transaction's request; a mutation's is built from `change` and `result`.
    reply: Option<Box<Reply>>,
}

impl Proposal {
    /// Its answer once acknowledged.
    fn answer(&mut self) -> Reply {
        let (change, result) = (std::mem::take(&mut self.change), std::mem::take(&mut self.result));
        let entry = Some(crate::ack::EntryId { term: self.term, index: self.index });
        self.reply.take().map_or(Reply::Mutated { ts: self.ts, change, result, entry }, |r| *r)
    }
}

/// What a write request does: a mutation of the layer above, or a transaction's command (008).
pub(crate) enum Work {
    Mutation(Box<dyn Mutation>),
    Txn(Box<TxnOp>),
}

impl MutState {
    /// The proposal of a write the core is working on.
    fn proposal(&mut self) -> &mut Proposal {
        match self {
            MutState::Proposed(p) => p,
            MutState::Latch | MutState::Read(_) | MutState::Answer(_) => {
                unreachable!("only a proposed write waits")
            }
        }
    }
}

/// A write request; `W` is its work, [`Work`] while it waits, a mutation's or a transaction's
/// command alone once its step knows which ([`MutReq::split`]).
pub(crate) struct MutReq<W = Work> {
    g: GroupId,
    /// Term of the leader whose latches it holds.
    term: u64,
    keys: Vec<Vec<u8>>,
    work: W,
    dedup: Option<DedupKey>,
    ack: AckWhen,
    state: MutState,
    /// It already waited for a latch (counted once, FR-022).
    waited: bool,
    /// It takes its latches only once the pending writes of its keys are applied (FR-029): its
    /// evaluation on them failed, and a failure answers only what is committed.
    settled: bool,
    /// The mark's physical part past which the leader no longer evaluates it (009 FR-006): the
    /// operation that sent it may have ended and released what it read of the catalog.
    deadline: Option<u64>,
    /// What it read of its keys under the latch it holds, while blocks of the others are read.
    read: Partial,
    /// The block reads it waits for since it last missed one (`Lsm::block_reads_asked` then, 0
    /// if none): until they are back it reads nothing again (FR-037).
    read_due: u64,
    /// How many times it missed a block and waited for it.
    read_waits: u32,
    /// When it reached the core (012 FR-015).
    arrived: Nanos,
    /// Until when it sleeps for a row, unless the row wakes it before (033 FR-004).
    asleep_until: Nanos,
    /// The write rate let it in (FR-038).
    admitted: bool,
}

/// A write request split by its work (`MutReq::split`).
pub(crate) enum SplitReq {
    Mutation(MutReq<Box<dyn Mutation>>),
    Txn(MutReq<Box<TxnOp>>),
}

impl MutReq {
    /// The request with its work as a mutation's or a transaction's own: what the step of each
    /// does needs no second look at the kind.
    fn split(self) -> SplitReq {
        let (work, req) = self.take_work();
        match work {
            Work::Mutation(m) => SplitReq::Mutation(req.with_work(m)),
            Work::Txn(t) => SplitReq::Txn(req.with_work(t)),
        }
    }
}

impl<W> MutReq<W> {
    /// Its work, and the request without it.
    fn take_work(self) -> (W, MutReq<()>) {
        let MutReq {
            g,
            term,
            keys,
            work,
            dedup,
            ack,
            state,
            waited,
            settled,
            deadline,
            read,
            read_due,
            read_waits,
            arrived,
            asleep_until,
            admitted,
        } = self;
        let req = MutReq {
            g,
            term,
            keys,
            work: (),
            dedup,
            ack,
            state,
            waited,
            settled,
            deadline,
            read,
            read_due,
            read_waits,
            arrived,
            asleep_until,
            admitted,
        };
        (work, req)
    }
}

impl MutReq<()> {
    /// The request with work `work`.
    fn with_work<V>(self, work: V) -> MutReq<V> {
        let MutReq {
            g,
            term,
            keys,
            work: (),
            dedup,
            ack,
            state,
            waited,
            settled,
            deadline,
            read,
            read_due,
            read_waits,
            arrived,
            asleep_until,
            admitted,
        } = self;
        MutReq {
            g,
            term,
            keys,
            work,
            dedup,
            ack,
            state,
            waited,
            settled,
            deadline,
            read,
            read_due,
            read_waits,
            arrived,
            asleep_until,
            admitted,
        }
    }
}

impl From<MutReq<Box<dyn Mutation>>> for MutReq {
    fn from(m: MutReq<Box<dyn Mutation>>) -> MutReq {
        let (work, req) = m.take_work();
        req.with_work(Work::Mutation(work))
    }
}

impl From<MutReq<Box<TxnOp>>> for MutReq {
    fn from(m: MutReq<Box<TxnOp>>) -> MutReq {
        let (work, req) = m.take_work();
        req.with_work(Work::Txn(work))
    }
}

/// What a request read of its keys under one latch, key by key (`None`: not yet): the latch
/// keeps them as they are, so a step after a block came reads only the keys still missing.
#[derive(Default)]
pub(crate) enum Partial {
    /// Nothing read yet.
    #[default]
    Nothing,
    /// A write's visible versions.
    Visible(LatchId, Vec<Option<crate::push::Visible>>),
    /// A transaction's newest versions.
    Versions(LatchId, Vec<Option<Vec<teseladb_lsm::Item>>>),
}

enum GetState {
    /// A mark the client gave ahead of this node's wall clock: the read waits for the clock to
    /// reach it before the core confirms the leadership.
    Clock,
    /// The core confirms the leadership (its operation is in `RangeHost::ops`).
    Core,
    /// Waiting for the latches at its mark.
    Admit(Hlc),
    /// Reading the LSM at its mark.
    Read(Hlc),
    /// Scanning the LSM at its mark: the cursor keeps its place while a block is read.
    Scanning(Box<ScanState>),
    /// Reading what changed up to its mark.
    Changed(Hlc, Box<ChangedScan>),
    /// Reading its uncertainty window above its mark before the read (008 FR-008).
    Window(Hlc, Box<Window>),
    /// Reading the keys of a [`RowsScan::Keys`].
    Points(Box<Points>),
}

pub use crate::push::Row;

/// Where a node's wall clock is against the mark a client gave a read.
enum ClockAt {
    /// At or past it, or the read has no mark of the client's.
    Reached,
    /// Behind it, within the time a read waits for.
    Behind,
    /// Too far behind it to wait for.
    TooFar,
}

pub(crate) struct GetReq {
    g: GroupId,
    /// The key, or the start of a scan.
    key: Vec<u8>,
    /// A scan's end and the most documents it returns (`None`: a point read).
    scan: Option<(Vec<u8>, usize)>,
    /// A scan from the last key down (H-003).
    backward: bool,
    /// The mark it reads at, if the client gave one (`get_at`); otherwise the clock's.
    at: Option<Hlc>,
    /// The range's GC threshold when the read arrived: a read below it fails (FR-013).
    gc_floor: Hlc,
    concern: ReadConcern,
    state: GetState,
    /// It already waited for a latch (counted once, FR-022).
    waited: bool,
    /// When it entered the state it is in, for the time each wait takes (012 FR-015).
    since: Nanos,
    /// What the reader knows about the transactions whose intents it may meet (008).
    view: TxnView,
    /// The end of its uncertainty window, for a mark from another node's clock (008 FR-008).
    uncertain_to: Option<Hlc>,
    /// The top-level fields whose columns a scan in key order takes in place of whole data blocks
    /// (010 FR-033): the answer is then [`Reply::Pieces`].
    columns: Option<std::sync::Arc<[String]>>,
    /// What rules out the data blocks of a scan in key order by their zone maps (004 FR-039).
    prune: Option<crate::push::BlockFilter>,
    /// Which stored documents the reader of a scan in key order keeps (010 FR-027): the answer
    /// is then [`Reply::Pieces`], with or without columns.
    keep: Option<crate::push::RowKeep>,
    /// How a scan in key order gives the rows of SQL it reads, when it is not one by one (032 FR-008, FR-013).
    rows: Option<RowsScan>,
}

impl GetReq {
    /// The most documents a scan returns.
    fn limit(&self) -> usize {
        self.scan.as_ref().map_or(0, |s| s.1)
    }
}

/// A read with what its reader knows about transactions (008 FR-003): a point read of `key`, or a
/// scan of `[key, end)` of at most `limit` documents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadSpec {
    /// Range.
    pub g: GroupId,
    /// The key, or the start of a scan.
    pub key: Vec<u8>,
    /// A scan's end and the most documents it returns (`None`: a point read).
    pub scan: Option<(Vec<u8>, usize)>,
    /// A scan from the last key down, the documents nearest its end first (H-003).
    pub backward: bool,
    /// The mark it reads at (`None`: the clock's).
    pub at: Option<Hlc>,
    /// Read concern.
    pub concern: ReadConcern,
    /// Its own transaction and the ones it learned about.
    pub view: TxnView,
    /// The end of its uncertainty window (`None`: none), for a mark taken from another node's
    /// clock (008 FR-008).
    pub uncertain_to: Option<Hlc>,
}

/// What the reader of a scan with a filter gives it ([`RangeHost::scan_pruned`]): what rules
/// out its data blocks by their zone maps and, when it tells, which stored documents the reader
/// keeps.
pub type ReaderFilter = (crate::push::BlockFilter, Option<crate::push::RowKeep>);

/// What a scan knows of the documents its reader keeps, if anything: [`ReaderFilter`]'s parts,
/// each when it is given.
type ScanFilter = (Option<crate::push::BlockFilter>, Option<crate::push::RowKeep>);

/// A scan of `[start, end)` that returns at most `limit` documents.
pub struct ScanReq {
    /// Range.
    pub g: GroupId,
    /// First key.
    pub start: Vec<u8>,
    /// End (excluded).
    pub end: Vec<u8>,
    /// Read concern.
    pub concern: ReadConcern,
    /// Most documents.
    pub limit: usize,
    /// From the last key down, the documents nearest `end` first (H-003).
    pub backward: bool,
}

pub(crate) enum Req {
    Mut(MutReq),
    Get(GetReq),
    Changes(feed::FeedReq),
    Purge(PurgeReq),
    Round(RoundReq),
    Fence(fence::FenceReq),
    Barrier(barrier::BarrierWait),
}

impl Req {
    /// What the request is and where it waits, for an operator: its kind, range, state and
    /// first key in hexadecimal.
    fn describe(&self) -> String {
        let hex = |k: &[u8]| k.iter().map(|b| format!("{b:02x}")).collect::<String>();
        match self {
            Req::Mut(m) => {
                let state = match &m.state {
                    MutState::Latch => "waiting for latches",
                    MutState::Read(_) => "reading its keys",
                    MutState::Proposed(_) => "proposed",
                    MutState::Answer(_) => "confirming an answer",
                };
                let work = match &m.work {
                    Work::Txn(op) => {
                        let shown = format!("{op:?}");
                        let name =
                            shown.split([' ', '{', '(']).next().unwrap_or_default().to_owned();
                        format!("transaction {name}")
                    }
                    Work::Mutation(_) => "write".to_owned(),
                };
                let key = m.keys.first().map_or_else(String::new, |k| hex(k));
                format!("{work} of range {} {state}, key {key}, {} keys", m.g.0, m.keys.len())
            }
            Req::Get(r) => {
                let state = match &r.state {
                    GetState::Clock => "waiting for the clock",
                    GetState::Core => "confirming the leadership",
                    GetState::Admit(_) => "waiting for latches",
                    GetState::Read(_) => "reading",
                    GetState::Scanning(_) | GetState::Changed(..) => "scanning",
                    _ => "in another state",
                };
                format!("read of range {} {state}, key {}", r.g.0, hex(&r.key))
            }
            Req::Changes(_) => "change stream read".to_owned(),
            Req::Purge(_) => "purge".to_owned(),
            Req::Round(_) => "leadership round".to_owned(),
            Req::Fence(_) => "write fence".to_owned(),
            Req::Barrier(b) => format!("statement barrier of range {}", b.g.0),
        }
    }
}

/// The ranges of a core.
pub struct RangeHost {
    pub(crate) lsm: Rc<RefCell<Lsm>>,
    clock: NodeClock,
    /// The views of the ranges it leads, for reads outside the core (005 FR-028).
    views: crate::view::RangeViews,
    /// The latest `valid_until` each range's view was published with: a read outside the core
    /// may take its mark until then.
    views_until: BTreeMap<GroupId, Nanos>,
    /// Whether the views close idle ranges at the clock: a reader asked for closed marks within
    /// [`CLOSED_DEMAND_SPAN`].
    closed_demand: crate::closed_ts::ClosedDemand,
    /// Marks of the clock taken to close views (025 FR-023): stays at zero while no reader asks.
    view_clock_marks: u64,
    pub(crate) ranges: BTreeMap<GroupId, Range>,
    pub(crate) reqs: BTreeMap<ReqId, Req>,
    /// When each request was first seen waiting, and whether it was reported ([`Self::long_waits`]).
    seen: BTreeMap<ReqId, (Nanos, bool)>,
    pub(crate) ops: BTreeMap<OpId, ReqId>,
    replies: Vec<(ReqId, Result<Reply, RangeError>)>,
    /// Splits its leaders saw applied, for the embedder (007).
    splits: Vec<SplitDone>,
    /// Splits this host's leaders dropped since the last call, with why (007 FR-005).
    split_drops: Vec<(GroupId, String)>,
    /// Barriers this host's leaders failed with `EntryLost` since the last call, with where the
    /// entry stood against the leader's log (005 FR-036).
    lost_entries: Vec<(GroupId, String)>,
    next: ReqId,
    /// Latches of writes that failed with an uncertain outcome, `(range, term, latch, index)`: the
    /// entry may still be applied at its mark, so the reads above it wait until it is or the term
    /// ends.
    uncertain: Vec<(GroupId, u64, LatchId, u64)>,
    /// The requests that wait for a latch, and those that may go on since it was let go.
    waiting: waiting::Waiting,
    /// Ranges that Group 0 moves to another core of the node (007 FR-011): their writes are
    /// refused before the proposal, so that none goes into the log past `Relocate` (H-025).
    moving: BTreeSet<GroupId>,
    /// Every node reads the writes that carry their change of documents (007 FR-039): the
    /// leaders write them.
    counted_writes: bool,
    /// Whether every node reads the writes whose records keep their greatest key (FR-022).
    reaching_records: bool,
    counted_resolutions: bool,
    /// Whether every node reads the writes that number their new documents (009 FR-023).
    local_ids: bool,
    /// Whether every node reads the changes of documents that carry their bytes
    /// ([`crate::command::FORMAT_SIZED`]): the leaders write them, and recount the bytes too.
    sized_counts: bool,
    wall_ms: u64,
    /// Monotonic time of the last call.
    now: Nanos,
    /// The GC thresholds last handed to the LSM (FR-013).
    pub(crate) gc_handed: Option<Vec<(GroupId, Hlc)>>,
    /// The released windows last handed to the LSM, by range (025 FR-065).
    pub(crate) released_handed:
        std::collections::BTreeMap<GroupId, Vec<teseladb_lsm::ReleasedDrop>>,
    /// The spans of the derived writes of dropped search indexes last handed to the LSM (026
    /// FR-066).
    pub(crate) dropped_handed: Vec<(Vec<u8>, Vec<u8>)>,
    /// This replica's sums for the leaders (FR-014).
    pub(crate) reports: Vec<Report>,
    /// The replicas this leader marked for rebuild.
    pub(crate) rebuilds: Vec<Rebuild>,
    /// Operations per second above which a range splits by load (007 FR-006).
    load_split_ops: u64,
    /// History each range keeps, in cluster time (007 FR-019).
    pub(crate) gc_ttl_ms: u64,
    /// The rate at which new writes are admitted while the LSM asks to slow down (FR-038).
    throttle: crate::throttle::WriteThrottle,
    /// What the leaders of the core keep in memory of the transactions of SQL that have not ended (033 FR-004).
    kept_bytes: Arc<AtomicUsize>,
    /// The requests by which a leader puts some of that in the log, with their range and transaction.
    flushes: BTreeMap<ReqId, (GroupId, crate::intents::TxnId)>,
    /// What some leader went with before it was in the log.
    lost_rows: Vec<rows::LostRows>,
    /// The parts of commits of several ranges that its leaders were asked for (033 FR-022).
    joints: joint::Parts,
}

fn op_error(e: OpError) -> RangeError {
    match e {
        OpError::NotLeader { hint } => RangeError::NotLeader { hint },
        // Another leader's entry took its index: the client retries with the new leader.
        OpError::ProposalDropped => RangeError::NotLeader { hint: NodeId(0) },
        OpError::Timeout => RangeError::Timeout,
        OpError::Overloaded => RangeError::Overloaded,
        // It will never fit: retrying does not help (the reference server's `BSONObjectTooLarge`).
        OpError::TooLarge => RangeError::TooLarge,
        OpError::GroupNotFound => RangeError::OutOfRange,
        _ => RangeError::Unavailable,
    }
}

/// The error a write gives for a fault of the read of its documents.
fn read_error(e: ReadFault) -> RangeError {
    match e {
        ReadFault::Intents(owners) => {
            owners.into_iter().next().map_or(RangeError::Unavailable, RangeError::IntentConflict)
        }
        ReadFault::Unavailable => RangeError::Unavailable,
        ReadFault::Uncertain(ts) => RangeError::ReadUncertain { ts },
    }
}

/// The end of `q`'s uncertainty window. The variant reads without one: a version written before
/// the read began on a node whose clock is ahead stays out of it (008 T024).
fn window_of(q: &GetReq) -> Option<Hlc> {
    q.uncertain_to.filter(|_| !cfg!(teseladb_bug = "zero_uncertainty"))
}

/// The state that reads `q` at mark `ts`: a point read, or a scan.
fn reading(lsm: &RefCell<Lsm>, q: &GetReq, ts: Hlc) -> GetState {
    match &q.scan {
        Some((end, _)) => {
            let mark = (ts, window_of(q));
            if let Some(RowsScan::Changed { since }) = q.rows {
                let marks = (since, mark.0, mark.1);
                let own = q.view.own.is_some();
                let scan = ChangedScan::new(lsm, (&q.key, end), marks, own, q.limit());
                return GetState::Changed(ts, Box::new(scan));
            }
            let scan = ScanState::new(lsm, (&q.key, end), mark, &q.view, q.backward);
            let scan = match &q.columns {
                Some(want) => scan.with_columns(want.clone()),
                None => scan,
            };
            let scan = match &q.prune {
                Some(prune) => scan.with_prune(prune.clone()),
                None => scan,
            };
            let scan = match &q.rows {
                Some(rows) => rows.open(scan),
                None => scan,
            };
            GetState::Scanning(Box::new(match &q.keep {
                Some(keep) => scan.with_keep(keep.clone()),
                None => scan,
            }))
        }
        None => GetState::Read(ts),
    }
}

/// The error a read at mark `at` gives for a fault.
fn read_fault(e: ReadFault, at: Hlc) -> RangeError {
    match e {
        ReadFault::Intents(owners) => RangeError::ReadIntent { owners, at },
        ReadFault::Unavailable => RangeError::Unavailable,
        ReadFault::Uncertain(ts) => RangeError::ReadUncertain { ts },
    }
}

impl RangeHost {
    /// The host of a core with this LSM and the node's clock.
    pub fn new(lsm: Rc<RefCell<Lsm>>, clock: NodeClock) -> RangeHost {
        RangeHost {
            lsm,
            clock,
            throttle: crate::throttle::WriteThrottle::default(),
            kept_bytes: Arc::default(),
            flushes: BTreeMap::new(),
            lost_rows: Vec::new(),
            joints: joint::Parts::default(),
            views: crate::view::RangeViews::default(),
            views_until: BTreeMap::new(),
            closed_demand: crate::closed_ts::ClosedDemand::default(),
            view_clock_marks: 0,
            ranges: BTreeMap::new(),
            reqs: BTreeMap::new(),
            seen: BTreeMap::new(),
            ops: BTreeMap::new(),
            replies: Vec::new(),
            splits: Vec::new(),
            split_drops: Vec::new(),
            lost_entries: Vec::new(),
            next: 1,
            uncertain: Vec::new(),
            waiting: waiting::Waiting::default(),
            moving: BTreeSet::new(),
            counted_writes: false,
            reaching_records: false,
            local_ids: false,
            sized_counts: false,
            counted_resolutions: false,
            wall_ms: 0,
            now: Nanos::ZERO,
            gc_handed: None,
            released_handed: std::collections::BTreeMap::new(),
            dropped_handed: Vec::new(),
            reports: Vec::new(),
            rebuilds: Vec::new(),
            load_split_ops: crate::load::LOAD_SPLIT_OPS,
            gc_ttl_ms: crate::gc::GC_TTL_MS,
        }
    }

    /// Operations per second above which a range splits by load (007 FR-006), for the ranges this
    /// host leads and those it will. The ones it led kept the value of when they took the term: a
    /// threshold raised to stop the cuts went on cutting them (26-12-2026).
    pub fn set_load_split_ops(&mut self, ops: u64) {
        self.load_split_ops = ops;
        for l in self.ranges.values_mut().filter_map(|r| r.leader.as_mut()) {
            l.load.set_threshold(ops);
        }
    }

    /// History each range this host leads keeps (`teselaHistoryRetention`, 007 FR-019): its next
    /// GC threshold is «now − ttl»; a threshold already raised never goes down. A new value
    /// brings the next round of each leader forward to now: it was due one period of the old
    /// value away, a minute after the window went from an hour to a second (H-054).
    pub fn set_gc_ttl_ms(&mut self, ttl_ms: u64) {
        if ttl_ms == self.gc_ttl_ms {
            return;
        }
        self.gc_ttl_ms = ttl_ms;
        for l in self.ranges.values_mut().filter_map(|r| r.leader.as_mut()) {
            let round = l.round(Periodic::Gc);
            if matches!(round, Round::Idle(_)) {
                *round = Round::Idle(0);
            }
        }
    }

    /// Counts an operation of range `g` on the keys from `first` to `last` if this host leads it.
    fn count_load(&mut self, g: GroupId, (first, last): (&[u8], &[u8]), now: Nanos) {
        if let Some(l) = self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut()) {
            l.load.record_span(first, last, now);
        }
    }

    /// The key at which range `g` splits by load, once this host led it above the threshold for
    /// 10 s (007 FR-006); asking starts the count again.
    pub fn load_cut(&mut self, g: GroupId, now: Nanos) -> Option<Vec<u8>> {
        let r = self.ranges.get_mut(&g)?;
        let start = r.start.clone();
        r.leader.as_mut()?.load.cut(now, &start)
    }

    /// Operations per second range `g` served in the last whole second (0 if this host does not
    /// lead it).
    pub fn load(&self, g: GroupId) -> u64 {
        self.ranges.get(&g).and_then(|r| r.leader.as_ref()).map_or(0, |l| l.load.ops_per_second())
    }

    /// Range `g` covers `[start, end)` on this core.
    pub fn add_range(&mut self, g: GroupId, start: Vec<u8>, end: Vec<u8>) {
        self.ranges.insert(
            g,
            Range {
                start,
                end,
                leader: None,
                sum: Computer::default(),
                counters: Counters::default(),
                genesis: None,
                frozen: false,
            },
        );
    }

    /// Range `g` leaves this core's host (FR-014: its replica is rebuilt; 007: a merge absorbed
    /// it): its requests end with `NotLeader` and no hint, so that their clients ask again, but a
    /// proposed write ends in doubt (`EntryLost`; a transaction's request, `Unavailable`), since it
    /// may still be applied; what it had with the core is forgotten. `false` if the host did not have it.
    pub fn remove_range(&mut self, g: GroupId) -> bool {
        self.note_lost_rows(g);
        if self.ranges.remove(&g).is_none() {
            return false;
        }
        self.waiting.forget(g);
        // The clients' requests are answered; the leader's own rounds and purges just end.
        // A proposed write may still be applied: its client learns that its outcome is unknown.
        let gone: Vec<(ReqId, Option<RangeError>)> = self
            .reqs
            .iter()
            .filter_map(|(id, r)| match r {
                // A plain write is in doubt as after a change of leader (F025): the range moved
                // or merged, the node did not stop. A transaction's request keeps `Unavailable`,
                // which its coordinator reads as an unknown outcome.
                Req::Mut(MutReq {
                    g: rg,
                    state: MutState::Proposed(_),
                    work: Work::Mutation(_),
                    ..
                }) => (*rg == g).then_some((*id, Some(RangeError::EntryLost))),
                Req::Mut(MutReq { g: rg, state: MutState::Proposed(_), .. }) => {
                    (*rg == g).then_some((*id, Some(RangeError::Unavailable)))
                }
                Req::Mut(MutReq { g: rg, .. })
                | Req::Get(GetReq { g: rg, .. })
                | Req::Changes(feed::FeedReq { g: rg, .. }) => {
                    (*rg == g).then_some((*id, Some(RangeError::NotLeader { hint: NodeId(0) })))
                }
                Req::Purge(PurgeReq { g: rg, .. }) | Req::Round(RoundReq { g: rg, .. }) => {
                    (*rg == g).then_some((*id, None))
                }
                // A `Fence` may still be applied; asking again changes nothing.
                Req::Fence(fence::FenceReq { g: rg, .. }) => {
                    (*rg == g).then_some((*id, Some(RangeError::Unavailable)))
                }
                // Asked again where the range went.
                Req::Barrier(b) => {
                    (b.g == g).then_some((*id, Some(RangeError::NotLeader { hint: NodeId(0) })))
                }
            })
            .collect();
        for (id, answer) in gone {
            self.reqs.remove(&id);
            self.ops.retain(|_, r| *r != id);
            if let Some(e) = answer {
                self.reply(id, Err(e));
            }
        }
        self.uncertain.retain(|(rg, ..)| *rg != g);
        self.reports.retain(|r| r.range != g);
        self.rebuilds.retain(|r| r.range != g);
        true
    }

    /// The ranges that Group 0 moves from this core to another one of the node (007 FR-011). A
    /// write of one of them that reaches its proposal is refused with `NotLeader` and no hint: the
    /// `Relocate` entry hands the log past it to the new core, and the old core could only answer
    /// such a write that its outcome is unknown (H-025). A move called off lets them through again.
    pub fn set_moving(&mut self, groups: impl IntoIterator<Item = GroupId>) {
        self.moving = groups.into_iter().collect();
    }

    /// Whether every node of the cluster reads the writes that carry their change of each
    /// collection's documents (007 FR-039): from then on this core's leaders write them.
    pub fn set_counted_writes(&mut self, on: bool) {
        self.counted_writes = on;
    }

    /// Whether every node reads the writes whose idempotence records keep the greatest data key
    /// they wrote ([`crate::command::KIND_WRITE_REACHING`], FR-022): only then does a leader
    /// write them, counted as well.
    pub fn set_reaching_records(&mut self, on: bool) {
        self.reaching_records = on;
    }

    /// Whether every node reads the writes that number their new documents (009 FR-023,
    /// [`crate::command::FORMAT_LOCAL_IDS`]): only then does a leader give them local
    /// identifiers; otherwise they keep none.
    pub fn set_local_ids(&mut self, on: bool) {
        self.local_ids = on;
    }

    /// Whether a transaction's commit says how it changes each collection's live documents
    /// ([`crate::command::KIND_RESOLVE_INTENTS_COUNTED`]): only once every node reads that format.
    pub fn set_counted_resolutions(&mut self, on: bool) {
        self.counted_resolutions = on;
    }

    /// Whether every node reads the changes of documents that carry their bytes of BSON and of
    /// keys ([`crate::command::KIND_WRITE_SIZED`], 007 FR-039): only then does a leader write
    /// them and recount the bytes.
    pub fn set_sized_counts(&mut self, on: bool) {
        self.sized_counts = on;
    }

    /// Whether range `g` is on its way to another core.
    pub(crate) fn is_moving(&self, g: GroupId) -> bool {
        // What its leader keeps in memory goes to the log first, before the entry that moves the range (033 FR-004).
        let leader = self.ranges.get(&g).and_then(|r| r.leader.as_ref());
        self.moving.contains(&g) && leader.is_none_or(|l| l.rows.drain())
    }

    /// The core's LSM.
    pub fn lsm(&self) -> &Rc<RefCell<Lsm>> {
        &self.lsm
    }

    /// The metrics of range `g` on this replica (FR-022), if this host has it.
    pub fn metrics<S: StateMachine>(
        &self,
        core: &MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) -> Option<RangeMetrics> {
        let r = self.ranges.get(&g)?;
        let (lease_reads, read_index_reads) = core.read_counts(g).unwrap_or_default();
        Some(RangeMetrics {
            applied_index: core.status(g).map_or(0, |st| st.applied),
            propose_latency: r.counters.propose_latency.clone(),
            lease_reads,
            read_index_reads,
            latch_waits: r.counters.latch_waits,
            clock_offset_ms: core.clock_offset(now),
        })
    }

    /// A request of range `g`, which this host leads, waits for a latch.
    fn count_wait(&mut self, g: GroupId) {
        self.ranges.get_mut(&g).expect("a range of this host").counters.latch_waits += 1;
    }

    /// The answers since the last call.
    pub fn take_replies(&mut self) -> Vec<(ReqId, Result<Reply, RangeError>)> {
        std::mem::take(&mut self.replies)
    }

    /// The mark and the leader's term of write `id` while it is proposed and not answered (an
    /// ordered batch proposes a document after the ones before it, FR-023).
    pub fn proposed(&self, id: ReqId) -> Option<(Hlc, u64)> {
        match self.reqs.get(&id)? {
            Req::Mut(MutReq { term, state: MutState::Proposed(p), .. }) => Some((p.ts, *term)),
            Req::Mut(_)
            | Req::Get(_)
            | Req::Changes(_)
            | Req::Purge(_)
            | Req::Round(_)
            | Req::Fence(_)
            | Req::Barrier(_) => None,
        }
    }

    fn reply(&mut self, id: ReqId, r: Result<Reply, RangeError>) {
        // A part of a commit of several ranges that ends before it is ready leaves its commit to refuse (033 FR-022).
        self.joints.answered(id);
        // Nobody waits for what the leader puts in the log on its own: what could not be goes again.
        if let Some((g, txn)) = self.flushes.remove(&id) {
            if let Some(l) = self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut()) {
                l.rows.flushed(txn);
            }
            return;
        }
        self.replies.push((id, r));
    }

    /// Cluster time in milliseconds: the node's clock, never behind its wall clock.
    pub(crate) fn cluster_ms(&self) -> u64 {
        self.clock.0.peek().physical.max(self.wall_ms)
    }

    pub(crate) fn new_id(&mut self) -> ReqId {
        let id = self.next;
        self.next += 1;
        id
    }

    /// Whether range `g` is on this core and holds `key`.
    fn covers(&self, g: GroupId, key: &[u8]) -> bool {
        // Faulty variant (007 T017): a range frozen for a merge goes on taking writes.
        #[cfg(teseladb_bug = "merge_without_freeze")]
        let frozen_ok = |_: &&Range| true;
        #[cfg(not(teseladb_bug = "merge_without_freeze"))]
        let frozen_ok = |r: &&Range| !r.frozen;
        self.ranges
            .get(&g)
            .filter(frozen_ok)
            .is_some_and(|r| r.start.as_slice() <= key && key < r.end.as_slice())
    }

    /// A write.
    pub fn mutate<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        w: WriteReq,
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        let WriteReq { g, keys, m, dedup, wc } = w;
        self.submit(core, (g, keys, Work::Mutation(m), dedup, wc), None, (now, wall_ms))
    }

    /// A write that the leader evaluates only at a mark whose physical part is at most
    /// `deadline`; past it the write answers [`RangeError::Timeout`] and writes nothing (009
    /// FR-006).
    pub fn mutate_until<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        w: WriteReq,
        deadline: u64,
        (now, wall_ms): (Nanos, u64),
    ) -> ReqId {
        let WriteReq { g, keys, m, dedup, wc } = w;
        self.submit(core, (g, keys, Work::Mutation(m), dedup, wc), Some(deadline), (now, wall_ms))
    }

    /// A write request: a mutation or a transaction's command.
    fn submit<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (g, keys, work, dedup, wc): (GroupId, Vec<Vec<u8>>, Work, Option<DedupKey>, WriteConcern),
        deadline: Option<u64>,
        (now, wall_ms): (Nanos, u64),
    ) -> ReqId {
        self.wall_ms = wall_ms;
        self.now = now;
        let id = self.new_id();
        if keys.is_empty() || !keys.iter().all(|k| self.covers(g, k)) {
            self.reply(id, crossing(&keys, |k| self.covers(g, k), &work));
            return id;
        }
        // A mutation counts once proposed, with the keys it writes (`RangeHost::propose`).
        if matches!(work, Work::Txn(_)) {
            self.count_load(g, span_of(&keys), now);
        }
        let replicas = core.conf(g).map_or(1, |c| c.voters.len() + c.learners.len());
        let Ok(ack) = ack_when(wc, replicas) else {
            self.reply(id, Err(RangeError::Unsatisfiable));
            return id;
        };
        // Level 0 past its rejection limit: no new write until compaction empties it (004
        // `lsm-api.md`; entries already in the log still apply).
        if self.lsm.borrow().pressure() == Pressure::Reject {
            self.reply(id, Err(RangeError::Overloaded));
            return id;
        }
        self.refresh(core, g);
        let (state, waited) = (MutState::Latch, false);
        let req = MutReq {
            g,
            term: 0,
            keys,
            work,
            dedup,
            ack,
            state,
            waited,
            settled: false,
            deadline,
            read: Partial::Nothing,
            read_due: 0,
            read_waits: 0,
            arrived: now,
            asleep_until: Nanos::ZERO,
            admitted: false,
        };
        self.reqs.insert(id, Req::Mut(req));
        self.step(core, id, now);
        id
    }

    /// A deletion of one document: a write whose mutation deletes the version it finds.
    pub fn delete<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        d: DeleteReq,
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        let DeleteReq { g, key, dedup, wc } = d;
        let m = Box::new(DeleteDoc(key.clone()));
        self.mutate(core, WriteReq { g, keys: vec![key], m, dedup, wc }, now, wall_ms)
    }

    /// A read of `key` with read concern `concern`.
    pub fn get<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        key: &[u8],
        concern: ReadConcern,
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        self.wall_ms = wall_ms;
        self.now = now;
        let req = GetReq {
            g,
            key: key.to_vec(),
            scan: None,
            backward: false,
            at: None,
            gc_floor: ZERO,
            concern,
            state: GetState::Core,
            waited: false,
            since: now,
            view: TxnView::default(),
            uncertain_to: None,
            columns: None,
            prune: None,
            keep: None,
            rows: None,
        };
        self.read(core, req, (true, true), now)
    }

    /// A read of `key` at mark `ts` (contract `ReadSpec::ts`): once this node's wall clock reaches
    /// `ts`, the core confirms the leadership, then the read waits for the writes proposed at or
    /// below `ts` and enters the read cache there, so that nothing is written below it later.
    pub fn get_at<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        key: &[u8],
        ts: Hlc,
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        self.wall_ms = wall_ms;
        self.now = now;
        let concern = ReadConcern::Linearizable;
        let req = GetReq {
            g,
            key: key.to_vec(),
            scan: None,
            backward: false,
            at: Some(ts),
            gc_floor: core.state_machine(g).map_or(ZERO, RangeState::gc_threshold),
            concern,
            state: GetState::Core,
            waited: false,
            since: now,
            view: TxnView::default(),
            uncertain_to: None,
            columns: None,
            prune: None,
            keep: None,
            rows: None,
        };
        self.read(core, req, (true, true), now)
    }

    /// A read with what its reader knows about transactions (008): at the mark it gives, or at
    /// the clock's.
    pub fn read_with<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        spec: ReadSpec,
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        self.read_spec(core, (spec, None), true, (now, wall_ms))
    }

    /// A scan of rows of SQL in key order, as [`RangeHost::read_with`] reads it, that does not give them one by one (032
    /// FR-008, FR-013): its answer is [`Reply::Pieces`] or [`Reply::Pushed`]. One from the last key down gives its rows.
    pub fn scan_rows<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (spec, rows): (ReadSpec, RowsScan),
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        let rows = (spec.scan.is_some() && !spec.backward).then_some(rows);
        self.read_spec(core, (spec, rows), true, (now, wall_ms))
    }

    /// [`RangeHost::read_with`]; `alone` as in [`RangeHost::read`].
    fn read_spec<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (spec, rows): (ReadSpec, Option<RowsScan>),
        alone: bool,
        (now, wall_ms): (Nanos, u64),
    ) -> ReqId {
        self.wall_ms = wall_ms;
        self.now = now;
        let ReadSpec { g, key, scan, backward, at, concern, view, uncertain_to } = spec;
        let ends_inside = scan.as_ref().is_none_or(|(end, _)| {
            let keys_inside = match &rows {
                Some(RowsScan::Keys(keys)) => points::are_inside(keys, (&key, end)),
                _ => true,
            };
            self.ranges.get(&g).is_some_and(|r| *end <= r.end) && key < *end && keys_inside
        });
        let gc_floor = match at {
            Some(_) => core.state_machine(g).map_or(ZERO, RangeState::gc_threshold),
            None => ZERO,
        };
        let concern = if at.is_some() { ReadConcern::Linearizable } else { concern };
        let req = GetReq {
            g,
            key,
            scan,
            backward,
            at,
            gc_floor,
            concern,
            state: GetState::Core,
            waited: false,
            since: now,
            view,
            uncertain_to,
            columns: None,
            prune: None,
            keep: None,
            rows,
        };
        self.read(core, req, (ends_inside, alone), now)
    }

    /// A scan in key order of `spec`, at the mark it gives (a SQL fragment's, 025 FR-023), that
    /// passes over the data blocks `prune` rules out by their zone maps (004 FR-039, 025 FR-052):
    /// what [`RangeHost::read_with`] reads, for a reader with a filter whose range's view did not
    /// serve it. Without `keep` its answer is the rows, as a scan's.
    pub fn scan_pruned_at<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (spec, (prune, keep)): (ReadSpec, ReaderFilter),
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        self.wall_ms = wall_ms;
        self.now = now;
        let ReadSpec { g, key, scan, backward, at, concern, view, uncertain_to } = spec;
        let ends_inside = scan.as_ref().is_some_and(|(end, _)| {
            self.ranges.get(&g).is_some_and(|r| *end <= r.end) && key < *end
        });
        let gc_floor = match at {
            Some(_) => core.state_machine(g).map_or(ZERO, RangeState::gc_threshold),
            None => ZERO,
        };
        let concern = if at.is_some() { ReadConcern::Linearizable } else { concern };
        // Backward scans read every block, as `scan_pruned`'s.
        let (prune, keep) = match backward {
            true => (None, None),
            false => (Some(prune), keep),
        };
        let req = GetReq {
            g,
            key,
            scan,
            backward,
            at,
            gc_floor,
            concern,
            state: GetState::Core,
            waited: false,
            since: now,
            view,
            uncertain_to,
            columns: None,
            prune,
            keep,
            rows: None,
        };
        self.read(core, req, (ends_inside, true), now)
    }

    /// The point reads of one request (the documents of an index scan's entries, 010 FR-027),
    /// each with its own answer. For the range's load (007 FR-006) they are the one operation
    /// their request is, on the keys from the first to the last of each range: counted one by
    /// one, the lookups another node sent of an aggregation by index went past the threshold on
    /// their own (002 run `c1n3`: 47 keys to a request, 20 cuts in 300 s).
    pub fn read_batch<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        specs: Vec<ReadSpec>,
        now: Nanos,
        wall_ms: u64,
    ) -> Vec<ReqId> {
        let mut keys: BTreeMap<GroupId, Vec<Vec<u8>>> = BTreeMap::new();
        for spec in &specs {
            if self.covers(spec.g, &spec.key) {
                keys.entry(spec.g).or_default().push(spec.key.clone());
            }
        }
        for (g, keys) in &keys {
            self.count_load(*g, span_of(keys), now);
        }
        specs
            .into_iter()
            .map(|spec| self.read_spec(core, (spec, None), false, (now, wall_ms)))
            .collect()
    }

    /// A scan.
    pub fn scan<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        r: ScanReq,
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        self.scan_with(core, (r, None, (None, None)), now, wall_ms)
    }

    /// A scan in key order that takes the data blocks it may as their columns of the top-level
    /// fields `columns` (010 FR-033): its answer is [`Reply::Pieces`], rows and batches in key
    /// order, each batch counting its documents in the scan's limit.
    pub fn scan_columns<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (r, columns): (ScanReq, std::sync::Arc<[String]>),
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        let columns = (!r.backward).then_some(columns);
        self.scan_with(core, (r, columns, (None, None)), now, wall_ms)
    }

    /// A scan in key order for a reader with a filter: it passes over the data blocks `prune`
    /// rules out by their zone maps (004 FR-039), whose documents the reader would not keep,
    /// and takes the others as [`RangeHost::scan_columns`] does when `columns` is given, or as
    /// [`RangeHost::scan`] does. With `keep` its answer is [`Reply::Pieces`], and the documents
    /// `keep` rules out come in it as documents passed over, which the scan does not copy (010
    /// FR-027).
    pub fn scan_pruned<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (r, columns, (prune, keep)): (ScanReq, Option<std::sync::Arc<[String]>>, ReaderFilter),
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        let (columns, filter) = match r.backward {
            true => (None, (None, None)),
            false => (columns, (Some(prune), keep)),
        };
        self.scan_with(core, (r, columns, filter), now, wall_ms)
    }

    fn scan_with<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (r, columns, (prune, keep)): (ScanReq, Option<std::sync::Arc<[String]>>, ScanFilter),
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        self.wall_ms = wall_ms;
        self.now = now;
        let ScanReq { g, start, end, concern, limit, backward } = r;
        // The scan stays inside the range: its start is checked with the keys, its end here.
        let ends_inside = self.ranges.get(&g).is_some_and(|r| end <= r.end) && start < end;
        let scan = Some((end, limit));
        let req = GetReq {
            g,
            key: start,
            scan,
            backward,
            at: None,
            gc_floor: ZERO,
            concern,
            state: GetState::Core,
            waited: false,
            since: now,
            view: TxnView::default(),
            uncertain_to: None,
            columns,
            prune,
            keep,
            rows: None,
        };
        self.read(core, req, (ends_inside, true), now)
    }

    /// Read `req`; `alone`: it is an operation of its own for the range's load (007 FR-006),
    /// and not one of the reads of a request that was counted once ([`RangeHost::read_batch`]).
    fn read<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        req: GetReq,
        (ends_inside, alone): (bool, bool),
        now: Nanos,
    ) -> ReqId {
        let id = self.new_id();
        if !ends_inside || !self.covers(req.g, &req.key) {
            self.reply(id, Err(RangeError::OutOfRange));
            return id;
        }
        if alone {
            let last = match &req.rows {
                Some(RowsScan::Keys(keys)) => keys.last(),
                _ => None,
            };
            self.count_load(req.g, (&req.key, last.unwrap_or(&req.key)), now);
        }
        // Faulty variant (005 T017): a node that believes it leads serves the read at once, without
        // a lease or ReadIndex, also after a partition took its leadership.
        #[cfg(teseladb_bug = "stale_lease_read")]
        if self.ranges.get(&req.g).is_some_and(|r| r.leader.is_some())
            && let Some(ts) = core.read_mark(now)
        {
            let req = GetReq { state: GetState::Admit(ts), ..req };
            self.reqs.insert(id, Req::Get(req));
            self.step(core, id, now);
            return id;
        }
        match self.clock_at(core, &req) {
            ClockAt::Reached => self.confirm(core, id, req, now),
            ClockAt::Behind => {
                self.reqs.insert(id, Req::Get(GetReq { state: GetState::Clock, ..req }));
            }
            ClockAt::TooFar => self.reply(id, Err(RangeError::Timeout)),
        }
        id
    }

    /// Where this node's clocks are against the mark read `q` was given, if any (005 FR-032). The
    /// mark is reached at or below the wall clock the core read at the start of this turn, and
    /// also above it once the node's clock reached it while it may give out marks
    /// ([`MultiRaftCore::clock_reached`]): the read is then at or below the mark a read without
    /// one would take now, and is served as that one is, after a round of its own confirms the
    /// leadership (a read at a mark is linearizable) and carries the clock to the voters.
    ///
    /// The node's clock runs ahead of its wall clock after a replica of the node wins a term,
    /// which raises it to the start of that term's read cache, 250 ms above the wall clock
    /// (FR-005). Every read at a mark the node gave in that time waited for the wall clock to
    /// pass it: 264 of them 194 ms each in a pass of the one-node load (002, series `s32`), and
    /// the first reads of a new collection 245 ms each on three nodes (`fresh_cluster.rs`).
    ///
    /// A mark above the node's clock, which a client or a faster node gives, waits for the wall
    /// clock as before: no round carried it, and the next leader's read cache may start below
    /// it (seed 1069 of `special-collections`).
    fn clock_at<S: StateMachine>(&self, core: &MultiRaftCore<S>, q: &GetReq) -> ClockAt {
        match q.at {
            None => ClockAt::Reached,
            Some(at) if at.physical <= self.wall_ms => ClockAt::Reached,
            Some(at) if core.clock_reached(at, self.now) => ClockAt::Reached,
            Some(at) if at.physical > self.wall_ms + FUTURE_READ_MS => ClockAt::TooFar,
            Some(_) => ClockAt::Behind,
        }
    }

    /// Asks the core to confirm the leadership for read `id`.
    fn confirm<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        q: GetReq,
        now: Nanos,
    ) {
        match core.read(q.g, q.concern.mode(), now) {
            Ok(op) => {
                self.ops.insert(op, id);
                self.reqs.insert(id, Req::Get(GetReq { state: GetState::Core, ..q }));
            }
            Err(e) => self.reply(id, Err(op_error(e))),
        }
    }

    /// A result of the core; `true` if it was one of the host's operations.
    pub fn on_done<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        op: OpId,
        r: Result<Done<S::Output>, OpError>,
    ) -> bool
    where
        S::Output: FenceOutcome,
    {
        // A part of a commit of several ranges is told first that it is in the log, or that it will not be (033 FR-022).
        if self.part_done(core, op, &r) {
            self.settle_joints(core);
            return true;
        }
        let Some(id) = self.ops.remove(&op) else { return false };
        // Requests with an operation in the core stay until it ends.
        let req = self.reqs.remove(&id).expect("an operation's request waits for it");
        match req {
            Req::Mut(MutReq { state: MutState::Answer(answer), .. }) => {
                self.reply(id, r.map_err(op_error).and(*answer));
            }
            Req::Mut(m) => {
                let r = r.map(|d| match &d {
                    Done::Applied(o) => fence::refusal(o),
                    _ => None,
                });
                self.mutation_done(core, id, m, r)
            }
            Req::Purge(p) => self.purge_done(p, r.map(|_| ())),
            Req::Round(p) => self.round_done(p),
            Req::Fence(f) => self.fence_done(id, f, r),
            // A barrier waits in the host and has no operation in the core.
            Req::Barrier(b) => {
                self.reqs.insert(id, Req::Barrier(b));
                return false;
            }
            // Only a stream's read at a mark has an operation in the core.
            Req::Changes(f) => self.changes_confirmed(core, id, f, r.is_ok()),
            // It told another voter to take its place since: whoever takes it knows only of the reads whose mark was
            // taken by then (005 FR-005). This one goes to that leader.
            Req::Get(q) if r.is_ok() && core.gave_way(q.g) => self.confirm(core, id, q, self.now),
            Req::Get(mut q) => match r {
                // The mark comes from the clock the core's clock rule checked (FR-006).
                Ok(_) => match q.at.or_else(|| core.read_mark(self.now)) {
                    Some(ts) => {
                        self.refresh(core, q.g);
                        record_wait(Stage::ReadConfirm, self.now, q.since);
                        q.since = self.now;
                        q.state = GetState::Admit(ts);
                        self.reqs.insert(id, Req::Get(q));
                        self.step(core, id, Nanos::ZERO);
                    }
                    None => self.reply(id, Err(RangeError::Overloaded)),
                },
                Err(e) => self.reply(id, Err(op_error(e))),
            },
        }
        true
    }

    /// Moves every request that can move and follows leadership changes; `true` if something
    /// changed.
    pub fn poll<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        now: Nanos,
        wall_ms: u64,
    ) -> bool {
        self.wall_ms = wall_ms;
        self.now = now;
        // The bounds the state machines applied, before any step that proposes: a cut from an
        // earlier leader's term may have been applied since the embedder last followed them.
        let mut moved = self.follow_bounds(core);
        let groups: Vec<GroupId> = self.ranges.keys().copied().collect();
        for g in groups {
            moved |= self.refresh(core, g);
            moved |= self.kept_step(core, g, now);
            moved |= self.split_step(core, g, now);
            moved |= self.genesis_step(core, g, now);
            moved |= self.merge_step(core, g, now);
        }
        moved |= self.settle_uncertain(core);
        {
            let lsm = self.lsm.borrow();
            self.throttle.observe(now, lsm.pressure(), lsm.write_debt());
        }
        // A frozen range runs no round: its state waits for the merge as it is.
        let led: Vec<GroupId> = self
            .ranges
            .iter()
            .filter(|(_, r)| r.leader.is_some() && !r.frozen)
            .map(|(g, _)| *g)
            .collect();
        for g in led {
            moved |= self.purge_step(core, g, now);
            moved |= self.round_step(core, g, Periodic::Gc, now);
            moved |= self.round_step(core, g, Periodic::Checksum, now);
            moved |= self.close_step(core, g, now);
            moved |= self.recount_step(core, g, now);
            moved |= self.keep_awake(core, g, now);
        }
        for id in self.take_due(now) {
            moved |= self.step(core, id, now);
        }
        self.settle_joints(core);
        self.publish_views(core, now);
        self.publish_txn_marks(core);
        moved
    }

    /// Publishes the transaction record mark of each range of the host when one moved (008
    /// FR-007, H-040): the node's reaper reads no range whose mark it saw empty.
    fn publish_txn_marks<S: StateMachine + RangeState>(&self, core: &MultiRaftCore<S>) {
        let published = self.views.txn_marks();
        let mark = |g: &GroupId| core.state_machine(*g).map(RangeState::txn_mark);
        let mut held = 0;
        let mut same = true;
        for (g, m) in self.ranges.keys().filter_map(|g| Some((g, mark(g)?))) {
            held += 1;
            same &= published.get(g) == Some(&m);
        }
        if !same || held != published.len() {
            let marks = self.ranges.keys().filter_map(|g| Some((*g, mark(g)?))).collect();
            self.views.publish_txn_marks(marks);
        }
    }

    /// Publishes the views of the ranges this host leads in `views`, which the node's handle
    /// reads (005 FR-028).
    pub fn set_views(&mut self, views: crate::view::RangeViews) {
        self.views = views;
    }

    /// Notes that reads of range `g` were served on other threads (005 FR-028). They are not
    /// load for its split (007 FR-006): they use no core, and a split whose half went to lead
    /// on another node would turn them into requests to that node. Counted, each key read as an
    /// operation, they cut the ranges of a three-node load 29 times in 300 s, between documents
    /// and their index entries, and the load lost 30 % of its operations (002 runs `d0n3` and
    /// `d0n3L`).
    pub fn read_outside(&mut self, g: GroupId, now: Nanos) {
        if let Some(l) = self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut()) {
            l.read_outside_at = Some(now);
        }
    }

    /// Reads of range `g` are coming that its view would serve if it were published (a count the
    /// view could not give went to the core): its group is kept awake as for reads served outside
    /// the core.
    pub fn note_reads<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) {
        if let Some(l) = self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut()) {
            l.read_outside_at = Some(now);
        }
        self.keep_awake(core, g, now);
    }

    /// Wakes the group of range `g` if it went quiescent while reads were served outside the core
    /// within [`READS_KEEP_AWAKE`]: a quiescent leader has no lease, so its view would not be
    /// published and those reads would go to the core (H-004 of the native tests). `true` if it
    /// woke it.
    fn keep_awake<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) -> bool {
        let read =
            self.ranges.get(&g).and_then(|r| r.leader.as_ref()).and_then(|l| l.read_outside_at);
        let recent = read.is_some_and(|at| now.0.saturating_sub(at.0) < READS_KEEP_AWAKE.0);
        recent && core.is_quiesced(g) && core.wake_leader(g)
    }

    /// The views of the ranges this host leads, for reads on other threads (005 FR-028).
    pub fn views(&self) -> crate::view::RangeViews {
        self.views.clone()
    }

    /// Publishes the LSM's version and a view of each range it leads and may serve reads of on
    /// other threads for [`VIEW_SPAN`]: caught up with its term, with the lease and the clock rule
    /// holding now and at the end of the span, and no merge or change of core in progress (the
    /// keys change range or core). The embedder takes the replies after `poll`, so a write is
    /// answered after the view that shows it.
    /// The requests that have waited longer than `limit` at `now` and were not reported yet,
    /// each described once: a request that never ends holds its latches and its client.
    pub fn long_waits(&mut self, now: Nanos, limit: Nanos) -> Vec<String> {
        let reqs = &self.reqs;
        self.seen.retain(|id, _| reqs.contains_key(id));
        let mut out = Vec::new();
        for (id, req) in &self.reqs {
            let (since, told) = self.seen.entry(*id).or_insert((now, false));
            if !*told && now.0.saturating_sub(since.0) >= limit.0 {
                *told = true;
                out.push(format!("{}{}{}", req.describe(), self.reading(req), self.blocker(req)));
            }
        }
        out
    }

    /// For a write that reads its keys: how many times it waited for blocks, and whether the reads it waits for now
    /// came back. One that never ends either asks for blocks without end or waits for one that the disk never gave.
    fn reading(&self, req: &Req) -> String {
        let Req::Mut(m) = req else { return String::new() };
        if !matches!(m.state, MutState::Read(_)) {
            return String::new();
        }
        let lsm = self.lsm.borrow();
        let back = if lsm.block_reads_back(m.read_due) { "back" } else { "not back" };
        format!(
            " ({} waits for blocks; the reads asked before number {} are {back}, of {} asked; {})",
            m.read_waits,
            m.read_due,
            lsm.block_reads_asked(),
            lsm.block_reads_probe()
        )
    }

    /// For a write waiting for latches: the write that holds them, and whether a request of
    /// this host still owns it (a latch no request owns is never released).
    fn blocker(&self, req: &Req) -> String {
        let Req::Mut(m) = req else { return String::new() };
        if !matches!(m.state, MutState::Latch) {
            return String::new();
        }
        let l = self.ranges.get(&m.g).and_then(|r| r.leader.as_ref());
        let Some((latch, pipelined)) = l.and_then(|l| l.latches.holder_of(&m.keys)) else {
            return "; no write holds its keys".to_owned();
        };
        let owner = self.reqs.values().find_map(|r| match r {
            Req::Mut(o) => match &o.state {
                MutState::Read(id) if *id == latch => {
                    Some(format!("{}{}", r.describe(), self.reading(r)))
                }
                MutState::Proposed(p) if p.latch == latch => Some(r.describe()),
                _ => None,
            },
            _ => None,
        });
        let uncertain = self.uncertain.iter().find(|(_, _, id, _)| *id == latch).map_or_else(
            || "no".to_owned(),
            |(_, term, _, index)| format!("term {term} index {index}"),
        );
        let leader_term = l.map_or(0, |l| l.term);
        format!(
            "; held by latch {} (pipelined {pipelined}, uncertain: {uncertain}, leader term \
             {leader_term}) of {}",
            latch.0,
            owner.unwrap_or_else(|| "no request of this host".to_owned())
        )
    }

    /// Whether no request waits in the host (H-037).
    pub fn idle(&self) -> bool {
        self.reqs.is_empty()
    }

    /// Whether a scan stopped at its step ([`crate::push::SCAN_STEP_ENTRIES`]) and goes on
    /// at the next [`poll`](RangeHost::poll), without waiting for anything to arrive: the
    /// embedder lets its shard run its other work and polls again at once.
    pub fn runnable(&self) -> bool {
        self.reqs.values().any(paused_scan)
    }

    /// Moves each scan that stopped at its entries one step on, and nothing else: going on with
    /// them costs their steps, not a whole [`poll`](RangeHost::poll) of every range.
    pub fn resume_scans<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        now: Nanos,
    ) {
        self.now = now;
        let ids: Vec<ReqId> =
            self.reqs.iter().filter(|(_, r)| paused_scan(r)).map(|(id, _)| *id).collect();
        for id in ids {
            self.step(core, id, now);
        }
    }

    fn publish_views<S: StateMachine + RangeState>(&mut self, core: &MultiRaftCore<S>, now: Nanos) {
        self.lsm.borrow().publish();
        let shared = self.lsm.borrow().shared();
        let until = now + VIEW_SPAN;
        let mut views = BTreeMap::new();
        // One mark of the clock for every view that closes at it (025 FR-023), taken only when one does: every write
        // after it takes a mark above it.
        let mut clock_mark: Option<Option<Hlc>> = None;
        // Only while a reader asks for closed marks (a SQL statement): without one, every view
        // closes at what its range applied (and at the leader's last closed mark it applied), so
        // the core reads neither the last index of each range nor the clock (FR-084). A mark
        // closed lower only sends more reads at a fixed mark to the core.
        let closing = self.closed_demand.closing(self.views.take_closed_ask(), now);
        // Once for all the ranges: it looks at every group of the core, and asked for each range a node with five
        // hundred of them spent its steps on it.
        let clock_serves = core.clock_serves(now) && core.clock_serves(until);
        for (g, r) in &mut self.ranges {
            let Some(l) = r.leader.as_mut() else { continue };
            // A range that splits keeps its view (FR-028, `spec/tla/SplitView.tla`): until its
            // cut is applied it holds all its keys and no write takes the ones it gives away,
            // and the poll that follows the cut publishes the view of the keys it keeps before
            // the new range can answer anything.
            let still =
                matches!(l.merge, merge::MergeJob::Idle) && !r.frozen && !self.moving.contains(g);
            if !still
                || !l.caught_up(core, *g)
                || !clock_serves
                || !core.lease_covers(*g, now)
                || !core.lease_covers(*g, until)
            {
                continue;
            }
            // Every view is built at the poll that publishes it.
            let handed = self.gc_handed.iter().flatten().find(|(r, _)| r == g).map(|(_, t)| *t);
            // One lookup of the range's state machine for every field the view takes from it.
            let sm = core.state_machine(*g);
            let applied = sm.map_or(ZERO, RangeState::applied_mark);
            let applied_index = sm.map_or(0, StateMachine::applied_index);
            // Without the group's whole status, which copies its peers' progress on every poll (FR-084); and only
            // while a reader asks for closed marks: else as if writes were in flight.
            let last_index = match closing {
                true => core.last_index(*g).unwrap_or(u64::MAX),
                false => u64::MAX,
            };
            // An idle range (every entry of its log applied) closes at the clock now; one with writes in flight at
            // what it applied or at the leader's last closed mark it applied.
            let now_mark = match last_index <= applied_index {
                true => *clock_mark.get_or_insert_with(|| core.read_mark(now)),
                false => None,
            };
            let closed = crate::closed_ts::view_closed(
                applied,
                (last_index, applied_index),
                l.last_closed,
                now_mark,
            );
            // The transactional entries the view lacks: those this leader proposed and the range has not applied
            // (005 FR-044). The count is read after them: this core proposes, so none goes in between.
            txn::forget_applied(&mut l.txn_pending, applied_index);
            // A part of a commit of several ranges counts as one of them from when it is ready, at the mark of its latches
            // (033 FR-022): the commit takes a later one.
            let pending = l.txn_pending.front().map(|(_, mark)| *mark);
            let txn_floor = pending.into_iter().chain(l.rows.joined_floor()).min();
            let txn_seen = l.txn_proposed.load(Ordering::SeqCst);
            let parts = crate::view::ViewParts {
                g: *g,
                term: l.term,
                range: (r.start.clone(), r.end.clone()),
                valid_until: until,
                gc_floor: handed.unwrap_or(ZERO),
                held: l.latches.held(),
                keys: l.latches.keys(),
                spans: l.latches.spans(),
                released: l.latches.released(),
                outside: l.cache.outside(),
                counts: sm.and_then(RangeState::shared_counts),
                archive: sm.and_then(RangeState::shared_archive),
                // After the LSM's version above: that version holds every entry up to them.
                applied,
                applied_index,
                closed,
                txn_floor,
                txn_seen,
                txn_proposed: Arc::clone(&l.txn_proposed),
                answered: Arc::clone(&l.answered),
                resolved: sm.map(RangeState::resolved).unwrap_or_default(),
                multikey: sm.map(RangeState::multikey).unwrap_or_default(),
                withdrawn: l.standing.flag(),
                kept: l.rows.shared(),
            };
            let view = crate::view::RangeView::new(parts, shared.clone(), self.clock.clone());
            views.insert(*g, Arc::new(view));
            self.views_until.insert(*g, until);
        }
        if clock_mark.is_some() {
            self.view_clock_marks += 1;
        }
        self.views.publish(views);
        self.views_until.retain(|_, u| now < *u);
    }

    /// How many publications of the views took a mark of the clock to close idle ranges (025
    /// FR-023): none while no reader asks for closed marks ([`crate::view::RangeViews::ask_closed`]).
    pub fn view_clock_marks(&self) -> u64 {
        self.view_clock_marks
    }

    /// Whether no read outside the core can still take a mark through a view of range `g`: it was withdrawn as the range
    /// froze, or it is past its `valid_until` at `now` (005 FR-028). A merge waits for it
    /// on the right range's replicas, so the frames they send after carry a clock above every mark
    /// those reads took, and the merged range writes above them.
    pub fn views_settled(&self, g: GroupId, now: Nanos) -> bool {
        self.views_until.get(&g).is_none_or(|u| now >= *u)
    }

    /// Follows the leadership of `g`: a new term gets new latches and a read cache whose minimum
    /// is 250 ms above the node's clock when the core saw it win the election (the core raised
    /// the clock to it then, `MultiRaftCore::lease_mark`).
    /// Any change fails the requests of `g` that have nothing in the core yet (their latches and
    /// marks belong to the old state); the client retries. `true` if it changed.
    fn refresh<S: StateMachine>(&mut self, core: &mut MultiRaftCore<S>, g: GroupId) -> bool {
        let Some(st) = core.status(g) else { return false };
        // The core raised the clock to the cache's minimum as the replica won the term. A
        // replica whose election the core has not seen yet (the only voter of a group that is
        // still reading its snapshot leads at once) has no mark: the host follows its term once
        // the core gives it one. A cache built before that started 250 ms above the clock, also
        // for a replica that takes no margin (FR-005), and its writes carried the clock there.
        let now = Hlc { physical: self.cluster_ms(), logical: 0 };
        let mark = core.lease_mark(g);
        let cached = core.state_machine(g).is_some_and(|sm| sm.read_cache_margin_ms().is_some());
        let leads = st.role == Role::Leader && (mark.is_some() || !cached);
        let lease = mark.unwrap_or(now);
        let range = self.ranges.get(&g).expect("a range of this host");
        let term = leads.then_some(st.hard_state.term);
        if range.leader.as_ref().map(|l| l.term) == term {
            return false;
        }
        // Faulty variant (005 T017): a leader that lost its term keeps its state and goes on serving
        // reads, as with an expired lease.
        #[cfg(teseladb_bug = "stale_lease_read")]
        if term.is_none() && range.leader.is_some() {
            return false;
        }
        self.note_lost_rows(g);
        self.waiting.forget(g);
        let ready = st.last_index;
        let load = crate::load::Load::new(self.load_split_ops, g.0);
        let leader = term.map(|term| Leader {
            term,
            ready,
            latches: Latches::default(),
            locks: crate::locks::LockTable::default(),
            rows: rows::LeaderRows::new(self.kept_bytes.clone()),
            cache: TsCache::for_lease(lease, CACHE_INTERVALS),
            purge: Purge::Idle(0, None),
            newest_txns: crate::dedup::NewestTxns::default(),
            gc: Round::Idle(0),
            check: Round::Idle(lease.physical + CHECKSUM_EVERY_MS),
            tally: None,
            split: split::SplitJob::Idle,
            merge: merge::MergeJob::Idle,
            load,
            close_at: Nanos::ZERO,
            log_close_at: Nanos::ZERO,
            next_local: 0,
            streams_until: Nanos::ZERO,
            last_closed: (ZERO, 0),
            fencing: Vec::new(),
            freezing: Vec::new(),
            recount: recount::RecountJob::default(),
            read_outside_at: None,
            answered: Arc::default(),
            txn_pending: std::collections::VecDeque::new(),
            txn_proposed: Arc::default(),
            standing: crate::view::Standing::default(),
        });
        if let Some(l) = &leader {
            core.on_giving_way(g, l.standing.stops(l.cache.outside()));
        }
        self.ranges.get_mut(&g).expect("a range of this host").leader = leader;
        let lost: Vec<ReqId> = self
            .reqs
            .iter()
            .filter(|(_, r)| match r {
                Req::Mut(MutReq { g: rg, state: MutState::Latch | MutState::Read(_), .. })
                | Req::Get(GetReq {
                    g: rg,
                    state:
                        GetState::Admit(_)
                        | GetState::Read(_)
                        | GetState::Scanning(..)
                        | GetState::Changed(..)
                        | GetState::Points(_),
                    ..
                }) => *rg == g,
                // A read waiting for the core is answered by the core.
                Req::Changes(f) => f.g == g && f.state != feed::FeedState::Core,
                // A barrier compares the entries of earlier terms with the new leader's log.
                Req::Mut(_)
                | Req::Get(_)
                | Req::Purge(_)
                | Req::Round(_)
                | Req::Fence(_)
                | Req::Barrier(_) => false,
            })
            .map(|(id, _)| *id)
            .collect();
        for id in lost {
            self.reqs.remove(&id);
            self.reply(id, Err(RangeError::NotLeader { hint: st.leader }));
        }
        true
    }

    /// Moves request `id` as far as it can; `true` if it moved.
    fn step<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        now: Nanos,
    ) -> bool {
        let req = self.reqs.remove(&id).expect("a request of this host");
        match req {
            Req::Mut(m) => self.step_mut(core, id, m, now),
            Req::Get(q) => self.step_get(core, id, q),
            Req::Changes(f) => self.step_changes(core, id, f),
            // The core answers for them.
            Req::Barrier(b) => self.step_barrier(core, id, b),
            r @ (Req::Purge(_) | Req::Round(_) | Req::Fence(_)) => {
                self.reqs.insert(id, r);
                false
            }
        }
    }

    /// Whether a read at a mark asks what changed since one from which the history is not whole any more, or since one
    /// after its own.
    fn is_collected(&self, q: &GetReq, ts: Hlc) -> bool {
        let Some(RowsScan::Changed { since }) = q.rows else { return false };
        let handed = self.gc_handed.iter().flatten().find(|(r, _)| *r == q.g).map(|(_, t)| *t);
        let floor = handed.map_or(q.gc_floor, |t| t.max(q.gc_floor));
        since.all != ZERO && (since.all < floor || since.all > ts)
    }

    fn step_get<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut q: GetReq,
    ) -> bool {
        let mut moved = false;
        if matches!(q.state, GetState::Clock) {
            // A mark the client gave (008 FR-008, FR-012) is served once this node's wall clock
            // reaches it (its HLC may already be past it, carried by a faster node), as a mark of
            // its own would be, and the leadership is confirmed only then. A lease confirmed
            // when the read arrived may end while the clock catches up, and a leader elected
            // after it starts its read cache only 250 ms above its own clock, so it may write
            // below the mark (seed 1069 of `special-collections`).
            match self.clock_at(core, &q) {
                ClockAt::Reached => {
                    let now = self.now;
                    record_wait(Stage::ReadClockWait, now, q.since);
                    q.since = now;
                    self.confirm(core, id, q, now);
                }
                ClockAt::Behind => {
                    self.reqs.insert(id, Req::Get(q));
                    return false;
                }
                ClockAt::TooFar => self.reply(id, Err(RangeError::Timeout)),
            }
            return true;
        }
        if let GetState::Admit(ts) = q.state {
            // The leadership was confirmed with the clock at or past the mark; a wall clock that
            // stepped back since waits and confirms again. The HLC takes the mark, so this
            // node's later writes go above it.
            match self.clock_at(core, &q) {
                ClockAt::Reached => {}
                ClockAt::Behind => {
                    self.reqs.insert(id, Req::Get(GetReq { state: GetState::Clock, ..q }));
                    return true;
                }
                ClockAt::TooFar => {
                    self.reply(id, Err(RangeError::Timeout));
                    return true;
                }
            }
            if q.at.is_some() {
                self.clock.0.update(ts);
            }
            let collected = self.is_collected(&q, ts);
            let Some(l) = self.ranges.get_mut(&q.g).and_then(|r| r.leader.as_mut()) else {
                // The leadership went between the core's answer and the admission.
                let hint = core.status(q.g).map_or(NodeId(0), |s| s.leader);
                self.reply(id, Err(RangeError::NotLeader { hint }));
                return true;
            };
            // Below the range's threshold when the read arrived, or below the one handed to the LSM
            // since (it may have gone up while the read waited), the compaction may have dropped the
            // versions the read needs (FR-013).
            let handed = self.gc_handed.iter().flatten().find(|(r, _)| *r == q.g).map(|(_, t)| *t);
            let floor = handed.map_or(q.gc_floor, |t| t.max(q.gc_floor));
            if ts < floor {
                self.reply(id, Err(RangeError::SnapshotTooOld));
                return true;
            }
            if collected {
                self.reply(id, Ok(Reply::Changed(None)));
                return true;
            }
            let end =
                q.scan.as_ref().map_or_else(|| [q.key.as_slice(), &[0]].concat(), |s| s.0.clone());
            // A mark the node chose may go just below the writes in flight instead of waiting
            // for them (DV-010); a mark the client gave is read where it was given.
            let (wait, ts) = match q.at {
                _ if let Some(RowsScan::Keys(keys)) = &q.rows => {
                    (points::admit(&l.latches, &mut l.cache, keys, ts, q.concern), ts)
                }
                None => match admit_own_read(&l.latches, &mut l.cache, &q.key, &end, ts, q.concern)
                {
                    (wait, at) if at >= floor => (wait, at),
                    _ => (admit_read(&l.latches, &mut l.cache, &q.key, &end, ts, q.concern), ts),
                },
                Some(_) => (admit_read(&l.latches, &mut l.cache, &q.key, &end, ts, q.concern), ts),
            };
            if let ReadWait::On(held) = wait {
                self.waiting.wait_latch(q.g, held, id);
                if !q.waited {
                    q.waited = true;
                    self.count_wait(q.g);
                }
                self.reqs.insert(id, Req::Get(q));
                return false;
            }
            record_wait(Stage::ReadLatchWait, self.now, q.since);
            q.state = match window_of(&q).filter(|limit| *limit > ts) {
                _ if let Some(RowsScan::Keys(keys)) = &q.rows => {
                    let marks = (ts, window_of(&q));
                    GetState::Points(Box::new(Points::new(&self.lsm, keys, marks, &q.view)))
                }
                Some(limit) => {
                    let w = Window::new(&self.lsm, (&q.key, &end), (ts, limit), q.view.own);
                    GetState::Window(ts, Box::new(w))
                }
                None => reading(&self.lsm, &q, ts),
            };
            moved = true;
        }
        if let GetState::Window(ts, w) = &mut q.state {
            let ts = *ts;
            match w.step(&self.lsm) {
                None => {
                    self.reqs.insert(id, Req::Get(q));
                    return moved;
                }
                Some(Ok(None)) if self.is_collected(&q, ts) => {
                    self.reply(id, Ok(Reply::Changed(None)));
                    return true;
                }
                Some(Ok(None)) => q.state = reading(&self.lsm, &q, ts),
                Some(Ok(Some(at))) => {
                    self.reply(id, Err(RangeError::ReadUncertain { ts: at }));
                    return true;
                }
                Some(Err(e)) => {
                    self.reply(id, Err(read_fault(e, ts)));
                    return true;
                }
            }
        }
        let limit = q.limit();
        let window = window_of(&q);
        let outcome = match &mut q.state {
            GetState::Read(ts) => {
                read_visible(&self.lsm, &q.key, (*ts, window), &q.view).map(|r| {
                    r.map(|value| Reply::Value { ts: *ts, value }).map_err(|e| read_fault(e, *ts))
                })
            }
            GetState::Points(points) => match &q.rows {
                Some(RowsScan::Keys(keys)) => points.step(&self.lsm, keys, &q.view),
                _ => Some(Err(RangeError::Unavailable)),
            },
            GetState::Changed(at, scan) => scan
                .step(&self.lsm, &q.view)
                .map(|r| r.map(|p| Reply::Changed(Some(p))).map_err(|e| read_fault(e, *at))),
            GetState::Scanning(scan) if let Some(rows) = &mut q.rows => {
                let at = scan.read_ts();
                match scan.step_pieces(&self.lsm, &q.view, limit) {
                    None => None,
                    Some(Err(e)) => Some(Err(read_fault(e, at))),
                    Some(Ok(pieces)) => match rows.answer(pieces, limit) {
                        Some(reply) => Some(Ok(reply)),
                        // It needs the rows themselves: they are read again, one by one.
                        None => {
                            q.state = reading(&self.lsm, &q, at);
                            self.reqs.insert(id, Req::Get(q));
                            return true;
                        }
                    },
                }
            }
            // In pieces too for a reader that keeps some documents: only they tell the ones
            // passed over from the ones given.
            GetState::Scanning(scan) if q.columns.is_some() || q.keep.is_some() => {
                let at = scan.read_ts();
                scan.step_pieces(&self.lsm, &q.view, limit)
                    .map(|r| r.map(Reply::Pieces).map_err(|e| read_fault(e, at)))
            }
            GetState::Scanning(scan) => {
                let at = scan.read_ts();
                scan.step(&self.lsm, &q.view, limit)
                    .map(|r| r.map(Reply::Batch).map_err(|e| read_fault(e, at)))
            }
            GetState::Clock | GetState::Core | GetState::Admit(_) | GetState::Window(..) => None,
        };
        match outcome {
            Some(r) => {
                self.reply(id, r);
                true
            }
            None => {
                // A scan that stopped at its entries moved; it goes on at the next poll.
                let paused = match &q.state {
                    GetState::Scanning(s) => s.paused(),
                    GetState::Changed(_, s) => s.paused(),
                    _ => false,
                };
                self.reqs.insert(id, Req::Get(q));
                moved || paused
            }
        }
    }
}

/// The refusal of a write request whose keys this range does not all hold. A mutation routed by
/// its first key, which the range holds, with another key in another range needs a transaction
/// across ranges, which the layer above runs: an `OutOfRange` would send it back here, by its
/// first key, until its deadline. Anything else goes to the ranges again (`OutOfRange`).
fn crossing(
    keys: &[Vec<u8>],
    covers: impl Fn(&[u8]) -> bool,
    work: &Work,
) -> Result<Reply, RangeError> {
    let first_here = keys.first().is_some_and(|k| covers(k));
    match (work, first_here, keys.iter().find(|k| !covers(k))) {
        (Work::Mutation(_), true, Some(k)) => {
            let msg =
                format!("{CROSSES_RANGES}: {k:02x?}, which needs a transaction across ranges");
            Err(RangeError::Mutation(MutationError(msg)))
        }
        _ => Err(RangeError::OutOfRange),
    }
}

/// The least and the greatest of `keys`, which hold at least one (a request has its keys).
fn span_of(keys: &[Vec<u8>]) -> (&[u8], &[u8]) {
    let one = keys[0].as_slice();
    keys.iter().fold((one, one), |(lo, hi), k| (lo.min(k.as_slice()), hi.max(k.as_slice())))
}

/// Whether `r` is a scan or a change stream's read that stopped at its step ([`crate::push::SCAN_STEP_ENTRIES`]).
fn paused_scan(r: &Req) -> bool {
    match r {
        Req::Get(GetReq { state: GetState::Scanning(s), .. }) => s.paused(),
        Req::Get(GetReq { state: GetState::Changed(_, s), .. }) => s.paused(),
        Req::Changes(f) => f.paused(),
        Req::Get(_)
        | Req::Mut(_)
        | Req::Barrier(_)
        | Req::Purge(_)
        | Req::Round(_)
        | Req::Fence(_) => false,
    }
}

/// Records how long a read waited in a state it entered at `since` (012 FR-015).
fn record_wait(stage: Stage, now: Nanos, since: Nanos) {
    teseladb_stages::record(stage, now.0.saturating_sub(since.0));
}
