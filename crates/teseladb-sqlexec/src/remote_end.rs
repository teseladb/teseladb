//! The remote side of the liveness of a statement (025 FR-025): a fragment or a partition of a keyed stage that runs
//! on another node than its coordinator ends, and lets go of its sender, its credit, its frames and its memory, once
//! its node lost the coordinator's (a link that broke, or a peer that fell silent). Nobody would take what it gives
//! and nobody would end it.
//!
//! The node's fragments (`sql_fragments` of the server) and partitions (`sql_stage`), and the simulator's model of
//! them, take the decision from here. The faulty variant `sql_fragment_outlives_coordinator` keeps them running; the
//! simulator's `sql-exchange` workload catches what they still hold with its `sql_resources` checker.

/// Whether a fragment or a partition ends now because of its coordinator: `coordinator_alive` is whether its node
/// still has the coordinator's node (not lost since the statement began to exchange with it).
#[must_use]
pub fn ends_without_coordinator(coordinator_alive: bool) -> bool {
    !coordinator_alive && !cfg!(teseladb_bug = "sql_fragment_outlives_coordinator")
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_fragment_ends_once_its_node_lost_the_coordinator_and_only_then() {
        assert!(ends_without_coordinator(false));
        assert!(!ends_without_coordinator(true));
    }
}
