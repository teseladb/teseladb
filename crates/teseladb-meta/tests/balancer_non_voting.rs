//! The balancer with non-voting nodes (025 FR-080, T196): such a node never counts among a
//! range's voting replicas nor for the replication factor nor for Group 0's voters, is never
//! promoted nor asked to lead, and holds one learner replica of each range per tag set of the
//! non-voting nodes, on the node of the set with the fewest bytes.

use std::collections::BTreeMap;

use teseladb_meta::balancer::{Decision, View, plan};
use teseladb_meta::command::{Group0Command, NodeAddrs, NodeState};
use teseladb_meta::group0::{Group0Sm, NodeInfo, RangeDesc, ReplicaRole};
use teseladb_meta::liveness::{LiveState, NodeLoad};
use teseladb_raft::{ConfChange, ConfChangeKind};
use teseladb_types::{GroupId, NodeId};

fn n(i: u64) -> NodeId {
    NodeId(i)
}

fn tags(t: &str) -> Vec<(String, String)> {
    if t.is_empty() { Vec::new() } else { vec![("workload".to_owned(), t.to_owned())] }
}

/// Nodes 1..=voting vote; each of `non_voting` is a non-voting node with its `workload` tag.
fn cluster(voting: u64, non_voting: &[(u64, &str)]) -> Group0Sm {
    let mut sm = Group0Sm { cluster_id: [1; 16], ..Group0Sm::default() };
    let all = (1..=voting).map(|i| (i, "")).chain(non_voting.iter().copied());
    for (i, t) in all {
        let info = NodeInfo {
            id: n(i),
            addrs: NodeAddrs { name: vec![i as u8], cores: 1, ..NodeAddrs::default() },
            state: NodeState::Active,
            joined_index: i,
            cert_fingerprint: [0; 32],
            boot_epoch: 1,
            tags: tags(t),
        };
        sm.nodes.insert(n(i), info);
    }
    sm.non_voting = non_voting.iter().map(|(i, _)| n(*i)).collect();
    sm
}

fn add_range(sm: &mut Group0Sm, g: u64, replicas: &[u64]) {
    let desc = RangeDesc {
        group: GroupId(g),
        start: vec![g as u8],
        end: vec![g as u8 + 1],
        core: 0,
        replicas: replicas.iter().map(|&i| (n(i), ReplicaRole::Voter)).collect(),
        replica_epoch: 4,
        generation: 1,
        leader_hint: None,
        leader_term: 0,
        pending_split: None,
        settling: false,
        moved_ms: 0,
    };
    sm.insert_range(desc);
}

struct World {
    sm: Group0Sm,
    voters: Vec<NodeId>,
    learners: Vec<NodeId>,
    states: BTreeMap<NodeId, LiveState>,
    loads: BTreeMap<NodeId, NodeLoad>,
}

impl World {
    fn new(sm: Group0Sm, voters: &[u64], learners: &[u64]) -> World {
        let states = sm.nodes.keys().map(|&i| (i, LiveState::Alive)).collect();
        World {
            sm,
            voters: voters.iter().map(|&i| n(i)).collect(),
            learners: learners.iter().map(|&i| n(i)).collect(),
            states,
            loads: BTreeMap::new(),
        }
    }

    fn plan(&self) -> Vec<Decision> {
        plan(&View {
            group0: &self.sm,
            ranges: &self.sm.ranges,
            voters: &self.voters,
            learners: &self.learners,
            leader: n(1),
            states: &self.states,
            loads: &self.loads,
            conf_in_flight: false,
            skewed: &[],
            local_offset_s: 0,
        })
    }

    fn replica_changes(&self) -> Vec<(GroupId, Vec<NodeId>, Vec<NodeId>)> {
        self.plan()
            .into_iter()
            .filter_map(|d| match d {
                Decision::Command(Group0Command::SetReplicas { group, add, remove, .. }) => {
                    Some((group, add, remove))
                }
                _ => None,
            })
            .collect()
    }

    fn group0_changes(&self) -> Vec<ConfChange> {
        self.plan()
            .into_iter()
            .filter_map(|d| match d {
                Decision::Group0Conf(cc) => Some(cc),
                _ => None,
            })
            .collect()
    }

    fn bytes(&mut self, node: u64, bytes: u64) {
        let load = NodeLoad { bytes, ..NodeLoad::default() };
        self.loads.insert(n(node), load);
    }
}

#[test]
fn a_range_gets_a_learner_on_the_non_voting_node() {
    let mut sm = cluster(3, &[(4, "analytics")]);
    add_range(&mut sm, 10, &[1, 2, 3]);
    let w = World::new(sm, &[1, 2, 3], &[4]);
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![n(4)], vec![])]);
}

#[test]
fn a_non_voting_node_never_counts_for_the_replication_factor() {
    // Two voting nodes: `auto` stays at one replica, the learners of the non-voting nodes aside.
    let mut sm = cluster(2, &[(3, "analytics"), (4, "analytics")]);
    add_range(&mut sm, 10, &[1, 3]);
    let w = World::new(sm, &[1], &[2, 3, 4]);
    assert!(w.replica_changes().is_empty(), "{:?}", w.replica_changes());
    // With three voting nodes a range on one voter and the learner gets two more voters, never
    // the non-voting node.
    let mut sm = cluster(3, &[(4, "analytics")]);
    add_range(&mut sm, 10, &[1, 4]);
    let w = World::new(sm, &[1, 2, 3], &[4]);
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![n(2), n(3)], vec![])]);
}

