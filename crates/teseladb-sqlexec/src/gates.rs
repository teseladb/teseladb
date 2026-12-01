//! The gates of the SQL frames and of chained keyed stages (025 FR-043, FR-056, SC-017): a coordinator sends a node
//! frames or specifications of a protocol only once every node of the cluster that is not removed recorded that it
//! reads them.

/// Whether every node of `recorded` (the protocol each node that is not removed recorded in Group 0, `None` for a node
/// that recorded nothing yet) reads protocol `least`. A node that recorded nothing does not pass: what it speaks is
/// not known (a node of an older build may have just joined), and it records its versions on its first ticks with
/// Group 0, so the gate stays shut only for that moment.
pub fn every_node_at_least(recorded: impl IntoIterator<Item = Option<u16>>, least: u16) -> bool {
    recorded.into_iter().all(|protocol| match protocol {
        Some(protocol) => protocol >= least,
        // Faulty variant (025 FR-056, lane SIM1): a node that recorded nothing counts as reading every protocol; the
        // simulator's `sql-exchange` workload sends a chained stage to a node of the build before that just joined.
        None => cfg!(teseladb_bug = "sql_gate_counts_unrecorded_nodes"),
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_gate_opens_only_once_every_node_recorded_a_protocol_that_reaches_it() {
        assert!(every_node_at_least([Some(9), Some(10)], 9));
        assert!(!every_node_at_least([Some(9), Some(8)], 9), "a node of the build before");
        assert!(!every_node_at_least([Some(9), None], 8), "a node that recorded nothing yet");
        assert!(every_node_at_least([], 9), "no node that is not removed");
    }
}
