//! What became of the dynamic filters of this process (025 FR-052), step by step: the bounds a join produced, the
//! filters sent and received, the pieces planned with or without them, the part of each piece the views or the cores
//! read, and the blocks their zone maps were checked against, with why a block was not ruled out. A test that expects
//! blocks ruled out prints them when none was ([`report`]).

use std::sync::atomic::{AtomicU64, Ordering};

/// A step of a dynamic filter's life, or a reason it went no further.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A join's build side was whole and its sink got its bounds (one per call).
    BoundsProduced,
    /// A key column's bounds that no filter could carry (no literal names their type, or a NaN).
    BoundsUntravelled,
    /// A join's sink found the coordinator's hub held elsewhere: its bounds went nowhere.
    HubBusy,
    /// A keyed stage's partition sent its bounds to the coordinator.
    PartitionBoundsSent,
    /// The coordinator had the bounds of every partition of a keyed join and sent their union.
    PartitionBoundsJoined,
    /// A filter went to a leaf fragment (one per fragment).
    FilterSent,
    /// A filter was not sent to a fragment that had already ended.
    FragmentEndedFirst,
    /// A fragment received a filter.
    FilterReceived,
    /// Pieces a fragment had already planned (or sent away) when one of its filters came.
    PiecesPlannedBeforeFilter,
    /// Pieces a fragment still had to plan when one of its filters came.
    PiecesLeftForFilter,
    /// A piece planned (here or away) without any dynamic filter.
    PieceWithoutFilters,
    /// A piece planned with dynamic filters.
    PieceWithFilters,
    /// A piece being read took a filter the fragment received after planning it.
    FilterTakenByRunningPiece,
    /// A filter of a piece that is on no column of its scan (`DynamicFilter::on_scan` gave none).
    FilterNotOnScan,
    /// A filter on a scan column that gives no query filter (its bounds do not compare with the column's type).
    NoPrefilter,
    /// A piece whose scan was given a query filter from its dynamic filters.
    PrefilterOnScan,
    /// A query filter the stored documents could not take: the scan read without it.
    PrefilterRefused,
    /// A filtered part of a piece at its mark that a view served.
    PartByView,
    /// A filtered part a view declined that the range's core read with the filter and its zone maps.
    PartByCore,
    /// A filtered part read by the plain scan, with no zone map consulted.
    PartByPlainScan,
}

impl Step {
    /// Every step, in the order of [`counts`].
    pub const ALL: [Step; STEPS] = [
        Step::BoundsProduced,
        Step::BoundsUntravelled,
        Step::HubBusy,
        Step::PartitionBoundsSent,
        Step::PartitionBoundsJoined,
        Step::FilterSent,
        Step::FragmentEndedFirst,
        Step::FilterReceived,
        Step::PiecesPlannedBeforeFilter,
        Step::PiecesLeftForFilter,
        Step::PieceWithoutFilters,
        Step::PieceWithFilters,
        Step::FilterTakenByRunningPiece,
        Step::FilterNotOnScan,
        Step::NoPrefilter,
        Step::PrefilterOnScan,
        Step::PrefilterRefused,
        Step::PartByView,
        Step::PartByCore,
        Step::PartByPlainScan,
    ];
}

/// How many steps [`Step`] has.
pub const STEPS: usize = 20;

static COUNTS: [AtomicU64; STEPS] = [const { AtomicU64::new(0) }; STEPS];

/// Counts `n` of `step`.
pub(crate) fn note(step: Step, n: u64) {
    COUNTS[step as usize].fetch_add(n, Ordering::Relaxed);
}

/// Each step's count in this process since it started, in the order of [`Step::ALL`].
#[must_use]
pub fn counts() -> Vec<(Step, u64)> {
    Step::ALL.iter().map(|&s| (s, COUNTS[s as usize].load(Ordering::Relaxed))).collect()
}

/// Every count of the filters' life, those of the server and the blocks checked by the scans and the cores, one per
/// line: what a test prints when no block was ruled out.
#[must_use]
pub fn report() -> String {
    use teseladb_wire::commands::sql::scan;
    let mut out: String =
        counts().iter().map(|(step, n)| format!("{step:?}: {n}\n")).collect::<String>();
    for (name, n) in [
        ("BlocksChecked", scan::blocks_checked_total()),
        ("BlocksPruned", scan::blocks_pruned_total()),
        ("BlocksZoneUnknown", scan::blocks_zone_unknown_total()),
        ("BlocksFieldAbsent", scan::blocks_field_absent_total()),
        ("CoreBlocksChecked", crate::pushed::core_blocks_checked_total()),
        ("CoreBlocksPruned", crate::pushed::core_blocks_pruned_total()),
    ] {
        out.push_str(&format!("{name}: {n}\n"));
    }
    for (cut, n) in crate::sql::pieces::cut_counts() {
        out.push_str(&format!("Pieces{cut:?}: {n}\n"));
    }
    out
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn each_step_counts_apart_and_the_report_names_every_one() {
        let before = counts();
        note(Step::FilterReceived, 2);
        note(Step::PieceWithFilters, 1);
        let after = counts();
        for ((step, was), (_, now)) in before.iter().zip(&after) {
            let added = match step {
                Step::FilterReceived => 2,
                Step::PieceWithFilters => 1,
                _ => 0,
            };
            assert!(now - was >= added, "{step:?}");
        }
        let report = report();
        for step in Step::ALL {
            assert!(report.contains(&format!("{step:?}: ")), "{step:?} in {report}");
        }
        assert!(report.contains("BlocksChecked: ") && report.contains("CoreBlocksChecked: "));
    }
}