#[test]
fn one_learner_per_tag_set_on_the_node_with_the_fewest_bytes() {
    let mut sm = cluster(3, &[(4, "analytics"), (5, "analytics"), (6, "reports")]);
    add_range(&mut sm, 10, &[1, 2, 3]);
    let mut w = World::new(sm, &[1, 2, 3], &[4, 5, 6]);
    w.bytes(4, 900);
    w.bytes(5, 100);
    w.bytes(6, 500);
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![n(5), n(6)], vec![])]);
    // Two learners of one set: the one with the most bytes goes.
    let mut sm = cluster(3, &[(4, "analytics"), (5, "analytics")]);
    add_range(&mut sm, 10, &[1, 2, 3, 4, 5]);
    let mut w = World::new(sm, &[1, 2, 3], &[4, 5]);
    w.bytes(4, 900);
    w.bytes(5, 100);
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![], vec![n(4)])]);
}

#[test]
fn a_dead_non_voting_node_gives_its_learner_to_another_of_its_set() {
    let mut sm = cluster(3, &[(4, "analytics"), (5, "analytics")]);
    add_range(&mut sm, 10, &[1, 2, 3, 4]);
    let mut w = World::new(sm, &[1, 2, 3], &[4, 5]);
    w.states.insert(n(4), LiveState::Dead);
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![n(5)], vec![n(4)])]);
}

#[test]
fn a_voter_replica_on_a_node_that_became_non_voting_is_replaced() {
    // Node 3 votes no more: the range keeps it as its learner and gets another voter.
    let mut sm = cluster(4, &[]);
    sm.non_voting.insert(n(3));
    add_range(&mut sm, 10, &[1, 2, 3]);
    let w = World::new(sm, &[1, 2, 4], &[3]);
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![n(4)], vec![])]);
}

#[test]
fn group0_never_promotes_a_non_voting_learner_nor_counts_it() {
    let sm = cluster(2, &[(3, "analytics"), (4, "analytics")]);
    let w = World::new(sm, &[1], &[2, 3, 4]);
    // Two voting nodes: one voter is the target; the non-voting ones do not raise it.
    assert!(w.group0_changes().is_empty(), "{:?}", w.group0_changes());
    let sm = cluster(3, &[(4, "analytics")]);
    let w = World::new(sm, &[1], &[4, 2, 3]);
    let cc = w.group0_changes();
    assert_eq!(cc, vec![ConfChange { kind: ConfChangeKind::PromoteLearner, node: n(2) }]);
}

#[test]
fn the_learners_of_a_set_even_out_between_its_nodes() {
    // Node 5 joined the set later: node 4 holds the learner of every range.
    let mut sm = cluster(3, &[(4, "analytics"), (5, "analytics")]);
    for g in 10..16 {
        add_range(&mut sm, g, &[1, 2, 3, 4]);
    }
    let w = World::new(sm, &[1, 2, 3], &[4, 5]);
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![n(5)], vec![n(4)])]);
}

#[test]
fn a_full_non_voting_node_gives_a_learner_to_the_roomiest_of_its_set() {
    let mut sm = cluster(3, &[(4, "analytics"), (5, "analytics")]);
    add_range(&mut sm, 10, &[1, 2, 3, 4]);
    add_range(&mut sm, 11, &[1, 2, 3, 5]);
    let mut w = World::new(sm, &[1, 2, 3], &[4, 5]);
    w.loads.insert(n(4), NodeLoad { free_bytes: 5, total_bytes: 100, ..NodeLoad::default() });
    w.loads.insert(n(5), NodeLoad { free_bytes: 90, total_bytes: 100, ..NodeLoad::default() });
    assert_eq!(w.replica_changes(), vec![(GroupId(10), vec![n(5)], vec![n(4)])]);
}

#[test]
fn a_learner_never_moves_to_a_node_of_another_set() {
    let mut sm = cluster(3, &[(4, "analytics"), (5, "reports")]);
    for g in 10..16 {
        add_range(&mut sm, g, &[1, 2, 3, 4, 5]);
    }
    let w = World::new(sm, &[1, 2, 3], &[4, 5]);
    assert!(w.replica_changes().is_empty(), "{:?}", w.replica_changes());
}

#[test]
fn a_non_voting_node_is_never_asked_to_lead() {
    let mut sm = cluster(1, &[(2, "analytics")]);
    for g in 10..20 {
        add_range(&mut sm, g, &[1, 2]);
        sm.ranges.get_mut(&GroupId(g)).unwrap().leader_hint = Some(n(1));
    }
    let w = World::new(sm, &[1], &[2]);
    let hints: Vec<_> = w
        .plan()
        .into_iter()
        .filter(|d| matches!(d, Decision::Command(Group0Command::SetLeaderHint { .. })))
        .collect();
    assert!(hints.is_empty(), "{hints:?}");
}
