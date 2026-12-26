//! The clock of a core (005 FR-006, FR-007): the wall clock its driver reads and what the rule says of it, what it hears of
//! the other nodes' clocks and tells them in its pings, and what it does while its own is out of margin.

use teseladb_hlc::{ClockBounds, ClockReasons};

use super::*;

/// A ping asks for an answer when the other core has told nothing of this clock for so long: two of its own pings.
const ASK_AFTER: Nanos = Nanos(2 * PING_EVERY.0);
/// The turns of the clock rule that a core keeps while nobody takes them: the oldest go first.
const CLOCK_TURNS_KEPT: usize = 64;

/// The clock rule put a core aside, or let it lead again ([`MultiRaftCore::take_clock_turns`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockTurn {
    /// The core's wall clock then (Unix ms).
    pub at_ms: u64,
    /// It may lead and assign marks again.
    pub in_margin: bool,
    /// What the rule saw.
    pub reasons: ClockReasons,
    /// The groups it led, which it handed to another voter.
    pub handed: Vec<GroupId>,
}

impl<S: StateMachine> MultiRaftCore<S> {
    /// The mark of a read served now (005 FR-006, FR-009): from the wall clock the clock rule
    /// checked at the last tick; `None` while the clock is out of margin or the mark has to wait.
    pub fn read_mark(&self, now: Nanos) -> Option<Hlc> {
        if !self.clock_serves(now) {
            return None;
        }
        match self.cfg.clock.0.now(self.wall_ms) {
            Next::Mark(ts) => Some(ts),
            Next::WaitUntil(_) | Next::AboveBound => None,
        }
    }

    /// Whether this node's clock reached mark `at` while it may give out marks (005 FR-006,
    /// FR-032): in margin, vouched for when there are other voters, and with the bound on disk
    /// above it, as [`MultiRaftCore::read_mark`] requires of the mark of a read served now. A read
    /// at `at` is then at or below that mark. The round that confirms its leadership leaves
    /// after this, so its frames carry a clock at or above `at` to the voters, which hand it to
    /// whoever leads next: that leader's read cache starts above its own clock, and so above
    /// `at` (`ReadAt` of `spec/tla/HlcLease.tla`). A node that restarts starts its clock above
    /// the bound. It takes no mark from the clock.
    pub fn clock_reached(&self, at: Hlc, now: Nanos) -> bool {
        let clock = &self.cfg.clock.0;
        clock.reached(at) && clock.covered() && self.clock_serves(now)
    }

    /// Whether this core's clock may give marks at monotonic time `at`, which is the same for every group: it looks at all
    /// of them, so whoever asks for many groups asks this once. With other voters another clock has to vouch for it (005
    /// FR-006), as a read's mark goes into the clock like a write's.
    pub fn clock_serves(&self, at: Nanos) -> bool {
        self.clock_rule.in_margin(at) && (!self.has_other_voters() || self.clock_rule.vouched(at))
    }

    fn has_other_voters(&self) -> bool {
        self.groups.values().any(|g| g.raw.conf().voters.len() > 1)
    }

    /// The clock part of a tick (H-044): the time and the wall clock read now, checked for a jump
    /// (005 FR-007), the HLC raised to the highest time read in margin and the lease's clock. A
    /// core that wakes from rest runs it before its work instead of a whole tick, so that every
    /// mark still comes from a wall clock read and checked in that instant, and the groups' duties
    /// wait for the next tick.
    pub fn on_wake(&mut self, now: Nanos, wall_ms: u64) {
        self.read_clock(now, wall_ms);
        self.say_clock(now);
        self.apply_clock_rule(now);
        self.keep_lease_clock();
    }

