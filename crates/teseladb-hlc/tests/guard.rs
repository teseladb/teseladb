//! The clock rule a node applies to itself (005 FR-006, FR-007; D-004): what the frames of its peers and their echoes show
//! of its wall clock, its own jumps, Group 0's reports, and what of all that vouches for its marks.

use std::collections::BTreeMap;

use teseladb_hlc::{ClockBounds, ClockGuard, MAX_CLOCK_OFFSET_MS, PEER_WINDOW, shown};
use teseladb_types::{Nanos, NodeId};

fn at(ms: u64) -> Nanos {
    Nanos::from_millis(ms)
}

/// A frame of voter `peer`, `late` ms on its way, read at `ms` by a clock that reads `wall` and is `ahead` ms ahead of the
/// peer's.
fn frame(g: &mut ClockGuard, peer: u64, ahead: i64, late: i64, (ms, wall): (u64, u64)) {
    let sent = wall.checked_add_signed(-ahead - late).unwrap();
    g.observe(NodeId(peer), true, sent, wall, at(ms));
}

/// The same frame as a ping: it says too what the peer sees of this node's frames, which take `back` ms to go.
fn ping(g: &mut ClockGuard, peer: u64, ahead: i64, (late, back): (i64, i64), now: (u64, u64)) {
    frame(g, peer, ahead, late, now);
    g.told(NodeId(peer), back - ahead, at(now.0));
}

/// A guard that heard nodes 2 and 3 on time at 0 ms, with its clock at 10,000 ms, and nobody for the two seconds after.
fn a_guard_after_a_silence() -> ClockGuard {
    let mut g = ClockGuard::default();
    for peer in [2, 3] {
        ping(&mut g, peer, 0, (1, 1), (0, 10_000));
    }
    g.tick(at(0), 10_000);
    g.tick(at(2_000), 12_000);
    g
}

#[test]
fn a_jump_or_a_distant_median_sets_the_node_aside() {
    let mut g = ClockGuard::default();
    assert!(!g.in_margin(at(0)), "it has not read its clock");
    // Ticks of 10 ms with the wall clock following.
    g.tick(at(0), 1_000);
    assert!(g.in_margin(at(0)), "nothing known of the others yet");
    for t in 1..10u64 {
        g.tick(at(t * 10), 1_000 + t * 10);
    }
    assert!(g.in_margin(at(90)));
    // The wall clock jumps 400 ms in one tick: aside for a window.
    g.tick(at(100), 1_500);
    assert!(!g.in_margin(at(100)));
    assert!(!g.in_margin(at(100) + PEER_WINDOW));
    g.tick(at(110), 1_510);
    assert!(g.in_margin(at(1_101)), "the window passed");
    // Two peers show that this clock is 200 ms ahead: it is out of margin.
    for peer in [2, 3] {
        ping(&mut g, peer, 200, (1, 1), (1_200, 2_600));
    }
    assert!(!g.in_margin(at(1_200)));
    // What was heard more than a second ago stops counting.
    assert!(g.in_margin(at(1_200) + PEER_WINDOW + at(1)));
    ping(&mut g, 2, 0, (1, 1), (4_000, 5_400));
    assert!(g.in_margin(at(4_000)));
}

#[test]
fn the_median_counts_the_node_itself() {
    // Seed 23 of testkv heavy: node 1 1453 ms behind, node 2 142 ms behind node 0. The median
    // clock of the three is node 2's: it may lead; nodes 0 and 1 may not.
    let against = |pairs: &[(u64, i64)]| {
        let mut g = ClockGuard::default();
        g.tick(at(0), 100_000);
        for &(n, ahead) in pairs {
            ping(&mut g, n, ahead, (0, 0), (0, 100_000));
        }
        g
    };
    let n0 = against(&[(1, 1_453), (2, 142)]);
    let n1 = against(&[(0, -1_453), (2, -1_311)]);
    let n2 = against(&[(0, -142), (1, 1_311)]);
    assert_eq!(n2.offset(at(0)), Some(0));
    assert!(n2.in_margin(at(0)));
    assert_eq!(n0.offset(at(0)), Some(142));
    assert!(!n0.in_margin(at(0)) && !n1.in_margin(at(0)));
    // With a single peer nobody can tell which clock is wrong: it has to be near both, whether
    // it is ahead or behind.
    for ahead in [400, -400] {
        assert!(!against(&[(1, ahead)]).in_margin(at(0)), "{ahead}");
    }
    assert!(against(&[(1, 100)]).in_margin(at(0)));
}

