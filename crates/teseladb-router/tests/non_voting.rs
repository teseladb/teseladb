//! A non-voting node's replica is no voter of any range for the router (025 FR-080): once a change of a range's
//! replicas settles, Group 0's descriptor holds every replica as a voter, and the routing table still leaves the
//! non-voting node's out.

use teseladb_meta::group0::{RangeDesc, ReplicaRole};
use teseladb_router::table::{RouteEntry, RouteTable, route_voters};
use teseladb_types::{GroupId, NodeId};

const NON_VOTING: NodeId = NodeId(4);

/// Range `g` over `[start, end)` on nodes 1 to 3 and on the non-voting node 4, every replica a voter as a settled
/// descriptor holds them.
fn settled(g: u64, start: &[u8], end: &[u8]) -> RangeDesc {
    RangeDesc {
        group: GroupId(g),
        start: start.to_vec(),
        end: end.to_vec(),
        core: 0,
        replicas: (1..=4).map(|n| (NodeId(n), ReplicaRole::Voter)).collect(),
        replica_epoch: 2,
        generation: 1,
        leader_hint: Some(NodeId(1)),
        leader_term: 1,
        pending_split: None,
        settling: false,
        moved_ms: 0,
    }
}

fn voting() -> Vec<NodeId> {
    vec![NodeId(1), NodeId(2), NodeId(3)]
}

#[test]
fn the_voters_of_a_range_are_its_voting_replicas_not_on_a_non_voting_node() {
    let mut replicas = settled(1, &[1], &[2]).replicas;
    assert_eq!(route_voters(&replicas, &[NON_VOTING]), voting());
    assert_eq!(
        route_voters(&replicas, &[]).len(),
        4,
        "without non-voting nodes every voter counts"
    );
    replicas[1].1 = ReplicaRole::Learner;
    assert_eq!(
        route_voters(&replicas, &[NON_VOTING]),
        vec![NodeId(1), NodeId(3)],
        "a learner is none"
    );
}

#[test]
fn a_table_lists_no_non_voting_replica_among_the_voters_whenever_it_learns_of_the_node() {
    // Known before the descriptors.
    let mut t = RouteTable::default();
    t.set_non_voting(vec![NON_VOTING]);
    t.refresh_ranges([settled(1, &[1], &[2])].iter());
    assert_eq!(t.lookup(&[1]).map(|e| e.voters.clone()), Some(voting()));
    // Known after them: the entries already there lose it too.
    let mut t = RouteTable::default();
    t.refresh_ranges([settled(1, &[1], &[2])].iter());
    assert_eq!(t.lookup(&[1]).map(|e| e.voters.len()), Some(4));
    t.set_non_voting(vec![NON_VOTING]);
    assert_eq!(t.lookup(&[1]).map(|e| e.voters.clone()), Some(voting()));
    // A range's answer that names it among its voters teaches the table without it.
    let newer = RangeDesc { generation: 2, ..settled(1, &[1], &[3]) };
    t.learn(RouteEntry::from_desc(&newer));
    assert_eq!(t.lookup(&[2]).map(|e| e.voters.clone()), Some(voting()));
    // And a later rebuild keeps it out.
    t.refresh_ranges([settled(1, &[1], &[2]), settled(2, &[2], &[3])].iter());
    for key in [[1_u8], [2]] {
        assert_eq!(t.lookup(&key).map(|e| e.voters.clone()), Some(voting()), "{key:?}");
    }
}
