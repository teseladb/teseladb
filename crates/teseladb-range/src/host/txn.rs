//! Transactions on the leader of a range (008 FR-002 to FR-005, contract `txn-protocol.md`): a
//! request takes the latches of its keys like a write, reads the newest versions of each one
//! (deletions and intents included), and is evaluated inside the proposal at its own mark with the
//! rules of [`crate::intents`]. `PutIntents` and `ResolveIntents` answer with the entry's mark,
//! `EndTxn` and `PushTxn` with the record they leave. `PutIntents` answers once the entry is in the
//! leader's log (FR-021, D-160), and `CheckIntents` tells the coordinator, before its commit,
//! whether those intents were applied. A conflict goes out only once the core
//! confirms the leadership, as a refused mutation does.

use super::*;
use teseladb_lsm::Item;
use teseladb_multiraft::ReadMode;

use crate::command::{DedupRecord, IntentPut, Resolution};
use crate::intents::{
    Conflict, Intent, IntentOp, Latest, Push, RecordError, RecordOp, TxnId, TxnRecord, TxnStatus,
    check_put, end_txn_above, push_txn, pushed_by_read, record_key, unmoved,
};
use crate::mutate::live_size_of;

/// Checks of a transaction's intents answered since the process started ([`intent_checks`]).
static INTENT_CHECKS: AtomicU64 = AtomicU64::new(0);

/// How many times a range of this process was asked, before a commit, whether a transaction's
/// intents were applied (008 FR-021), since it started: a batch whose intents answered applied
/// asks for none (D-192).
pub fn intent_checks() -> u64 {
    INTENT_CHECKS.load(Ordering::Relaxed)
}

/// Drops from `pending`, the transactional entries a leader proposed with the index and the mark each took, those
/// the range applied up to `applied_index` (005 FR-044): the first left is the oldest a view published now lacks.
pub(super) fn forget_applied(
    pending: &mut std::collections::VecDeque<(u64, Hlc)>,
    applied_index: u64,
) {
    while pending.front().is_some_and(|(index, _)| *index <= applied_index) {
        pending.pop_front();
    }
}

/// What a transaction asks of one range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TxnOp {
    /// Writes intents of `txn`, which reads at `read_ts` (FR-002).
    PutIntents {
        /// The transaction.
        txn: TxnId,
        /// Its read mark: a newer version is a conflict.
        read_ts: Hlc,
        /// The keys and what each will write, without repeated keys.
        writes: Vec<(Vec<u8>, IntentOp)>,
        /// Its coordinator commits right after this write (a batch, D-192): whoever sends it to
        /// the range asks for the range's majority, and the answer, which comes once the
        /// intents are applied, says so ([`Reply::IntentsApplied`]). Not carried between nodes.
        settled: bool,
    },
    /// Changes the record of `txn`, which this range holds (FR-001, FR-004).
    EndTxn {
        /// The transaction.
        txn: TxnId,
        /// What the coordinator asks.
        op: RecordOp,
    },
    /// Pushes the record of `txn`, which this range holds (FR-002, FR-003).
    PushTxn {
        /// The transaction.
        txn: TxnId,
        /// The push.
        push: Push,
    },
    /// Commits a transaction whose keys are all in this range with one `Write` (FR-006), after the
    /// same conflict checks as `PutIntents`: no record and no intents.
    OnePhase {
        /// The transaction.
        txn: TxnId,
        /// Its read mark.
        read_ts: Hlc,
        /// The keys and what each writes, without repeated keys.
        writes: Vec<(Vec<u8>, IntentOp)>,
        /// The session and `txnNumber` of a client transaction (FR-022): the commit leaves their
        /// idempotence record in the same entry, so that the same request sent again answers
        /// with the commit's mark and a recovery from another node finds the decision. A commit
        /// a recovery refused first answers [`RangeError::NoSuchTransaction`].
        session: Option<(u128, i64)>,
    },
    /// The decision on the one-phase commit of client transaction `txn_number` of session `lsid`
    /// in this range (FR-022), for a recovery that found no record of it: [`Reply::Intents`] with
    /// the commit's mark if it committed here; otherwise the range writes the record that refuses
    /// the commit from then on and answers an empty [`Reply::Batch`], or
    /// [`RangeError::NoSuchTransaction`] when it was refused before.
    DecideOnePhase {
        /// The session.
        lsid: u128,
        /// Its transaction.
        txn_number: i64,
        /// A key of the range, which routes the request.
        at: Vec<u8>,
    },
    /// Locks `keys` for `txn`, which reads at `read_ts` and holds its writes until the commit, in
    /// the leader's memory and without an entry (FR-022): refused as [`TxnOp::PutIntents`] is when
    /// a version newer than `read_ts` or another transaction's intent is on a key, and with
    /// [`RangeError::WriteConflict`] when another live transaction holds one. It answers
    /// [`Reply::Intents`] with `read_ts`. Sent again with the same keys, it keeps `txn` active.
    LockKeys {
        /// The transaction.
        txn: TxnId,
        /// Its read mark.
        read_ts: Hlc,
        /// The keys its statement writes in this range.
        keys: Vec<Vec<u8>>,
    },
    /// Lets go of every lock of `txn` in this range (FR-022): it aborted, or its writes are
    /// intents now. It answers [`Reply::Intents`] and writes nothing.
    UnlockKeys {
        /// The transaction.
        txn: TxnId,
        /// The keys it locked in this range, which route and latch the request.
        keys: Vec<Vec<u8>>,
    },
    /// Whether every key of `keys` holds an applied intent of `txn` (FR-021): it waits for their
    /// latches, so for the intents in the leader's log to be applied or dropped, and answers
    /// [`Reply::Intents`] with the highest mark among them, or [`RangeError::NoSuchTransaction`]
    /// when a change of leader lost one. It writes nothing.
    CheckIntents {
        /// The transaction.
        txn: TxnId,
        /// The keys it wrote in this range.
        keys: Vec<Vec<u8>>,
    },
    /// Resolves the intents of a finished `txn` on `keys` (FR-005); a key without its intent is
    /// left as it is.
    ResolveIntents {
        /// The transaction.
        txn: TxnId,
        /// Its final state.
        status: TxnStatus,
        /// Its commit mark.
        commit_ts: Hlc,
        /// Keys with its intents.
        keys: Vec<Vec<u8>>,
    },
    /// Finds the keys of `[start, end)` this range holds with an intent of `txn`, at most
    /// [`FIND_BATCH`] (the reaper, for an interval its record could not list key by key, 008
    /// record GC). It answers with [`Reply::Batch`] of those keys, with empty values, followed by
    /// [`continues`] if the interval goes on past the range's end. It writes nothing.
    FindIntents {
        /// The transaction.
        txn: TxnId,
        /// First key.
        start: Vec<u8>,
        /// End (excluded).
        end: Vec<u8>,
    },
    /// A reader at `at` pushes `txn` above its mark by reading its record (008 T043): the leader
    /// reads it at a mark of its clock at or above `at`, which goes into the read cache of the
    /// record's key, and answers once it confirms it still leads, with the record as
    /// [`pushed_by_read`] leaves it. Nothing is written; `EndTxn` commits above that cache. A mark
    /// ahead of the leader's wall clock is refused with [`RangeError::Overloaded`], and the reader
    /// goes again after a pause.
    PushByRead {
        /// The transaction.
        txn: TxnId,
        /// The reader's mark.
        at: Hlc,
    },
    /// Reads the record of `txn` without writing anything: it answers with the record, or
    /// `NoSuchTransaction` (the reaper looks for a session's next transaction, 008 record GC).
    ReadRecord {
        /// The transaction.
        txn: TxnId,
    },
    /// A request of the rows of SQL (033, contract `range-commands-sql.md`).
    Rows(Box<crate::rows::RowOp>),
    /// Removes the record of `txn` if it is final, has no intervals left (every intent resolved,
    /// [`RecordOp::Resolved`]) and its last activity is below `before` (008 record GC); a record
    /// that is still needed is refused with [`RangeError::WriteConflict`].
    ForgetRecord {
        /// The transaction.
        txn: TxnId,
        /// The record's last heartbeat or commit has to be below this mark.
        before: Hlc,
    },
}