/// What a frame that comes late says is that this clock is at most that far ahead: it shows nothing. Those of a run of
/// three nodes on a busy machine (26-12-2026): node 2's one on time leaves the window, and the ones after it came 257 and
/// 905 ms late; the only one of node 3, 191.
#[test]
fn late_frames_never_set_the_node_aside() {
    let mut g = a_guard_after_a_silence();
    for (ms, peer, late) in
        [(2_100, 2, 13), (2_352, 2, 257), (2_352, 3, 191), (3_006, 2, 905), (3_283, 2, 5_565)]
    {
        let wall = 10_000 + ms;
        frame(&mut g, peer, 0, late, (ms, wall));
        g.tick(at(ms), wall);
        assert!(g.in_margin(at(ms)) && g.vouched(at(ms)), "{late} ms late");
    }
    assert_eq!(g.peak_ms(), 13_283, "its clock is as good as before the silence");
    // Not even when each peer says that this node's frames come late too.
    for peer in [2, 3] {
        ping(&mut g, peer, 0, (700, 900), (3_300, 13_300));
    }
    g.tick(at(3_300), 13_300);
    assert!(g.in_margin(at(3_300)) && g.vouched(at(3_300)));
    // The next ones come on time.
    for peer in [2, 3] {
        ping(&mut g, peer, 0, (1, 1), (3_350, 13_350));
    }
    g.tick(at(3_350), 13_350);
    assert!(g.in_margin(at(3_350)) && g.vouched(at(3_350)));
}

/// A frame shows a clock that is behind at once: no delay makes it look so. That it is ahead, the peers tell it in the
/// ping that answers its own.
#[test]
fn a_clock_behind_goes_aside_with_a_frame_and_one_ahead_with_the_answer() {
    let now = (2_500, 12_500);
    let mut behind = a_guard_after_a_silence();
    for peer in [2, 3] {
        frame(&mut behind, peer, -400, 20, now);
    }
    behind.tick(at(now.0), now.1);
    assert!(!behind.in_margin(at(now.0)) && !behind.vouched(at(now.0)));

    let mut ahead = a_guard_after_a_silence();
    for peer in [2, 3] {
        frame(&mut ahead, peer, 400, 20, now);
    }
    ahead.tick(at(now.0), now.1);
    assert!(ahead.in_margin(at(now.0)), "its frames say the same as frames that come 420 ms late");
    for peer in [2, 3] {
        ahead.told(NodeId(peer), 20 - 400, at(now.0));
    }
    assert!(!ahead.in_margin(at(now.0)) && !ahead.vouched(at(now.0)));
}

