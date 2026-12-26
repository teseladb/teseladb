//! The commits of several groups that the groups of this core are ready for (033 FR-022, `spec/tla/JointCommit.tla`).
//!
//! A group that is ready ([`MultiRaftCore::join`]) puts its entry in its log, at the mark of the commit, once all the groups
//! of the commit are. Until then it takes any other entry, whose mark is lower. From then on nothing with a later mark
//! goes before it: [`MultiRaftCore::propose_at`] takes its mark first and looks at these commits afterwards.
//!
//! What the other groups put in the log of the node waits there for the entries of the rest (012 FR-047). So a group that is
//! ready for a commit that is complete has to do its part, and if it cannot the node has to stop
//! ([`MultiRaftCore::must_stop`]): nothing of the commit is on disk then.

use std::sync::Arc;

use teseladb_hlc::Hlc;
use teseladb_raft::Role;
use teseladb_types::{Bytes, GroupId, Nanos};

use super::{Done, MultiRaftCore, OpId, OpKind, usable};
use crate::envelope;
use crate::error::OpError;
use crate::joint::{Joint, Stands};
use crate::log_store::GroupStore;
use crate::state_machine::StateMachine;

/// What the envelope of an entry takes besides its payload.
const ENVELOPE_BYTES: usize = 14;

/// The payload of an entry, given its mark.
pub type JointEntry = Box<dyn FnOnce(Hlc) -> Vec<u8>>;

/// What a group does in a joint commit.
pub struct JointPart {
    /// The commit.
    pub joint: Arc<Joint>,
    /// Its entry; `None` for a group where the commit writes nothing.
    pub entry: Option<JointEntry>,
    /// Until when it waits for the other groups.
    pub until: Nanos,
}

/// A part of a group that is ready.
pub(super) struct Joined {
    pub(super) op: OpId,
    part: JointPart,
}

/// What there is to do in a group for the commits it is ready for.
enum Turn {
    /// Nothing, until something else happens to them.
    Nothing,
    /// The part at this position goes to the log at this mark.
    Enter(usize, Hlc),
    /// The commit of the part at this position was refused.
    LetGo(usize),
    /// A commit is complete and the clock gives no mark for it now. Another core may have taken one for it and not have
    /// said so yet, so nobody knows what goes before it.
    NoMark,
}

impl<S: StateMachine> MultiRaftCore<S> {
    /// Whether this replica is the only one of `g`, and no change of that is on its way.
    pub fn is_only_replica(&self, g: GroupId) -> bool {
        self.groups.get(&g).is_some_and(|grp| {
            let conf = grp.raw.conf();
            conf.voters == [self.cfg.node_id]
                && conf.learners.is_empty()
                && !grp.raw.is_changing_conf()
        })
    }

    /// Whether group `g` can promise that it will do its part of a joint commit, with a payload of `bytes` at most, at a
    /// mark above `floor`: the last mark of the clock, which the one of the commit will be above.
    pub fn may_join(
        &mut self,
        g: GroupId,
        floor: Hlc,
        bytes: usize,
        now: Nanos,
    ) -> Result<Hlc, OpError> {
        self.now = now;
        if !self.clock_rule.in_margin(now) {
            return Err(OpError::Overloaded);
        }
        if bytes.saturating_add(ENVELOPE_BYTES) > self.cfg.raft.max_entry_bytes {
            return Err(OpError::TooLarge);
        }
        let grp = usable(&mut self.groups, g)?;
        let st = grp.raw.status(&GroupStore::new(&self.store, g));
        if st.role != Role::Leader {
            return Err(OpError::NotLeader { hint: st.leader });
        }
        let last = grp.last_mark;
        if self.store.is_failed() || self.store.is_disk_full() {
            return Err(OpError::Unavailable);
        }
        if !self.is_only_replica(g) || self.takes_no_proposals(g) {
            return Err(OpError::NotReady);
        }
        let clock = &self.cfg.clock.0;
        // Faulty variant: as in `propose_at`.
        #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
        clock.update(last);
        clock.update(floor);
        Ok(clock.peek())
    }

    /// Group `g`, which can ([`MultiRaftCore::may_join`]), is ready for a commit. The operation ends with
    /// [`OpError::Refused`] if the commit is refused. If it goes on it gives [`Done::Joined`], and afterwards the
    /// [`Done::Applied`] of its entry if it has one.
    pub fn join(&mut self, g: GroupId, part: JointPart) -> OpId {
        let op = self.new_op(OpKind::Propose { group: g });
        let joint = part.joint.clone();
        self.groups.get_mut(&g).expect("a group that may join").joined.push(Joined { op, part });
        self.joined.insert(g);
        if joint.ready() == Stands::Complete {
            self.decided.push(joint);
        }
        self.step_joined(self.now);
        op
    }

    /// Refuses a commit that a group of this core cannot do its part of, unless it is complete.
    pub fn refuse_joint(&mut self, joint: &Arc<Joint>) {
        if joint.refuse() {
            self.decided.push(joint.clone());
        }
    }

    /// The commits that this core completed or refused since the last call: the other cores of each one have something to
    /// do ([`MultiRaftCore::step_joined`]).
    pub fn take_decided(&mut self) -> Vec<Arc<Joint>> {
        std::mem::take(&mut self.decided)
    }