/// Most keys one [`TxnOp::FindIntents`] answers.
pub const FIND_BATCH: usize = 1_000;

/// Most versions one [`TxnOp::FindIntents`] looks at before it answers where its interval goes on: about a millisecond of
/// its core, which has the requests of its ranges waiting meanwhile.
pub const FIND_STRETCH: usize = 1_024;

/// Value of the row that ends a [`TxnOp::FindIntents`] answer when its interval goes on past the
/// range's end (the rows of the keys found have none): the row's key is where it goes on.
pub const CONTINUES: &[u8] = b"continues";

/// The row of a [`TxnOp::FindIntents`] answer that says where its interval goes on.
pub fn continues(at: Vec<u8>) -> Row {
    (at, (0, CONTINUES.to_vec()))
}

/// The last mark at which record `r` showed activity: its last heartbeat or its commit.
pub fn last_activity(r: &TxnRecord) -> Hlc {
    r.heartbeat_ts.max(r.commit_ts)
}

impl TxnOp {
    /// The keys it latches and reads.
    pub(super) fn keys(&self) -> Vec<Vec<u8>> {
        match self {
            TxnOp::PutIntents { writes, .. } | TxnOp::OnePhase { writes, .. } => {
                writes.iter().map(|(k, _)| k.clone()).collect()
            }
            TxnOp::EndTxn { txn, .. }
            | TxnOp::PushTxn { txn, .. }
            | TxnOp::ForgetRecord { txn, .. }
            | TxnOp::ReadRecord { txn }
            | TxnOp::PushByRead { txn, .. } => vec![record_key(*txn)],
            TxnOp::ResolveIntents { keys, .. }
            | TxnOp::CheckIntents { keys, .. }
            | TxnOp::LockKeys { keys, .. }
            | TxnOp::UnlockKeys { keys, .. } => keys.clone(),
            TxnOp::FindIntents { start, .. } => vec![start.clone()],
            TxnOp::DecideOnePhase { at, .. } => vec![at.clone()],
            TxnOp::Rows(op) => op.keys(),
        }
    }

    /// The idempotence record it reads and leaves (FR-022): a client transaction's one-phase
    /// commit and the decision on it.
    fn dedup(&self) -> Option<DedupKey> {
        match self {
            TxnOp::OnePhase { session: Some((lsid, txn_number)), .. }
            | TxnOp::DecideOnePhase { lsid, txn_number, .. } => Some(DedupKey {
                lsid: *lsid,
                txn_number: *txn_number,
                stmt_id: crate::onepc::COMMIT_STMT,
            }),
            _ => None,
        }
    }
}