/// Three nodes that ping each other, with clocks that do not move against each other and frames that come whenever they
/// want: what each one knows of its clock holds the truth at any time, so that it is never put aside for a delay, nor
/// vouched for with a clock that is out.
#[test]
fn no_delay_makes_a_node_wrong_about_its_clock() {
    for seed in 1..=90u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut random = |most: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % (most + 1)
        };
        // Within the margin of each other, at its edge or far away.
        let spread = [60, 140, 2_000][usize::try_from(seed % 3).unwrap()];
        let clocks: Vec<u64> = (0..3).map(|_| 1_000_000 + random(spread)).collect();
        let mut guards = vec![ClockGuard::default(); 3];
        // By time of arrival: to, from, the wall clock it was sent at and what the sender sees of the other's frames.
        let mut on_the_way: BTreeMap<(u64, u64), (usize, usize, u64, Option<i64>)> =
            BTreeMap::new();
        let (mut sent, mut verdicts) = (0, 0);
        for ms in (0..8_000u64).step_by(5) {
            while let Some(first) = on_the_way.first_entry().filter(|e| e.key().0 <= ms) {
                let (to, from, wall, seen) = first.remove();
                let peer = NodeId(from as u64);
                guards[to].observe(peer, true, wall, clocks[to] + ms, at(ms));
                if let Some(seen) = seen {
                    guards[to].told(peer, seen, at(ms));
                }
            }
            for node in 0..3 {
                let others: Vec<usize> = (0..3).filter(|o| *o != node).collect();
                if ms % 100 == node as u64 * 5 {
                    for &to in &others {
                        let late = if random(9) < 6 { random(3) } else { random(5_000) };
                        let seen = guards[node].seen(NodeId(to as u64), at(ms));
                        sent += 1;
                        on_the_way.insert((ms + late, sent), (to, node, clocks[node] + ms, seen));
                    }
                }
                guards[node].tick(at(ms), clocks[node] + ms);
                let mut truth = Vec::new();
                for (peer, b) in guards[node].heard(at(ms)) {
                    let ahead =
                        clocks[node] as i64 - clocks[usize::try_from(peer.0).unwrap()] as i64;
                    assert!(
                        b.least <= ahead && ahead <= b.most,
                        "seed {seed}, {ms} ms: {ahead} in {b:?}"
                    );
                    truth.push(ClockBounds { least: ahead, most: ahead });
                }
                let ok = shown(&truth).is_none_or(|o| o.abs() <= MAX_CLOCK_OFFSET_MS);
                let g = &guards[node];
                assert!(
                    g.in_margin(at(ms)) || !ok,
                    "seed {seed}, {ms} ms: aside with a good clock"
                );
                if truth.len() == 2 && g.vouched(at(ms)) {
                    assert!(ok, "seed {seed}, {ms} ms: vouched for and out of margin");
                    verdicts += 1;
                }
            }
        }
        assert!(verdicts > 0, "seed {seed}: the clock in the middle was never vouched for");
    }
}

/// The time a frame takes counts against both bounds: within the margin the clock is vouched for, and past it nobody can
/// tell.
#[test]
fn a_clock_is_vouched_for_while_its_frames_take_less_than_the_margin() {
    for (flight, vouched) in [(1, true), (100, true), (125, true), (126, false)] {
        let mut g = ClockGuard::default();
        for peer in [2, 3] {
            ping(&mut g, peer, 0, (flight, flight), (0, 10_000));
        }
        g.tick(at(0), 10_000);
        assert_eq!((g.in_margin(at(0)), g.vouched(at(0))), (true, vouched), "{flight} ms each way");
    }
}

#[test]
fn a_report_of_group_0_out_of_margin_sets_the_node_aside_for_a_window() {
    let now = Nanos::from_secs(5);
    let mut g = ClockGuard::default();
    g.tick(now, 10_000);
    g.report(MAX_CLOCK_OFFSET_MS, now);
    assert!(g.in_margin(now), "125 ms is still inside");
    g.report(-(MAX_CLOCK_OFFSET_MS + 1), now);
    assert!(!g.in_margin(now) && !g.in_margin(now + PEER_WINDOW));
    assert!(g.in_margin(now + PEER_WINDOW + Nanos(1)), "an old report no longer counts");
    g.report(30, now + PEER_WINDOW);
    assert!(g.in_margin(now + PEER_WINDOW));
    // One that another core of the node left there before is not news.
    g.report(400, now);
    assert!(g.in_margin(now + PEER_WINDOW));
}

/// Group 0 looks at a clock through frames of up to a second ago: what it says right after a jump is of the clock before.
#[test]
fn a_report_in_the_second_after_a_jump_vouches_for_nothing() {
    let mut g = ClockGuard::default();
    g.tick(at(0), 10_000);
    g.report(0, at(5));
    g.tick(at(10), 16_000);
    // Another core that still has the one from before, and a new one of a leader that has not heard this clock since.
    for came in [5, 11, 400] {
        g.report(0, at(came));
        g.tick(at(came.max(11)), 15_990 + came.max(11));
        assert!(!g.vouched(at(came.max(11))), "the one of {came} ms");
    }
    g.tick(at(1_100), 17_090);
    assert!(g.in_margin(at(1_100)) && !g.vouched(at(1_100)), "alone, it is its own median");
    assert_eq!(g.peak_ms(), 0);
    g.report(0, at(1_110));
    assert!(g.vouched(at(1_110)), "the jump's second is over");
}