    /// Whether group `g` is ready for a commit that is not in its log yet.
    pub fn has_joined(&self, g: GroupId) -> bool {
        self.joined.contains(&g)
    }

    /// The time of the last thing this core was told: what says whether a part waited for the others until its time.
    pub fn now(&self) -> Nanos {
        self.now
    }

    /// Goes on with the commits that the groups of this core are ready for: puts in the logs what is complete, and lets go
    /// of those that were refused or waited too long.
    pub fn step_joined(&mut self, now: Nanos) {
        self.now = now;
        if self.joined.is_empty() {
            return;
        }
        let groups: Vec<GroupId> = self.joined.iter().copied().collect();
        for g in groups {
            let waited = self.groups[&g].joined.iter().filter(|p| p.part.until <= now);
            let waited: Vec<Arc<Joint>> = waited.map(|p| p.part.joint.clone()).collect();
            waited.iter().for_each(|joint| self.refuse_joint(joint));
            self.enter_joined(g);
        }
    }

    /// Puts in the log of `g` its parts of the commits that are complete, the one with the lowest mark first, and lets go
    /// of the refused ones: whether it put any, or `None` if one is complete and the clock gives no mark for it now.
    pub(super) fn enter_joined(&mut self, g: GroupId) -> Option<bool> {
        let mut entered = false;
        while self.has_joined(g) {
            match self.joined_turn(g) {
                Turn::Nothing => return Some(entered),
                Turn::NoMark => return None,
                Turn::LetGo(k) => {
                    let op = self.take_joined(g, k).op;
                    self.finish(op, Err(OpError::Refused));
                }
                Turn::Enter(k, at) => {
                    let joined = self.take_joined(g, k);
                    self.enter(g, joined, at);
                    entered = true;
                }
            }
        }
        Some(entered)
    }

    /// Whether `op` is of a commit that its group is ready for and is not in its log.
    pub(super) fn is_joined(&self, op: OpId) -> bool {
        self.joined.iter().any(|g| self.groups[g].joined.iter().any(|p| p.op == op))
    }

    /// The next thing to do. A commit that was not complete when it was looked at may be so when the lowest mark is known,
    /// with one below it, so they are all looked at again until none has a lower one.
    fn joined_turn(&self, g: GroupId) -> Turn {
        let grp = &self.groups[&g];
        let mut first: Option<(Hlc, usize)> = None;
        loop {
            let known = first;
            for (k, p) in grp.joined.iter().enumerate() {
                match p.part.joint.stands() {
                    Stands::Open => {}
                    Stands::Refused => return Turn::LetGo(k),
                    Stands::Complete => {
                        let Some(at) = p.part.joint.mark(&self.cfg.clock.0, self.wall_ms) else {
                            return Turn::NoMark;
                        };
                        if first.is_none_or(|(lowest, _)| at < lowest) {
                            first = Some((at, k));
                        }
                    }
                }
            }
            if first == known {
                return first.map_or(Turn::Nothing, |(at, k)| Turn::Enter(k, at));
            }
        }
    }

    fn take_joined(&mut self, g: GroupId, k: usize) -> Joined {
        let grp = self.groups.get_mut(&g).expect("a group with parts");
        let joined = grp.joined.remove(k);
        if grp.joined.is_empty() {
            self.joined.remove(&g);
        }
        joined
    }

    /// Does the part of `g` in a commit that is complete.
    fn enter(&mut self, g: GroupId, Joined { op, part }: Joined, at: Hlc) {
        let Some(entry) = part.entry else {
            return self.finish(op, Ok(Done::Joined { index: None, at }));
        };
        let grp = self.groups.get_mut(&g).expect("a group with parts");
        let last = grp.last_mark;
        if at <= last {
            return self.cannot_join(g, &format!("its mark {at:?} is not above {last:?}"));
        }
        let data = Bytes::from_vec(envelope::encode(at, &entry(at)));
        let view = GroupStore::new(&self.store, g);
        let id = match grp.raw.propose_promised(data, &view) {
            Ok(id) => id,
            Err(e) => return self.cannot_join(g, &e.to_string()),
        };
        grp.last_mark = at;
        let term = grp.raw.status(&view).hard_state.term;
        grp.proposals.insert(id.0, (term, op));
        grp.parts.push(part.joint.part());
        self.done.push((op, Ok(Done::Joined { index: Some(id.0), at })));
        self.drive(g);
    }

    /// Group `g` can do none of the parts it was ready for: refuses their commits. If one is complete the node has to stop.
    pub(super) fn give_up_joined(&mut self, g: GroupId, parts: Vec<Joined>, why: &str) {
        self.joined.remove(&g);
        for Joined { op, part } in parts {
            self.refuse_joint(&part.joint);
            if part.joint.stands() == Stands::Complete {
                self.cannot_join(g, why);
            }
            self.finish(op, Err(OpError::Refused));
        }
    }

    pub(super) fn cannot_join(&mut self, g: GroupId, why: &str) {
        let say = || format!("range {} cannot do its part of a commit of several: {why}", g.0);
        self.broken.get_or_insert_with(say);
    }

    /// Why the node has to stop, if it has to: a group could not do its part of a commit that was complete, and what the
    /// other groups did of it waits in the log for ever.
    pub fn must_stop(&self) -> Option<&str> {
        self.broken.as_deref()
    }
}