/// A transaction's request to a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxnReq {
    /// Range.
    pub g: GroupId,
    /// What it asks.
    pub op: TxnOp,
    /// Write concern.
    pub wc: WriteConcern,
}

/// What came of proposing an entry: the core's operation, its mark and its answer, or why there is none.
pub(super) type Entered = Result<(OpId, Hlc, Reply), NotEntered>;

/// Why an entry was not proposed.
pub(super) enum NotEntered {
    /// By what the replica holds, which goes out only while it leads (005 FR-009).
    Held(Box<RangeError>),
    /// By the core.
    Core(Box<RangeError>),
}

/// Versions of an aborted transaction's key a resolution reads at most while it looks for the intent under newer
/// versions ([`ResolveDepth`]).
const BURIED_VERSIONS: usize = 64;

/// How far down a key's versions a request reads, newest first.
#[derive(Clone, Copy, Debug)]
pub(super) enum ResolveDepth {
    /// The newest `n` versions.
    Newest(usize),
    /// A resolution's: down to the intent and the version below it (FR-005). A plain write may have gone over the
    /// intent: it reads only the documents it writes, and the index entries and change descriptions of a document
    /// can hold intents of a transaction that a writer resolved on the document alone (F018). Those newer versions
    /// are above a committed transaction's mark, so the read stops at the first version at or below it that is no
    /// intent; an aborted transaction has no mark, and the read stops after [`BURIED_VERSIONS`].
    ToIntent { commit_ts: Option<Hlc> },
}

impl ResolveDepth {
    /// Whether the read stops once it holds `found`.
    fn done(self, found: &[Item]) -> bool {
        match self {
            ResolveDepth::Newest(n) => found.len() >= n,
            ResolveDepth::ToIntent { commit_ts } => {
                let Some(last) = found.last() else { return false };
                let intent = found.iter().position(|i| i.kind == Kind::Intent);
                match (intent, commit_ts) {
                    // The intent and the version below it.
                    (Some(p), _) => found.len() > p + 1,
                    (None, Some(ts)) => last.ts <= ts,
                    (None, None) => found.len() >= BURIED_VERSIONS,
                }
            }
        }
    }
}

/// The newest versions of `key` down to `depth`, newest first, deletions and intents included (a retracted intent
/// does not show): `None` while a block is being read.
pub(super) fn newest_versions(
    lsm: &RefCell<Lsm>,
    key: &[u8],
    depth: ResolveDepth,
) -> Option<Result<Vec<Item>, ()>> {
    let view = lsm.borrow().view();
    let end = [key, &[0]].concat();
    let mut scan = view.scan_time(key, &end, ZERO, NEWEST);
    let mut found = Vec::new();
    // Each version is a step, and it starts again from the first one at a miss: the blocks just read are held until it
    // has them all (004 FR-058).
    lsm.borrow_mut().hold_blocks();
    let read = loop {
        if depth.done(&found) {
            break Some(Ok(found));
        }
        let step = scan.next(&mut lsm.borrow_mut());
        match step {
            Step::Item(i) => found.push(i),
            Step::Done => break Some(Ok(found)),
            Step::Miss(_) => break None,
            Step::Failed(_) => break Some(Err(())),
        }
    };
    lsm.borrow_mut().release_blocks(read.is_some());
    read
}

/// A version as the conflict rules read it; a deletion has no value.
/// What [`TxnOp::CheckIntents`] answers from the newest version of each key: the highest mark
/// of the intents of `txn`, if each key holds one.
fn held_intents(txn: TxnId, versions: &[Vec<Item>]) -> Result<Reply, RangeError> {
    let mut ts = Hlc { physical: 0, logical: 0 };
    for v in versions {
        let held = v.first().filter(|i| i.kind == Kind::Intent).is_some_and(|i| {
            crate::intents::Intent::decode(&i.value).is_ok_and(|intent| intent.txn == txn)
        });
        if !held {
            return Err(RangeError::NoSuchTransaction);
        }
        ts = ts.max(v[0].ts);
    }
    Ok(Reply::Intents { ts })
}

fn latest_of(i: &Item) -> Latest {
    let value = if i.kind == Kind::Delete { Vec::new() } else { i.value.to_vec() };
    Latest { ts: i.ts, intent: i.kind == Kind::Intent, value }
}

fn conflict_error(c: Conflict) -> RangeError {
    match c {
        Conflict::Newer(_) => RangeError::WriteConflict,
        Conflict::Intent(owner) => RangeError::IntentConflict(owner),
        Conflict::Corrupt => RangeError::Unavailable,
    }
}

fn record_error(e: RecordError) -> RangeError {
    match e {
        RecordError::NoSuchTransaction => RangeError::NoSuchTransaction,
        RecordError::Corrupt => RangeError::Unavailable,
    }
}

/// The stored record among a key's versions: its newest version, if it is a value.
pub(super) fn stored_record(versions: &[Item]) -> Option<&[u8]> {
    versions.first().filter(|i| i.kind == Kind::Put).map(|i| &i.value[..])
}