#[test]
fn a_node_knows_whether_other_clocks_vouch_for_its_own() {
    // 005 FR-006: a node assigns marks only while the last verdict of other clocks (peers heard
    // in the last second, a recent report of Group 0) is in margin; a silence keeps that verdict
    // (an idle group sends no heartbeats), a start or a jump clears it.
    let now = Nanos::from_secs(9);
    let mut g = ClockGuard::default();
    assert!(!g.vouched(now), "after a restart it knows nothing");
    frame(&mut g, 2, 0, 10, (9_000, 1_010));
    assert!(!g.vouched(now), "its peer has not told what it sees of this clock");
    g.told(NodeId(2), 10, now);
    assert!(g.vouched(now));
    g.tick(now, 1_010);
    // An idle group sends no heartbeats: the verdict stands.
    assert!(g.vouched(now + Nanos(PEER_WINDOW.0 * 10)));
    let mut r = ClockGuard::default();
    r.report(10, now);
    assert!(r.vouched(now));
    r.report(400, now);
    assert!(!r.vouched(now), "a report out of margin");
    // A jump of its wall clock makes it unknown again: alone, a node whose clock jumped would be
    // its own median once the jump's second is over, with nothing to check it against.
    g.tick(at(19_000), 30_000);
    assert!(!g.vouched(at(19_000)), "its clock jumped since it last heard another");
    ping(&mut g, 2, 0, (5, 5), (20_000, 31_000));
    assert!(!g.vouched(at(20_000)), "what its peer saw may be the clock before the jump");
    ping(&mut g, 2, 0, (5, 5), (20_001, 31_001));
    assert!(g.vouched(at(20_001)));
    // Out of margin with the only clock it hears, then a silence: still not vouched for.
    ping(&mut g, 2, -6_000, (1, 1), (20_002, 31_002));
    g.tick(at(20_002), 31_002);
    assert!(!g.vouched(at(20_002) + Nanos(PEER_WINDOW.0 * 3)));
}

#[test]
fn a_clock_not_known_yet_is_no_sample() {
    // Seed 512 of range-docs heavy: a core restarted and not ticked yet took a frame with its wall
    // clock still at 0; the absurd offset made the median its own clock while it was 1.9 s off.
    let now = Nanos::from_secs(13);
    let mut g = ClockGuard::default();
    g.observe(NodeId(3), true, 1_800_000_011_714, 0, now);
    g.observe(NodeId(4), true, 0, 1_800_000_013_814, now);
    assert_eq!(g.heard(now), vec![], "neither says anything");
    ping(&mut g, 2, 1_865, (0, 0), (13_000, 1_800_000_013_814));
    assert!(!g.vouched(now) && !g.in_margin(now), "1.9 s from the only clock it heard");
}

/// The middle of the bounds: what the frames take each way goes away if it is the same.
#[test]
fn the_offset_is_the_median_of_the_clocks_heard_in_the_last_second() {
    let now = Nanos::from_secs(20);
    let mut g = ClockGuard::default();
    assert_eq!(g.offset(now), None, "no peer heard");
    // A report of Group 0 is not a peer's clock: still no offset of its own.
    g.report(40, now);
    assert_eq!(g.offset(now), None);
    // This clock 300 ms and 90 ms ahead of two peers: offsets 0, 90 and 300, median 90.
    ping(&mut g, 2, 300, (30, 30), (20_000, 50_000));
    ping(&mut g, 3, 90, (30, 30), (20_000, 50_000));
    assert_eq!(g.offset(now), Some(90));
    assert_eq!(g.offset(now + PEER_WINDOW), Some(90), "a second still counts");
    assert_eq!(g.offset(now + PEER_WINDOW + Nanos(1)), None, "older samples do not");
    // Before a peer tells what it sees, the frames' flight counts as offset.
    let mut one_way = ClockGuard::default();
    frame(&mut one_way, 2, 90, 30, (20_000, 50_000));
    frame(&mut one_way, 3, 90, 30, (20_000, 50_000));
    assert_eq!(one_way.offset(now), Some(120));
}

