//! The node's HLC (FR-003, D-003; research R1): `l = max(l, pt)` and a logical counter while
//! `pt` does not move. One clock per node, shared by its cores in one atomic word advanced with
//! compare-and-swap:
//!
//! ```text
//! word = milliseconds (42 bits) · sequence (12 bits) · node (10 bits)
//! ```
//!
//! The low 22 bits are the mark's logical part. The word keeps the last mark issued or received
//! (with this node's number); the next mark is above it. When the sequence of a millisecond runs
//! out the caller waits for the physical clock to reach the next millisecond, so the clock is
//! never ahead of the physical one by more than the marks it received impose.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_keys::Hlc;
use teseladb_types::Nanos;

use crate::persist::{AHEAD_MS, RENEW_MS};
use crate::standing::{Says, Standing};

/// Bits of the node number.
pub const NODE_BITS: u32 = 10;
/// Highest node number.
pub const MAX_NODE: u32 = (1 << NODE_BITS) - 1;
/// Bits of the sequence within a millisecond.
pub const SEQ_BITS: u32 = 12;
/// Highest sequence within a millisecond.
pub const MAX_SEQ: u32 = (1 << SEQ_BITS) - 1;
/// Bits of the logical part (sequence and node).
pub const LOGICAL_BITS: u32 = SEQ_BITS + NODE_BITS;
/// Highest physical part of a mark: the last millisecond whose seconds fit a BSON timestamp's
/// `t` (early 2106, FR-024); the word's 42 bits would reach 2109.
pub const MAX_PHYSICAL: u64 = u32::MAX as u64 * 1000 + 999;

/// The node number of a mark.
pub fn node_of(h: Hlc) -> u32 {
    h.logical & MAX_NODE
}

/// The sequence of a mark within its millisecond.
pub fn seq_of(h: Hlc) -> u32 {
    (h.logical >> NODE_BITS) & MAX_SEQ
}

/// The mark of `node` at `physical` with sequence `seq`.
fn mark(physical: u64, seq: u32, node: u32) -> Hlc {
    Hlc { physical, logical: (seq << NODE_BITS) | node }
}

/// The smallest mark above `t` that `node` can assign (FR-025): the next sequence of the same
/// millisecond, or the first one of the next millisecond.
pub fn succ(t: Hlc, node: u32) -> Hlc {
    match seq_of(t) {
        MAX_SEQ => mark(t.physical + 1, 0, node),
        s => mark(t.physical, s + 1, node),
    }
}

/// A node number above [`MAX_NODE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadNode(pub u32);

/// What [`HlcClock::now`] gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// The new mark.
    Mark(Hlc),
    /// The sequence of the millisecond ran out: ask again once the physical clock reaches this.
    WaitUntil(u64),
    /// The mark would reach the bound on disk: ask again once a new one is written
    /// ([`HlcClock::renewal`]).
    AboveBound,
}

/// Bits of the offset in the word of a report; the others are the monotonic millisecond it came at, plus one.
const REPORT_BITS: u32 = 24;
/// The furthest offset the word holds, more than two hours: what is beyond it is as far out of margin.
const REPORT_MOST_MS: i64 = (1 << (REPORT_BITS - 1)) - 1;

/// The clock of a node.
#[derive(Debug)]
pub struct HlcClock {
    word: AtomicU64,
    node: u32,
    /// Milliseconds no mark reaches (the bound in `node.meta`); `u64::MAX` without one.
    bound: AtomicU64,
    /// The highest millisecond of a mark refused at the bound: the next bound covers it.
    wanted: AtomicU64,
    /// Marks refused at the bound since the clock started.
    refused: AtomicU64,
    /// The highest millisecond heard from another node: in its frames, its forwarded requests and
    /// answers, the entries it proposed and its snapshots ([`HlcClock::hear`]). The node's own
    /// raises do not count.
    heard: AtomicU64,
    /// What the cores say of the wall clock.
    standing: Standing,
    /// Group 0's last report of this node's clock, which one core hears ([`HlcClock::set_report`]); 0 before the first.
    report: AtomicU64,
}

fn pack(physical: u64, seq: u32, node: u32) -> u64 {
    debug_assert!(physical <= MAX_PHYSICAL);
    (physical << LOGICAL_BITS) | (u64::from(seq) << NODE_BITS) | u64::from(node)
}

