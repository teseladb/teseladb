//! The rows of SQL on the leader of a range (033, contract `range-commands-sql.md`): each request takes the latches of
//! its keys, reads their newest versions, and answers or proposes what the rules of [`crate::rows`] give. A write and a
//! lock answer once they are applied, so that a change of leader loses none that was told (`spec/tla/RowLocks.tla`),
//! or, for a session that will ask for them before its commit counts, once they are in the log of the leader
//! (`spec/tla/FlyingWrites.tla`). Those of a transaction that has everything in one range may stay in the memory of the
//! leader until its commit, which is then one entry (`spec/tla/KeptWrites.tla`). The sessions of its node add to that memory
//! by themselves too ([`crate::view::writes`]): who has the latch of a key has it alone all the same.

use super::txn::{ResolveDepth, newest_versions, stored_record, stored_size};
use super::waiting::Sleepers;
use super::*;
use std::collections::HashMap;
use teseladb_lsm::Item;

use crate::command::RowsKind;
use crate::dedup;
use crate::intents::{Intent, IntentOp, TxnId, TxnRecord, record_key};
use crate::mutate::live_size_of;
use crate::rows::held::HeldRows;
use crate::rows::kept::{KEPT_MS, Kept, Layers, OLD_MS, mode_of};
use crate::rows::record::{RecordChange, Refused as RecordRefused, change};
use crate::rows::sequence::{self, Options, State};
use crate::rows::wait_queue::WaitQueue;
use crate::rows::{
    Change, Current, Done, Expect, Holder, Left, LockMode, NOBODY, Peeked, Refusal, RowEnd, RowOp,
    RowReply, RowWrite, Span, Undone, Waiting, Writer, goes_on, has_left, holders, lock, release,
    sight, taken_as_free, write,
};
use crate::sm::done_name;

/// How long one that waits sleeps at most before it looks at its row again: whoever goes before it may have gone away
/// without a word.
const SLEEP: Nanos = Nanos::from_millis(250);

/// For how long a leader that is about to hand its range over keeps nothing in its memory.
pub const LEAVING: Nanos = Nanos::from_millis(1_000);

/// How often a leader looks for what it has kept for long.
const LOOK_FOR_OLD: Nanos = Nanos::from_millis(100);

/// The numbers of a sequence in the memory of its leader.
struct Numbers {
    options: Options,
    state: State,
    /// How many are left of those the log has as given.
    left: i64,
}

/// What a leader keeps for the rows of SQL. A change of leader loses it: the locks are in the rows, the numbers go on
/// from the log and those who wait ask again.
pub(crate) struct LeaderRows {
    queue: WaitQueue,
    /// The requests that wait.
    sleeping: Sleepers,
    /// Those that the request being looked at takes out of the queue.
    left: Vec<Waiting>,
    /// Those that get what they waited for with an entry that is not applied yet, by the latch of each one: until then they
    /// are seen waiting.
    getting: BTreeMap<LatchId, Vec<Waiting>>,
    sequences: HashMap<Vec<u8>, Numbers>,
    /// What the transactions that have not ended have here.
    kept: Kept,
    /// Those whose part is on its way to the log.
    flushing: std::collections::BTreeSet<TxnId>,
    /// Until when nothing more is kept: the range changes hands.
    leaving_until: Nanos,
    /// When it looks again for what it has kept for long.
    looks_at: Nanos,
    /// Its parts of commits of several ranges that are ready or in the log and not applied, by their latch, with the mark
    /// of the latch (033 FR-022): the range does not change hands with any, and its views lack them.
    joined: BTreeMap<LatchId, Hlc>,
}

/// What the leader of a range had only in its memory when it stopped leading (033 FR-004): the transactions it was of do
/// not commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LostRows {
    /// The range.
    pub range: GroupId,
    /// The term of that leader.
    pub term: u64,
    /// How many transactions had something there.
    pub transactions: usize,
}

impl LeaderRows {
    /// The entry with a latch was applied, or it never will be.
    pub(super) fn is_in_the_log(&mut self, latch: LatchId) {
        self.kept.left(latch);
        self.getting.remove(&latch);
        self.joined.remove(&latch);
    }

    pub(super) fn new(bytes: Arc<AtomicUsize>) -> LeaderRows {
        LeaderRows {
            queue: WaitQueue::default(),
            sleeping: Sleepers::default(),
            left: Vec::new(),
            getting: BTreeMap::new(),
            sequences: HashMap::new(),
            kept: Kept::new(bytes),
            flushing: std::collections::BTreeSet::new(),
            leaving_until: Nanos::ZERO,
            looks_at: Nanos::ZERO,
            joined: BTreeMap::new(),
        }
    }

    /// What the sessions of the node see of it and add to it.
    pub(super) fn shared(&self) -> Arc<HeldRows> {
        self.kept.shared()
    }

    /// Nobody adds anything more to the memory of the leader, whose range is about to change hands: whether nothing is
    /// left, there or in a part of a commit of several ranges that is not applied.
    pub(super) fn drain(&self) -> bool {
        // The memory is closed whatever the parts: what a session adds later would be lost without a word.
        let empty = self.kept.drain();
        empty && self.joined.is_empty()
    }

    /// The part with a latch is ready for its commit, with the last mark the clock gave.
    pub(super) fn ready(&mut self, latch: LatchId, mark: Hlc) {
        self.joined.insert(latch, mark);
    }

    /// The lowest mark of its parts of commits of several ranges that are not applied.
    pub(super) fn joined_floor(&self) -> Option<Hlc> {
        self.joined.values().copied().min()
    }

    /// Those who wait in the queue of a key, or that nobody does any more: a session goes before none of them.
    fn tell_awaited(&self, key: &[u8]) {
        self.kept.table().set_awaited(key, self.queue.has(key));
    }

    /// Takes a transaction out of the queue of a key.
    fn leave_queue(&mut self, key: &[u8], txn: TxnId) -> Option<Waiting> {
        let left = self.queue.leave(key, txn)?;
        self.tell_awaited(key);
        Some(left)
    }

    /// Drops those whose time in a queue ended.
    fn expire_queues(&mut self, now_ms: u64) {
        for key in self.queue.expire(now_ms) {
            self.tell_awaited(&key);
        }
    }

    pub(super) fn flushed(&mut self, txn: TxnId) {
        self.flushing.remove(&txn);
    }

    pub(super) fn asleep(&self, id: ReqId, now: Nanos) -> bool {
        self.sleeping.asleep(id, now)
    }
}

impl RowOp {
    /// Whether it says that a transaction waits no more.
    fn gives_up(&self) -> bool {
        matches!(self, RowOp::Wait { for_ms: 0, .. })
    }

