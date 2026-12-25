//! The leader of a range carries out the replica changes Group 0 records (005 FR-016, 001
//! `SetReplicas` and `ReplicasSettled`): the balancer on Group 0's leader decides them, Group 0
//! keeps the range's replicas in its descriptor, and the range's leader brings its Raft
//! configuration there one change at a time: it adds the new nodes as learners, promotes each
//! learner once it has the log up to the commit index, removes the nodes that left (never
//! itself, and a voter only once every new node votes), and then tells Group 0 that the change settled.

use teseladb_meta::group0::RangeDesc;
use teseladb_raft::{ConfChange, ConfChangeKind, ConfState};
use teseladb_types::NodeId;

/// The next thing the range's leader does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A configuration change of the range.
    Conf(ConfChange),
    /// The configuration matches Group 0's replicas: `ReplicasSettled` for this epoch.
    Settle {
        /// Replica epoch of the descriptor.
        epoch: u64,
    },
}

/// The next step of the leader `me` of a range with configuration `conf`, whose replicas have the
/// log up to `progress` and whose commit index is `commit`, towards Group 0's descriptor `desc`.
pub fn next_step(
    desc: &RangeDesc,
    conf: &ConfState,
    progress: &[(NodeId, u64)],
    commit: u64,
    me: NodeId,
) -> Option<Step> {
    next_step_with(desc, conf, progress, commit, me, &[])
}

/// [`next_step`] with the permanent learners `permanent` (the non-voting nodes, 025 FR-080): a
/// replica on one stays a learner, never promoted, and the range settles with it; a voter on one
/// leaves the configuration (never the leader itself, which hands the range over first,
/// [`successor_with`]) and comes back as a learner.
pub fn next_step_with(
    desc: &RangeDesc,
    conf: &ConfState,
    progress: &[(NodeId, u64)],
    commit: u64,
    me: NodeId,
    permanent: &[NodeId],
) -> Option<Step> {
    let wanted = desc.nodes();
    let member = |n: &NodeId| conf.voters.contains(n) || conf.learners.contains(n);
    let change = |kind, node| Some(Step::Conf(ConfChange { kind, node }));
    if let Some(&n) = wanted.iter().find(|n| !member(n)) {
        return change(ConfChangeKind::AddLearner, n);
    }
    let caught_up = |n: &NodeId| progress.iter().any(|(p, matched)| p == n && *matched >= commit);
    let promotable = |n: &&NodeId| wanted.contains(n) && caught_up(n) && !permanent.contains(n);
    if let Some(&n) = conf.learners.iter().find(promotable) {
        return change(ConfChangeKind::PromoteLearner, n);
    }
    // A voter goes only once every node that comes votes: before, a range that already misses a node would be left
    // without a quorum, and nothing could be changed in it any more.
    let coming = wanted.iter().any(|n| !conf.voters.contains(n) && !permanent.contains(n));
    let mut members = conf.learners.iter().chain(conf.voters.iter().filter(|_| !coming));
    let leaving = members.find(|n| !wanted.contains(n) && **n != me);
    let demoted = || conf.voters.iter().find(|n| permanent.contains(n) && **n != me);
    if let Some(&n) = leaving.or_else(demoted) {
        return change(ConfChangeKind::Remove, n);
    }
    let settled = conf.learners.iter().all(|n| permanent.contains(n))
        && conf.voters.iter().all(|n| !permanent.contains(n))
        && conf.voters.len() + conf.learners.len() == wanted.len();
    (desc.settling && settled).then_some(Step::Settle { epoch: desc.replica_epoch })
}

/// The voter a leader `me` that Group 0's descriptor `desc` no longer names hands the range to,
/// once the configuration has nothing else to do but remove `me`: a node the descriptor names,
/// voting and with the log up to `commit`. Until then the leader carries out [`next_step`] as any
/// other, so the range always has a voter with its data (021 FR-040, FR-041).
pub fn successor(
    desc: &RangeDesc,
    conf: &ConfState,
    progress: &[(NodeId, u64)],
    commit: u64,
    me: NodeId,
) -> Option<NodeId> {
    successor_with(desc, conf, progress, commit, me, &[])
}