/// The least of a peer's samples in the last second is what this node tells it, whether it votes or not: the peer needs it
/// for its own rule. Only a voter's clock makes the median.
#[test]
fn a_node_that_does_not_vote_is_heard_and_does_not_count() {
    let mut g = ClockGuard::default();
    g.tick(at(0), 10_000);
    assert_eq!(g.seen(NodeId(9), at(0)), None);
    for (ms, sent) in [(0, 9_960), (400, 10_390), (800, 9_900)] {
        g.observe(NodeId(9), false, sent, 10_000 + ms, at(ms));
    }
    assert_eq!(g.seen(NodeId(9), at(800)), Some(10));
    assert_eq!(g.seen(NodeId(9), at(1_401)), Some(900), "the one of 400 ms is out of the window");
    assert_eq!(g.seen(NodeId(9), at(1_801)), None);
    // Three of them, 5 s away, more than the voters.
    for node in [7, 8, 9] {
        g.observe(NodeId(node), false, 5_800, 10_800, at(800));
        g.told(NodeId(node), -5_000, at(800));
    }
    for peer in [2, 3] {
        ping(&mut g, peer, 0, (1, 1), (800, 10_800));
    }
    assert!(g.in_margin(at(800)) && g.vouched(at(800)));
    assert_eq!(g.offset(at(800)), Some(0));
    let heard: Vec<u64> = g.heard(at(800)).iter().map(|(n, _)| n.0).collect();
    assert_eq!(heard, [2, 3, 7, 8, 9], "Group 0's leader reports to all of them");
}

/// Every 30 s the host of a virtual machine sets its hour, and with much to do it does so late: the wall clock went 1 to 7
/// ms back for every node on it at once, and each one handed all its ranges over (fresh_cluster, 26-12-2026).
#[test]
fn a_wall_clock_set_back_a_little_stands_still_until_it_passes() {
    let mut g = ClockGuard::default();
    ping(&mut g, 2, 0, (0, 0), (0, 10_000));
    assert_eq!(g.tick(at(0), 10_000), 10_000);
    assert_eq!(g.tick(at(100), 10_100), 10_100);
    // 7 ms back.
    for (ms, wall, goes_by) in [
        (101, 10_094, 10_100),
        (106, 10_099, 10_100),
        (107, 10_100, 10_100),
        (108, 10_101, 10_101),
        (200, 10_193, 10_193),
    ] {
        assert_eq!(g.tick(at(ms), wall), goes_by, "at {ms}");
        assert!(g.in_margin(at(ms)) && g.vouched(at(ms)), "at {ms}");
        assert_eq!(g.reasons(at(ms)).behind_ms, 0);
        assert_eq!(g.peak_ms(), goes_by);
    }
    // As much as the margin in one step is no jump yet.
    assert_eq!(g.tick(at(200), 10_068), 10_193);
    assert!(g.in_margin(at(200)));
    // A second step takes it further back than the margin: it is aside with the hour it reads, until it is within the
    // margin of its peak again.
    assert_eq!(g.tick(at(210), 9_968), 9_968);
    assert!(!g.in_margin(at(210)));
    assert_eq!(g.reasons(at(210)).behind_ms, 225);
    assert_eq!(g.tick(at(309), 10_067), 10_067);
    assert!(!g.in_margin(at(309)));
    assert_eq!(g.tick(at(310), 10_068), 10_193);
    assert!(g.in_margin(at(310)));
    assert_eq!(g.tick(at(500), 10_258), 10_258);
}