    /// The keys it latches.
    pub(super) fn keys(&self) -> Vec<Vec<u8>> {
        match self {
            RowOp::Write { writes, .. } => writes.iter().map(|w| w.key.clone()).collect(),
            RowOp::Lock { keys, .. } | RowOp::Release { keys, .. } => keys.clone(),
            RowOp::Record { txn, .. } => vec![record_key(*txn)],
            RowOp::Prove { left, .. } | RowOp::Commit { left, .. } => {
                left.iter().map(|l| l.key.clone()).collect()
            }
            RowOp::Decided { key, .. } => vec![key.clone()],
            RowOp::Refresh { spans, .. } => spans.iter().map(|s| s.0.clone()).collect(),
            RowOp::Peek { span, .. } | RowOp::Waiting { span } => vec![span.0.clone()],
            RowOp::Wait { key, .. }
            | RowOp::Ahead { key, .. }
            | RowOp::Next { key, .. }
            | RowOp::Last { key }
            | RowOp::Set { key, .. } => vec![key.clone()],
        }
    }
}

/// The newest versions of a key as the rules read them.
fn current(versions: &[Item]) -> Result<Current, RangeError> {
    let (intent, below) = match versions.split_first() {
        Some((i, rest)) if i.kind == Kind::Intent => {
            let intent = Intent::decode(&i.value).map_err(|_| RangeError::Unavailable)?;
            (Some((i.ts, intent)), rest.first())
        }
        _ => (None, versions.first()),
    };
    let committed = below
        .filter(|i| i.kind == Kind::Put)
        .and_then(|i| i.value.split_first())
        .map(|(t, v)| (*t, v.to_vec()));
    Ok(Current { intent, committed })
}

/// The change of live bytes the commits of some changes make over what was committed.
fn live_delta(changes: &[Change], keys: &[Vec<u8>], versions: &[Vec<Item>]) -> i64 {
    let commits = changes.iter().filter_map(|c| c.commit.as_ref().map(|(_, op)| (c, op)));
    commits
        .map(|(c, op)| {
            let below = keys
                .iter()
                .position(|k| *k == c.key)
                .and_then(|at| versions.get(at)?.iter().find(|i| i.kind != Kind::Intent));
            let new = match op {
                IntentOp::Put { value_type, value } => live_size_of(&c.key, *value_type, value),
                IntentOp::Delete => 0,
            };
            new - stored_size(&c.key, below)
        })
        .sum()
}

/// Whether what a transaction was told that it had in some keys is there.
fn still_there(by: &Writer, keys: &[Vec<u8>], rows: &[Layers]) -> bool {
    // Faulty variant: a write does not look at whether its lock is still there.
    if cfg!(teseladb_bug = "write_without_lock") {
        return true;
    }
    by.had.iter().all(|l| {
        let row = keys.iter().position(|k| *k == l.key).and_then(|at| rows.get(at));
        row.is_none_or(|row| goes_on(row.all(), by, l))
    })
}

/// Whether what a transaction left is there, once it is all in the log.
fn prove(txn: TxnId, left: &[Left], keys: &[Vec<u8>], rows: &[Layers]) -> Next {
    if !left.iter().zip(rows).all(|(l, row)| has_left(row.all(), txn, l)) {
        return Next::Answer(RowReply::Proved(None));
    }
    let kept = keys.iter().zip(rows).filter(|(_, row)| row.is_kept(txn));
    let changes: Vec<Change> = kept
        .map(|(key, row)| Change {
            key: key.clone(),
            replaces: row.logged_at(),
            commit: None,
            intent: row.with(txn).intent.map(|(_, i)| i),
            stays: row.has_value_of_another(txn),
        })
        .collect();
    if changes.is_empty() {
        let top = rows.iter().filter_map(Layers::logged_at).max().unwrap_or(ZERO);
        return Next::Answer(RowReply::Proved(Some(top)));
    }
    Entry::of(RowsKind::Put, changes, RowReply::Proved(Some(ZERO)), txn)
}

/// A command with the commits of its transaction at the mark of its entry.
pub(super) fn committed_at(command: Command, at: Hlc) -> Command {
    let Command::Rows { kind: kind @ RowsKind::Commit(_), changes, live_delta } = command else {
        return command;
    };
    let changes = changes.into_iter().map(|c| {
        let commit = c.commit.map(|(_, op)| (at, op));
        Change { commit, ..c }
    });
    Command::Rows { kind, changes: changes.collect(), live_delta }
}

/// What a request does once its keys are read.
enum Next {
    /// Answers what the range holds.
    Answer(RowReply),
    /// Answers what the leader left in its memory. Nothing hangs on whether it still leads: a commit looks for it again.
    Keep(RowReply),
    /// Proposes the changes.
    Propose(Entry),
    /// A block is being read.
    Blocks,
    /// Proposes the numbers of a sequence.
    Reserve(Vec<u8>, State, RowReply),
    /// Waits for its row to change, until this moment at most.
    Sleep(Nanos),
}

/// An entry of changes of the rows.
struct Entry {
    kind: RowsKind,
    changes: Vec<Change>,
    reply: RowReply,
    /// The transaction whose part in the memory of the leader goes with it.
    takes: Option<TxnId>,
    /// No mark below this one.
    above: Hlc,
}

impl Entry {
    fn of(kind: RowsKind, changes: Vec<Change>, reply: RowReply, takes: TxnId) -> Next {
        Next::Propose(Entry { kind, changes, reply, takes: Some(takes), above: ZERO })
    }
}

/// A change worked out over what the log has and what is kept, as one of the log alone.
fn logged(change: Change, layers: &Layers) -> Change {
    let has_value = |i: &Intent| i.rows.as_ref().is_some_and(|r| !r.values.is_empty());
    let stays = change.stays && layers.logged.intent.as_ref().is_some_and(|(_, i)| has_value(i));
    Change { replaces: layers.logged_at(), stays, ..change }
}

type Request = MutReq<Box<TxnOp>>;