    /// The wall clock read at the start of a turn with work (005 FR-032): what the turn stamps,
    /// and what it compares the marks of its reads with, comes from this reading and not from
    /// the last tick's, up to a tick old. The marks of a node come from an HLC that its other
    /// threads move with the wall clock they read; a read at one of them waited here for the
    /// core's next tick. The rule checks the reading as a tick does, so a jump is seen at once
    /// (FR-007); the groups follow a verdict that changed, and the rest of their duties and the
    /// lease's clock wait for the tick.
    pub fn on_clock(&mut self, now: Nanos, wall_ms: u64) {
        // The log store counts the waits of its batches from its own clock (012 FR-015):
        // without the turn's reading it kept that of its last poll, a turn earlier.
        self.store.on_tick(now);
        self.read_clock(now, wall_ms);
        if self.clock_rule.in_margin(now) == self.aside {
            self.say_clock(now);
            self.apply_clock_rule(now);
        }
    }

    fn read_clock(&mut self, now: Nanos, wall_ms: u64) {
        self.now = now;
        self.take_report();
        self.wall_ms = self.clock_rule.tick(now, wall_ms);
        // The HLC is not below the highest time the node read while in margin (005 FR-005,
        // FR-006), so the bound on disk covers that time across a restart: a node whose wall
        // clock went back waits to pass it also after a restart.
        self.cfg.clock.0.update(Hlc { physical: self.clock_rule.peak_ms(), logical: 0 });
    }

    /// Leaves what the rule says of the wall clock where the node's other threads find it (005 FR-006).
    fn say_clock(&self, now: Nanos) {
        let says = self.clock_rule.says(now, self.has_other_voters());
        self.cfg.clock.0.say(self.cfg.core, says, now, self.wall_ms);
    }

    /// The node's clock.
    pub fn node_clock(&self) -> &crate::NodeClock {
        &self.cfg.clock
    }

    /// Group 0's `ClockReport` (005 FR-006): this node's offset from the median of the voters.
    /// Out of margin, the node hands over its leaderships at once. One core hears it, and the
    /// others take it from the node's clock at their next turn: they read the same wall clock.
    pub fn on_clock_report(&mut self, offset_ms: i64, now: Nanos) {
        self.cfg.clock.0.set_report(offset_ms, now);
        self.take_report();
        self.say_clock(now);
        self.apply_clock_rule(now);
    }

    fn take_report(&mut self) {
        if let Some((offset_ms, at)) = self.cfg.clock.0.report() {
            self.clock_rule.report(offset_ms, at);
        }
    }

    /// The clock rule (005 FR-006): out of margin, no group of this node campaigns and the
    /// leadership of each one it leads goes to another voter, a different one on each attempt in
    /// case that voter may not lead either.
    fn apply_clock_rule(&mut self, now: Nanos) {
        let ok = self.clock_rule.in_margin(now);
        let me = self.cfg.node_id;
        let mut handed = Vec::new();
        let ids: Vec<GroupId> = self.groups.keys().copied().collect();
        for g in ids {
            let grp = self.groups.get_mut(&g).expect("listed");
            // A replica that waits for a snapshot lacks the data of its log's start (a range
            // born on a node that did not apply its parent's cut): leading, it would serve what
            // an older life of the range left on its disk. It still votes and follows.
            grp.raw.set_may_lead(ok && !grp.sm.needs_snapshot());
            let view = GroupStore::new(&self.store, g);
            if ok || grp.stopped || grp.raw.status(&view).role != Role::Leader {
                continue;
            }
            let others: Vec<NodeId> =
                grp.raw.conf().voters.iter().copied().filter(|&v| v != me).collect();
            if others.is_empty() {
                continue;
            }
            self.aside_turn = self.aside_turn.wrapping_add(1);
            grp.raw.transfer_leader(others[self.aside_turn % others.len()], &view);
            handed.push(g);
            self.drive(g);
        }
        if self.aside != ok {
            return;
        }
        self.aside = !ok;
        if self.clock_turns.len() == CLOCK_TURNS_KEPT {
            self.clock_turns.pop_front();
        }
        let reasons = self.clock_rule.reasons(now);
        let turn = ClockTurn { at_ms: self.wall_ms, in_margin: ok, reasons, handed };
        self.clock_turns.push_back(turn);
    }

    /// When the clock rule put this core aside and when it let it lead again, since the last call, with why: the node's log
    /// says it.
    pub fn take_clock_turns(&mut self) -> Vec<ClockTurn> {
        self.clock_turns.drain(..).collect()
    }

