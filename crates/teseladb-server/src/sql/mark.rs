//! The mark of a statement whose read concern gives none (025 FR-023): the lowest closed mark of the views of its
//! ranges when this node leads them all and their views can serve it, so its fragments read their pieces from the
//! views on their own threads; else the clock now, read through the cores.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_keys::Hlc;

/// Statements whose mark was the closed mark of their ranges' views rather than the clock now.
static CLOSED_MARKS: AtomicU64 = AtomicU64::new(0);

/// How many statements read at the closed mark of their ranges' views ([`closed_statement_mark`]).
pub fn closed_marks_taken() -> u64 {
    CLOSED_MARKS.load(Ordering::Relaxed)
}

/// Counts a statement that took the closed mark of its views.
pub(crate) fn count_closed_mark() {
    CLOSED_MARKS.fetch_add(1, Ordering::Relaxed);
}

/// The mark of a statement under `local`, `majority` or `available` without a mark of its own: the lowest closed
/// mark of the views of its ranges (`views.1`) when it is at or above every mark below which a view may lack an
/// answered write (`views.0`) and the last commit of the statement's session (`committed`), and never above the
/// clock `now`; else `now`.
#[must_use]
pub fn closed_statement_mark(now: Hlc, committed: Hlc, views: Option<(Hlc, Hlc)>) -> Hlc {
    // The choice is the simulator's too (`teseladb_sqlexec::statement_mark`).
    teseladb_sqlexec::statement_mark::closed_statement_mark(now, committed, views)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn h(physical: u64, logical: u32) -> Hlc {
        Hlc { physical, logical }
    }

    #[test]
    fn a_statement_over_views_that_closed_above_what_they_applied_reads_at_the_lowest_closed_mark()
    {
        let now = h(1_000, 0);
        assert_eq!(closed_statement_mark(now, h(0, 0), Some((h(900, 3), h(990, 1)))), h(990, 1));
    }

    #[test]
    fn a_statement_reads_at_the_clock_when_a_view_may_lack_a_write_at_or_below_the_closed_mark() {
        let now = h(1_000, 0);
        // A range applied above what another closed: no mark is in both.
        assert_eq!(closed_statement_mark(now, h(0, 0), Some((h(995, 0), h(990, 1)))), now);
        // The session committed above the closed mark.
        assert_eq!(closed_statement_mark(now, h(992, 0), Some((h(900, 0), h(990, 1)))), now);
        // No view serves one of its ranges.
        assert_eq!(closed_statement_mark(now, h(0, 0), None), now);
    }

    #[test]
    fn the_mark_of_a_statement_is_never_above_the_clock() {
        let now = h(1_000, 0);
        assert_eq!(closed_statement_mark(now, h(0, 0), Some((h(900, 0), h(1_200, 0)))), now);
    }

    #[test]
    fn a_mark_at_the_floor_or_at_the_session_commit_is_taken() {
        let now = h(1_000, 0);
        assert_eq!(closed_statement_mark(now, h(950, 0), Some((h(950, 0), h(950, 0)))), h(950, 0));
    }
}
