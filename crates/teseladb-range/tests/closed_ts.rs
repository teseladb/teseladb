//! Closed marks (007 FR-012): the mark a leader closes and the mark a follower reads at.

use teseladb_hlc::Hlc;
use teseladb_range::closed_ts::{
    CLOSED_LAG_MS, ClosedDemand, STREAM_CLOSE_LAG_MS, closing, follower_mark, view_closed,
    view_kept, view_serves_at,
};
use teseladb_range::host::CLOSED_DEMAND_SPAN;
use teseladb_types::Nanos;

fn h(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

#[test]
fn the_closed_mark_goes_three_seconds_behind_the_clock() {
    assert_eq!(closing(Hlc { physical: 10_000, logical: 7 }, CLOSED_LAG_MS), Some(h(7_000)));
    assert_eq!(closing(h(CLOSED_LAG_MS), CLOSED_LAG_MS), None);
    assert_eq!(closing(h(5), CLOSED_LAG_MS), None);
    // With change streams on the range (014 FR-004).
    assert_eq!(closing(h(10_000), STREAM_CLOSE_LAG_MS), Some(h(9_800)));
}

#[test]
fn a_follower_reads_at_the_highest_mark_whose_index_it_applied() {
    let known = [Some((h(30), 9)), Some((h(20), 4)), None];
    assert_eq!(follower_mark(&known, 3, None), None, "it applied neither index");
    assert_eq!(follower_mark(&known, 4, None), Some(h(20)));
    assert_eq!(follower_mark(&known, 9, None), Some(h(30)));
    assert_eq!(follower_mark(&known, 4, Some(h(15))), Some(h(15)));
    assert_eq!(follower_mark(&known, 4, Some(h(25))), None, "above what it can read at");
    assert_eq!(follower_mark(&[None, None], 100, None), None);
}

#[test]
fn a_view_closes_at_the_clock_only_when_every_entry_of_its_log_is_applied() {
    // 025 FR-023: the view of an idle range closes at the clock now; one with an entry proposed and not applied
    // closes at what it applied, or at a closed mark of the leader whose index it applied.
    let applied = h(100);
    assert_eq!(view_closed(applied, (7, 7), (h(40), 3), Some(h(500))), h(500), "nothing in flight");
    assert_eq!(
        view_closed(applied, (8, 7), (h(40), 3), Some(h(500))),
        applied,
        "an entry in flight"
    );
    assert_eq!(
        view_closed(h(30), (8, 7), (h(40), 3), Some(h(500))),
        h(40),
        "the leader's closed mark"
    );
    assert_eq!(
        view_closed(h(30), (8, 7), (h(40), 8), Some(h(500))),
        h(30),
        "its index not applied"
    );
    assert_eq!(view_closed(applied, (7, 7), (h(40), 3), None), applied, "no mark of the clock");
    assert_eq!(
        view_closed(applied, (7, 7), (h(40), 3), Some(h(50))),
        applied,
        "never below what it applied"
    );
}

#[test]
fn a_view_serves_a_fixed_mark_at_or_below_its_closed_mark_and_no_later_one() {
    assert!(view_serves_at(h(40), h(50)));
    assert!(view_serves_at(h(50), h(50)));
    assert!(!view_serves_at(h(51), h(50)));
}

#[test]
fn views_close_at_the_clock_from_an_ask_until_the_span_passes_without_another() {
    let at = |ms: u64| Nanos::from_millis(ms);
    let mut demand = ClosedDemand::default();
    assert!(!demand.closing(false, at(1)), "nobody asked yet");
    assert!(demand.closing(true, at(100)), "the publication after an ask");
    assert!(demand.closing(false, at(100) + CLOSED_DEMAND_SPAN - Nanos(1)), "within the span");
    assert!(!demand.closing(false, at(100) + CLOSED_DEMAND_SPAN), "the span passed");
    assert!(
        !demand.closing(false, at(100)),
        "a lapsed demand is forgotten, even with an older clock"
    );
    // Every ask starts the span again.
    assert!(demand.closing(true, at(50_000)));
    assert!(demand.closing(true, at(55_000)));
    assert!(demand.closing(false, at(55_000) + CLOSED_DEMAND_SPAN - Nanos(1)));
    assert!(!demand.closing(false, at(55_000) + CLOSED_DEMAND_SPAN));
}

#[test]
fn a_leader_builds_every_view_afresh_whether_a_statement_asks_or_not() {
    assert!(!view_kept(true));
    assert!(!view_kept(false), "after a quiet spell too: no view keeps an old closed mark");
}