/// Live bytes of a stored version (type and value), or 0 for a deletion.
pub(super) fn stored_size(key: &[u8], version: Option<&Item>) -> i64 {
    version
        .filter(|v| v.kind == Kind::Put)
        .and_then(|v| v.value.split_first())
        .map_or(0, |(t, value)| live_size_of(key, *t, value))
}

/// What resolving a transaction's intents changes: the resolutions, the change of live bytes and
/// the change of each collection's live documents (007 FR-039).
type Resolved = (Vec<Resolution>, i64, Vec<(crate::doc_count::Coll, crate::doc_count::Change)>);

/// The resolutions of `txn`'s intents among `versions` and the changes of live bytes and of live
/// documents they make: a committed intent replaces the version below it, which the leader read
/// with it.
fn resolutions(
    txn: TxnId,
    status: TxnStatus,
    keys: &[Vec<u8>],
    versions: &[Vec<Item>],
    sized: bool,
) -> Result<Resolved, RangeError> {
    if status == TxnStatus::Pending {
        let e = "a pending transaction's intents are not resolved";
        return Err(RangeError::Mutation(MutationError(e.into())));
    }
    let mut out = Vec::new();
    let mut delta = 0;
    // What the commit writes over what it reads, for the change of documents and their bytes.
    let (mut read, mut current, mut puts, mut deletes) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (key, v) in keys.iter().zip(versions) {
        // The intent, under the versions a plain write left over it if any ([`ResolveDepth::ToIntent`]).
        let Some(at) = v.iter().position(|i| i.kind == Kind::Intent) else { continue };
        let intent_version = &v[at];
        let intent = Intent::decode(&intent_version.value).map_err(|_| RangeError::Unavailable)?;
        if intent.txn != txn {
            continue;
        }
        let commit = (status == TxnStatus::Committed).then_some(intent.op);
        // Under a newer version, the commit changes no document nor byte a read sees: the newer version replaced
        // what the intent's key held, and its write counted that change.
        let buried = at > 0;
        if let Some(op) = commit.as_ref().filter(|_| !buried) {
            let new = match op {
                IntentOp::Put { value_type, value } => live_size_of(key, *value_type, value),
                IntentOp::Delete => 0,
            };
            delta += new - stored_size(key, v.get(1));
            let below =
                v.get(1).filter(|i| i.kind == Kind::Put).and_then(|i| i.value.split_first());
            read.push(key.clone());
            current.push(below.map(|(t, rest)| (*t, rest)));
            match op {
                IntentOp::Put { value_type, value } => puts.push(crate::command::Put {
                    key: key.clone(),
                    value_type: *value_type,
                    value: value.clone(),
                }),
                IntentOp::Delete => deletes.push(key.clone()),
            }
        }
        out.push(Resolution { key: key.clone(), intent_ts: intent_version.ts, commit });
    }
    let docs = crate::doc_count::doc_delta(&read, &current, (&puts, &deletes), sized);
    Ok((out, delta, docs))
}

/// The idempotence record of the one-phase commit of a client transaction, with `result`
/// ([`crate::onepc::COMMITTED`] or [`crate::onepc::REFUSED`]).
fn decision(lsid: u128, txn_number: i64, result: &[u8]) -> DedupRecord {
    let stmt_id = crate::onepc::COMMIT_STMT;
    DedupRecord { lsid, txn_number, stmt_id, result: result.to_vec(), reaching: false }
}

