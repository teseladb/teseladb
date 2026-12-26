//! The part of a range in the commit of a transaction over several ranges of its node (033 FR-022, contract
//! `range-commands-sql.md`, `spec/tla/JointCommit.tla`).
//!
//! The leader takes the latches of the keys without waiting for any, checks what a commit in one entry checks and says
//! that it is ready ([`MultiRaftCore::join`]). Until every range is, any of them may refuse, and the transaction commits by
//! its record. After that none may: each one puts its entry in its log at the mark of the commit. The request of a part is
//! answered `Committed(None)` when the commit was refused, here or in another range, and with the mark of the commit once
//! its entry is applied.

use std::sync::Arc;

use teseladb_lsm::Item;
use teseladb_multiraft::{Joint, JointEntry, JointPart, Stands};

use super::rows::committed_at;
use super::*;
use crate::intents::TxnId;
use crate::rows::{Left, RowOp, RowReply, Undone};

/// How long a part that is ready waits for the other ranges before it refuses the commit. It is less than what a leader
/// keeps something in its memory for (`KEPT_MS`): what the part had is still there for the commit that the transaction
/// makes next.
pub const JOINT_WAIT: Nanos = Nanos::from_millis(500);

/// What a range is asked to do of a commit of several.
#[derive(Clone, Debug)]
pub struct JoinReq {
    /// Range.
    pub g: GroupId,
    /// The transaction.
    pub txn: TxnId,
    /// All that it left in the range.
    pub left: Vec<Left>,
    /// The orders it undid.
    pub undone: Undone,
    /// No mark below this one.
    pub floor: Hlc,
    /// The commit, which every range of the transaction has.
    pub joint: Arc<Joint>,
    /// Whether it wrote something in the range: where it only locked rows, the range puts nothing in its log.
    pub writes: bool,
    /// Write concern.
    pub wc: WriteConcern,
}

/// Why a range refused its part of a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinRefusal {
    /// Another request has the latch of one of its keys.
    Latched,
    /// Not all that the transaction left is in the memory of the leader.
    Lost,
    /// The range changes hands or bounds, or this replica does not lead it.
    Leaving,
    /// The node is not the only replica of the range.
    Replicas,
    /// Its clock gives no marks.
    Clock,
    /// Its entry does not fit in a proposal.
    TooLarge,
    /// The time of its request ended while it read its keys.
    Late,
    /// The other ranges were not ready in time.
    Waited,
    /// Another range refused.
    Elsewhere,
    /// The range could not read its keys or write in its log.
    Unavailable,
}

impl JoinRefusal {
    /// Every one of them, for whoever counts them.
    pub const ALL: [JoinRefusal; 10] = [
        JoinRefusal::Latched,
        JoinRefusal::Lost,
        JoinRefusal::Leaving,
        JoinRefusal::Replicas,
        JoinRefusal::Clock,
        JoinRefusal::TooLarge,
        JoinRefusal::Late,
        JoinRefusal::Waited,
        JoinRefusal::Elsewhere,
        JoinRefusal::Unavailable,
    ];

    /// Its name in `/metrics`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            JoinRefusal::Latched => "latched",
            JoinRefusal::Lost => "lost",
            JoinRefusal::Leaving => "leaving",
            JoinRefusal::Replicas => "replicas",
            JoinRefusal::Clock => "clock",
            JoinRefusal::TooLarge => "too_large",
            JoinRefusal::Late => "late",
            JoinRefusal::Waited => "waited",
            JoinRefusal::Elsewhere => "elsewhere",
            JoinRefusal::Unavailable => "unavailable",
        }
    }

    /// Why the core does not let a range promise its part.
    fn of(e: OpError) -> JoinRefusal {
        match e {
            OpError::NotLeader { .. } | OpError::GroupNotFound => JoinRefusal::Leaving,
            OpError::NotReady | OpError::Busy | OpError::ConfChangePending => JoinRefusal::Replicas,
            OpError::Overloaded => JoinRefusal::Clock,
            OpError::TooLarge => JoinRefusal::TooLarge,
            OpError::Refused => JoinRefusal::Elsewhere,
            _ => JoinRefusal::Unavailable,
        }
    }
}

