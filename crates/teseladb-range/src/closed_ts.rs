//! Closed marks (007 FR-012, plan «Marcas cerradas», `spec/tla/ClosedTimestamp.tla`). The leader
//! of a range closes the mark [`CLOSED_LAG_MS`] behind its clock every [`CLOSE_EVERY`] while its
//! lease holds, and its heartbeats carry it with the last index of its log then; every
//! [`LOG_EVERY`] it also writes it in the log (`SetClosedTs`), so that a restarted replica learns
//! it again. Every write takes its mark from the clock as it enters the log, so none after the
//! closing goes at or below the mark. A follower that applied up to a closed mark's index reads at
//! that mark or below without the leader.

use teseladb_hlc::Hlc;
use teseladb_types::Nanos;

/// How far behind the leader's clock its closed mark goes.
pub const CLOSED_LAG_MS: u64 = 3_000;
/// How often a leader closes a mark for its heartbeats.
pub const CLOSE_EVERY: Nanos = Nanos::from_millis(200);
/// How often a leader closes a mark while change streams read its range (014 SC-002): the
/// resolved mark trails the clock by [`STREAM_CLOSE_LAG_MS`] plus at most this.
pub const STREAM_CLOSE_EVERY: Nanos = Nanos::from_millis(20);
/// How often a leader writes its closed mark in the log.
pub const LOG_EVERY: Nanos = Nanos::from_secs(5);

/// How far behind its clock a leader closes marks while change streams read its range (014
/// FR-004, `ClosedTimestamp.tla` with `Streams`).
pub const STREAM_CLOSE_LAG_MS: u64 = 200;

/// The mark a leader whose clock reads `mark` closes `lag_ms` behind it ([`CLOSED_LAG_MS`], or
/// [`STREAM_CLOSE_LAG_MS`] with streams); none while the clock is within the lag of its start.
pub fn closing(mark: Hlc, lag_ms: u64) -> Option<Hlc> {
    let physical = mark.physical.checked_sub(lag_ms).filter(|p| *p > 0)?;
    Some(Hlc { physical, logical: 0 })
}

/// The closed mark a leader publishes with the view of a range (025 FR-023): the highest mark at or below which the
/// range will take no write it has not applied, so a read at a mark up to it is served by the view's LSM version.
///
/// - `applied`: the mark of the last entry the range applied (every write at or below it is applied);
/// - `(last_index, applied_index)`: the last index of the range's log and the last it applied;
/// - `last_closed`: the highest mark the leader closed with the last index of its log then: every write at or below it
///   is at or below that index;
/// - `now`: a mark the clock gave now, if the caller took one. Every write takes its mark from the clock as it enters
///   the log, so with no entry proposed and not applied none can go at or below it.
pub fn view_closed(
    applied: Hlc,
    (last_index, applied_index): (u64, u64),
    last_closed: (Hlc, u64),
    now: Option<Hlc>,
) -> Hlc {
    let mut closed = applied;
    if last_closed.1 <= applied_index {
        closed = closed.max(last_closed.0);
    }
    if last_index <= applied_index
        && let Some(now) = now
    {
        closed = closed.max(now);
    }
    closed
}

/// Whether a leader's view whose closed mark is `closed` ([`view_closed`]) serves a read at the fixed mark `at` (025
/// FR-023): only at or below it, where no write the view lacks can be. Above it a write still in the log may be at or
/// below `at`, and the read goes through the core. The faulty variant `sql_view_serves_above_closed` serves any mark;
/// the simulator's `sql` workload catches it with `sql_equivalence`.
pub fn view_serves_at(at: Hlc, closed: Hlc) -> bool {
    at <= closed || cfg!(teseladb_bug = "sql_view_serves_above_closed")
}

/// Whether the views a leader publishes close its idle ranges at the clock (025 FR-023, FR-084; MQLR row 4): from the
/// publication after a reader asked for closed marks (a SQL statement, `RangeViews::ask_closed`) until
/// [`CLOSED_DEMAND_SPAN`](crate::host::CLOSED_DEMAND_SPAN) passes without another ask. Without the demand a view
/// closes as if writes were in flight ([`view_closed`] without the last index nor the clock), so the core reads
/// neither. The core keeps one; the simulator's `sql` workload drives the same one across quiet spells longer than
/// the span.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClosedDemand {
    /// Until when the views close idle ranges at the clock; `None` while no ask is in force.
    until: Option<Nanos>,
}

impl ClosedDemand {
    /// Whether the views published at `now` close idle ranges at the clock; `asked`: a reader asked since the last
    /// publication. A lapsed demand is forgotten.
    pub fn closing(&mut self, asked: bool, now: Nanos) -> bool {
        if asked {
            self.until = Some(now + crate::host::CLOSED_DEMAND_SPAN);
        }
        match self.until {
            Some(until) if now < until => true,
            Some(_) => {
                self.until = None;
                false
            }
            None => false,
        }
    }
}

/// Whether a leader keeps the view of a range it published before instead of building it at this publication
/// (`closing`: the views close idle ranges at the clock, [`ClosedDemand::closing`]): never, a view's contents and
/// closed mark are those of the poll that publishes it. The faulty variant `sql_closed_mark_stale_after_idle` keeps
/// the last view while no statement asks: after a quiet spell the view still holds what it applied and the clock
/// mark it closed at before the spell, and the first statement takes them as current, missing the writes the range
/// answered since. The simulator's `sql` workload catches it with `sql_equivalence`.
#[must_use]
pub fn view_kept(closing: bool) -> bool {
    !closing && cfg!(teseladb_bug = "sql_closed_mark_stale_after_idle")
}

/// The mark a replica that applied up to `applied` reads at, from the closed marks it knows
/// (`(mark, index)`, from the heartbeats and from its log): the client's mark `at` if a known mark
/// covers it, or the highest mark it can read at without one. `None`: the read goes to the leader.
pub fn follower_mark(known: &[Option<(Hlc, u64)>], applied: u64, at: Option<Hlc>) -> Option<Hlc> {
    let readable = known.iter().flatten().filter(|(_, index)| *index <= applied);
    let best = readable.map(|(mark, _)| *mark).max()?;
    match at {
        None => Some(best),
        Some(t) if t <= best => Some(t),
        Some(_) => None,
    }
}