/// The command a transaction's request proposes at mark `ts`, with the record it leaves.
fn evaluate_txn(
    op: &TxnOp,
    keys: &[Vec<u8>],
    versions: &[Vec<Item>],
    (ts, read_floor): (Hlc, Hlc),
    (counted, sized): (bool, bool),
) -> Result<(Command, Option<TxnRecord>), RangeError> {
    match op {
        TxnOp::PutIntents { txn, read_ts, writes, .. } => {
            let mut intents = Vec::with_capacity(writes.len());
            for ((key, op), v) in writes.iter().zip(versions) {
                let latest = v.first().map(latest_of);
                let replaces =
                    check_put(key, latest.as_ref(), *txn, *read_ts).map_err(conflict_error)?;
                intents.push(IntentPut { key: key.clone(), op: op.clone(), replaces });
            }
            let command = Command::PutIntents { txn: *txn, record_key: record_key(*txn), intents };
            Ok((command, None))
        }
        TxnOp::OnePhase { txn, read_ts, writes, session } => {
            let newest: Vec<Option<Latest>> =
                versions.iter().map(|v| v.first().map(latest_of)).collect();
            let command =
                crate::onepc::one_phase(*txn, *read_ts, writes, &newest).map_err(conflict_error)?;
            // A client transaction's commit leaves its decision in the same entry (FR-022).
            let command = match (command, session) {
                (Command::Write { puts, deletes, live_delta, docs, .. }, Some((lsid, number))) => {
                    let dedup = Some(decision(*lsid, *number, crate::onepc::COMMITTED));
                    Command::Write { puts, deletes, dedup, live_delta, docs }
                }
                (command, _) => command,
            };
            Ok((command, None))
        }
        // No commit of the transaction is in the range: none comes after this entry.
        TxnOp::DecideOnePhase { lsid, txn_number, .. } => {
            let command = Command::Write {
                puts: Vec::new(),
                deletes: Vec::new(),
                dedup: Some(decision(*lsid, *txn_number, crate::onepc::REFUSED)),
                live_delta: 0,
                docs: None,
            };
            Ok((command, None))
        }
        TxnOp::EndTxn { txn, op } => {
            let stored = versions.first().and_then(|v| stored_record(v));
            let record =
                end_txn_above(stored, *txn, op.clone(), ts, read_floor).map_err(record_error)?;
            Ok((Command::EndTxn { record: record.clone() }, Some(record)))
        }
        TxnOp::PushTxn { txn, push } => {
            let stored = versions.first().and_then(|v| stored_record(v));
            let record = push_txn(stored, *txn, *push, ts).map_err(record_error)?;
            // Faulty variant (008): a recovery answers «aborted» for a record that does not exist
            // and leaves none, so its slow coordinator may still begin and commit it.
            #[cfg(teseladb_bug = "record_not_fenced")]
            if stored.is_none() && matches!(push, Push::Abort { .. }) {
                let none = Command::Write {
                    puts: Vec::new(),
                    deletes: Vec::new(),
                    dedup: None,
                    live_delta: 0,
                    docs: None,
                };
                return Ok((none, Some(record)));
            }
            Ok((Command::PushTxn { record: record.clone() }, Some(record)))
        }
        TxnOp::ForgetRecord { txn, before } => {
            let stored = versions.first().and_then(|v| stored_record(v));
            let record = TxnRecord::decode(stored.ok_or(RangeError::NoSuchTransaction)?)
                .map_err(|_| RangeError::Unavailable)?;
            let gone = record.status.is_final()
                && record.spans.is_empty()
                && last_activity(&record) < *before;
            match gone {
                true => Ok((Command::ForgetRecord { txn: *txn }, None)),
                false => Err(RangeError::WriteConflict),
            }
        }
        TxnOp::FindIntents { .. }
        | TxnOp::ReadRecord { .. }
        | TxnOp::PushByRead { .. }
        | TxnOp::CheckIntents { .. }
        | TxnOp::LockKeys { .. }
        | TxnOp::Rows(_)
        | TxnOp::UnlockKeys { .. } => {
            unreachable!("answered without a proposal (`step_txn`)")
        }
        TxnOp::ResolveIntents { txn, status, commit_ts, .. } => {
            let (resolutions, live_delta, docs) =
                resolutions(*txn, *status, keys, versions, sized)?;
            let command = Command::ResolveIntents {
                txn: *txn,
                status: *status,
                commit_ts: *commit_ts,
                resolutions,
                live_delta,
                docs: counted.then_some(docs),
            };
            Ok((command, None))
        }
    }
}

