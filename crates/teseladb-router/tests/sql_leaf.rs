//! Where the leaf fragments of a statement of the SQL read (025 T198, T199; FR-081): on the learner replicas of the
//! non-voting nodes of the tags asked for, at their closed mark, the coordinator's own first when it is one of them;
//! a statement that came to a non-voting node reads its tags' learners; `linearizable` reads at the leader; without a
//! learner of those tags, or with no tags, the read goes where any read of its preference goes.

use teseladb_router::read_pref::{
    Coordinator, LeafPlacement, ReadPreference, Replica, TagSet, sql_leaf_placement,
};
use teseladb_types::NodeId;

fn tags(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect()
}

fn set(pairs: &[(&str, &str)]) -> TagSet {
    Some(tags(pairs))
}

fn replica(node: u64, leader: bool, latency_ms: u64, t: &[(&str, &str)]) -> Replica {
    Replica { node: NodeId(node), leader, latency_ms, tags: tags(t) }
}

const ANALYTICS: (&str, &str) = ("workload", "analytics");
const REPORTS: (&str, &str) = ("workload", "reports");

/// Three voters (1 leads) and learners on the non-voting nodes 4 and 5 (analytics) and 6 (reports).
fn replicas() -> Vec<Replica> {
    vec![
        replica(1, true, 1, &[]),
        replica(2, false, 1, &[]),
        replica(3, false, 2, &[]),
        replica(4, false, 9, &[ANALYTICS]),
        replica(5, false, 3, &[ANALYTICS]),
        replica(6, false, 1, &[REPORTS]),
    ]
}

const NON_VOTING: [NodeId; 3] = [NodeId(4), NodeId(5), NodeId(6)];

fn voter() -> Coordinator<'static> {
    Coordinator { node: NodeId(2), non_voting: false, tags: &[] }
}

fn nodes(p: &LeafPlacement) -> Vec<u64> {
    p.nodes.iter().map(|n| n.0).collect()
}

#[test]
fn a_preference_with_tags_reads_the_learners_of_those_tags_at_their_closed_mark() {
    let pref = ReadPreference::new("secondary", None, vec![set(&[ANALYTICS])], false).unwrap();
    let p = sql_leaf_placement(Some(&pref), false, &voter(), &replicas(), &NON_VOTING);
    assert_eq!(nodes(&p), [5, 4], "the nearest learner of the tags first");
    assert!(p.at_closed_mark);
    // The first tag set with a learner chooses.
    let pref =
        ReadPreference::new("nearest", None, vec![set(&[("dc", "x")]), set(&[REPORTS])], false)
            .unwrap();
    let p = sql_leaf_placement(Some(&pref), false, &voter(), &replicas(), &NON_VOTING);
    assert_eq!(nodes(&p), [6]);
}

#[test]
fn a_statement_on_a_non_voting_node_reads_its_tags_learners_its_own_first() {
    let own = tags(&[ANALYTICS]);
    let here = Coordinator { node: NodeId(4), non_voting: true, tags: &own };
    let p = sql_leaf_placement(None, false, &here, &replicas(), &NON_VOTING);
    assert_eq!(nodes(&p), [4, 5], "its own replica first, though another is nearer");
    assert!(p.at_closed_mark);
}

#[test]
fn linearizable_reads_go_to_the_leader() {
    let own = tags(&[ANALYTICS]);
    let here = Coordinator { node: NodeId(4), non_voting: true, tags: &own };
    let pref = ReadPreference::new("secondary", None, vec![set(&[ANALYTICS])], false).unwrap();
    let p = sql_leaf_placement(Some(&pref), true, &here, &replicas(), &NON_VOTING);
    assert_eq!(p, LeafPlacement { nodes: vec![NodeId(1)], at_closed_mark: false });
}

#[test]
fn without_a_learner_of_the_tags_the_read_goes_as_any_read() {
    let pref = ReadPreference::new("secondary", None, vec![set(&[("dc", "x")])], false).unwrap();
    let p = sql_leaf_placement(Some(&pref), false, &voter(), &replicas(), &NON_VOTING);
    assert!(p.nodes.is_empty(), "no replica of the tags: the preference cannot be satisfied");
    let p = sql_leaf_placement(None, false, &voter(), &replicas(), &NON_VOTING);
    assert_eq!(p, LeafPlacement { nodes: vec![NodeId(1)], at_closed_mark: false });
    let pref = ReadPreference::new("secondaryPreferred", None, Vec::new(), false).unwrap();
    let p = sql_leaf_placement(Some(&pref), false, &voter(), &replicas(), &NON_VOTING);
    assert!(p.at_closed_mark);
    assert_eq!(p.nodes.last(), Some(&NodeId(1)), "the leader last");
}
