//! A leader that hands its group to another voter tells it how far the group was read (005 FR-005, FR-042).
//!
//! From the moment it tells that voter to stand (`TimeoutNow`) it registers no read, none is served with its lease, and
//! the threads that read the group without the core are told to stop. If the hand-over does not end it steps down. So the
//! highest mark it had read at until then is the highest of its whole term, and it goes in the message. The voter that
//! wins the very next term starts its read cache right above it: nobody else led in between. One that wins any other
//! term does not know who read, and takes the margin (`Take` and `Acquire` of `spec/tla/HlcLease.tla`).

use teseladb_hlc::Hlc;
use teseladb_raft::{Message, MessageType};
use teseladb_types::GroupId;

use super::MultiRaftCore;
use crate::state_machine::StateMachine;

/// Stops the reads of a group that other threads serve without its core, and then says the highest millisecond they read
/// at (0 if none).
pub type StopReads = Box<dyn Fn() -> u64>;

/// How far a leader that gave way in `term` says its group was read.
#[derive(Clone, Copy, Debug)]
pub(super) struct Told {
    term: u64,
    read_ms: u64,
}

impl<S: StateMachine> MultiRaftCore<S> {
    /// What stops the reads of group `g` that other threads of this node serve, run when its leader here gives way.
    pub fn on_giving_way(&mut self, g: GroupId, stop: StopReads) {
        if let Some(grp) = self.groups.get_mut(&g) {
            grp.stop_reads = Some(stop);
        }
    }

    /// Whether this replica leads `g` and told another voter to take its place: a read whose leadership was confirmed
    /// before may not take its mark any more.
    pub fn gave_way(&self, g: GroupId) -> bool {
        self.groups.get(&g).is_some_and(|grp| grp.raw.gave_way())
    }

    /// Writes in each `TimeoutNow` of `messages`, which leave now, how far `g` was read. Nothing (0) for a group without a
    /// read cache.
    pub(super) fn tell_how_far(&self, g: GroupId, messages: &mut [Message]) {
        for m in messages.iter_mut().filter(|m| m.ty == MessageType::TimeoutNow) {
            let grp = &self.groups[&g];
            if grp.sm.read_cache_margin_ms().is_none() {
                continue;
            }
            // First they stop, and then it is looked at how far they went. This core's own marks are in its clock.
            let outside = grp.stop_reads.as_ref().map_or(0, |stop| stop());
            m.ctx = self.cfg.clock.0.peek().physical.max(outside);
        }
    }

    /// Keeps what a `TimeoutNow` says for the term it makes this replica stand for.
    pub(super) fn hear_how_far(&mut self, g: GroupId, m: &Message) {
        if m.ty == MessageType::TimeoutNow
            && let Some(grp) = self.groups.get_mut(&g)
        {
            grp.told = (m.ctx != 0).then_some(Told { term: m.term, read_ms: m.ctx });
        }
    }
}

/// The clock above which a replica that won `term` starts its read cache, with its own at `own`, if the leader of the term
/// before told it how far it read.
pub(super) fn above_what_was_told(told: Option<Told>, term: u64, own: Hlc) -> Option<Hlc> {
    let told = told.filter(|t| t.term + 1 == term)?;
    Some(Hlc { physical: own.physical.max(told.read_ms), logical: 0 })
}