    /// This node's clock minus the median clock of the voters it heard in the last second, if it
    /// heard any (005 FR-006, FR-022).
    pub fn clock_offset(&self, now: Nanos) -> Option<i64> {
        self.clock_rule.offset(now)
    }

    /// This node's clock minus that of each node this core heard in the last second: Group 0's leader makes its reports
    /// with them (005 FR-006).
    pub fn clocks_heard(&self, now: Nanos) -> Vec<(NodeId, ClockBounds)> {
        self.clock_rule.heard(now)
    }

    /// The HLC of a forwarded request or answer moves this node's clock past it (005 FR-003): the
    /// request runs, or the answer is read, above every mark its sender gave out.
    pub(super) fn receive_clock(&mut self, hlc: Option<Hlc>) {
        // Faulty variant `hlc_regress_restart`: the clock takes no mark it receives.
        #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
        if let Some(h) = hlc {
            self.cfg.clock.0.hear(h);
        }
        #[cfg(teseladb_bug = "hlc_regress_restart")]
        let _ = hlc;
    }

    /// The clocks of a frame from `from`: its HLC moves this node's clock past it (005 FR-003);
    /// its wall clock is a sample for the clock rule (FR-006), whose median is that of the voters
    /// of this core's groups.
    pub(super) fn observe_clock(&mut self, from: NodeId, wall_ms: u64, hlc: Hlc, now: Nanos) {
        // Faulty variant `hlc_regress_restart`: the clock takes no mark it receives, from an
        // entry or from a frame.
        #[cfg(not(teseladb_bug = "hlc_regress_restart"))]
        self.cfg.clock.0.hear(hlc);
        #[cfg(teseladb_bug = "hlc_regress_restart")]
        let _ = hlc;
        let votes = self.groups.values().any(|g| g.raw.conf().voters.contains(&from));
        self.clock_rule.observe(from, votes, wall_ms, self.wall_ms, now);
        // Its flight (012 FR-015); a clock of 0 is not known yet and says nothing.
        if wall_ms != 0 && self.wall_ms != 0 {
            let flight_ms = self.wall_ms.saturating_sub(wall_ms);
            teseladb_stages::record(
                teseladb_stages::Stage::PeerFrameFlight,
                flight_ms.saturating_mul(1_000_000),
            );
        }
    }

    /// Pings `to`: that this core is alive, its clocks and the least sample it has of the other's, which is what the other
    /// one lacks to know how far ahead its own is at least. It asks for an answer if the other has not told it the same: a
    /// core that has just met it, or one whose number has no range in common with this one, as while a range changes core.
    pub(super) fn ping(&mut self, to: NodeId, now: Nanos) {
        let told = self.clock_rule.told_at(to);
        self.push_ping(to, told.is_none_or(|at| at + ASK_AFTER <= now), now);
    }

    fn push_ping(&mut self, to: NodeId, asks: bool, now: Nanos) {
        let (hlc, seen_ms) = (self.cfg.clock.0.peek(), self.clock_rule.seen(to, now));
        self.frames.push((to, PeerFrame::Ping { wall_ms: self.wall_ms, hlc, seen_ms, asks }));
    }

    /// What `from` told in a ping. An answer asks for nothing: two nodes whose clocks have just jumped keep nothing of what
    /// they tell each other, and would go on asking.
    pub(super) fn hear_ping(&mut self, from: NodeId, seen_ms: Option<i64>, asks: bool, now: Nanos) {
        if let Some(seen_ms) = seen_ms {
            self.clock_rule.told(from, seen_ms, now);
        }
        if asks {
            self.push_ping(from, false, now);
        }
    }

    /// This core has something for `peer`. If it was not pinging it, it does so now, so that the other's answer vouches for
    /// this clock before a range that has just come here takes its first write; and the peer's silence counts from now,
    /// because nobody told it to speak before (a range that came back to a core found its live peers silent at once).
    pub(super) fn meet(&mut self, peer: NodeId, now: Nanos) {
        if !self.peers_last.insert(peer) {
            return;
        }
        let at = self.heard.entry(peer).or_insert(now);
        *at = (*at).max(now);
        self.ping(peer, now);
    }
}