/// [`successor`] with the permanent learners `permanent` (025 FR-080): a leader that is one hands
/// the range over too, and only to a voter that is not one.
pub fn successor_with(
    desc: &RangeDesc,
    conf: &ConfState,
    progress: &[(NodeId, u64)],
    commit: u64,
    me: NodeId,
    permanent: &[NodeId],
) -> Option<NodeId> {
    let wanted = desc.nodes();
    let stays = wanted.contains(&me) && !permanent.contains(&me);
    if stays || next_step_with(desc, conf, progress, commit, me, permanent).is_some() {
        return None;
    }
    let caught_up = |n: &NodeId| progress.iter().any(|(p, matched)| p == n && *matched >= commit);
    conf.voters
        .iter()
        .copied()
        .find(|n| *n != me && wanted.contains(n) && caught_up(n) && !permanent.contains(n))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_meta::group0::ReplicaRole;
    use teseladb_types::GroupId;

    use super::*;

    fn desc(replicas: &[(u64, ReplicaRole)], settling: bool) -> RangeDesc {
        RangeDesc {
            group: GroupId(1),
            start: vec![1],
            end: vec![4],
            core: 0,
            replicas: replicas.iter().map(|&(n, r)| (NodeId(n), r)).collect(),
            replica_epoch: 4,
            generation: 1,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling,
            moved_ms: 0,
        }
    }

    fn conf(voters: &[u64], learners: &[u64]) -> ConfState {
        ConfState {
            voters: voters.iter().map(|&n| NodeId(n)).collect(),
            learners: learners.iter().map(|&n| NodeId(n)).collect(),
        }
    }

    fn cc(kind: ConfChangeKind, node: u64) -> Option<Step> {
        Some(Step::Conf(ConfChange { kind, node: NodeId(node) }))
    }

    const V: ReplicaRole = ReplicaRole::Voter;
    const L: ReplicaRole = ReplicaRole::Learner;

    #[test]
    fn new_replicas_join_as_learners_and_are_promoted_once_they_caught_up() {
        let d = desc(&[(1, V), (2, L), (3, L)], true);
        let me = NodeId(1);
        assert_eq!(next_step(&d, &conf(&[1], &[]), &[], 9, me), cc(ConfChangeKind::AddLearner, 2));
        assert_eq!(next_step(&d, &conf(&[1], &[2]), &[], 9, me), cc(ConfChangeKind::AddLearner, 3));
        // Node 2 is behind, node 3 has the log.
        let progress = [(NodeId(2), 5), (NodeId(3), 9)];
        assert_eq!(
            next_step(&d, &conf(&[1], &[2, 3]), &progress, 9, me),
            cc(ConfChangeKind::PromoteLearner, 3)
        );
        assert_eq!(next_step(&d, &conf(&[1, 3], &[2]), &progress, 9, me), None);
        let all = conf(&[1, 2, 3], &[]);
        assert_eq!(next_step(&d, &all, &progress, 9, me), Some(Step::Settle { epoch: 4 }));
        // Once settled in Group 0 there is nothing left.
        let d = desc(&[(1, V), (2, V), (3, V)], false);
        assert_eq!(next_step(&d, &all, &progress, 9, me), None);
    }

    #[test]
    fn a_leader_the_descriptor_no_longer_names_brings_in_the_new_replica_then_hands_it_over() {
        // The only replica moves from node 1, the leader, to node 2.
        let d = desc(&[(2, L)], true);
        let me = NodeId(1);
        assert_eq!(next_step(&d, &conf(&[1], &[]), &[], 9, me), cc(ConfChangeKind::AddLearner, 2));
        assert_eq!(successor(&d, &conf(&[1], &[]), &[], 9, me), None);
        let behind = [(NodeId(2), 5)];
        assert_eq!(next_step(&d, &conf(&[1], &[2]), &behind, 9, me), None);
        assert_eq!(
            successor(&d, &conf(&[1], &[2]), &behind, 9, me),
            None,
            "a learner leads nothing"
        );
        let caught_up = [(NodeId(2), 9)];
        assert_eq!(
            next_step(&d, &conf(&[1], &[2]), &caught_up, 9, me),
            cc(ConfChangeKind::PromoteLearner, 2)
        );
        let both = conf(&[1, 2], &[]);
        assert_eq!(next_step(&d, &both, &caught_up, 9, me), None);
        assert_eq!(successor(&d, &both, &caught_up, 9, me), Some(NodeId(2)));
        assert_eq!(successor(&d, &both, &behind, 9, me), None, "only with the whole log");
        // The new leader removes node 1, then settles.
        assert_eq!(next_step(&d, &both, &[], 9, NodeId(2)), cc(ConfChangeKind::Remove, 1));
        assert_eq!(
            next_step(&d, &conf(&[2], &[]), &[], 9, NodeId(2)),
            Some(Step::Settle { epoch: 4 })
        );
        // A leader the descriptor still names hands nothing over.
        let stays = desc(&[(1, V), (2, V)], false);
        assert_eq!(successor(&stays, &both, &caught_up, 9, me), None);
    }

    #[test]
    fn a_voter_leaves_only_once_the_node_that_takes_its_place_votes() {
        // Node 3 is down and the replica of node 1 moves to node 4.
        let d = desc(&[(2, V), (3, V), (4, L)], true);
        let me = NodeId(2);
        let three = conf(&[1, 2, 3], &[4]);
        let behind = [(NodeId(1), 9), (NodeId(3), 4), (NodeId(4), 0)];
        assert_eq!(next_step(&d, &three, &behind, 9, me), None, "nodes 2 and 3 have no quorum");
        let caught_up = [(NodeId(1), 9), (NodeId(3), 4), (NodeId(4), 9)];
        assert_eq!(next_step(&d, &three, &caught_up, 9, me), cc(ConfChangeKind::PromoteLearner, 4));
        assert_eq!(
            next_step(&d, &conf(&[1, 2, 3, 4], &[]), &caught_up, 9, me),
            cc(ConfChangeKind::Remove, 1)
        );
        // A learner that left counts for no quorum: it goes at once.
        assert_eq!(
            next_step(&d, &conf(&[2, 3], &[1, 4]), &behind, 9, me),
            cc(ConfChangeKind::Remove, 1)
        );
    }

    #[test]
    fn a_learner_on_a_non_voting_node_is_never_promoted_and_the_range_settles_with_it() {
        let d = desc(&[(1, V), (2, V), (4, L)], true);
        let nv = [NodeId(4)];
        let me = NodeId(1);
        let progress = [(NodeId(2), 9), (NodeId(4), 9)];
        assert_eq!(
            next_step_with(&d, &conf(&[1, 2], &[]), &progress, 9, me, &nv),
            cc(ConfChangeKind::AddLearner, 4)
        );
        let with = conf(&[1, 2], &[4]);
        assert_eq!(
            next_step_with(&d, &with, &progress, 9, me, &nv),
            Some(Step::Settle { epoch: 4 })
        );
        // Without the set the learner would be promoted.
        assert_eq!(next_step(&d, &with, &progress, 9, me), cc(ConfChangeKind::PromoteLearner, 4));
    }

    #[test]
    fn a_voter_on_a_node_that_became_non_voting_leaves_and_comes_back_a_learner() {
        let d = desc(&[(1, V), (2, V), (3, V)], false);
        let nv = [NodeId(3)];
        let me = NodeId(1);
        let all = conf(&[1, 2, 3], &[]);
        assert_eq!(next_step_with(&d, &all, &[], 9, me, &nv), cc(ConfChangeKind::Remove, 3));
        assert_eq!(
            next_step_with(&d, &conf(&[1, 2], &[]), &[], 9, me, &nv),
            cc(ConfChangeKind::AddLearner, 3)
        );
        assert_eq!(next_step_with(&d, &conf(&[1, 2], &[3]), &[], 9, me, &nv), None);
        // A leader that became non-voting hands the range to a voting voter with the log.
        let caught_up = [(NodeId(1), 9), (NodeId(2), 9)];
        assert_eq!(next_step_with(&d, &all, &caught_up, 9, NodeId(3), &nv), None);
        assert_eq!(successor_with(&d, &all, &caught_up, 9, NodeId(3), &nv), Some(NodeId(1)));
    }

    #[test]
    fn replicas_that_left_are_removed_except_the_leader_itself() {
        let d = desc(&[(1, V), (3, V)], true);
        assert_eq!(
            next_step(&d, &conf(&[1, 2, 3], &[]), &[], 1, NodeId(1)),
            cc(ConfChangeKind::Remove, 2)
        );
        // A learner that left is removed, not promoted, even with the whole log.
        let progress = [(NodeId(2), 1)];
        assert_eq!(
            next_step(&d, &conf(&[1, 3], &[2]), &progress, 1, NodeId(1)),
            cc(ConfChangeKind::Remove, 2)
        );
        // The leader leaves only once another leads.
        let d = desc(&[(2, V), (3, V)], true);
        assert_eq!(next_step(&d, &conf(&[1, 2, 3], &[]), &[], 1, NodeId(1)), None);
    }
}
