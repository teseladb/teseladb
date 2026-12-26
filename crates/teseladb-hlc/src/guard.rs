//! The clock rule a node applies to itself (005 FR-006, D-004): it compares its wall clock with its peers' through the
//! frames they send each other, and with its own monotonic clock, and takes Group 0's `ClockReport`s. Shown more than
//! [`MAX_CLOCK_OFFSET_MS`] from the median of the voters by what it heard in the last second, by a report or by a jump
//! against the monotonic clock, it stops leading and assigning marks at once.
//!
//! Only what is shown counts. A frame says how far a clock is ahead at most, because it carries the time it took on the
//! way: a machine with too much to do reads frames seconds late, and none of them is a clock that is wrong. The other
//! bound is what the peer sees of this node's frames, which its pings tell.

use std::collections::{BTreeMap, VecDeque};

use crate::Says;
use teseladb_types::{Nanos, NodeId};

/// Largest offset from the median of the other clocks with which a node may lead a range.
pub const MAX_CLOCK_OFFSET_MS: i64 = 125;
/// How long what a peer's frames say of a clock counts, and how long a jump keeps a node aside.
pub const PEER_WINDOW: Nanos = Nanos::from_secs(1);

/// Whether a node with that offset may lead ranges.
pub fn may_lead(offset_ms: i64) -> bool {
    offset_ms.abs() <= MAX_CLOCK_OFFSET_MS
}

/// Whether what was heard at `at` still counts at `now`.
fn counts(at: Nanos, now: Nanos) -> bool {
    now.0.saturating_sub(at.0) <= PEER_WINDOW.0
}

/// What a clock minus another one can be, in milliseconds.
///
/// A frame that comes from the other node gives the most: the time it was read at minus the time it was sent at is the
/// difference plus what it took to come, which is never negative. A frame that goes to it gives the least in the same way.
/// So a delay, however long, opens the bounds and never takes them past the difference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockBounds {
    /// The least; `i64::MIN` while the other node has not told what it sees.
    pub least: i64,
    /// The most.
    pub most: i64,
}

/// Whether the bounds of a clock minus each of `others` show it within the margin of the median of them all, its own among
/// them, or out of it; `None` if they show neither, or there is none. With an even count nobody can tell which middle
/// clock is right, so it has to be within the margin of both. It is asked for every mark, so it only counts: a clock is
/// more than the margin above the median when it is that far ahead of more than half of the others.
fn verdict(others: impl Iterator<Item = ClockBounds>) -> Option<bool> {
    let (mut heard, mut ahead, mut behind) = (0, 0, 0);
    let (mut maybe_ahead, mut maybe_behind) = (0, 0);
    for b in others {
        heard += 1;
        ahead += usize::from(b.least > MAX_CLOCK_OFFSET_MS);
        behind += usize::from(b.most < -MAX_CLOCK_OFFSET_MS);
        maybe_ahead += usize::from(b.most > MAX_CLOCK_OFFSET_MS);
        maybe_behind += usize::from(b.least < -MAX_CLOCK_OFFSET_MS);
    }
    let half = heard / 2;
    if ahead > half || behind > half {
        return Some(false);
    }
    (heard > 0 && maybe_ahead <= half && maybe_behind <= half).then_some(true)
}

/// One of the bounds of each of `others` and the clock's own zero, in order.
fn in_order(others: &[ClockBounds], bound: fn(&ClockBounds) -> i64) -> Vec<i64> {
    let mut all: Vec<i64> = others.iter().map(bound).chain([0]).collect();
    all.sort_unstable();
    all
}

/// The offset from the median that shows a clock within the margin or out of it, given the bounds of its difference with
/// each of `others`: out, the least it is away; within, the most it can be. `None` if they show neither.
pub fn shown(others: &[ClockBounds]) -> Option<i64> {
    let within = verdict(others.iter().copied())?;
    let (least, most) = (in_order(others, |b| b.least), in_order(others, |b| b.most));
    let (low, high) = (others.len() / 2, others.len().div_ceil(2));
    Some(match within {
        false if least[high] > MAX_CLOCK_OFFSET_MS => least[high],
        false => most[low],
        true if least[low].unsigned_abs() > most[high].unsigned_abs() => least[low],
        true => most[high],
    })
}

