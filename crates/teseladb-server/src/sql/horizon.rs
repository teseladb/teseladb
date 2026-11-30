//! The history an open SQL cursor reads (025 FR-023, T229): a statement reads every range at one mark, and an open
//! cursor does not hold the ranges' GC threshold back, as no MQL cursor does (the threshold is the clock less
//! `teselaHistoryRetention`, whatever reads are open). Once the threshold of a range the statement reads passes its
//! mark, the compaction may drop versions the statement sees, so the statement fails with `SnapshotTooOld` (239) at
//! its next ask and lets go of everything it holds, whether its next rows would read that range again or come from
//! operators that already read it (a sort, an aggregation).
//!
//! The ranges are asked only once the threshold may have passed the mark: the clock less the retention is past it.
//! Until then each `getMore` costs no message.

use std::time::Instant;

use teseladb_hlc::Hlc;
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::parameters::{HISTORY_RETENTION, history_retention_ms};
use teseladb_wire::error::{CommandError, SNAPSHOT_TOO_OLD};

use crate::backend::ServerBackend;

/// Whether the GC threshold of a range may have passed `mark` at cluster time `now_ms` with `retention_ms` of history:
/// a threshold is the cluster time of its round less the retention, never later than `now_ms` less it.
#[must_use]
pub fn may_have_passed(now_ms: u64, retention_ms: u64, mark: Hlc) -> bool {
    now_ms.saturating_sub(retention_ms) > mark.physical
}

/// Whether a range whose GC threshold is `threshold` still keeps what a read at `mark` sees: a read below the
/// threshold is refused by the range itself (`teseladb_range::host`, FR-013).
#[must_use]
pub fn keeps(threshold: Hlc, mark: Hlc) -> bool {
    mark >= threshold
}

/// The error of a statement whose mark the history left behind.
#[must_use]
pub fn too_old() -> CommandError {
    CommandError::new(
        SNAPSHOT_TOO_OLD,
        "the history the statement reads at its mark is gone: the GC threshold passed it",
    )
}

/// The mark of a statement and the ranges it reads, which each ask of its cursor checks.
#[derive(Debug)]
pub struct Horizon {
    backend: ServerBackend,
    mark: Hlc,
    /// A key of each range the statement reads (its first key of the table there).
    keys: Vec<Vec<u8>>,
}

impl Horizon {
    /// The horizon of a statement at `mark` over the ranges that hold `keys`, asked with `backend`.
    #[must_use]
    pub fn new(backend: ServerBackend, mark: Hlc, keys: Vec<Vec<u8>>) -> Horizon {
        Horizon { backend, mark, keys }
    }

    /// Whether the statement may go on: `Ok` while every range it reads keeps its mark.
    ///
    /// # Errors
    ///
    /// `SnapshotTooOld` (239) once a range's threshold passed the mark; a range's error when it could not be asked
    /// before `deadline`.
    pub fn check(&mut self, deadline: Option<Instant>) -> Result<(), CommandError> {
        if self.keys.is_empty() {
            return Ok(());
        }
        // A retention the node cannot read is taken as none: the ranges are asked.
        let retention = self
            .backend
            .cluster_parameters()
            .map(|p| history_retention_ms(p.get(HISTORY_RETENTION).map(Vec::as_slice)))
            .unwrap_or(0);
        if !may_have_passed(self.backend.now_ms(), retention, self.mark) {
            return Ok(());
        }
        for key in &self.keys {
            let threshold = self.backend.range_gc_threshold(key, deadline)?;
            if !keeps(threshold, self.mark) {
                return Err(too_old());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn h(physical: u64, logical: u32) -> Hlc {
        Hlc { physical, logical }
    }

    #[test]
    fn within_the_retention_no_threshold_can_have_passed_the_mark() {
        assert!(!may_have_passed(10_000, 1_000, h(9_500, 0)));
        assert!(
            !may_have_passed(10_000, 1_000, h(9_000, 7)),
            "the threshold at most reaches the mark"
        );
        assert!(
            !may_have_passed(500, 1_000, h(0, 0)),
            "a clock below the retention has no threshold"
        );
    }

    #[test]
    fn past_the_retention_the_ranges_are_asked() {
        assert!(may_have_passed(10_000, 1_000, h(8_999, 9)));
    }

    #[test]
    fn a_range_keeps_a_mark_at_or_above_its_threshold() {
        assert!(keeps(h(100, 0), h(100, 0)));
        assert!(keeps(h(100, 0), h(100, 1)));
        assert!(!keeps(h(100, 1), h(100, 0)));
        assert!(!keeps(h(101, 0), h(100, 9)));
    }

    #[test]
    fn the_error_is_snapshot_too_old() {
        assert_eq!(too_old().code.code, 239);
    }
}