#[test]
fn a_wall_clock_that_went_back_stays_aside_until_it_nears_its_peak() {
    // 005 FR-005, FR-006: the node keeps the highest wall clock it read while in margin; after a
    // jump back it assigns no mark and serves no lease read until its wall clock is within the margin of it, also
    // when the clocks of a majority jumped together and stay within margin of each other.
    let mut g = ClockGuard::default();
    let hear = |g: &mut ClockGuard, ms: u64, wall: u64| ping(g, 2, 0, (0, 0), (ms, wall));
    assert_eq!(g.peak_ms(), 0, "nothing read yet");
    g.tick(at(0), 10_000);
    assert_eq!(g.peak_ms(), 0, "no other clock heard: nothing confirms this one");
    hear(&mut g, 50, 10_050);
    g.tick(at(100), 10_100);
    assert_eq!(g.peak_ms(), 10_100);
    // NTP steps the wall clock back 2 s: the node is aside past the jump's second.
    g.tick(at(200), 8_200);
    assert_eq!(g.peak_ms(), 10_100);
    hear(&mut g, 1_250, 9_250);
    g.tick(at(1_300), 9_300);
    assert!(!g.in_margin(at(1_300)), "its wall clock is below its peak");
    assert_eq!(g.peak_ms(), 10_100, "no peak while aside");
    hear(&mut g, 2_150, 10_150);
    g.tick(at(2_200), 10_200);
    assert!(g.in_margin(at(2_200)));
    assert_eq!(g.peak_ms(), 10_200);
    // Once the other clocks fall silent (an idle group), what it heard still counts.
    g.tick(at(4_300), 12_300);
    assert_eq!(g.peak_ms(), 12_300);
    // A jump makes it a clock nobody vouched for: no peak until it hears another clock again,
    // also once the jump's second is over and, alone, it is its own median.
    g.tick(at(4_400), 14_400);
    g.tick(at(5_500), 15_500);
    assert!(g.in_margin(at(5_500)) && !g.vouched(at(5_500)));
    assert_eq!(g.peak_ms(), 12_300);
    g.report(10, at(5_600));
    g.tick(at(5_600), 15_600);
    assert_eq!(g.peak_ms(), 15_600, "a report of Group 0 in margin vouches for it");
    // A wall clock that jumps forward while out of margin does not raise the peak.
    g.report(400, at(5_700));
    g.tick(at(5_700), 25_000);
    assert_eq!(g.peak_ms(), 15_600);
}

#[test]
fn a_clock_out_of_margin_raises_no_peak_while_it_hears_nobody() {
    // Seed 4976 of range-docs heavy at 200 %: a node restarted with its wall clock 4 s ahead heard
    // its only peer and was out of margin; once that peer fell silent for a second it was its own
    // median again and kept its wall clock as its peak, which took its HLC and the bound on disk
    // 4 s ahead. The last verdict of the other clocks stands for the peak while nobody is heard;
    // leading still follows the median of what it hears, so that a cluster where every node is
    // out of margin elects a leader once it hears nobody.
    let mut g = ClockGuard::default();
    g.tick(at(0), 14_000);
    frame(&mut g, 2, 4_000, 0, (0, 14_000));
    g.tick(at(10), 14_010);
    assert!(!g.vouched(at(10)), "its peer has not told what it sees");
    ping(&mut g, 2, 4_000, (0, 0), (100, 14_100));
    g.tick(at(110), 14_110);
    assert!(!g.vouched(at(110)) && !g.in_margin(at(110)), "4 s from its only peer");
    g.tick(at(3_000), 17_000);
    assert!(g.in_margin(at(3_000)), "alone, it is its own median");
    assert_eq!(g.peak_ms(), 0, "but nothing vouched for its clock");
    // Heard again within the margin, its clock counts again, also through a silence.
    ping(&mut g, 2, 50, (0, 0), (3_100, 17_100));
    g.tick(at(3_100), 17_100);
    assert_eq!(g.peak_ms(), 17_100);
    g.tick(at(5_000), 19_000);
    assert_eq!(g.peak_ms(), 19_000, "the last verdict was in margin");
}