/// What the frames between this node and a peer say of their clocks.
#[derive(Clone, Debug, Default)]
struct PeerClock {
    /// It votes in a group with this node: only voters' clocks make the median.
    votes: bool,
    /// The samples of its frames in the window that may still be the least: each one is later and greater than the one
    /// before.
    samples: VecDeque<(i64, Nanos)>,
    /// The least sample it has of this node's frames, as its last ping told, and when that ping came.
    told: Option<(i64, Nanos)>,
}

impl PeerClock {
    fn observe(&mut self, offset_ms: i64, now: Nanos) {
        while self.samples.back().is_some_and(|(o, _)| *o >= offset_ms) {
            self.samples.pop_back();
        }
        while self.samples.front().is_some_and(|(_, at)| !counts(*at, now)) {
            self.samples.pop_front();
        }
        self.samples.push_back((offset_ms, now));
    }

    /// The least sample of the window.
    fn least_sample(&self, now: Nanos) -> Option<i64> {
        self.samples.iter().find(|(_, at)| counts(*at, now)).map(|(o, _)| *o)
    }

    /// This node's clock minus the peer's; `None` if it was not heard in the window.
    fn bounds(&self, now: Nanos) -> Option<ClockBounds> {
        let most = self.least_sample(now)?;
        let told = self.told.filter(|(_, at)| counts(*at, now));
        let least = told.map_or(i64::MIN, |(seen, _)| seen.saturating_neg());
        Some(ClockBounds { least, most })
    }
}

/// What a guard's verdict comes from, for the node's log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockReasons {
    /// How long ago the wall clock jumped, while that keeps the node aside.
    pub jumped: Option<Nanos>,
    /// How far the wall clock is below the highest time the node may have given out, in milliseconds, if it is more than
    /// the margin: with less it stands still and keeps nobody aside.
    pub behind_ms: u64,
    /// The offset of Group 0's report, while it counts.
    pub report: Option<i64>,
    /// This node's clock minus that of each voter heard in the last second.
    pub peers: Vec<(NodeId, ClockBounds)>,
}

/// The rule a node applies to itself: its peers' clocks and its own jumps.
#[derive(Clone, Debug, Default)]
pub struct ClockGuard {
    peers: BTreeMap<NodeId, PeerClock>,
    /// Monotonic and wall clocks at the last tick.
    last: Option<(Nanos, u64)>,
    /// When the wall clock last jumped against the monotonic one.
    jumped: Option<Nanos>,
    /// Group 0's latest report: this node's offset from the voters' median, and when it came.
    report: Option<(i64, Nanos)>,
    /// The other clocks' verdict (peers heard and Group 0's report in the last second) at the last
    /// tick that had one; `false` after a start or a jump. See [`ClockGuard::vouched`].
    vouched: bool,
    /// The highest wall clock read while the node was in margin and [`ClockGuard::vouched`]: the
    /// latest time it may have given out in a mark or a read.
    peak_ms: u64,
}

impl ClockGuard {
    /// A tick at monotonic `now` with the wall clock at `wall_ms`: a wall clock that moved more
    /// than [`MAX_CLOCK_OFFSET_MS`] away from the monotonic time elapsed jumped. It gives the hour the node goes by,
    /// which its marks and its frames carry: that of the wall clock, or [`ClockGuard::peak_ms`] while the wall clock is
    /// below it by no more than the margin. A clock set back a little so stands still until it passes, and nobody is put
    /// aside for it: that hour is between the one the clock had and the one it has, both within the margin.
    pub fn tick(&mut self, now: Nanos, wall_ms: u64) -> u64 {
        if let Some((then, wall_then)) = self.last {
            let elapsed = i128::from(now.0.saturating_sub(then.0) / 1_000_000);
            let moved = i128::from(wall_ms) - i128::from(wall_then);
            if (moved - elapsed).abs() > i128::from(MAX_CLOCK_OFFSET_MS) {
                self.jumped = Some(now);
                self.vouched = false;
                // The peers' samples and Group 0's report measured the clock before the jump:
                // they say nothing of the clock it reads now.
                self.peers.clear();
                self.report = None;
            }
        }
        self.last = Some((now, wall_ms));
        self.vouched = self.vouched(now);
        if self.vouched && self.in_margin(now) {
            self.peak_ms = self.peak_ms.max(wall_ms);
        }
        if self.behind_ms() == 0 { wall_ms.max(self.peak_ms) } else { wall_ms }
    }

