//! The joins (025 FR-049, FR-050): the hash join and the nested loop join.

mod bounds;
mod hash;
mod nested_loop;
mod ranges;

pub use bounds::{
    BoundsSink, BoundsTracker, KeyBounds, MOST_IN_VALUES, drops_unmatched_probe_rows,
};
pub use hash::HashJoin;
pub use nested_loop::NestedLoopJoin;

/// The kind of a join.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoinType {
    /// The pairs of rows whose keys are equal.
    Inner,
    /// The inner pairs and the left rows without a match, with nulls on the right.
    Left,
    /// The inner pairs and the right rows without a match, with nulls on the left.
    Right,
    /// The inner pairs and the rows of both sides without a match.
    Full,
    /// The left rows with a match, once each.
    Semi,
    /// The left rows without a match.
    Anti,
    /// Every pair.
    Cross,
}

/// The side whose rows go into the hash table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildSide {
    /// The left input builds; the right probes.
    Left,
    /// The right input builds; the left probes.
    Right,
}

/// The most bytes a build side goes whole to every partition with: the original's
/// `hash_join_single_partition_threshold`.
pub const BROADCAST_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// The most rows a build side goes whole to every partition with: the original's
/// `hash_join_single_partition_threshold_rows`.
pub const BROADCAST_MAX_ROWS: u64 = 128 * 1024;

/// Whether the build side of a join of `kind`, expected to hold `rows` rows of `bytes` bytes, goes whole to every
/// partition of the other side instead of both being repartitioned by their keys, as the original collects a build
/// side under its thresholds. Only where each partition can decide its rows alone: the kinds that never give the
/// build rows themselves (an outer join's unmatched build rows, or the rows of a semi or anti join that builds its
/// left side, would come once per partition), never a null-aware anti join, and never without statistics.
pub fn broadcasts_build(
    kind: JoinType,
    build: BuildSide,
    (rows, bytes): (u64, u64),
    null_aware: bool,
) -> bool {
    let gives_build_rows = match build {
        BuildSide::Left => {
            matches!(kind, JoinType::Left | JoinType::Full | JoinType::Semi | JoinType::Anti)
        }
        BuildSide::Right => matches!(kind, JoinType::Right | JoinType::Full),
    };
    !null_aware
        && !gives_build_rows
        && kind != JoinType::Cross
        && rows > 0
        && rows < BROADCAST_MAX_ROWS
        && bytes < BROADCAST_MAX_BYTES
}

/// The side that builds, by the rows the statistics of the ranges give (010 FR-029): the smaller, as the original's
/// join selection swaps the sides of every kind it can swap, semi and anti joins included (a semi or anti join that
/// builds its left side gives its matched or unmatched build rows at the end). A null-aware anti join (`NOT IN`)
/// always builds its right side, as the original never swaps it. Equal or unknown statistics keep the right side.
pub fn choose_build_side(
    kind: JoinType,
    left_rows: u64,
    right_rows: u64,
    null_aware: bool,
) -> BuildSide {
    match kind {
        JoinType::Semi | JoinType::Anti if null_aware => BuildSide::Right,
        _ if left_rows < right_rows => BuildSide::Left,
        _ => BuildSide::Right,
    }
}