#[test]
fn samples_taken_before_a_jump_vouch_for_nothing_after_it() {
    // Seed 313 of `multirange` (plan `heavy` at 200 %): a leader's wall clock jumped 6 s ahead
    // while it was cut off. The samples of its peers from just before the jump still counted for
    // a second and said it was in margin; once they expired, that verdict stood, the node took
    // its wall clock as vouched for and carried it into the cluster time (005 FR-006).
    let mut g = ClockGuard::default();
    g.tick(at(4_000), 4_000);
    for peer in [2, 3] {
        ping(&mut g, peer, 0, (0, 0), (4_000, 4_000));
    }
    g.report(0, at(4_000));
    g.tick(at(4_000), 4_000);
    assert!(g.vouched(at(4_000)));
    g.tick(at(4_010), 10_010);
    assert!(!g.vouched(at(4_010)), "its peers measured the clock before the jump");
    g.tick(at(5_020), 11_020);
    assert!(g.in_margin(at(5_020)), "alone, it is its own median");
    assert!(!g.vouched(at(5_020)), "and nothing vouches for it");
    assert_eq!(g.peak_ms(), 4_000, "its peak stays below the jump");
}

/// A peer goes on telling for a second what it saw of the clock before it jumped. This node's own samples of after it say
/// that it is behind, or leave the matter open.
#[test]
fn what_the_others_saw_before_a_jump_vouches_for_nothing_after_it() {
    for by in [-6_000_i64, 6_000] {
        let mut g = ClockGuard::default();
        g.tick(at(0), 20_000);
        for peer in [2, 3] {
            ping(&mut g, peer, 0, (1, 1), (0, 20_000));
        }
        g.tick(at(10), 20_010);
        assert!(g.vouched(at(10)));
        for ms in (20..=1_500u64).step_by(20) {
            let wall = (20_000 + ms).checked_add_signed(by).unwrap();
            g.tick(at(ms), wall);
            for peer in [2, 3] {
                frame(&mut g, peer, by, 1, (ms, wall));
                g.told(NodeId(peer), 1, at(ms));
            }
            g.tick(at(ms), wall);
            assert!(!g.vouched(at(ms)), "{by} ms, {ms} ms after it started");
        }
        assert_eq!(g.peak_ms(), 20_010);
    }
}

/// What the node's log says when a core goes aside.
#[test]
fn the_reasons_say_what_each_clock_shows() {
    let mut g = a_guard_after_a_silence();
    let now = at(2_500);
    ping(&mut g, 2, 300, (20, 10), (2_500, 12_500));
    frame(&mut g, 3, 300, 5, (2_500, 12_500));
    g.report(290, now);
    let r = g.reasons(now);
    assert_eq!((r.jumped, r.behind_ms, r.report), (None, 0, Some(290)));
    let peers = vec![
        (NodeId(2), ClockBounds { least: 290, most: 320 }),
        (NodeId(3), ClockBounds { least: i64::MIN, most: 305 }),
    ];
    assert_eq!(r.peers, peers);
    // Two seconds back, 40 ms later.
    g.tick(at(2_540), 10_540);
    let r = g.reasons(at(2_600));
    assert_eq!((r.jumped, r.behind_ms, r.report), (Some(at(60)), 1_460, None));
    assert!(r.peers.is_empty());
}

/// What a set of bounds shows: the least that puts the clock out, or the most it can be while it is in.
#[test]
fn what_is_shown_is_the_bound_that_shows_it() {
    let b = |least, most| ClockBounds { least, most };
    assert_eq!(shown(&[]), None, "nobody heard");
    assert_eq!(shown(&[b(390, 410), b(380, 405)]), Some(380), "ahead of the two");
    assert_eq!(shown(&[b(-410, -390), b(-900, -380)]), Some(-380), "behind the two");
    assert_eq!(shown(&[b(390, 410), b(-3, 5)]), Some(5), "one of them is the wrong one");
    assert_eq!(shown(&[b(-20, 5), b(-9, 3)]), Some(-9), "in, and that far at most");
    assert_eq!(shown(&[b(i64::MIN, 700), b(i64::MIN, 300)]), None, "late, or ahead");
    assert_eq!(shown(&[b(100, 140)]), None, "at the edge");
    assert_eq!(shown(&[b(126, 126)]), Some(126));
    assert_eq!(shown(&[b(125, 125)]), Some(125));
}