    /// How far below its peak the wall clock went at the last tick, if it is more than the margin.
    fn behind_ms(&self) -> u64 {
        let behind = self.last.map_or(0, |(_, wall)| self.peak_ms.saturating_sub(wall));
        if behind > MAX_CLOCK_OFFSET_MS.unsigned_abs() { behind } else { 0 }
    }

    /// A frame from `peer`, which `votes` in a group with this node or not, sent when its wall clock read `peer_wall_ms`
    /// and read here with this node's at `wall_ms`, which has to be a reading of after it came: an older one makes this
    /// clock look behind. The sender's may be older than the frame, which only makes it look later. A clock of 0 is not
    /// known yet (a core before its first tick) and says nothing.
    pub fn observe(
        &mut self,
        peer: NodeId,
        votes: bool,
        peer_wall_ms: u64,
        wall_ms: u64,
        now: Nanos,
    ) {
        if peer_wall_ms == 0 || wall_ms == 0 {
            return;
        }
        let offset =
            i64::try_from(i128::from(wall_ms) - i128::from(peer_wall_ms)).unwrap_or(i64::MAX);
        let clock = self.peers.entry(peer).or_default();
        clock.votes = votes;
        clock.observe(offset, now);
    }

    /// The least sample that `peer` has of this node's frames ([`ClockGuard::seen`] there), as its ping told at `now`. In
    /// the second after a jump it may be of the clock there was before, and says nothing.
    pub fn told(&mut self, peer: NodeId, seen_ms: i64, now: Nanos) {
        if !self.jumped_before(now) {
            self.peers.entry(peer).or_default().told = Some((seen_ms, now));
        }
    }

    /// When `peer` last told what it sees of this node's frames.
    pub fn told_at(&self, peer: NodeId) -> Option<Nanos> {
        self.peers.get(&peer)?.told.map(|(_, at)| at)
    }

    /// Whether what came at `at` may speak of the clock there was before a jump: it is older, or of the second after it.
    fn jumped_before(&self, at: Nanos) -> bool {
        self.jumped.is_some_and(|jumped| counts(jumped, at))
    }

    /// The least sample of `peer`'s frames in the last second: what this node's ping tells it.
    pub fn seen(&self, peer: NodeId, now: Nanos) -> Option<i64> {
        self.peers.get(&peer)?.least_sample(now)
    }

    /// This node's clock minus that of every node heard in the last second, voters or not.
    pub fn heard(&self, now: Nanos) -> Vec<(NodeId, ClockBounds)> {
        self.peers.iter().filter_map(|(n, p)| Some((*n, p.bounds(now)?))).collect()
    }

