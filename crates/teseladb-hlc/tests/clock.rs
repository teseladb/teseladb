//! The node's HLC (005 T003, T034, T035, T036; FR-003, FR-024, FR-025): monotonic, advanced by
//! the physical clock and by received marks, a logical counter with the node number and a
//! sequence that waits for the next millisecond when it runs out, no going back after a restart,
//! `succ`, and the conversion to BSON timestamps.

use std::collections::BTreeSet;
use std::sync::Arc;

use teseladb_hlc::{
    AHEAD_MS, HlcClock, MAX_PHYSICAL, MAX_SEQ, Next, RENEW_MS, from_timestamp, node_of, seq_of,
    succ, to_timestamp, wait_on_start,
};
use teseladb_keys::Hlc;
use teseladb_types::Nanos;

fn mark(physical: u64, seq: u32, node: u32) -> Hlc {
    Hlc { physical, logical: (seq << 10) | node }
}

fn take(c: &HlcClock, phys: u64) -> Hlc {
    match c.now(phys) {
        Next::Mark(h) => h,
        other => panic!("no mark: {other:?}"),
    }
}

#[test]
fn marks_grow_and_follow_the_physical_clock() {
    let c = HlcClock::new(7).unwrap();
    let a = take(&c, 1000);
    assert_eq!(a, mark(1000, 0, 7));
    let b = take(&c, 1000);
    assert_eq!(b, mark(1000, 1, 7), "same millisecond: the sequence advances");
    let d = take(&c, 999);
    assert!(d > b, "a physical clock going back does not take the HLC back");
    assert_eq!(take(&c, 1005), mark(1005, 0, 7));
    assert_eq!(c.peek(), mark(1005, 0, 7));
    assert_eq!((node_of(d), seq_of(d)), (7, 2));
}

#[test]
fn a_received_mark_moves_the_clock_past_it() {
    let c = HlcClock::new(1).unwrap();
    take(&c, 100);
    let remote = mark(500, 9, 900);
    c.update(remote);
    let next = take(&c, 120);
    assert!(next > remote, "{next:?}");
    assert_eq!(next, mark(500, 10, 1));
    // An older received mark changes nothing.
    c.update(mark(10, 0, 3));
    assert_eq!(take(&c, 120), mark(500, 11, 1));
}

#[test]
fn the_clock_reached_the_marks_it_issued_or_took_whatever_their_node() {
    let c = HlcClock::new(3).unwrap();
    let own = take(&c, 1000);
    assert!(c.reached(own) && c.reached(mark(999, 40, 9)));
    assert!(!c.reached(mark(1000, 1, 3)) && !c.reached(mark(1001, 0, 1)));
    // A mark another node gave is reached once the clock took it: the node number of a mark
    // does not order it against the clock, which gives its next mark above it either way.
    for other in [1, 9] {
        let given = mark(1000, 5 + other, other);
        assert!(!c.reached(given));
        c.update(given);
        assert!(c.reached(given), "the clock took {given:?} and is at {:?}", c.peek());
        assert!(take(&c, 1000) > given);
    }
}

#[test]
fn an_exhausted_sequence_waits_for_the_next_millisecond_without_getting_ahead() {
    let c = HlcClock::new(2).unwrap();
    for s in 0..=MAX_SEQ {
        assert_eq!(take(&c, 50), mark(50, s, 2));
    }
    assert_eq!(c.now(50), Next::WaitUntil(51));
    assert_eq!(take(&c, 51), mark(51, 0, 2));
    // The same when a received mark filled the sequence ahead of the physical clock.
    c.update(mark(80, MAX_SEQ, 5));
    assert_eq!(c.now(60), Next::WaitUntil(81));
    assert_eq!(take(&c, 81), mark(81, 0, 2));
}

#[test]
fn two_nodes_and_many_threads_never_share_a_mark() {
    let a = Arc::new(HlcClock::new(1).unwrap());
    let b = Arc::new(HlcClock::new(2).unwrap());
    let mut handles = Vec::new();
    for clock in [a.clone(), a, b.clone(), b] {
        handles.push(std::thread::spawn(move || {
            let mut got = Vec::new();
            let mut phys = 1_000;
            while got.len() < 20_000 {
                match clock.now(phys) {
                    Next::Mark(h) => got.push(h),
                    Next::WaitUntil(ms) => phys = ms,
                    Next::AboveBound => unreachable!("a clock without a bound"),
                }
            }
            got
        }));
    }
    let mut all = BTreeSet::new();
    let mut count = 0;
    for h in handles {
        let marks = h.join().unwrap();
        assert!(marks.windows(2).all(|w| w[0] < w[1]), "each thread sees them grow");
        count += marks.len();
        all.extend(marks);
    }
    assert_eq!(all.len(), count, "no mark repeats");
}

