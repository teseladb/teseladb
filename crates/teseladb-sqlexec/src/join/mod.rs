//! The joins (025 FR-049, FR-050): the hash join and the nested loop join.

mod hash;
mod nested_loop;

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
