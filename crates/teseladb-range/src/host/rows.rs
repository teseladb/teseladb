//! The rows of SQL on the leader of a range (033, contract `range-commands-sql.md`): each request takes the latches of
//! its keys, reads their newest versions, and answers or proposes what the rules of [`crate::rows`] give. A write and a
//! lock answer once they are applied, so that a change of leader loses none that was told
//! (`spec/tla/RowLocks.tla`).

use super::txn::{ResolveDepth, newest_versions, stored_record, stored_size};
use super::*;
use std::collections::HashMap;
use teseladb_lsm::Item;
use teseladb_multiraft::ReadMode;

use crate::command::RowsKind;
use crate::intents::{Intent, IntentOp, TxnId, TxnRecord, record_key};
use crate::mutate::live_size_of;
use crate::rows::record::{RecordChange, Refused as RecordRefused, change};
use crate::rows::sequence::{self, Options, State};
use crate::rows::wait_queue::WaitQueue;
use crate::rows::{
    Change, Current, Holder, LockMode, Peeked, Refusal, RowOp, RowReply, Span, holders, lock,
    release, taken_as_free, write,
};

/// How long one that waits sleeps at most before it looks at its row again: whoever goes before it may have gone away
/// without a word.
const SLEEP: Nanos = Nanos::from_millis(250);

/// The numbers of a sequence in the memory of its leader.
struct Numbers {
    options: Options,
    state: State,
    /// How many are left of those the log has as given.
    left: i64,
}

/// What a leader keeps for the rows of SQL. A change of leader loses it: the locks are in the rows, the numbers go on
/// from the log and those who wait ask again.
#[derive(Default)]
pub(crate) struct LeaderRows {
    queue: WaitQueue,
    /// The requests that wait, with their key and when they look again.
    sleeping: HashMap<ReqId, (Vec<u8>, Nanos)>,
    sequences: HashMap<Vec<u8>, Numbers>,
}