fn unpack(word: u64) -> (u64, u32) {
    (word >> LOGICAL_BITS, ((word >> NODE_BITS) as u32) & MAX_SEQ)
}

impl HlcClock {
    /// The clock of node `node` (at most [`MAX_NODE`]) without a bound on disk (simulations and
    /// tests).
    pub fn new(node: u32) -> Result<HlcClock, BadNode> {
        HlcClock::with_bound(node, u64::MAX)
    }

    /// The clock of node `node` whose `node.meta` holds the bound `bound` (FR-003): no mark
    /// reaches it until a new one is written and given to [`HlcClock::raise_bound`].
    pub fn with_bound(node: u32, bound: u64) -> Result<HlcClock, BadNode> {
        if node > MAX_NODE {
            return Err(BadNode(node));
        }
        let word = AtomicU64::new(pack(0, 0, node));
        Ok(HlcClock {
            word,
            node,
            bound: AtomicU64::new(bound),
            wanted: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            heard: AtomicU64::new(0),
            standing: Standing::default(),
            report: AtomicU64::new(0),
        })
    }

    /// How many marks [`HlcClock::now`] refused at the bound since the clock started: each
    /// one a read or a write that waited for the next bound to be written.
    pub fn refused_at_bound(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// The bound in force (`None` without one).
    pub fn bound(&self) -> Option<u64> {
        let b = self.bound.load(Ordering::Acquire);
        (b != u64::MAX).then_some(b)
    }

    /// The bound to write to `node.meta` now, if one is due: half a second before marks reach
    /// the current one, one second ahead of the newest of the last mark and of a mark refused at
    /// the bound. It follows the marks the node gives out, not its wall clock: a wall clock far
    /// ahead while the node is aside (005 FR-006) asks for no mark, so when NTP steps it back the
    /// node does not wait for that time on a restart.
    pub fn renewal(&self) -> Option<u64> {
        self.renewal_within(RENEW_MS)
    }

    /// [`HlcClock::renewal`] once the marks are within `margin_ms` of the bound: the node's shared
    /// log renews it in its records from [`crate::LOG_RENEW_MS`] on (D-172).
    pub fn renewal_within(&self, margin_ms: u64) -> Option<u64> {
        let bound = self.bound()?;
        let ms = self.peek().physical.max(self.wanted.load(Ordering::Acquire));
        (ms + margin_ms >= bound).then_some(ms + AHEAD_MS)
    }

    /// Whether the bound on disk is above the last mark issued or received (always, without a
    /// bound). A received mark can pass it: until a new bound covers that mark, a restart would
    /// bring the clock back below it, so the node acknowledges nothing (005 FR-003).
    pub fn covered(&self) -> bool {
        self.peek().physical < self.bound.load(Ordering::Acquire)
    }

    /// A bound is on disk (a write that finishes late never takes it back).
    pub fn raise_bound(&self, bound: u64) {
        self.bound.fetch_max(bound, Ordering::AcqRel);
    }

    /// The exact bound of a node that stops cleanly (D-158): one millisecond past the last mark
    /// issued or received, which no mark reaches from then on. A mark taken while it seals either
    /// is below the bound it returns or is refused.
    pub fn seal(&self) -> u64 {
        let mut exact = unpack(self.word.load(Ordering::SeqCst)).0 + 1;
        loop {
            self.bound.store(exact, Ordering::SeqCst);
            let last = unpack(self.word.load(Ordering::SeqCst)).0;
            if last < exact {
                return exact;
            }
            exact = last + 1;
        }
    }

    /// The last mark issued or received.
    pub fn peek(&self) -> Hlc {
        let (ms, seq) = unpack(self.word.load(Ordering::Acquire));
        mark(ms, seq, self.node)
    }

    /// Whether the clock reached `mark`: it issued it, or took it or a later one
    /// ([`HlcClock::update`]), so the next mark this node issues is above it. The node number of
    /// the mark does not count, as it does not for [`HlcClock::update`]: a mark another node gave
    /// is reached once this clock took it, whichever of the two numbers is higher.
    pub fn reached(&self, mark: Hlc) -> bool {
        let given = (mark.physical.min(MAX_PHYSICAL), seq_of(mark));
        given <= unpack(self.word.load(Ordering::Acquire))
    }

    /// What core `core` says at its tick of the wall clock it read then (005 FR-006).
    pub fn say(&self, core: u16, says: Says, now: Nanos, wall_ms: u64) {
        self.standing.say(core, says, now, wall_ms);
    }

    /// Group 0 said at `now` that this node's clock is `offset_ms` from the median of its voters (005 FR-006). One core
    /// hears it and all of them read the same wall clock, so it is left here for them.
    pub fn set_report(&self, offset_ms: i64, now: Nanos) {
        let offset = offset_ms.clamp(-REPORT_MOST_MS, REPORT_MOST_MS) + REPORT_MOST_MS;
        let word = ((now.as_millis() + 1) << REPORT_BITS) | offset.unsigned_abs();
        self.report.store(word, Ordering::Release);
    }

    /// Group 0's last report, and the monotonic time it came at.
    pub fn report(&self) -> Option<(i64, Nanos)> {
        let word = self.report.load(Ordering::Acquire);
        let at_ms = (word >> REPORT_BITS).checked_sub(1)?;
        let offset = (word & ((1 << REPORT_BITS) - 1)).cast_signed() - REPORT_MOST_MS;
        Some((offset, Nanos::from_millis(at_ms)))
    }

    /// Whether the wall clock, read just now outside the cores, may go into a mark: no core says that it is out, one says
    /// that it is good, and it did not jump since.
    pub fn is_good(&self, now: Nanos, wall_ms: u64) -> bool {
        self.standing.is_good(now, wall_ms)
    }

    /// The next mark for someone outside the cores; `None`, and the clock stays as it was, while the wall clock is not good.
    pub fn mark(&self, now: Nanos, wall_ms: u64) -> Option<Next> {
        self.is_good(now, wall_ms).then(|| self.now(wall_ms))
    }

    /// The time to measure with outside the cores: the wall clock, and while it is not good what it would be if it had not
    /// jumped.
    pub fn time_ms(&self, now: Nanos, wall_ms: u64) -> u64 {
        self.standing.time_ms(now, wall_ms)
    }

    /// The next mark, with the physical clock at `physical` milliseconds.
    pub fn now(&self, physical: u64) -> Next {
        let physical = physical.min(MAX_PHYSICAL);
        let mut cur = self.word.load(Ordering::Acquire);
        loop {
            let (ms, seq) = unpack(cur);
            let (nms, nseq) = if physical > ms {
                (physical, 0)
            } else if seq < MAX_SEQ {
                (ms, seq + 1)
            } else {
                return Next::WaitUntil(ms + 1);
            };
            if nms >= self.bound.load(Ordering::Acquire) {
                self.wanted.fetch_max(nms, Ordering::AcqRel);
                self.refused.fetch_add(1, Ordering::Relaxed);
                return Next::AboveBound;
            }
            let new = pack(nms, nseq, self.node);
            match self.word.compare_exchange_weak(cur, new, Ordering::SeqCst, Ordering::Acquire) {
                // Checked again after it is taken: a bound sealed meanwhile ([`HlcClock::seal`])
                // either saw this mark or is seen here.
                Ok(_) if nms >= self.bound.load(Ordering::SeqCst) => {
                    self.wanted.fetch_max(nms, Ordering::AcqRel);
                    self.refused.fetch_add(1, Ordering::Relaxed);
                    return Next::AboveBound;
                }
                Ok(_) => return Next::Mark(mark(nms, nseq, self.node)),
                Err(seen) => cur = seen,
            }
        }
    }

    /// Takes a mark heard from another node, as [`HlcClock::update`] does, and remembers its
    /// millisecond in [`HlcClock::heard_ms`].
    pub fn hear(&self, received: Hlc) {
        self.update(received);
        self.heard.fetch_max(received.physical.min(MAX_PHYSICAL), Ordering::AcqRel);
    }

    /// The highest millisecond of a mark heard from another node ([`HlcClock::hear`]).
    pub fn heard_ms(&self) -> u64 {
        self.heard.load(Ordering::Acquire)
    }

    /// The node number its marks carry.
    pub fn node(&self) -> u32 {
        self.node
    }

    /// Takes a received mark: the next mark this node issues is above it.
    pub fn update(&self, received: Hlc) {
        let incoming = (received.physical.min(MAX_PHYSICAL), seq_of(received));
        let mut cur = self.word.load(Ordering::Acquire);
        loop {
            if incoming <= unpack(cur) {
                return;
            }
            let new = pack(incoming.0, incoming.1, self.node);
            match self.word.compare_exchange_weak(cur, new, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(seen) => cur = seen,
            }
        }
    }
}