/// A part that a leader was asked for and has not answered.
struct Part {
    joint: Arc<Joint>,
    txn: TxnId,
    writes: bool,
    /// Until when it waits for the other ranges: `None` while it is not ready.
    until: Option<Nanos>,
    /// Its entry is in the log of the range.
    entered: bool,
}

/// The parts of commits of several ranges of the leaders of a core.
#[derive(Default)]
pub(super) struct Parts {
    asked: BTreeMap<ReqId, Part>,
    /// The commits of the requests that ended before their range was ready: nobody refused them yet.
    unrefused: Vec<Arc<Joint>>,
    /// Why each part that was refused was.
    refused: Vec<(ReqId, JoinRefusal)>,
}

impl Parts {
    /// A request was answered. If it was of a part that never got ready, its commit is refused: the other ranges would
    /// wait for it otherwise.
    pub(super) fn answered(&mut self, id: ReqId) {
        if let Some(part) = self.asked.remove(&id).filter(|part| part.until.is_none()) {
            self.unrefused.push(part.joint);
        }
    }
}

impl RangeHost {
    /// Asks the leader of a range for its part of a commit of several ranges. The request is answered at once when the
    /// range refuses; otherwise once the commit ended in every range, as a commit in one entry is.
    pub fn join<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        req: JoinReq,
        deadline: Option<u64>,
        (now, wall_ms): (Nanos, u64),
    ) -> ReqId {
        self.wall_ms = wall_ms;
        self.now = now;
        let JoinReq { g, txn, left, undone, floor, joint, writes, wc } = req;
        let id = self.new_id();
        let op = RowOp::Commit { txn, left, undone, floor };
        let keys = op.keys();
        // Another range refused already: this one takes no latch for it.
        let refused = joint.stands() == Stands::Refused;
        self.joints.asked.insert(id, Part { joint, txn, writes, until: None, entered: false });
        let latched = match refused {
            true => Err(JoinRefusal::Elsewhere),
            false => self.latch_at_once(core, (g, &keys, wc), now),
        };
        match latched {
            Err(why) => self.refuse_part(core, id, why),
            Ok((latch, term, ack)) => {
                // All that the transaction did in the range, as one operation of its load (007 FR-006).
                self.count_load(g, span_of(&keys), now);
                let work = Work::Txn(Box::new(TxnOp::Rows(Box::new(op))));
                let req = MutReq {
                    g,
                    term,
                    keys,
                    work,
                    dedup: None,
                    ack,
                    state: MutState::Read(latch),
                    waited: false,
                    settled: false,
                    deadline,
                    read: Partial::Nothing,
                    read_due: 0,
                    read_waits: 0,
                    arrived: now,
                    asleep_until: Nanos::ZERO,
                    admitted: true,
                };
                self.reqs.insert(id, Req::Mut(req));
                self.step(core, id, now);
            }
        }
        self.settle_joints(core);
        id
    }

    /// Takes the latches of the keys of a part, if nothing is in its way now: a part waits for nobody.
    fn latch_at_once<S: StateMachine + RangeState>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (g, keys, wc): (GroupId, &[Vec<u8>], WriteConcern),
        now: Nanos,
    ) -> Result<(LatchId, u64, AckWhen), JoinRefusal> {
        // The bounds the state machine applied: a cut may have taken its keys.
        self.follow_bounds(core);
        if keys.is_empty() || !keys.iter().all(|k| self.covers(g, k)) {
            return Err(JoinRefusal::Leaving);
        }
        let replicas = core.conf(g).map_or(1, |c| c.voters.len() + c.learners.len());
        let Ok(ack) = ack_when(wc, replicas) else { return Err(JoinRefusal::Replicas) };
        if self.lsm.borrow().pressure() == Pressure::Reject {
            return Err(JoinRefusal::Unavailable);
        }
        self.refresh(core, g);
        if self.leaves(core, g, now) {
            return Err(JoinRefusal::Leaving);
        }
        let Some(l) = self.ranges.get_mut(&g).and_then(|r| r.leader.as_mut()) else {
            return Err(JoinRefusal::Leaving);
        };
        if !l.caught_up(core, g) {
            return Err(JoinRefusal::Leaving);
        }
        match l.latches.acquire(keys) {
            Ok(latch) => Ok((latch, l.term, ack)),
            Err(_) => Err(JoinRefusal::Latched),
        }
    }

    /// Whether a request is of a part of a commit of several ranges.
    pub(super) fn is_part(&self, id: ReqId) -> bool {
        self.joints.asked.contains_key(&id)
    }

    /// The part of a request that holds its latch and has read its keys says that it is ready, or refuses.
    pub(super) fn join_rows<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        mut m: MutReq<Box<TxnOp>>,
        latch: LatchId,
        versions: &[Vec<Item>],
        now: Nanos,
    ) -> bool {
        match self.get_ready(core, (id, &m, latch), versions, now) {
            Ok((op, mark)) => {
                let reply = Reply::Rows(Box::new(RowReply::Committed(Some(mark))));
                // Its entry has no index until the commit is complete: nothing that looks at the log finds it there.
                let p = Proposal {
                    latch,
                    ts: mark,
                    change: Vec::new(),
                    result: Vec::new(),
                    term: m.term,
                    index: u64::MAX,
                    replied: false,
                    applied: false,
                    proposed_at: self.now,
                    reply: Some(Box::new(reply)),
                };
                m.state = MutState::Proposed(p);
                self.ops.insert(op, id);
                self.reqs.insert(id, Req::Mut(m.into()));
            }
            Err(why) => {
                self.release(m.g, m.term, latch);
                self.refuse_part(core, id, why);
            }
        }
        true
    }

    /// Checks what the contract asks of a part and promises it to the core: its operation there and the mark of its
    /// latches, the last one the clock gave. The mark of the commit is a later one.
    fn get_ready<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (id, m, latch): (ReqId, &MutReq<Box<TxnOp>>, LatchId),
        versions: &[Vec<Item>],
        now: Nanos,
    ) -> Result<(OpId, Hlc), JoinRefusal> {
        let part = self.joints.asked.get(&id).expect("the part of the request");
        let (joint, writes) = (Arc::clone(&part.joint), part.writes);
        if joint.stands() == Stands::Refused {
            return Err(JoinRefusal::Elsewhere);
        }
        // It read its keys for too long.
        if m.deadline.is_some_and(|d| self.cluster_ms() > d) {
            return Err(JoinRefusal::Late);
        }
        let stopped = core.state_machine(m.g).is_some_and(StateMachine::halted);
        if stopped || self.is_moving(m.g) || self.leaves(core, m.g, now) {
            return Err(JoinRefusal::Leaving);
        }
        let entry = self.part_entry(m, versions).map_err(|_| JoinRefusal::Unavailable)?;
        let (command, above) = entry.ok_or(JoinRefusal::Lost)?;
        // Who made the commit counted an entry for each range where the transaction wrote: one that has values to write
        // where it counted none would lose them.
        let has_values = matches!(&command, Command::Rows { changes, .. } if !changes.is_empty());
        if has_values && !writes {
            return Err(JoinRefusal::Unavailable);
        }
        let bytes = if writes { command.encode().len() } else { 0 };
        let l = self.ranges.get_mut(&m.g).and_then(|r| r.leader.as_mut()).expect("latched");
        let floor = l.cache.floor_of(&m.keys).max(above);
        // Counted before it takes its mark, as an entry that is proposed: the views published before lack it (005 FR-044).
        l.txn_proposed.fetch_add(1, Ordering::SeqCst);
        let mark = core.may_join(m.g, floor, bytes, now).map_err(JoinRefusal::of)?;
        l.latches.set_mark(latch, mark);
        l.rows.ready(latch, mark);
        let entry =
            writes.then(|| Box::new(move |at| committed_at(command, at).encode()) as JointEntry);
        let until = now + JOINT_WAIT;
        if let Some(part) = self.joints.asked.get_mut(&id) {
            part.until = Some(until);
        }
        Ok((core.join(m.g, JointPart { joint, entry, until }), mark))
    }

    /// Refuses the commit of a part, which is not ready, and answers its request.
    fn refuse_part<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        id: ReqId,
        why: JoinRefusal,
    ) {
        if let Some(part) = self.joints.asked.remove(&id) {
            core.refuse_joint(&part.joint);
        }
        self.joints.refused.push((id, why));
        self.reply(id, Ok(Reply::Rows(Box::new(RowReply::Committed(None)))));
    }

    /// Refuses the commits of the requests that ended before their range was ready.
    pub(super) fn settle_joints<S: StateMachine>(&mut self, core: &mut MultiRaftCore<S>) {
        for joint in std::mem::take(&mut self.joints.unrefused) {
            core.refuse_joint(&joint);
        }
    }

    /// The parts that were refused since the last call, by their request, with why.
    pub fn take_joint_refusals(&mut self) -> Vec<(ReqId, JoinRefusal)> {
        std::mem::take(&mut self.joints.refused)
    }

    /// A result of the core for the operation of a part that is ready: whether it was all there was to do with it. Once
    /// its entry is in the log, what comes next is of an entry like any other.
    pub(super) fn part_done<S: StateMachine + RangeState, O>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        op: OpId,
        r: &Result<Done<O>, OpError>,
    ) -> bool {
        let Some(&id) = self.ops.get(&op) else { return false };
        let Some(part) = self.joints.asked.get_mut(&id) else { return false };
        if part.entered {
            self.joints.asked.remove(&id);
            return false;
        }
        let txn = part.txn;
        match r {
            Ok(Done::Joined { index: Some(index), at }) => {
                part.entered = true;
                self.entered(id, txn, (*index, *at));
                self.step(core, id, self.now);
            }
            Ok(Done::Joined { index: None, at }) => {
                self.joints.asked.remove(&id);
                self.ops.remove(&op);
                self.entered(id, txn, (0, *at));
                let Some(Req::Mut(m)) = self.reqs.remove(&id) else {
                    unreachable!("the request of a part waits for it")
                };
                // The commit is complete and it has nothing to write: its latches go as those of an applied entry.
                self.mutation_done(core, id, m, Ok(None));
            }
            Ok(_) => return false,
            Err(e) => {
                // By the clock of the core, which is the one that let go of it: that of the host is of its last step.
                let waited = part.until.is_some_and(|until| core.now() >= until);
                let complete = part.joint.stands() == Stands::Complete;
                self.not_entered(core, (op, id), (*e, waited, complete));
            }
        }
        true
    }

    /// The part of a request that was ready will not go to the log: its latches go, and it is answered that the commit
    /// was refused. If every range was ready the node stops instead, and nobody knows of the commit until it comes back.
    fn not_entered<S: StateMachine>(
        &mut self,
        core: &mut MultiRaftCore<S>,
        (op, id): (OpId, ReqId),
        (e, waited, complete): (OpError, bool, bool),
    ) {
        self.ops.remove(&op);
        let Some(Req::Mut(mut m)) = self.reqs.remove(&id) else {
            unreachable!("the request of a part waits for it")
        };
        let latch = m.state.proposal().latch;
        self.release(m.g, m.term, latch);
        match (complete, e) {
            (true, _) => self.reply(id, Err(RangeError::Unavailable)),
            (false, OpError::Refused) if waited => self.refuse_part(core, id, JoinRefusal::Waited),
            (false, e) => self.refuse_part(core, id, JoinRefusal::of(e)),
        }
    }

    /// The entry of a part is in the log of its range at the mark of the commit: what its transaction had in the memory of
    /// the leader goes with it, and its request answers that mark.
    fn entered(&mut self, id: ReqId, txn: TxnId, (index, at): (u64, Hlc)) {
        let Some(Req::Mut(m)) = self.reqs.get_mut(&id) else { return };
        let p = m.state.proposal();
        (p.index, p.ts) = (index, at);
        p.reply = Some(Box::new(Reply::Rows(Box::new(RowReply::Committed(Some(at))))));
        let (g, latch, keys) = (m.g, p.latch, m.keys.clone());
        self.take_kept(g, &keys, txn, latch);
    }
}
