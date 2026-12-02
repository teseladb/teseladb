//! The mark a statement reads at when its client gives none (025 FR-023, FR-081, T074b), as its coordinator chooses
//! it. The node's coordinator (`sql_dist` of the server) and the simulator's model of it take the choice from here,
//! so the faulty variants below reach both; the simulator's `sql` workload catches each one with `sql_equivalence`,
//! comparing the rows with the documents the statement must see:
//!
//! - `sql_mark_below_answered_write`: the closed mark of the views is taken even below a write they answered or the
//!   last commit of the session;
//! - `sql_replica_mark_below_after`: a statement on replicas reads at the closed mark of the replicas below the
//!   client's `afterClusterTime`;
//! - `sql_linearizable_at_coordinator_clock`: a `linearizable` statement reads at the coordinator's clock, below a
//!   write that a leader whose clock is ahead confirmed.

/// The mark of a statement under `local`, `majority` or `available` without a mark of its own: the lowest closed
/// mark of the views of its ranges (`views.1`) when it is at or above every mark below which a view may lack an
/// answered write (`views.0`) and the last commit of the statement's session (`committed`), and never above the
/// clock `now`; else `now`.
#[must_use]
pub fn closed_statement_mark<M: Ord + Copy>(now: M, committed: M, views: Option<(M, M)>) -> M {
    let Some((floor, closed)) = views else { return now };
    let covers =
        closed >= floor.max(committed) || cfg!(teseladb_bug = "sql_mark_below_answered_write");
    if covers { closed.min(now) } else { now }
}

/// The mark a statement on replicas reads at (FR-023, T074b): the client's `atClusterTime` (`given`); else `closed`,
/// a mark the leaders closed, or the client's `afterClusterTime` (`after`) when that is later, so the statement sees
/// every write the client saw.
#[must_use]
pub fn replica_statement_mark<M: Ord + Copy>(given: Option<M>, after: Option<M>, closed: M) -> M {
    if let Some(given) = given {
        return given;
    }
    match after {
        // The faulty variant's build reads at `closed` below the client's `afterClusterTime`.
        #[cfg(not(teseladb_bug = "sql_replica_mark_below_after"))]
        Some(after) => after.max(closed),
        _ => closed,
    }
}

/// The mark of a `linearizable` statement (FR-081): the highest of the coordinator's clock `clock` and the marks
/// `leaders` that the leaders of its ranges gave once each confirmed its leadership, so it sees every write confirmed
/// before it began, also from a leader whose clock is ahead of the coordinator's.
#[must_use]
pub fn linearizable_statement_mark<M: Ord + Copy>(
    clock: M,
    leaders: impl IntoIterator<Item = M>,
) -> M {
    if cfg!(teseladb_bug = "sql_linearizable_at_coordinator_clock") {
        return clock;
    }
    leaders.into_iter().fold(clock, Ord::max)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_statement_over_views_closed_above_every_answered_write_reads_at_their_lowest_closed_mark()
    {
        assert_eq!(closed_statement_mark(1_000_u64, 0, Some((900, 990))), 990);
        assert_eq!(closed_statement_mark(1_000_u64, 950, Some((950, 950))), 950);
        assert_eq!(
            closed_statement_mark(1_000_u64, 0, Some((900, 1_200))),
            1_000,
            "never above the clock"
        );
    }

    #[test]
    fn a_statement_reads_at_the_clock_when_a_view_may_lack_an_answered_write_or_a_commit_of_its_session()
     {
        assert_eq!(closed_statement_mark(1_000_u64, 0, Some((995, 990))), 1_000);
        assert_eq!(closed_statement_mark(1_000_u64, 992, Some((900, 990))), 1_000);
        assert_eq!(closed_statement_mark(1_000_u64, 0, None), 1_000);
    }

    #[test]
    fn a_statement_on_replicas_reads_at_the_clients_mark_or_the_later_of_the_closed_mark_and_after_cluster_time()
     {
        assert_eq!(replica_statement_mark(Some(40_u64), Some(90), 60), 40);
        assert_eq!(replica_statement_mark(None, Some(90_u64), 60), 90);
        assert_eq!(replica_statement_mark(None, Some(30_u64), 60), 60);
        assert_eq!(replica_statement_mark(None, None, 60_u64), 60);
    }

    #[test]
    fn a_linearizable_statement_reads_at_the_highest_of_the_clock_and_the_leaders_marks() {
        assert_eq!(linearizable_statement_mark(100_u64, [90, 130, 110]), 130);
        assert_eq!(linearizable_statement_mark(100_u64, [90, 95]), 100);
        assert_eq!(linearizable_statement_mark(100_u64, []), 100);
    }
}