#[test]
fn node_numbers_above_the_limit_are_refused() {
    assert!(HlcClock::new(1023).is_ok());
    assert!(HlcClock::new(1024).is_err());
}

#[test]
fn succ_is_the_next_mark_the_node_can_assign() {
    assert_eq!(succ(mark(10, 4, 900), 3), mark(10, 5, 3));
    assert_eq!(succ(mark(10, MAX_SEQ, 3), 3), mark(11, 0, 3));
    let t = mark(77, 12, 40);
    assert!(succ(t, 1) > t && succ(t, 1000) > t);
}

#[test]
fn a_restart_never_assigns_below_what_was_assigned() {
    // A node whose `node.meta` holds no bound yet: nothing goes out until one is written.
    let c = HlcClock::with_bound(3, 0).unwrap();
    assert_eq!(c.renewal(), Some(AHEAD_MS), "an empty bound is due at once, below any mark");
    c.raise_bound(AHEAD_MS);
    assert_eq!(c.renewal(), None, "no mark asked for yet");
    let far = AHEAD_MS + 5_000;
    assert_eq!(c.now(far), Next::AboveBound, "nothing above the persisted bound");
    assert_eq!(c.renewal(), Some(far + AHEAD_MS), "persist first, above the mark asked for");
    c.raise_bound(far + AHEAD_MS);
    assert_eq!(c.bound(), Some(far + AHEAD_MS));
    assert_eq!(take(&c, far).physical, far);
    assert_eq!(c.renewal(), None);
    // `RENEW_MS` before the bound it is renewed, while marks keep going out below it.
    let near = far + AHEAD_MS - RENEW_MS;
    assert_eq!(take(&c, near).physical, near);
    assert_eq!(c.renewal(), Some(near + AHEAD_MS));
    // A mark received from a node ahead takes the clock past the bound: the renewal follows it.
    let ahead = far + AHEAD_MS + 200;
    c.update(mark(ahead, 0, 9));
    assert_eq!(c.now(near + 100), Next::AboveBound);
    assert_eq!(c.renewal(), Some(ahead + AHEAD_MS));
    c.raise_bound(ahead + AHEAD_MS);
    c.raise_bound(far);
    assert_eq!(c.bound(), Some(ahead + AHEAD_MS), "an older write does not take the bound back");
    assert_eq!(take(&c, near + 100), mark(ahead, 1, 3));
    // After a restart with the physical clock behind, the node waits until it passes the bound.
    assert_eq!(wait_on_start(6_500, 4_000), Some(6_501));
    assert_eq!(wait_on_start(6_500, 6_501), None);
    // A clock without a bound on disk never asks for one.
    let free = HlcClock::new(1).unwrap();
    let _ = free.now(u64::MAX >> 30);
    assert_eq!((free.bound(), free.renewal()), (None, None));
}

#[test]
fn the_bound_follows_the_marks_and_not_an_idle_wall_clock() {
    // 005 FR-003: a node out of margin asks for no mark, so a wall clock far ahead does not take
    // the bound with it; when NTP steps that clock back, a restart waits for the marks it gave
    // out, not for the time its clock read.
    let c = HlcClock::with_bound(3, 6_000).unwrap();
    assert_eq!(take(&c, 1_000).physical, 1_000);
    assert_eq!(c.renewal(), None, "the wall clock alone does not renew it");
    // A mark asked for far ahead is refused and renews the bound above it.
    assert_eq!(c.now(60_000), Next::AboveBound);
    assert_eq!(c.renewal(), Some(60_000 + AHEAD_MS));
    c.raise_bound(60_000 + AHEAD_MS);
    assert_eq!(take(&c, 60_000).physical, 60_000);
}

#[test]
fn a_sealed_clock_gives_no_mark_at_or_past_its_exact_bound() {
    // D-158: a node that stops cleanly writes one millisecond past its last mark.
    let c = HlcClock::with_bound(3, 100_000).unwrap();
    assert_eq!(take(&c, 50_000).physical, 50_000);
    assert_eq!(c.seal(), 50_001);
    assert_eq!(c.bound(), Some(50_001));
    // The same millisecond still fits under it; the next one does not.
    assert_eq!(take(&c, 50_000), mark(50_000, 1, 3));
    assert_eq!(c.now(50_001), Next::AboveBound);
    // A mark received past the bound is sealed with it.
    c.update(mark(70_000, 0, 9));
    assert_eq!(c.seal(), 70_001);
}

