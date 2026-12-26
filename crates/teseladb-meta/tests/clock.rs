//! The clock rule as Group 0 applies it (005 FR-006): the offset of each node from the median of Group 0's voters, when
//! what its leader heard shows it. A node 400 ms off is set aside and one 100 ms off is not, and a single skewed clock,
//! even the leader's, only excludes itself.

use teseladb_meta::clock::{ClockBounds, MAX_CLOCK_OFFSET_MS, may_lead, reports};
use teseladb_types::NodeId;

const N: [NodeId; 4] = [NodeId(1), NodeId(2), NodeId(3), NodeId(4)];

/// The leader hears that `node` is `ahead` ms ahead of it, through frames that take `flight` ms each way.
fn heard(node: NodeId, ahead: i64, flight: i64) -> (NodeId, ClockBounds) {
    (node, ClockBounds { least: -ahead - flight, most: -ahead + flight })
}

/// Who may lead, for the leader N1 and the voters N1, N2 and N3.
fn lead(heard: &[(NodeId, ClockBounds)]) -> Vec<(NodeId, bool)> {
    reports(N[0], &N[..3], heard).into_iter().map(|(n, o)| (n, may_lead(o))).collect()
}

#[test]
fn a_node_400_ms_off_is_set_aside_and_one_100_ms_off_is_not() {
    assert_eq!(MAX_CLOCK_OFFSET_MS, 125);
    let clocks = [heard(N[1], 400, 0), heard(N[2], 100, 0), heard(N[3], -130, 0)];
    assert_eq!(lead(&clocks), [(N[0], true), (N[1], false), (N[2], true), (N[3], false)]);
    // The offsets are from the median, here that of N3.
    let offsets = reports(N[0], &N[..3], &clocks);
    assert_eq!(offsets, [(N[0], -100), (N[1], 300), (N[2], 0), (N[3], -230)]);
    // What the frames take opens the bounds, twice between two nodes that only the leader hears: what is shown is the
    // least that a node out is off, and the most that one within can be.
    let clocks = [heard(N[1], 400, 5), heard(N[2], 0, 5)];
    assert_eq!(reports(N[0], &N[..3], &clocks), [(N[0], -5), (N[1], 390), (N[2], -5)]);
}

#[test]
fn the_leaders_own_clock_can_be_the_wrong_one() {
    for off in [-1_000, 1_000] {
        let clocks = [heard(N[1], off, 0), heard(N[2], off + 10, 0)];
        assert_eq!(lead(&clocks), [(N[0], false), (N[1], true), (N[2], true)], "{off}");
    }
}

#[test]
fn a_node_that_is_no_voter_is_reported_and_does_not_move_the_median() {
    let clocks = [heard(N[1], 0, 0), heard(N[3], 4_000, 0)];
    assert_eq!(reports(N[0], &N[..3], &clocks), [(N[0], 0), (N[1], 0), (N[3], 4_000)]);
    // With an even count nobody can tell which middle clock is right.
    let clocks = [heard(N[1], 400, 0)];
    assert_eq!(lead(&clocks), [(N[0], false), (N[1], false)]);
    // Alone, a leader has nothing to say, voter or not.
    assert_eq!(reports(N[0], &N[..3], &[]), []);
    assert_eq!(reports(N[0], &[], &clocks), []);
    // One that no longer votes is not its own median: it is as far from the voters as any other.
    let clocks = [heard(N[1], 400, 0), heard(N[2], 400, 0)];
    assert_eq!(reports(N[0], &N[1..3], &clocks), [(N[0], -400), (N[1], 0), (N[2], 0)]);
}

/// A machine with too much to do reads the frames of a node hundreds of milliseconds late: its clock is within the margin
/// or not, nobody can tell, and it gets no report (one of 306 ms put a good node aside for two seconds, 26-12-2026).
#[test]
fn what_late_frames_do_not_show_is_not_reported() {
    let unknown = |node, most| (node, ClockBounds { least: i64::MIN, most });
    for late in [heard(N[1], 0, 306), unknown(N[1], 306), unknown(N[1], 3)] {
        let got = reports(N[0], &N[..3], &[late, heard(N[2], 0, 1)]);
        let told: Vec<NodeId> = got.iter().map(|(n, _)| *n).collect();
        assert_eq!(told, [N[0], N[2]], "{late:?}");
        assert!(got.iter().all(|(_, o)| o.abs() == 1), "{got:?}");
    }
    // It is ahead for sure, and how far nobody knows: no delay makes a clock look ahead of the one that reads its frames.
    let ahead = unknown(N[1], -1_000);
    let got = reports(N[0], &N[..3], &[ahead, heard(N[2], 0, 1)]);
    assert_eq!(got, [(N[0], -1), (N[1], 999), (N[2], -1)]);
}

#[test]
fn an_absurd_clock_only_skews_its_own_node() {
    let absurd = (N[1], ClockBounds { least: i64::MIN + 1, most: i64::MIN + 1 });
    assert_eq!(lead(&[absurd, heard(N[2], 0, 0)]), [(N[0], true), (N[1], false), (N[2], true)]);
}