impl RangeHost {
    pub(super) fn step_rows<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut m: Request,
        (latch, moved): (LatchId, bool),
        now: Nanos,
    ) -> bool {
        let TxnOp::Rows(op) = &*m.work else { unreachable!("a request of the rows") };
        let op = (**op).clone();
        match &op {
            RowOp::Refresh { txn, spans, from, to, above, ever } => {
                let (txn, marks) = (*txn, (*from, *to, *ever));
                return self.refresh_spans(
                    core,
                    id,
                    m,
                    (latch, moved),
                    (txn, spans, marks, above),
                    now,
                );
            }
            RowOp::Peek { span, limit } => {
                return match self.peek(m.g, span, *limit) {
                    None => {
                        self.wait_for_blocks(id, m);
                        moved
                    }
                    Some(r) => self.answer_rows(core, id, m, latch, r, now),
                };
            }
            RowOp::Waiting { span } => {
                return match self.waiting(m.g, span) {
                    None => {
                        self.wait_for_blocks(id, m);
                        moved
                    }
                    Some(r) => self.answer_rows(core, id, m, latch, r, now),
                };
            }
            _ => {}
        }
        // Every key is read in one pass, and what was read stays read, as the keys of the other transactions
        // (`RangeHost::step_txn`): the latch keeps it so. Read again at each block that came back, the thousand rows of
        // a batch never had all their blocks at once in a cache that holds fewer.
        let mut read = match std::mem::take(&mut m.read) {
            Partial::Versions(l, read) if l == latch && read.len() == m.keys.len() => read,
            _ => vec![None; m.keys.len()],
        };
        let mut missing = false;
        for (k, slot) in m.keys.iter().zip(read.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            match newest_versions(&self.lsm, k, ResolveDepth::Newest(2)) {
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
        if let RowOp::Record { txn, op } = op {
            return self.change_record(core, id, m, latch, (txn, op, &versions), now);
        }
        // The part of a commit of several ranges gets ready for it, and proposes nothing by itself (FR-022).
        if self.is_part(id) {
            return self.join_rows(core, id, m, latch, &versions, now);
        }
        match self.evaluate_rows(core, &m, id, &op, &versions, now) {
            Err(e) => {
                self.release(m.g, m.term, latch);
                self.reply(id, Err(e));
                true
            }
            Ok(Next::Answer(r)) => self.answer_rows(core, id, m, latch, Ok(r), now),
            Ok(Next::Sleep(until)) => {
                self.release(m.g, m.term, latch);
                m.state = MutState::Latch;
                m.asleep_until = until;
                self.reqs.insert(id, Req::Mut(m.into()));
                false
            }
            Ok(Next::Keep(r)) => {
                self.release(m.g, m.term, latch);
                self.reply(id, Ok(Reply::Rows(Box::new(r))));
                true
            }
            Ok(Next::Blocks) => {
                m.read = Partial::Versions(latch, versions.into_iter().map(Some).collect());
                self.wait_for_blocks(id, m);
                moved
            }
            Ok(Next::Propose(Entry { kind, changes, reply, takes, above })) => {
                let live_delta = live_delta(&changes, &m.keys, &versions);
                // A commit is written at its mark: the entry goes above it.
                let commit = changes.iter().filter_map(|c| c.commit.as_ref().map(|(ts, _)| *ts));
                let above = commit.max().unwrap_or(ZERO).max(above);
                let command = Command::Rows { kind, changes, live_delta };
                self.propose_rows(core, id, m, latch, (command, above, reply, takes), now)
            }
            Ok(Next::Reserve(key, state, reply)) => {
                let command = Command::SequenceReserve { key, state: sequence::encode(state) };
                self.propose_rows(core, id, m, latch, (command, ZERO, reply, None), now)
            }
        }
    }

    /// Proposes a command, whose answer takes the mark of its entry.
    fn propose_rows<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        m: Request,
        latch: LatchId,
        (command, above, reply, takes): (Command, Hlc, RowReply, Option<TxnId>),
        now: Nanos,
    ) -> bool {
        let stopped = core.state_machine(m.g).is_some_and(StateMachine::halted);
        if self.refuse_moving(id, &m, latch, stopped) {
            return true;
        }
        let floor = self.leader(m.g).map_or(ZERO, |l| l.cache.floor_of(&m.keys)).max(above);
        let gets = matches!(command, Command::Rows { kind: RowsKind::Put | RowsKind::Lock, .. });
        let build = |ts: Hlc| {
            let reply = match &reply {
                RowReply::Written(_) => RowReply::Written(ts),
                RowReply::Locked(_, held, sights) => {
                    RowReply::Locked(ts, held.clone(), sights.clone())
                }
                RowReply::Proved(Some(_)) => RowReply::Proved(Some(ts)),
                RowReply::Committed(Some(_)) => RowReply::Committed(Some(ts)),
                other => other.clone(),
            };
            Ok((committed_at(command.clone(), ts), Reply::Rows(Box::new(reply))))
        };
        let outcome = self.propose_entry(core, (m.g, latch), floor, now, build);
        // It is in the log from here on. Whoever asks for its key waits for its latch, and whoever looks at an interval finds
        // it as it was until it is applied.
        if let (Ok((_, ts, _)), Some(txn), Some(l)) = (&outcome, takes, self.leader(m.g)) {
            m.keys.iter().for_each(|key| l.rows.kept.take(key, txn, latch));
            // Answered before that, what it leaves is found from its answer on.
            // Faulty variant: it is found once it is applied.
            let is_early = m.ack != AckWhen::Applied && !cfg!(teseladb_bug = "answered_unseen");
            if let (true, Command::Rows { changes, .. }) = (gets && is_early, command) {
                changes.into_iter().for_each(|c| l.rows.kept.goes(c, (txn, *ts), latch));
            }
        }
        if let (Ok(_), true, Some(l)) = (&outcome, gets, self.leader(m.g)) {
            let left = std::mem::take(&mut l.rows.left);
            l.rows.getting.extend((!left.is_empty()).then_some((latch, left)));
        }
        self.proposed_entry(core, id, m, latch, outcome, now)
    }

    /// Answers what the range holds, once the leadership is confirmed, as a read does (005 FR-009).
    fn answer_rows<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        m: Request,
        latch: LatchId,
        reply: Result<RowReply, RangeError>,
        now: Nanos,
    ) -> bool {
        self.release(m.g, m.term, latch);
        let reply = reply.map(|r| Reply::Rows(Box::new(r)));
        self.answer_held(core, id, m.into(), reply, now)
    }

    fn leader(&mut self, g: GroupId) -> Option<&mut Leader> {
        self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut())
    }

    /// What a transaction has in the memory of the leader in some keys goes to the log in the entry with a latch.
    pub(super) fn take_kept(&mut self, g: GroupId, keys: &[Vec<u8>], txn: TxnId, latch: LatchId) {
        if let Some(l) = self.leader(g) {
            keys.iter().for_each(|key| l.rows.kept.take(key, txn, latch));
        }
    }

    /// The keys of a request as the rules read them, in the log and in the memory of the leader. The latches count since
    /// before this: from here on no session changes these keys.
    fn layers_of(&self, m: &Request, versions: &[Vec<Item>]) -> Result<Vec<Layers>, RangeError> {
        let logged = versions.iter().map(|v| current(v)).collect::<Result<Vec<_>, _>>()?;
        let rows = self.ranges.get(&m.g).and_then(|r| r.leader.as_ref()).map(|l| &l.rows);
        let of = |key: &Vec<u8>| rows.and_then(|rows| rows.kept.table().get(key));
        Ok(m.keys.iter().zip(logged).map(|(key, c)| Layers::new(c, of(key))).collect())
    }

    /// The command that commits the transaction of a request in this range as its part of a commit of several ranges,
    /// with the mark that it goes above. `None` when not all that it left is in the memory of the leader: it commits by
    /// its record then.
    pub(super) fn part_entry(
        &mut self,
        m: &Request,
        versions: &[Vec<Item>],
    ) -> Result<Option<(Command, Hlc)>, RangeError> {
        let TxnOp::Rows(op) = &*m.work else { return Err(RangeError::Unavailable) };
        let RowOp::Commit { txn, left, undone, floor } = &**op else {
            return Err(RangeError::Unavailable);
        };
        let rows = self.layers_of(m, versions)?;
        if !self.is_whole(*txn, left, &rows) {
            return Ok(None);
        }
        let Entry { kind, changes, above, .. } =
            self.commit_entry(m.g, *txn, (left, undone, *floor), &rows);
        let live_delta = live_delta(&changes, &m.keys, versions);
        Ok(Some((Command::Rows { kind, changes, live_delta }, above)))
    }

    /// Wakes those who wait for the rows a request changed.
    pub(super) fn wake_rows(&mut self, m: &MutReq) {
        if matches!(&m.work, Work::Txn(op) if matches!(**op, TxnOp::Rows(_))) {
            for key in &m.keys {
                self.wake_row(m.g, key);
            }
        }
    }

    /// Wakes those who may take a row now. The rest of its queue goes on sleeping: each of them would look at the row
    /// only to find somebody before it.
    fn wake_row(&mut self, g: GroupId, key: &[u8]) {
        let now_ms = self.cluster_ms();
        let Some(l) = self.leader(g).filter(|l| !l.rows.queue.is_empty()) else { return };
        let next = l.rows.queue.next(key, now_ms);
        let woken = l.rows.sleeping.wake(key, &next);
        self.waiting.wake(woken);
    }

    /// Those that stop a transaction from locking a key: its holders, or, when it has none, those that came before.
    fn in_the_way(
        &mut self,
        g: GroupId,
        key: &[u8],
        current: &Current,
        (txn, mode): (TxnId, LockMode),
    ) -> Vec<Holder> {
        let held = holders(current, txn, mode);
        let now_ms = self.cluster_ms();
        let ts = Hlc { physical: now_ms, logical: 0 };
        let Some(l) = self.leader(g) else { return held };
        // The one that goes on with its own row does not stand in line for it.
        let shared = current.intent.is_some();
        if (!held.is_empty() || shared) && !l.rows.queue.in_turn(key) {
            return held;
        }
        let blocked = |t, m| holders(current, t, m).iter().any(|h| h.txn == txn);
        let before = l.rows.queue.before(key, txn, mode, now_ms, blocked);
        let first = before.into_iter().filter(|t| held.iter().all(|h| h.txn != *t));
        // The order only matters to who looks for a circle when the key is taken in turn: for a row, the first one tells
        // that there is somebody.
        let most = if l.rows.queue.in_turn(key) { usize::MAX } else { 1 };
        let first = first.take(most).map(|txn| Holder { txn, mode, ts, ahead: true });
        let first: Vec<_> = first.collect();
        held.into_iter().chain(first).collect()
    }

    fn evaluate_rows<S: StateMachine>(
        &mut self,
        core: &MultiRaftCore<S>,
        m: &Request,
        id: ReqId,
        op: &RowOp,
        versions: &[Vec<Item>],
        now: Nanos,
    ) -> Result<Next, RangeError> {
        let g = m.g;
        let layers = self.layers_of(m, versions)?;
        if let RowOp::Write { by, .. } | RowOp::Lock { by, .. } = op
            && !still_there(by, &m.keys, &layers)
        {
            return Ok(Next::Answer(RowReply::Proved(None)));
        }
        if let Some(l) = self.leader(g) {
            l.rows.left.clear();
        }
        match op {
            RowOp::Write { by, writes } => {
                let keeps = self.may_keep(core, g, by, &layers, now);
                self.write_rows(g, (by, writes), &layers, keeps)
            }
            RowOp::Lock { by, mode, keys, expect, give } => {
                let keeps = self.may_keep(core, g, by, &layers, now);
                self.lock_rows(g, (by, *mode, keys), (expect, *give), &layers, keeps)
            }
            RowOp::Prove { txn, left } => Ok(prove(*txn, left, &m.keys, &layers)),
            RowOp::Commit { txn, left, undone, floor } => {
                self.commit_rows(g, *txn, (left, undone, *floor), &layers)
            }
            RowOp::Decided { txn, .. } => Ok(match self.decided(g, *txn) {
                None => Next::Blocks,
                Some(Ok(at)) => Next::Answer(RowReply::Committed(at)),
                Some(Err(())) => return Err(RangeError::Unavailable),
            }),
            RowOp::Release { txn, end, keys } => {
                Ok(self.release_rows(g, (*txn, end), keys, &layers))
            }
            RowOp::Wait { txn, key, .. } if op.gives_up() => {
                self.leave_queues(g, *txn, std::iter::once(key));
                Ok(Next::Answer(RowReply::Turn(false)))
            }
            RowOp::Wait { .. } => self.wait_turn(m, id, op, &layers, now),
            RowOp::Next { key, options, cache } => {
                self.next_numbers(g, key, &layers, options, *cache)
            }
            RowOp::Last { key } => {
                let stored = stored_state(&layers)?;
                let known = self.leader(g).and_then(|l| l.rows.sequences.get(key));
                Ok(Next::Answer(match known {
                    Some(n) => RowReply::At(Some(n.state), n.left),
                    None => RowReply::At(stored, 0),
                }))
            }
            RowOp::Ahead { key, first, second } => {
                if self.leader(g).is_some_and(|l| l.rows.queue.put_before(key, *first, *second)) {
                    self.wake_row(g, key);
                }
                Ok(Next::Answer(RowReply::Released))
            }
            RowOp::Set { key, value, called } => {
                if let Some(l) = self.leader(g) {
                    l.rows.sequences.remove(key);
                }
                let state = State { value: *value, called: *called };
                Ok(Next::Reserve(key.clone(), state, RowReply::Released))
            }
            RowOp::Record { .. }
            | RowOp::Refresh { .. }
            | RowOp::Peek { .. }
            | RowOp::Waiting { .. } => unreachable!("answered by `step_rows`"),
        }
    }
    /// Whether what a transaction does in some keys may stay in the memory of the leader.
    fn may_keep<S: StateMachine>(
        &self,
        core: &MultiRaftCore<S>,
        g: GroupId,
        by: &Writer,
        layers: &[Layers],
        now: Nanos,
    ) -> bool {
        let Some(l) = self.ranges.get(&g).and_then(|r| r.leader.as_ref()) else { return false };
        by.in_memory
            && !l.rows.kept.table().is_full()
            && !self.leaves(core, g, now)
            && !layers.iter().any(|row| row.is_logged(by.txn))
    }

    /// Whether a range is about to change hands, whole or in part, or is doing so: what is kept from then on nobody would
    /// put in the log.
    pub(super) fn leaves<S: StateMachine>(
        &self,
        core: &MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) -> bool {
        let Some(l) = self.ranges.get(&g).and_then(|r| r.leader.as_ref()) else { return true };
        now < l.rows.leaving_until
            || l.split.gate().is_some()
            || l.merge.gates()
            || self.moving.contains(&g)
            || core.takes_no_proposals(g)
    }

    fn keep(&mut self, g: GroupId, changes: Vec<Change>) -> Hlc {
        let at = Hlc { physical: self.cluster_ms(), logical: 0 };
        if let Some(l) = self.leader(g) {
            changes.into_iter().for_each(|c| l.rows.kept.set(&c.key, c.intent, at));
        }
        at
    }

    fn write_rows(
        &mut self,
        g: GroupId,
        (by, writes): (&Writer, &[RowWrite]),
        rows: &[Layers],
        keeps: bool,
    ) -> Result<Next, RangeError> {
        let mut changes = Vec::with_capacity(writes.len());
        for (at, (w, row)) in (0u32..).zip(writes.iter().zip(rows)) {
            let held = self.in_the_way(g, &w.key, row.all(), (by.txn, w.mode));
            if !held.is_empty() && !taken_as_free(w) {
                return Ok(Next::Answer(RowReply::Refused(at, Refusal::Held(held))));
            }
            // What stops it may be in either place; what it changes is in one.
            let change = write(row.all(), by, w).and_then(|change| match (keeps, &row.kept) {
                (false, None) => Ok(change),
                (false, Some(_)) => write(&row.with(by.txn), by, w).map(|c| logged(c, row)),
                (true, _) => write(&row.in_memory(), by, w),
            });
            match change {
                Ok(change) => changes.push(change),
                Err(why) => return Ok(Next::Answer(RowReply::Refused(at, why))),
            }
        }
        self.leave_queues(g, by.txn, writes.iter().map(|w| &w.key));
        if keeps {
            return Ok(Next::Keep(RowReply::Written(self.keep(g, changes))));
        }
        Ok(Entry::of(RowsKind::Put, changes, RowReply::Written(ZERO), by.txn))
    }

    fn lock_rows(
        &mut self,
        g: GroupId,
        (by, mode, keys): (&Writer, LockMode, &[Vec<u8>]),
        (expect, give): (&[Expect], bool),
        rows: &[Layers],
        keeps: bool,
    ) -> Result<Next, RangeError> {
        let (mut changes, mut refused, mut had) = (Vec::new(), Vec::new(), Vec::new());
        let mut sights = Vec::new();
        for (at, (k, row)) in (0u32..).zip(keys.iter().zip(rows)) {
            let held = self.in_the_way(g, k, row.all(), (by.txn, mode));
            if !held.is_empty() {
                refused.push((at, held));
                continue;
            }
            let base = if keeps { row.in_memory() } else { row.with(by.txn) };
            match lock(&base, by, k, mode) {
                Ok(Some(change)) if keeps => changes.push(change),
                Ok(Some(change)) => changes.push(logged(change, row)),
                Ok(None) => {}
                Err(held) => {
                    refused.push((at, held));
                    continue;
                }
            }
            had.push(k);
            let expect = expect.get(at as usize).unwrap_or(&Expect::Any);
            sights.extend(sight(row.all(), by, expect, give).map(|s| (at, s)));
        }
        self.leave_queues(g, by.txn, had.into_iter());
        let reply = RowReply::Locked(ZERO, refused, sights);
        if keeps {
            self.keep(g, changes);
            // Who holds the others is only so while it leads.
            return Ok(match &reply {
                RowReply::Locked(_, refused, _) if refused.is_empty() => Next::Keep(reply),
                _ => Next::Answer(reply),
            });
        }
        Ok(match changes.is_empty() {
            true => Next::Answer(reply),
            false => Entry::of(RowsKind::Lock, changes, reply, by.txn),
        })
    }

    fn release_rows(
        &mut self,
        g: GroupId,
        (txn, end): (TxnId, &RowEnd),
        keys: &[Vec<u8>],
        rows: &[Layers],
    ) -> Next {
        // One that ended while it waited goes before nobody.
        self.leave_queues(g, txn, keys.iter());
        let kept = keys.iter().zip(rows).filter(|(_, row)| row.is_kept(txn));
        let kept: Vec<Change> =
            kept.filter_map(|(k, row)| release(&row.in_memory(), txn, end, k)).collect();
        let freed: Vec<Vec<u8>> = kept.iter().map(|c| c.key.clone()).collect();
        self.keep(g, kept);
        // What was in the memory goes at once: no entry says it when it is applied.
        freed.iter().for_each(|key| self.wake_row(g, key));
        let changes = keys.iter().zip(rows);
        let changes: Vec<Change> =
            changes.filter_map(|(k, row)| release(&row.logged, txn, end, k)).collect();
        match changes.is_empty() {
            true => Next::Answer(RowReply::Released),
            false => Next::Propose(Entry {
                kind: RowsKind::Release,
                changes,
                reply: RowReply::Released,
                takes: None,
                above: ZERO,
            }),
        }
    }

    /// How a transaction committed in one entry in a range, if it did; `None` while a block is being read.
    fn decided(&self, g: GroupId, txn: TxnId) -> Option<Result<Option<Hlc>, ()>> {
        let found = dedup::lookup(&self.lsm, g, done_name(txn))?;
        Some(found.map(|found| found.map(|(at, _)| at)))
    }

    /// Commits a transaction with the entry that writes its values. One that left something in the log, or that has been
    /// silent for long, ends by its record.
    fn commit_rows(
        &mut self,
        g: GroupId,
        txn: TxnId,
        (left, undone, floor): (&[Left], &Undone, Hlc),
        rows: &[Layers],
    ) -> Result<Next, RangeError> {
        // Faulty variant: it commits what there is.
        if !self.is_whole(txn, left, rows) && !cfg!(teseladb_bug = "commit_what_is_left") {
            return match self.decided(g, txn) {
                None => Ok(Next::Blocks),
                Some(Ok(at)) => Ok(Next::Answer(RowReply::Committed(at))),
                Some(Err(())) => Err(RangeError::Unavailable),
            };
        }
        Ok(Next::Propose(self.commit_entry(g, txn, (left, undone, floor), rows)))
    }

    /// Whether all that a transaction left in some keys is in the memory of the leader, not for long, and one entry can
    /// say it.
    fn is_whole(&self, txn: TxnId, left: &[Left], rows: &[Layers]) -> bool {
        let old = Hlc { physical: self.cluster_ms().saturating_sub(OLD_MS), logical: 0 };
        left.iter().zip(rows).all(|(l, row)| {
            // The locks of the others in the log go above the values, which one entry cannot say.
            let alone = row.logged.intent.is_none() || l.order.is_none();
            let young = row.kept.as_ref().is_some_and(|(k, _)| k.since > old);
            young && row.is_kept(txn) && alone && has_left(row.all(), txn, l)
        })
    }

    /// The entry that commits a transaction with the values that it left in some keys, all of them in the memory of the
    /// leader.
    fn commit_entry(
        &mut self,
        g: GroupId,
        txn: TxnId,
        (left, undone, floor): (&[Left], &Undone, Hlc),
        rows: &[Layers],
    ) -> Entry {
        self.leave_queues(g, txn, left.iter().map(|l| &l.key));
        let end = RowEnd::Committed(ZERO, undone.clone());
        let values = left.iter().zip(rows).filter_map(|(l, row)| {
            let commit = release(&row.in_memory(), txn, &end, &l.key)?.commit?;
            let key = l.key.clone();
            Some(Change { key, replaces: None, commit: Some(commit), intent: None, stays: false })
        });
        let reach = left.iter().map(|l| l.key.clone()).max().unwrap_or_default();
        Entry {
            kind: RowsKind::Commit(Done { txn, reach }),
            changes: values.collect(),
            reply: RowReply::Committed(Some(ZERO)),
            takes: Some(txn),
            above: floor,
        }
    }

    fn wait_turn(
        &mut self,
        m: &Request,
        id: ReqId,
        op: &RowOp,
        rows: &[Layers],
        now: Nanos,
    ) -> Result<Next, RangeError> {
        let RowOp::Wait { txn, key, mode, for_ms, in_turn } = op else {
            return Err(RangeError::Unavailable);
        };
        let row = rows.first().ok_or(RangeError::Unavailable)?;
        let now_ms = self.cluster_ms();
        let waited = now.0.saturating_sub(m.arrived.0) / Nanos::from_millis(1).0;
        let left_ms = for_ms.saturating_sub(waited);
        let Some(l) = self.leader(m.g) else { return Err(RangeError::Unavailable) };
        l.rows.expire_queues(now_ms);
        l.rows.queue.join(key, (*txn, *mode, *in_turn), now_ms.saturating_add(left_ms));
        l.rows.tell_awaited(key);
        l.rows.sleeping.remove(id);
        if self.in_the_way(m.g, key, row.all(), (*txn, *mode)).is_empty() {
            return Ok(Next::Answer(RowReply::Turn(true)));
        }
        if left_ms == 0 {
            return Ok(Next::Answer(RowReply::Turn(false)));
        }
        let left = Nanos::from_millis(left_ms);
        let until = now + if left.0 < SLEEP.0 { left } else { SLEEP };
        let locks = row.all().intent.iter().filter_map(|(_, i)| i.rows.as_ref());
        let holds = locks.flat_map(|r| &r.locks).any(|l| l.txn == *txn);
        if let Some(l) = self.leader(m.g) {
            l.rows.sleeping.insert(id, (key, *txn, holds), until);
        }
        Ok(Next::Sleep(until))
    }

    /// Asks the leader of a range to put in its log what it keeps in its memory, and to keep nothing more for a while,
    /// because the range is about to have another leader (033 FR-004): whether nothing is left, so that it may go. Who
    /// hands a range over asks again until it is so. Raft may know who leads before this host does: there is nobody to
    /// tell yet, and the leader that comes would take rows in its memory while the range changes hands.
    pub fn may_leave(&mut self, g: GroupId, now: Nanos) -> bool {
        let Some(l) = self.leader(g) else { return !self.ranges.contains_key(&g) };
        l.rows.leaving_until = now + LEAVING;
        l.rows.drain()
    }

    /// The state of the leader of a range goes, and with it what is only in its memory.
    pub(super) fn note_lost_rows(&mut self, g: GroupId) {
        let Some(l) = self.ranges.get(&g).and_then(|r| r.leader.as_ref()) else { return };
        // Closed first: what a session added later would be lost without a word.
        l.rows.kept.table().set_open(false);
        let transactions = l.rows.kept.transactions();
        if transactions > 0 {
            self.lost_rows.push(LostRows { range: g, term: l.term, transactions });
        }
    }

    /// What the leaders of the core went with since the last call, for the node's log.
    pub fn take_lost_rows(&mut self) -> Vec<LostRows> {
        std::mem::take(&mut self.lost_rows)
    }

    /// Puts in the log what the leader of a range has kept for long, and all of it before the range changes hands. The
    /// sessions of the node may add to it while the range does not change hands.
    pub(super) fn kept_step<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        g: GroupId,
        now: Nanos,
    ) -> bool {
        let now_ms = self.cluster_ms();
        let Some(l) = self.leader(g) else { return false };
        let looks = now >= l.rows.looks_at;
        if looks {
            l.rows.looks_at = now + LOOK_FOR_OLD;
            l.rows.expire_queues(now_ms);
        }
        let open = l.rows.kept.table().is_open();
        if open && !l.rows.kept.table().may_have_keys() {
            return false;
        }
        let leaves = self.leaves(core, g, now);
        let Some(l) = self.leader(g) else { return false };
        if open == leaves {
            l.rows.kept.table().set_open(!leaves);
        }
        let any = l.rows.kept.table().may_have_keys();
        if !(any && (leaves || looks)) || core.takes_no_proposals(g) {
            return false;
        }
        let than = if leaves { u64::MAX } else { now_ms.saturating_sub(KEPT_MS) };
        let old = l.rows.kept.older(than);
        let old: Vec<_> =
            old.into_iter().filter(|(txn, _)| !l.rows.flushing.contains(txn)).collect();
        for (txn, left) in old {
            if let Some(l) = self.leader(g) {
                l.rows.flushing.insert(txn);
            }
            self.flushes.insert(self.next, (g, txn));
            let op = TxnOp::Rows(Box::new(RowOp::Prove { txn, left }));
            let wc = WriteConcern { w: crate::ack::W::Majority, j: true };
            let work = (g, op.keys(), Work::Txn(Box::new(op)), None, wc);
            self.submit(core, work, None, (now, self.wall_ms));
        }
        self.leader(g).is_some_and(|l| !l.rows.kept.table().may_have_keys())
    }

    fn leave_queues<'k>(
        &mut self,
        g: GroupId,
        txn: TxnId,
        keys: impl Iterator<Item = &'k Vec<u8>>,
    ) {
        for key in keys {
            // Those behind it look again.
            let Some(l) = self.leader(g) else { return };
            if let Some(left) = l.rows.leave_queue(key, txn) {
                l.rows.left.push(left);
                self.wake_row(g, key);
            }
        }
    }

    /// Numbers of a sequence, from memory while the log has them as given.
    fn next_numbers(
        &mut self,
        g: GroupId,
        key: &[u8],
        rows: &[Layers],
        options: &Options,
        cache: u32,
    ) -> Result<Next, RangeError> {
        let stored = stored_state(rows)?;
        let Some(l) = self.leader(g) else { return Err(RangeError::Unavailable) };
        let known = l.rows.sequences.get(key).map(|n| {
            // Those in the log were counted with the options of then.
            (n.state, if n.options == *options { n.left } else { 0 })
        });
        let (state, left) = known
            .or(stored.map(|s| (s, 0)))
            .unwrap_or((State { value: options.start, called: false }, 0));
        let Some(given) = sequence::next(options, state, left, cache) else {
            return Ok(Next::Answer(RowReply::Exhausted(options.increment < 0)));
        };
        let numbers = Numbers { options: *options, state: given.state, left: given.left };
        l.rows.sequences.insert(key.to_vec(), numbers);
        let reply = RowReply::Numbers { first: given.first, last: given.last };
        Ok(match given.logged {
            None => Next::Answer(reply),
            Some(value) => Next::Reserve(key.to_vec(), State { value, called: true }, reply),
        })
    }

    /// Changes the record of a transaction (`EndTxn` with its orders, contract `range-commands-sql.md`).
    fn change_record<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        m: Request,
        latch: LatchId,
        (txn, op, versions): (TxnId, RecordChange, &[Vec<Item>]),
        now: Nanos,
    ) -> bool {
        let stopped = core.state_machine(m.g).is_some_and(StateMachine::halted);
        if self.refuse_moving(id, &m, latch, stopped) {
            return true;
        }
        let stored = versions.first().and_then(|v| stored_record(v));
        let floor = self.leader(m.g).map_or(ZERO, |l| l.cache.floor_of(&m.keys));
        let build = |ts: Hlc| {
            let record: TxnRecord =
                change(stored, txn, op.clone(), ts, floor).map_err(|e| match e {
                    RecordRefused::Gone => RangeError::NoSuchTransaction,
                    RecordRefused::Above(ts) => RangeError::ReadUncertain { ts },
                    RecordRefused::Corrupt => RangeError::Unavailable,
                })?;
            Ok((Command::EndTxn { record: record.clone() }, Reply::Record(record)))
        };
        let outcome = self.propose_entry(core, (m.g, latch), floor, now, build);
        self.proposed_entry(core, id, m, latch, outcome, now)
    }

    /// Whether what a transaction read is still as it was, and from then on nobody writes there up to `to` (033 FR-003,
    /// `spec/tla/Serializable.tla`): the interval goes into the read cache before the versions are read, so a write
    /// proposed later takes a mark above `to`.
    fn refresh_spans<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut m: Request,
        (latch, moved): (LatchId, bool),
        (txn, spans, (from, to, ever), above): (TxnId, &[Span], (Hlc, Hlc, bool), &[TxnId]),
        now: Nanos,
    ) -> bool {
        self.release(m.g, m.term, latch);
        if !spans.iter().all(|(_, end)| self.ends_inside(m.g, end)) {
            self.reply(id, Err(RangeError::OutOfRange));
            return true;
        }
        // The cache keeps only marks the clock of the leader reached, as in `push_by_read`.
        if to.physical > self.wall_ms && !core.clock_reached(to, now) {
            self.reply(id, Err(RangeError::Overloaded));
            return true;
        }
        // Faulty variant (033 T017): nothing keeps the writes to come above the reads validated, neither the clock nor the
        // cache. Either of the two is enough while the leader is the same.
        #[cfg(not(teseladb_bug = "refresh_leaves_no_mark"))]
        self.clock.0.update(to);
        let Some(l) = self.leader(m.g) else {
            self.reply(id, Err(RangeError::Unavailable));
            return true;
        };
        let concern = ReadConcern::Majority;
        for (start, end) in spans {
            #[cfg(teseladb_bug = "refresh_leaves_no_mark")]
            let wait = l.latches.read_wait(start, end, to, WaitFor::AtOrBelow);
            #[cfg(not(teseladb_bug = "refresh_leaves_no_mark"))]
            let wait = admit_read(&l.latches, &mut l.cache, start, end, to, concern);
            let _ = concern;
            if let ReadWait::On(held) = wait {
                self.waiting.wait_latch(m.g, held, id);
                m.state = MutState::Latch;
                self.reqs.insert(id, Req::Mut(m.into()));
                return moved;
            }
        }
        // A write that is only in memory takes its mark when it goes to the log, above the reads: it only stops who looks at
        // whatever mark.
        let kept = self.ranges.get(&m.g).and_then(|r| r.leader.as_ref()).map(|l| &l.rows.kept);
        let writers = kept.iter().filter(|_| ever).flat_map(|kept| {
            spans.iter().flat_map(|(start, end)| kept.visible(start, end)).map(|(_, k)| k)
        });
        let writers = writers.filter(|k| ![txn, NOBODY].contains(&k.intent.txn));
        let mut meets: Vec<Holder> = Vec::new();
        for k in writers.filter(|k| !above.contains(&k.intent.txn)) {
            if meets.iter().all(|h| h.txn != k.intent.txn) {
                let mode = mode_of(&k.intent, k.intent.txn).unwrap_or(LockMode::Update);
                meets.push(Holder { txn: k.intent.txn, mode, ts: k.last, ahead: false });
            }
        }
        let mut stale = false;
        let last = if ever { NEWEST } else { to };
        for (start, end) in spans {
            let mut scan = self.lsm.borrow().view().scan_time(start, end, from, last);
            while !stale {
                let step = scan.next(&mut self.lsm.borrow_mut());
                let i = match step {
                    Step::Item(i) => i,
                    Step::Done => break,
                    Step::Miss(_) => {
                        m.state = MutState::Latch;
                        self.wait_for_blocks(id, m);
                        return moved;
                    }
                    Step::Failed(_) => {
                        self.reply(id, Err(RangeError::Unavailable));
                        return true;
                    }
                };
                if i.kind != Kind::Intent {
                    stale = true;
                    continue;
                }
                let Ok(intent) = Intent::decode(&i.value) else {
                    self.reply(id, Err(RangeError::Unavailable));
                    return true;
                };
                let other = intent.txn != txn && intent.txn != crate::rows::NOBODY;
                if other
                    && !above.contains(&intent.txn)
                    && meets.iter().all(|h| h.txn != intent.txn)
                {
                    meets.push(Holder {
                        txn: intent.txn,
                        mode: LockMode::Update,
                        ts: i.ts,
                        ahead: false,
                    });
                }
            }
        }
        let reply = match (stale, meets.is_empty()) {
            (true, _) => RowReply::Stale,
            (false, true) => RowReply::Fresh,
            (false, false) => RowReply::Meets(meets),
        };
        self.answer_held(core, id, m.into(), Ok(Reply::Rows(Box::new(reply))), now)
    }

    /// Whether an interval that ends at `end` does not go past the range.
    fn ends_inside(&self, g: GroupId, end: &[u8]) -> bool {
        self.ranges
            .get(&g)
            .is_some_and(|r| r.end.is_empty() || (!end.is_empty() && end <= r.end.as_slice()))
    }

    /// The keys of an interval as they are, with what the leader keeps in its memory; `None` while a block is being read.
    fn peek(&self, g: GroupId, span: &Span, limit: u32) -> Option<Result<RowReply, RangeError>> {
        let (mut found, next) = match self.peek_logged(g, span, limit)? {
            Ok(RowReply::Peeked(found, next)) => (found, next),
            other => return Some(other),
        };
        let kept = self.ranges.get(&g).and_then(|r| r.leader.as_ref()).map(|l| &l.rows.kept);
        let end = next.as_ref().unwrap_or(&span.1);
        for (key, k) in kept.iter().flat_map(|kept| kept.visible(&span.0, end)) {
            let at = found.binary_search_by(|p| p.key.cmp(&key)).unwrap_or_else(|at| {
                let ts = k.last;
                let nothing = Peeked { key, committed: None, writing: None, locks: Vec::new(), ts };
                found.insert(at, nothing);
                at
            });
            add_intent(&mut found[at], &k.intent);
        }
        Some(Ok(RowReply::Peeked(found, next)))
    }

    /// The keys of an interval as the log has them; `None` while a block is being read.
    fn peek_logged(
        &self,
        g: GroupId,
        (start, end): &Span,
        limit: u32,
    ) -> Option<Result<RowReply, RangeError>> {
        // The rest is of the next range.
        let past = (!self.ends_inside(g, end)).then(|| self.ranges.get(&g).map(|r| r.end.clone()));
        let past = past.flatten();
        let end = past.as_ref().unwrap_or(end);
        let mut scan = self.lsm.borrow().view().scan_time(start, end, ZERO, NEWEST);
        let mut found: Vec<Peeked> = Vec::new();
        let value = |bytes: &[u8]| bytes.get(1..).map(<[u8]>::to_vec);
        loop {
            let step = scan.next(&mut self.lsm.borrow_mut());
            let i = match step {
                Step::Item(i) => i,
                Step::Done => return Some(Ok(RowReply::Peeked(found, past))),
                Step::Miss(_) => return None,
                Step::Failed(_) => return Some(Err(RangeError::Unavailable)),
            };
            if found.last().is_none_or(|p| p.key != i.key) {
                if found.len() >= limit as usize {
                    return Some(Ok(RowReply::Peeked(found, Some(i.key))));
                }
                found.push(Peeked {
                    key: i.key.clone(),
                    committed: None,
                    writing: None,
                    locks: Vec::new(),
                    ts: i.ts,
                });
            }
            let Some(last) = found.last_mut() else { continue };
            if i.kind != Kind::Intent {
                // Newest first: the versions after it are its history.
                let bytes = (i.kind == Kind::Put).then(|| value(&i.value)).flatten();
                last.committed = Some((i.ts, bytes));
                scan.skip_older();
                continue;
            }
            let Ok(intent) = Intent::decode(&i.value) else {
                return Some(Err(RangeError::Unavailable));
            };
            add_intent(last, &intent);
        }
    }

    /// Those who wait in an interval, with those each one waits for; `None` while a block is being read.
    fn waiting(&self, g: GroupId, (start, end): &Span) -> Option<Result<RowReply, RangeError>> {
        let now_ms = self.cluster_ms();
        let l = self.ranges.get(&g).and_then(|r| r.leader.as_ref());
        let mut found = Vec::new();
        for key in l.iter().flat_map(|l| l.rows.queue.keys_in(start, end)) {
            let current = match newest_versions(&self.lsm, key, ResolveDepth::Newest(2))? {
                Ok(v) => match current(&v) {
                    Ok(c) => c,
                    Err(e) => return Some(Err(e)),
                },
                Err(()) => return Some(Err(RangeError::Unavailable)),
            };
            let kept = l.and_then(|l| l.rows.kept.table().get(key));
            let current = Layers::new(current, kept);
            let leaving = l.iter().flat_map(|l| l.rows.kept.leaving(key));
            let leaving: Vec<Current> = leaving
                .map(|k| Current { intent: Some((k.last, k.intent.clone())), committed: None })
                .collect();
            let held = |txn, mode| {
                let all = std::iter::once(current.all()).chain(&leaving);
                all.flat_map(|c| holders(c, txn, mode)).collect::<Vec<_>>()
            };
            found.extend(l.iter().flat_map(|l| l.rows.queue.waits(key, held, now_ms)));
        }
        let within = |w: &&Waiting| w.key >= *start && (end.is_empty() || w.key < *end);
        found.extend(
            l.iter().flat_map(|l| l.rows.getting.values().flatten().filter(within)).cloned(),
        );
        Some(Ok(RowReply::Waiting(found)))
    }
}

/// Adds what an intent has to a key.
fn add_intent(found: &mut Peeked, intent: &Intent) {
    let Some(rows) = &intent.rows else { return };
    let new = rows.locks.iter().filter(|l| !found.locks.contains(l)).copied();
    found.locks.extend(new.collect::<Vec<_>>());
    if !rows.values.is_empty() {
        let values = rows.values.iter().map(|(order, op)| match op {
            IntentOp::Put { value, .. } => (*order, Some(value.clone())),
            IntentOp::Delete => (*order, None),
        });
        found.writing = Some((intent.txn, values.collect()));
    }
}

/// Where a sequence is, by the log.
fn stored_state(rows: &[Layers]) -> Result<Option<State>, RangeError> {
    match rows.first().and_then(|row| row.logged.committed.as_ref()) {
        None => Ok(None),
        Some((_, bytes)) => sequence::decode(bytes).map(Some).ok_or(RangeError::Unavailable),
    }
}