    /// This node's clock minus that of each voter heard in the last second.
    fn voters(&self, now: Nanos) -> impl Iterator<Item = (NodeId, ClockBounds)> + '_ {
        let voters = self.peers.iter().filter(|(_, p)| p.votes);
        voters.filter_map(move |(n, p)| Some((*n, p.bounds(now)?)))
    }

    /// What the voters heard in the last second show of this node's clock.
    fn verdict(&self, now: Nanos) -> Option<bool> {
        verdict(self.voters(now).map(|(_, b)| b))
    }

    /// Group 0's `ClockReport` that came at `at`: this node's offset from the median of its voters. It
    /// counts for a window; Group 0 sends one every 500 ms. One older than the last is no news, and one from before a
    /// jump or of the second after it may still speak of the clock there was before.
    pub fn report(&mut self, offset_ms: i64, at: Nanos) {
        let newer = self.report.is_none_or(|(_, last)| last <= at);
        if newer && !self.jumped_before(at) {
            self.report = Some((offset_ms, at));
        }
    }

    /// This node's offset from the median clock of the voters heard in the last second (the lower
    /// median with an even count), if it heard any: the middle of its bounds, where what a frame takes goes away if it
    /// takes the same each way. Until the peers tell what they see it is the most it can be.
    pub fn offset(&self, now: Nanos) -> Option<i64> {
        let heard: Vec<ClockBounds> = self.voters(now).map(|(_, b)| b).collect();
        if heard.is_empty() {
            return None;
        }
        let (least, most) = (in_order(&heard, |b| b.least), in_order(&heard, |b| b.most));
        let low = heard.len() / 2;
        Some(match least[low] {
            i64::MIN => most[low],
            least => least.midpoint(most[low]),
        })
    }

    /// Whether other clocks vouch for this node's: the verdict of the peers heard in the last
    /// second and of a recent report of Group 0, or, if neither gives one, the last such verdict since the
    /// node started and since its wall clock last jumped. After a restart it knows nothing of a
    /// jump from before; once a jump's second is over a node that hears nobody is its own median;
    /// and a node out of margin with the clocks it heard would be in margin again by hearing
    /// nobody. In a group with other voters it assigns no mark while nothing vouches for its
    /// clock, and its peak does not move (005 FR-006). Leading follows [`ClockGuard::in_margin`]
    /// alone, so that a cluster whose nodes all hear nobody still elects a leader.
    pub fn vouched(&self, now: Nanos) -> bool {
        let report = self.report.filter(|(_, at)| counts(*at, now)).map(|(o, _)| may_lead(o));
        match (self.verdict(now), report) {
            (None, None) => self.vouched,
            (p, r) => p.unwrap_or(true) && r.unwrap_or(true),
        }
    }

    /// The highest wall clock read while in margin and [`ClockGuard::vouched`] (005 FR-005,
    /// FR-006): marks and reads given out are not above it, give or take the margin. 0 before the
    /// first such tick.
    pub fn peak_ms(&self) -> u64 {
        self.peak_ms
    }

    /// What a core says of the wall clock at its last tick, for those who give marks outside it. `others`: it has groups
    /// with other voters.
    pub fn says(&self, now: Nanos, others: bool) -> Says {
        match self.in_margin(now) {
            false => Says::Out,
            true if others && !self.vouched(now) => Says::Unknown,
            true => Says::Good,
        }
    }

    /// What the verdict at `now` comes from.
    pub fn reasons(&self, now: Nanos) -> ClockReasons {
        let ago = |at: Nanos| now.saturating_since(at);
        ClockReasons {
            jumped: self.jumped.filter(|at| counts(*at, now)).map(ago),
            behind_ms: self.behind_ms(),
            report: self.report.filter(|(_, at)| counts(*at, now)).map(|(o, _)| o),
            peers: self.voters(now).collect(),
        }
    }

    /// Whether this node may lead and assign marks now. One that has not read its clock since it started may not: the only
    /// mark it could give is the one after the last of its log, which may be below reads it answered before it stopped.
    pub fn in_margin(&self, now: Nanos) -> bool {
        let recent = |at| counts(at, now);
        let jumped = self.jumped.is_some_and(recent);
        let reported_out = self.report.is_some_and(|(o, at)| recent(at) && !may_lead(o));
        // A wall clock that went back more than the margin stays aside: its time is below marks and reads the node may
        // have given out, and the time those have is not the clock's any more.
        let clock_read = self.last.is_some();
        clock_read
            && !jumped
            && self.behind_ms() == 0
            && !reported_out
            && self.verdict(now) != Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The verdict counts, and what is shown looks for the middle ones: they say the same of any set.
    #[test]
    fn counting_says_the_same_as_the_middle_clocks() {
        let ends = [i64::MIN, -400, -126, -125, 0, 125, 126, 400];
        let mut all = Vec::new();
        for (i, &least) in ends.iter().enumerate() {
            all.extend(ends[i.max(1)..].iter().map(|&most| ClockBounds { least, most }));
        }
        let check = |others: &[ClockBounds]| {
            let (least, most) = (in_order(others, |b| b.least), in_order(others, |b| b.most));
            let (low, high) = (others.len() / 2, others.len().div_ceil(2));
            let (out, max) = (least[high] > MAX_CLOCK_OFFSET_MS, MAX_CLOCK_OFFSET_MS);
            let expected = if out || most[low] < -max {
                Some(false)
            } else {
                (least[low] >= -max && most[high] <= max).then_some(true)
            };
            assert_eq!(verdict(others.iter().copied()), expected, "{others:?}");
            assert_eq!(shown(others).map(may_lead), expected, "{others:?}");
        };
        for (i, &a) in all.iter().enumerate() {
            check(&[a]);
            for (j, &b) in all.iter().enumerate().skip(i) {
                check(&[a, b]);
                for &c in &all[j..] {
                    check(&[a, b, c]);
                }
                check(&[a, a, b, b]);
            }
        }
    }
}