impl LeaderRows {
    pub(super) fn asleep(&self, id: ReqId, now: Nanos) -> bool {
        self.sleeping.get(&id).is_some_and(|(_, until)| *until > now)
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

/// What a request does once its keys are read.
enum Next {
    /// Answers what the range holds.
    Answer(RowReply),
    /// Proposes the changes.
    Propose(RowsKind, Vec<Change>, RowReply),
    /// Proposes the numbers of a sequence.
    Reserve(Vec<u8>, State, RowReply),
    /// Waits for its row to change.
    Sleep,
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
        let mut versions = Vec::with_capacity(m.keys.len());
        let mut missing = false;
        for k in &m.keys {
            match newest_versions(&self.lsm, k, ResolveDepth::Newest(2)) {
                Some(Ok(v)) => versions.push(v),
                Some(Err(())) => {
                    self.release(m.g, m.term, latch);
                    self.reply(id, Err(RangeError::Unavailable));
                    return true;
                }
                None => missing = true,
            }
        }
        if missing {
            self.wait_for_blocks(id, m);
            return moved;
        }
        // A split cut the range while the request read its keys (007): the caller retries there.
        if !m.keys.iter().all(|k| self.covers(m.g, k)) {
            self.release(m.g, m.term, latch);
            self.reply(id, Err(RangeError::OutOfRange));
            return true;
        }
        if let RowOp::Record { txn, op } = op {
            return self.change_record(core, id, m, latch, (txn, op, &versions), now);
        }
        match self.evaluate_rows(&m, id, &op, &versions, now) {
            Err(e) => {
                self.release(m.g, m.term, latch);
                self.reply(id, Err(e));
                true
            }
            Ok(Next::Answer(r)) => self.answer_rows(core, id, m, latch, Ok(r), now),
            Ok(Next::Sleep) => {
                self.release(m.g, m.term, latch);
                m.state = MutState::Latch;
                self.reqs.insert(id, Req::Mut(m.into()));
                false
            }
            Ok(Next::Propose(kind, changes, reply)) => {
                let live_delta = live_delta(&changes, &m.keys, &versions);
                // A commit is written at its mark: the entry goes above it.
                let commit = changes.iter().filter_map(|c| c.commit.as_ref().map(|(ts, _)| *ts));
                let above = commit.max().unwrap_or(ZERO);
                let command = Command::Rows { kind, changes, live_delta };
                self.propose_rows(core, id, m, latch, (command, above, reply), now)
            }
            Ok(Next::Reserve(key, state, reply)) => {
                let command = Command::SequenceReserve { key, state: sequence::encode(state) };
                self.propose_rows(core, id, m, latch, (command, ZERO, reply), now)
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
        (command, above, reply): (Command, Hlc, RowReply),
        now: Nanos,
    ) -> bool {
        let stopped = core.state_machine(m.g).is_some_and(StateMachine::halted);
        if self.refuse_moving(id, &m, latch, stopped) {
            return true;
        }
        let floor = self.leader(m.g).map_or(ZERO, |l| l.cache.floor_of(&m.keys)).max(above);
        let build = |ts: Hlc| {
            let reply = match &reply {
                RowReply::Written(_) => RowReply::Written(ts),
                RowReply::Locked(_, held) => RowReply::Locked(ts, held.clone()),
                other => other.clone(),
            };
            Ok((command.clone(), Reply::Rows(Box::new(reply))))
        };
        let outcome = self.propose_entry(core, (m.g, latch), floor, now, build);
        self.proposed_entry(core, id, m, latch, outcome, now)
    }

    /// Answers what the range holds, once the leadership is confirmed, as a read does (005 FR-009).
    fn answer_rows<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut m: Request,
        latch: LatchId,
        reply: Result<RowReply, RangeError>,
        now: Nanos,
    ) -> bool {
        self.release(m.g, m.term, latch);
        let reply = match reply {
            Ok(r) => Reply::Rows(Box::new(r)),
            Err(e) => {
                self.reply(id, Err(e));
                return true;
            }
        };
        match core.read(m.g, ReadMode::Lease, now) {
            Ok(op_id) => {
                m.state = MutState::Answer(Box::new(reply));
                self.ops.insert(op_id, id);
                self.reqs.insert(id, Req::Mut(m.into()));
            }
            Err(e) => self.reply(id, Err(op_error(e))),
        }
        true
    }

    fn leader(&mut self, g: GroupId) -> Option<&mut Leader> {
        self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut())
    }

    /// Wakes those who wait for the rows a request changed.
    pub(super) fn wake_rows(&mut self, m: &MutReq) {
        if !matches!(&m.work, Work::Txn(op) if matches!(**op, TxnOp::Rows(_))) {
            return;
        }
        if let Some(l) = self.leader(m.g) {
            l.rows.sleeping.retain(|_, (key, _)| !m.keys.contains(key));
        }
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

    fn evaluate_rows(
        &mut self,
        m: &Request,
        id: ReqId,
        op: &RowOp,
        versions: &[Vec<Item>],
        now: Nanos,
    ) -> Result<Next, RangeError> {
        let g = m.g;
        let rows = versions.iter().map(|v| current(v)).collect::<Result<Vec<_>, _>>()?;
        match op {
            RowOp::Write { by, writes } => {
                let mut changes = Vec::with_capacity(writes.len());
                for (at, (w, c)) in (0u32..).zip(writes.iter().zip(&rows)) {
                    let held = self.in_the_way(g, &w.key, c, (by.txn, w.mode));
                    if !held.is_empty() && !taken_as_free(w) {
                        return Ok(Next::Answer(RowReply::Refused(at, Refusal::Held(held))));
                    }
                    match write(c, by, w) {
                        Ok(change) => changes.push(change),
                        Err(why) => return Ok(Next::Answer(RowReply::Refused(at, why))),
                    }
                }
                self.leave_queues(g, by.txn, writes.iter().map(|w| &w.key));
                Ok(Next::Propose(RowsKind::Put, changes, RowReply::Written(ZERO)))
            }
            RowOp::Lock { by, mode, keys } => {
                let (mut changes, mut refused, mut had) = (Vec::new(), Vec::new(), Vec::new());
                for (at, (k, c)) in (0u32..).zip(keys.iter().zip(&rows)) {
                    let held = self.in_the_way(g, k, c, (by.txn, *mode));
                    if !held.is_empty() {
                        refused.push((at, held));
                        continue;
                    }
                    match lock(c, by, k, *mode) {
                        Ok(Some(change)) => changes.push(change),
                        Ok(None) => {}
                        Err(held) => {
                            refused.push((at, held));
                            continue;
                        }
                    }
                    had.push(k);
                }
                self.leave_queues(g, by.txn, had.into_iter());
                let reply = RowReply::Locked(ZERO, refused);
                Ok(match changes.is_empty() {
                    true => Next::Answer(reply),
                    false => Next::Propose(RowsKind::Lock, changes, reply),
                })
            }
            RowOp::Release { txn, end, keys } => {
                // One that ended while it waited goes before nobody.
                self.leave_queues(g, *txn, keys.iter());
                let changes: Vec<Change> =
                    keys.iter().zip(&rows).filter_map(|(k, c)| release(c, *txn, end, k)).collect();
                Ok(match changes.is_empty() {
                    true => Next::Answer(RowReply::Released),
                    false => Next::Propose(RowsKind::Release, changes, RowReply::Released),
                })
            }
            RowOp::Wait { txn, key, .. } if op.gives_up() => {
                self.leave_queues(g, *txn, std::iter::once(key));
                Ok(Next::Answer(RowReply::Turn(false)))
            }
            RowOp::Wait { txn, key, mode, for_ms, in_turn } => {
                let current = rows.first().ok_or(RangeError::Unavailable)?;
                let now_ms = self.cluster_ms();
                let waited = now.0.saturating_sub(m.arrived.0) / Nanos::from_millis(1).0;
                let left_ms = for_ms.saturating_sub(waited);
                let Some(l) = self.leader(g) else { return Err(RangeError::Unavailable) };
                l.rows.queue.expire(now_ms);
                l.rows.queue.join(key, (*txn, *mode, *in_turn), now_ms.saturating_add(left_ms));
                l.rows.sleeping.remove(&id);
                if self.in_the_way(g, key, current, (*txn, *mode)).is_empty() {
                    return Ok(Next::Answer(RowReply::Turn(true)));
                }
                if left_ms == 0 {
                    return Ok(Next::Answer(RowReply::Turn(false)));
                }
                let left = Nanos::from_millis(left_ms);
                let until = now + if left.0 < SLEEP.0 { left } else { SLEEP };
                if let Some(l) = self.leader(g) {
                    l.rows.sleeping.insert(id, (key.clone(), until));
                }
                Ok(Next::Sleep)
            }
            RowOp::Next { key, options, cache } => {
                self.next_numbers(g, key, &rows, options, *cache)
            }
            RowOp::Last { key } => {
                let stored = stored_state(&rows)?;
                let known = self.leader(g).and_then(|l| l.rows.sequences.get(key));
                Ok(Next::Answer(match known {
                    Some(n) => RowReply::At(Some(n.state), n.left),
                    None => RowReply::At(stored, 0),
                }))
            }
            RowOp::Ahead { key, first, second } => {
                if let Some(l) = self.leader(g)
                    && l.rows.queue.put_before(key, *first, *second)
                {
                    l.rows.sleeping.retain(|_, (k, _)| k != key);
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

    fn leave_queues<'k>(
        &mut self,
        g: GroupId,
        txn: TxnId,
        keys: impl Iterator<Item = &'k Vec<u8>>,
    ) {
        if let Some(l) = self.leader(g).filter(|l| !l.rows.queue.is_empty()) {
            for key in keys {
                // Those behind it look again.
                if l.rows.queue.leave(key, txn) {
                    l.rows.sleeping.retain(|_, (k, _)| k != key);
                }
            }
        }
    }

    /// Numbers of a sequence, from memory while the log has them as given.
    fn next_numbers(
        &mut self,
        g: GroupId,
        key: &[u8],
        rows: &[Current],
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
            if wait != ReadWait::Free {
                m.state = MutState::Latch;
                self.reqs.insert(id, Req::Mut(m.into()));
                return moved;
            }
        }
        let mut meets: Vec<Holder> = Vec::new();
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
        match core.read(m.g, ReadMode::Lease, now) {
            Ok(op_id) => {
                m.state = MutState::Answer(Box::new(Reply::Rows(Box::new(reply))));
                self.ops.insert(op_id, id);
                self.reqs.insert(id, Req::Mut(m.into()));
            }
            Err(e) => self.reply(id, Err(op_error(e))),
        }
        true
    }

    /// Whether an interval that ends at `end` does not go past the range.
    fn ends_inside(&self, g: GroupId, end: &[u8]) -> bool {
        self.ranges
            .get(&g)
            .is_some_and(|r| r.end.is_empty() || (!end.is_empty() && end <= r.end.as_slice()))
    }

    /// The keys of an interval as they are; `None` while a block is being read.
    fn peek(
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
            let rows = intent.rows.unwrap_or_default();
            last.locks = rows.locks;
            if !rows.values.is_empty() {
                let values = rows.values.into_iter().map(|(order, op)| match op {
                    IntentOp::Put { value, .. } => (order, Some(value)),
                    IntentOp::Delete => (order, None),
                });
                last.writing = Some((intent.txn, values.collect()));
            }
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
            let held = |txn, mode| holders(&current, txn, mode);
            found.extend(l.iter().flat_map(|l| l.rows.queue.waits(key, held, now_ms)));
        }
        Some(Ok(RowReply::Waiting(found)))
    }
}

/// Where a sequence is, by the log.
fn stored_state(rows: &[Current]) -> Result<Option<State>, RangeError> {
    match rows.first().and_then(|c| c.committed.as_ref()) {
        None => Ok(None),
        Some((_, bytes)) => sequence::decode(bytes).map(Some).ok_or(RangeError::Unavailable),
    }
}
