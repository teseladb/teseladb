//! Where the next attempt of a leaf fragment runs (025 FR-025, FR-055): its range's leader as the routing table knows
//! it, or another of its voters, never a node the statement lost while it ran. A lost node may hang with its sockets
//! open (a silent peer counts as lost once, when it falls silent): an attempt sent there would never answer, and the
//! coordinator would hear of no new loss to run it elsewhere.
//!
//! The node's coordinator (`sql_dist` of the server) and the simulator's model of it take the choice from here. The
//! faulty variant `sql_retry_on_lost_node` takes the first node the routing table names, lost or not; the
//! simulator's `sql-exchange` workload, whose dead nodes hang, catches it as an exchange that stalls
//! (`sql_equivalence`).

use std::collections::BTreeSet;

/// The node that runs the next attempt of a leaf fragment whose range is led by `leader`, as the routing table knows
/// it, and replicated on `voters`: the leader, else the first voter, that is not one of `gone`, the nodes the
/// statement lost while it ran. `None` when every one of them is gone: the statement then fails with a retryable
/// error.
#[must_use]
pub fn next_attempt_node<N: Copy + Ord>(
    leader: Option<N>,
    voters: &[N],
    gone: &BTreeSet<N>,
) -> Option<N> {
    let mut nodes = leader.into_iter().chain(voters.iter().copied());
    if cfg!(teseladb_bug = "sql_retry_on_lost_node") {
        return nodes.next();
    }
    nodes.find(|node| !gone.contains(node))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_next_attempt_runs_on_the_leader_or_the_first_voter_the_statement_did_not_lose() {
        let none = BTreeSet::new();
        assert_eq!(next_attempt_node(Some(2_u32), &[1, 2, 3], &none), Some(2));
        let lost = BTreeSet::from([2_u32]);
        assert_eq!(next_attempt_node(Some(2), &[1, 2, 3], &lost), Some(1));
        assert_eq!(next_attempt_node(None, &[2, 3], &lost), Some(3));
        let all = BTreeSet::from([1_u32, 2, 3]);
        assert_eq!(next_attempt_node(Some(2), &[1, 2, 3], &all), None);
    }
}