impl RangeHost {
    /// A transaction's request to a range (008).
    pub fn txn<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        req: TxnReq,
        now: Nanos,
        wall_ms: u64,
    ) -> ReqId {
        let TxnReq { g, op, wc } = req;
        let (keys, dedup) = (op.keys(), op.dedup());
        self.submit(core, (g, keys, Work::Txn(Box::new(op)), dedup, wc), None, (now, wall_ms))
    }

    /// A transaction's request that the leader evaluates only at a mark whose physical part is
    /// at most `deadline`; past it the request answers [`RangeError::Timeout`] and writes nothing
    /// (009 FR-006).
    pub fn txn_until<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        req: TxnReq,
        deadline: u64,
        (now, wall_ms): (Nanos, u64),
    ) -> ReqId {
        let TxnReq { g, op, wc } = req;
        let (keys, dedup) = (op.keys(), op.dedup());
        let work = (g, keys, Work::Txn(Box::new(op)), dedup, wc);
        self.submit(core, work, Some(deadline), (now, wall_ms))
    }

    /// Reads the newest versions of a transaction's keys, then proposes its command.
    pub(super) fn step_txn<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut m: MutReq<Box<TxnOp>>,
        (latch, moved): (LatchId, bool),
        now: Nanos,
    ) -> bool {
        if matches!(*m.work, TxnOp::Rows(_)) {
            return self.step_rows(core, id, m, (latch, moved), now);
        }
        // The decision a one-phase commit of a client transaction left, or the refusal a recovery
        // left before it (FR-022): answered as it is, without a new entry. A session that has a
        // newer `txnNumber` in the range no longer commits this one.
        if let Some(key) = m.dedup {
            // Past every record of its session in the range: nothing to read (FR-011).
            let decided = if self.newest_txns(m.g).is_some_and(|n| n.is_new(&key)) {
                Some(Ok(Reply::Batch(Vec::new())))
            } else {
                match dedup::lookup(&self.lsm, m.g, key) {
                    None => None,
                    Some(Err(())) => Some(Err(RangeError::Unavailable)),
                    Some(Ok(Some((ts, result)))) => Some(match result == crate::onepc::COMMITTED {
                        true => Ok(Reply::Intents { ts }),
                        false => Err(RangeError::NoSuchTransaction),
                    }),
                    Some(Ok(None)) => match dedup::superseded(&self.lsm, m.g, key) {
                        None => None,
                        Some(Err(())) => Some(Err(RangeError::Unavailable)),
                        Some(Ok(Some(_))) => Some(Err(RangeError::NoSuchTransaction)),
                        Some(Ok(None)) => Some(Ok(Reply::Batch(Vec::new()))),
                    },
                }
            };
            match decided {
                // A block is being read: the request waits for it.
                None => {
                    self.reqs.insert(id, Req::Mut(m.into()));
                    return moved;
                }
                // Nothing decided yet: the request goes on and leaves its record.
                Some(Ok(Reply::Batch(_))) => self.note_txn(m.g, &key),
                Some(answer) => {
                    self.release(m.g, m.term, latch);
                    self.reply(id, answer);
                    return true;
                }
            }
        }
        let depth = match *m.work {
            TxnOp::ResolveIntents { status, commit_ts, .. } => ResolveDepth::ToIntent {
                commit_ts: (status == TxnStatus::Committed).then_some(commit_ts),
            },
            _ => ResolveDepth::Newest(1),
        };
        // Every key is read in one pass: the blocks missing from the cache are all asked for
        // together, and the request waits once for them (H-051 of the native tests: one block at
        // a time, 600 keys waited more than 10 s behind the disk's other work). What was read
        // stays read: the latch keeps it so.
        let mut read = match std::mem::take(&mut m.read) {
            Partial::Versions(l, read) if l == latch && read.len() == m.keys.len() => read,
            _ => vec![None; m.keys.len()],
        };
        let mut missing = false;
        for (k, slot) in m.keys.iter().zip(read.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            match newest_versions(&self.lsm, k, depth) {
                Some(Ok(v)) => *slot = Some(v),
                Some(Err(())) => {
                    self.release(m.g, m.term, latch);
                    self.reply(id, Err(RangeError::Unavailable));
                    return true;
                }
                None => missing = true,
            }
        }
        if missing {
            m.read = Partial::Versions(latch, read);
            self.wait_for_blocks(id, m);
            return moved;
        }
        let versions: Vec<Vec<Item>> = read.into_iter().flatten().collect();
        // A split cut the range while the request read its keys (007): the caller retries there.
        if !m.keys.iter().all(|k| self.covers(m.g, k)) {
            self.release(m.g, m.term, latch);
            self.reply(id, Err(RangeError::OutOfRange));
            return true;
        }
        if let Some(answer) = self.held_answer(core, &m, &versions) {
            self.release(m.g, m.term, latch);
            return self.answer_held(core, id, m.into(), answer, now);
        }
        let op = &m.work;
        if let TxnOp::UnlockKeys { txn, .. } = **op {
            if let Some(l) = self.ranges.get_mut(&m.g).and_then(|r| r.leader.as_mut()) {
                l.locks.release(txn);
            }
            self.release(m.g, m.term, latch);
            self.reply(id, Ok(Reply::Intents { ts: Hlc { physical: 0, logical: 0 } }));
            return true;
        }
        if let TxnOp::PushByRead { txn, at } = **op {
            let stored = versions.first().and_then(|v| stored_record(v)).map(<[u8]>::to_vec);
            return self.push_by_read(core, id, m, latch, (txn, at, stored), now);
        }
        if let TxnOp::FindIntents { txn, start, end } = &**op {
            let range_end = self.ranges.get(&m.g).map(|r| r.end.clone()).unwrap_or_default();
            let past = !range_end.is_empty() && (end.is_empty() || *end > range_end);
            let stop = if past { range_end.clone() } else { end.clone() };
            let most = (FIND_BATCH, FIND_STRETCH);
            let found = match crate::push::intent_keys(&self.lsm, (start, &stop), *txn, most) {
                None => {
                    self.reqs.insert(id, Req::Mut(m.into()));
                    return moved;
                }
                Some(Err(_)) => Err(RangeError::Unavailable),
                Some(Ok(found)) => {
                    let mut rows: Vec<Row> =
                        found.keys.into_iter().map(|k| (k, (0, Vec::new()))).collect();
                    // With nothing found it says where the interval goes on: after the stretch it looked at, or past
                    // the end of the range.
                    if rows.is_empty() {
                        let on = found.goes_on.or_else(|| past.then_some(range_end));
                        rows.extend(on.map(continues));
                    }
                    Ok(Reply::Batch(rows))
                }
            };
            self.release(m.g, m.term, latch);
            return self.answer_held(core, id, m.into(), found, now);
        }
        self.propose_txn(core, id, m, latch, &versions, now)
    }

    /// The answer of a request that the newest versions of its keys answer, without writing anything; `None` for another.
    fn held_answer<S: StateMachine>(
        &mut self,
        core: &MultiRaftCore<S>,
        m: &MutReq<Box<TxnOp>>,
        versions: &[Vec<Item>],
    ) -> Option<Result<Reply, RangeError>> {
        let stored = || versions.first().and_then(|v| stored_record(v));
        match &*m.work {
            TxnOp::ReadRecord { .. } => Some(match stored().map(TxnRecord::decode) {
                None => Err(RangeError::NoSuchTransaction),
                Some(Ok(rec)) => Ok(Reply::Record(rec)),
                Some(Err(_)) => Err(RangeError::Unavailable),
            }),
            // A push that leaves the record as it is writes nothing: whoever waits for a transaction asks again and again.
            TxnOp::PushTxn { txn, push } => {
                let at = Hlc { physical: self.cluster_ms(), logical: 0 };
                unmoved(stored(), *txn, *push, at).map(|record| Ok(Reply::Record(record)))
            }
            TxnOp::CheckIntents { txn, .. } => {
                INTENT_CHECKS.fetch_add(1, Ordering::Relaxed);
                let answer = held_intents(*txn, versions);
                // Its transaction commits next, and a read that begins after the commit has to see
                // it: from now on a scan outside the core reads a view that applied these intents
                // (005 FR-031), where they send it to the core. The view of before reads at a mark
                // below the commit's.
                if answer.is_ok()
                    && let Some(applied) = core.state_machine(m.g).map(StateMachine::applied_index)
                {
                    self.note_answered(m.g, m.term, applied);
                }
                Some(answer)
            }
            TxnOp::LockKeys { txn, read_ts, keys } => {
                Some(self.lock_keys(m.g, (*txn, *read_ts), keys, versions))
            }
            _ => None,
        }
    }

    /// [`TxnOp::LockKeys`] on the leader of range `g`, whose newest versions of `keys` are
    /// `versions` (FR-022).
    fn lock_keys(
        &mut self,
        g: GroupId,
        (txn, read_ts): (TxnId, Hlc),
        keys: &[Vec<u8>],
        versions: &[Vec<Item>],
    ) -> Result<Reply, RangeError> {
        for (key, v) in keys.iter().zip(versions) {
            let latest = v.first().map(latest_of);
            check_put(key, latest.as_ref(), txn, read_ts).map_err(conflict_error)?;
        }
        let now_ms = self.cluster_ms();
        let Some(l) = self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut()) else {
            return Err(RangeError::Unavailable);
        };
        if l.locks.holder(keys, Some(txn), now_ms).is_some() {
            return Err(RangeError::WriteConflict);
        }
        l.locks.lock(txn, keys, now_ms);
        Ok(Reply::Intents { ts: read_ts })
    }

    /// Whether another live transaction holds a lock on one of `keys` of range `g` (FR-022):
    /// `txn` is the transaction that asks, `None` for a write outside one.
    pub(super) fn locked_by_other(&self, g: GroupId, keys: &[Vec<u8>], txn: Option<TxnId>) -> bool {
        let now_ms = self.cluster_ms();
        self.ranges
            .get(&g)
            .and_then(|r| r.leader.as_ref())
            .is_some_and(|l| l.locks.holder(keys, txn, now_ms).is_some())
    }

    fn propose_txn<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        m: MutReq<Box<TxnOp>>,
        latch: LatchId,
        versions: &[Vec<Item>],
        now: Nanos,
    ) -> bool {
        let stopped = core.state_machine(m.g).is_some_and(StateMachine::halted);
        if self.refuse_moving(id, &m, latch, stopped) {
            return true;
        }
        let op = &m.work;
        // A key another live transaction locked is a conflict for a transaction's writes, as its
        // intent would be; the writes of a transaction replace its own locks (008 FR-022).
        let writer = match &**op {
            TxnOp::PutIntents { txn, .. } | TxnOp::OnePhase { txn, .. } => Some(*txn),
            _ => None,
        };
        if let Some(txn) = writer {
            if self.locked_by_other(m.g, &m.keys, Some(txn)) {
                self.release(m.g, m.term, latch);
                self.reply(id, Err(RangeError::WriteConflict));
                return true;
            }
            if let Some(l) = self.ranges.get_mut(&m.g).and_then(|r| r.leader.as_mut()) {
                l.locks.release(txn);
            }
        }
        let deciding = matches!(**op, TxnOp::DecideOnePhase { .. });
        let counted_resolutions = (self.counted_resolutions, self.sized_counts);
        let l = self.ranges.get_mut(&m.g).and_then(|r| r.leader.as_mut()).expect("latched");
        let mut floor = l.cache.floor_of(&m.keys);
        // The reads of the keys, the record's for an `EndTxn`: its commit goes above them (008 T043).
        let read_floor = floor;
        // The commit is written at its mark: the entry goes above it.
        if let TxnOp::ResolveIntents { commit_ts, .. } = **op {
            floor = floor.max(commit_ts);
        }
        let (keys, deadline, ack) = (&m.keys, m.deadline, m.ack);
        let build = |ts: Hlc| {
            // Past its deadline the request is not evaluated (009 FR-006).
            if deadline.is_some_and(|d| ts.physical > d) {
                return Err(RangeError::Timeout);
            }
            let (command, after) =
                evaluate_txn(op, keys, versions, (ts, read_floor), counted_resolutions)?;
            let reply = match after {
                Some(record) => Reply::Record(record),
                // The commit is refused from this entry on.
                None if deciding => Reply::Batch(Vec::new()),
                // Intents that answer once applied say so (FR-021, D-192): their transaction
                // commits without asking for them again.
                None if matches!(**op, TxnOp::PutIntents { settled: true, .. })
                    && ack == AckWhen::Applied =>
                {
                    Reply::IntentsApplied { ts }
                }
                None => Reply::Intents { ts },
            };
            Ok((command, reply))
        };
        let outcome = self.propose_entry(core, (m.g, latch), floor, now, build);
        self.proposed_entry(core, id, m, latch, outcome, now)
    }

    /// Proposes on the leader of range `g`, above `floor`, the command `build` gives for the mark of the entry, and
    /// its answer. A failure of `build` answers what the replica holds.
    pub(super) fn propose_entry<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (g, latch): (GroupId, LatchId),
        floor: Hlc,
        now: Nanos,
        mut build: impl FnMut(Hlc) -> Result<(Command, Reply), RangeError>,
    ) -> Entered {
        let l = self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut()).expect("latched");
        let mut reply = None;
        let build = |ts: Hlc| {
            let (command, answer) = build(ts)?;
            reply = Some(answer);
            Ok(command.encode())
        };
        // Counted before it takes its mark: a view that saw the count without it lacks no transactional entry at
        // or below a mark the clock gave before (005 FR-044, `RangeView::holds_transactions_at`).
        l.txn_proposed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // `propose_at` gives a mark above the floor.
        match core.propose_at(g, floor, now, build) {
            Ok((op_id, ts)) => {
                l.latches.set_mark(latch, ts);
                // Pending until the range applies it: the views published meanwhile lack it.
                let applied = core.state_machine(g).map_or(0, StateMachine::applied_index);
                forget_applied(&mut l.txn_pending, applied);
                l.txn_pending.push_back((core.last_index(g).unwrap_or(u64::MAX), ts));
                Ok((op_id, ts, reply.expect("a command was built with its answer")))
            }
            Err(ProposeAt::Build(e)) => {
                l.latches.release(latch);
                self.waiting.let_go(g, latch);
                Err(NotEntered::Held(Box::new(e)))
            }
            Err(ProposeAt::Op(e)) => {
                l.latches.release(latch);
                self.waiting.let_go(g, latch);
                Err(NotEntered::Core(Box::new(op_error(e))))
            }
        }
    }

    /// Leaves a request waiting for its entry, or for the leadership to be confirmed when it was refused.
    pub(super) fn proposed_entry<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut m: MutReq<Box<TxnOp>>,
        latch: LatchId,
        outcome: Entered,
        now: Nanos,
    ) -> bool {
        match outcome {
            Ok((op_id, ts, reply)) => {
                let index = core.status(m.g).map_or(0, |st| st.last_index);
                let p = Proposal {
                    latch,
                    ts,
                    change: Vec::new(),
                    result: Vec::new(),
                    term: m.term,
                    index,
                    replied: false,
                    applied: false,
                    proposed_at: self.now,
                    reply: Some(Box::new(reply)),
                };
                m.state = MutState::Proposed(p);
                self.ops.insert(op_id, id);
                self.reqs.insert(id, Req::Mut(m.into()));
            }
            Err(NotEntered::Held(e)) => {
                return self.answer_held(core, id, m.into(), Err(*e), now);
            }
            Err(NotEntered::Core(e)) => self.reply(id, Err(*e)),
        }
        true
    }

    /// Answers a request with what the replica holds once it is confirmed that it leads, as a read does (005 FR-009): one
    /// that another replaced without knowing it lacks what the other has written since.
    pub(super) fn answer_held<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut m: MutReq,
        answer: Result<Reply, RangeError>,
        now: Nanos,
    ) -> bool {
        match core.read(m.g, ReadMode::Lease, now) {
            Ok(op) => {
                m.state = MutState::Answer(Box::new(answer));
                self.ops.insert(op, id);
                self.reqs.insert(id, Req::Mut(m));
            }
            Err(e) => self.reply(id, Err(op_error(e))),
        }
        true
    }

    /// [`TxnOp::PushByRead`] once the record's latch is held: the read at a mark of the clock at or
    /// above the reader's, which goes into the read cache of the record's key before the latch is
    /// released (an `EndTxn` waiting for it then commits above), and its answer once the core
    /// confirms the leadership, as a read's (005 FR-009).
    fn push_by_read<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        m: MutReq<Box<TxnOp>>,
        latch: LatchId,
        (txn, at, stored): (TxnId, Hlc, Option<Vec<u8>>),
        now: Nanos,
    ) -> bool {
        // The cache keeps only reads at marks the leader's clock reached, which the next leader's
        // cache starts above (005 FR-005): a mark ahead of the wall clock that the node's clock
        // did not reach goes again later (`RangeHost::clock_at`).
        let mark = match at.physical <= self.wall_ms || core.clock_reached(at, now) {
            true => {
                self.clock.0.update(at);
                core.read_mark(now)
            }
            false => None,
        };
        let Some(mark) = mark.filter(|mark| *mark >= at) else {
            self.release(m.g, m.term, latch);
            self.reply(id, Err(RangeError::Overloaded));
            return true;
        };
        let record = pushed_by_read(stored.as_deref(), txn, mark).map_err(record_error);
        // Faulty variant (008 T043): the read does not go into the cache, so a commit evaluated
        // after it may go at or below the reader's mark.
        #[cfg(not(teseladb_bug = "push_read_not_cached"))]
        if let Some(l) = self.ranges.get_mut(&m.g).and_then(|r| r.leader.as_mut()) {
            let key = record_key(txn);
            l.cache.record(&key, &[key.as_slice(), &[0]].concat(), mark);
        }
        self.release(m.g, m.term, latch);
        let record = match record {
            Ok(r) => Reply::Record(r),
            Err(e) => {
                self.reply(id, Err(e));
                return true;
            }
        };
        // It has no faulty variant: a deposed leader gives a mark only while the clocks of the
        // others vouch for its own (005 FR-006), so its mark stays below the read cache of the
        // next leader, which commits above it anyway, and no run can tell the answer apart.
        self.answer_held(core, id, m.into(), Ok(record), now)
    }
}