#[test]
fn a_mark_taken_while_the_clock_seals_is_below_the_bound_or_refused() {
    // Threads take marks with a wall clock that keeps moving while another seals: every mark given
    // out is below the bound the seal returns.
    for round in 0..200u64 {
        let c = Arc::new(HlcClock::with_bound(3, u64::MAX - 1).unwrap());
        let wall = Arc::new(std::sync::atomic::AtomicU64::new(1_000 + round));
        let takers: Vec<_> = (0..4)
            .map(|_| {
                let (c, wall) = (c.clone(), wall.clone());
                std::thread::spawn(move || {
                    let mut given = Vec::new();
                    for _ in 0..2_000 {
                        let w = wall.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if let Next::Mark(m) = c.now(w) {
                            given.push(m.physical);
                        }
                    }
                    given
                })
            })
            .collect();
        std::thread::yield_now();
        let exact = c.seal();
        let given: Vec<u64> = takers.into_iter().flat_map(|t| t.join().unwrap()).collect();
        assert!(given.iter().all(|&m| m < exact), "a mark at or past {exact}");
    }
}

#[test]
fn timestamps_round_trip_and_keep_the_order() {
    let marks = [
        mark(0, 0, 0),
        mark(999, MAX_SEQ, 1023),
        mark(1_000, 0, 5),
        mark(1_700_000_000_123, 17, 9),
    ];
    for m in marks {
        assert_eq!(from_timestamp(to_timestamp(m)), m);
    }
    let ts: Vec<(u32, u32)> = marks.iter().map(|m| to_timestamp(*m)).collect();
    assert!(ts.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        to_timestamp(mark(1_700_000_000_123, 17, 9)),
        (1_700_000_000, (123 << 22) | (17 << 10) | 9)
    );
    // A timestamp the conversion never makes maps to the greatest mark not above it.
    assert_eq!(from_timestamp((5, 1000 << 22)), Hlc { physical: 5_999, logical: (1 << 22) - 1 });
    assert_eq!(from_timestamp((5, u32::MAX)), Hlc { physical: 5_999, logical: (1 << 22) - 1 });
}

#[test]
fn concurrent_received_marks_leave_the_clock_at_the_highest() {
    // Four threads take received marks at once, each its own growing series: whatever order their
    // updates land in, none takes the clock back, and it ends at the highest of them all.
    let clock = Arc::new(HlcClock::new(5).unwrap());
    let handles: Vec<_> = (0..4u32)
        .map(|t| {
            let clock = clock.clone();
            std::thread::spawn(move || {
                for i in 0..20_000u64 {
                    clock.update(mark(1_000 + i, t, 9));
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(clock.peek(), mark(1_000 + 19_999, 3, 5));
}

#[test]
fn the_last_physical_milliseconds_still_convert_in_order() {
    // FR-024 (audit A005-17): the physical part stops where a BSON timestamp's seconds do.
    assert_eq!(MAX_PHYSICAL, u64::from(u32::MAX) * 1000 + 999);
    let last = Hlc { physical: MAX_PHYSICAL, logical: 5 };
    let before = Hlc { physical: MAX_PHYSICAL - 1, logical: 5 };
    assert!(to_timestamp(before) < to_timestamp(last));
    assert_eq!(to_timestamp(last).0, u32::MAX);
    assert_eq!(from_timestamp(to_timestamp(last)), last);
    // A physical clock beyond it gives no mark past the limit.
    let c = HlcClock::new(1).unwrap();
    let Next::Mark(m) = c.now(MAX_PHYSICAL + 5_000) else { panic!("a mark") };
    assert_eq!(m.physical, MAX_PHYSICAL);
}

/// One core hears Group 0's report and the others take it from the clock of the node.
#[test]
fn a_report_of_group_0_is_left_for_every_core_of_the_node() {
    let c = HlcClock::new(1).unwrap();
    assert_eq!(c.report(), None);
    for (offset, came) in [(0, 0), (-130, 5), (400, 5), (i64::MAX, 9), (i64::MIN, 1 << 38)] {
        c.set_report(offset, Nanos::from_millis(came));
        let (kept, at) = c.report().unwrap();
        assert_eq!(at, Nanos::from_millis(came));
        assert_eq!(kept, offset.clamp(-8_388_607, 8_388_607));
    }
}
