//! The clock rule as Group 0 applies it (005 FR-006, D-004): every 500 ms its leader reports to each node the offset of its
//! clock from the median of Group 0's voters (`ClockReport`), if what it heard of them shows it. A node more than
//! [`MAX_CLOCK_OFFSET_MS`] away cannot lead any range, so a single skewed clock, even the leader's, only excludes itself.
//! Each node also applies the rule to itself with the clocks of its peers ([`teseladb_hlc::ClockGuard`]), without waiting
//! for Group 0.

use teseladb_types::NodeId;

pub use teseladb_hlc::{ClockBounds, MAX_CLOCK_OFFSET_MS, PEER_WINDOW, may_lead, shown};

/// The offset of each node from the median of `voters`' clocks, given the bounds of the leader's clock minus each one's
/// that it `heard`. A node whose bounds show neither that it is within the margin nor that it is out gets no report, and
/// one that is not heard neither; a voter that is not heard does not count for the median.
#[must_use]
pub fn reports(
    leader: NodeId,
    voters: &[NodeId],
    heard: &[(NodeId, ClockBounds)],
) -> Vec<(NodeId, i64)> {
    let own = (leader, ClockBounds { least: 0, most: 0 });
    let clocks: Vec<(NodeId, ClockBounds)> =
        heard.iter().copied().filter(|(n, _)| *n != leader).chain([own]).collect();
    let mut out: Vec<(NodeId, i64)> = clocks
        .iter()
        .filter_map(|&(node, of)| {
            let others: Vec<ClockBounds> = clocks
                .iter()
                .filter(|(v, _)| *v != node && voters.contains(v))
                .map(|&(_, voter)| minus(voter, of))
                .collect();
            Some((node, shown(&others)?))
        })
        .collect();
    out.sort_unstable();
    out
}

/// The bounds of `b`'s clock minus `a`'s, from those of a third clock minus each: `(c - a) - (c - b)`. What is not known of
/// one is not known of the difference.
fn minus(a: ClockBounds, b: ClockBounds) -> ClockBounds {
    let least = if a.least == i64::MIN { i64::MIN } else { a.least.saturating_sub(b.most) };
    let most = if b.least == i64::MIN { i64::MAX } else { a.most.saturating_sub(b.least) };
    ClockBounds { least, most }
}
