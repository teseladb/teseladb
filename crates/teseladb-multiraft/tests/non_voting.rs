//! A node started with `--non-voting` (025 FR-080): the core of every node learns the permanent
//! learners from the catalog, and in each of their groups — Group 0 too — the learner replica of
//! such a node receives the log but is never promoted, never stands and never counts to commit.

mod common;

use common::*;
use teseladb_multiraft::{Done, GroupDesc, OpError};
use teseladb_raft::{ConfChange, ConfChangeKind, GroupId, Role};

const GROUP0: GroupId = GroupId(0);

/// Three voters with groups `G` and Group 0, and node 4 added to both as a learner after every
/// core was told it is a permanent learner.
fn cluster_with_a_non_voting_node() -> Cluster {
    let mut c = Cluster::new(3);
    for n in 1..=3 {
        let desc = GroupDesc { group: GROUP0, voters: vec![id(1), id(2), id(3)], learners: vec![] };
        c.nodes.get_mut(&id(n)).unwrap().core.create_group(desc, Appender::default()).unwrap();
    }
    c.add_node(4, cfg);
    for n in 1..=4 {
        c.nodes.get_mut(&id(n)).unwrap().core.set_permanent_learners(&[id(4)]);
    }
    for g in [G, GROUP0] {
        let desc = GroupDesc { group: g, voters: vec![id(1), id(2), id(3)], learners: vec![id(4)] };
        c.nodes.get_mut(&id(4)).unwrap().core.create_group(desc, Appender::default()).unwrap();
    }
    c.ticks(300);
    for g in [G, GROUP0] {
        let l = leader_of(&c, g);
        let now = c.now;
        let add = ConfChange { kind: ConfChangeKind::AddLearner, node: id(4) };
        let op = c.nodes.get_mut(&l).unwrap().core.propose_conf_change(g, add, now).unwrap();
        c.ticks(20);
        assert!(matches!(&c.results(l, op)[..], [Ok(Done::ConfChanged(_))]), "group {g:?}");
    }
    c
}

fn leader_of(c: &Cluster, g: GroupId) -> teseladb_types::NodeId {
    c.nodes
        .iter()
        .filter(|(_, n)| n.core.status(g).is_some_and(|s| s.role == Role::Leader))
        .max_by_key(|(_, n)| n.core.status(g).unwrap().hard_state.term)
        .map(|(i, _)| *i)
        .expect("a leader")
}

#[test]
fn the_promotion_of_a_permanent_learner_is_refused_in_every_group_group0_too() {
    let mut c = cluster_with_a_non_voting_node();
    for g in [G, GROUP0] {
        let l = leader_of(&c, g);
        let now = c.now;
        let promote = ConfChange { kind: ConfChangeKind::PromoteLearner, node: id(4) };
        let r = c.nodes.get_mut(&l).unwrap().core.propose_conf_change(g, promote, now);
        assert_eq!(r, Err(OpError::InvalidConfChange), "group {g:?}");
        let conf = c.nodes[&l].core.conf(g).unwrap();
        assert_eq!(conf.learners, vec![id(4)], "group {g:?}");
        assert_eq!(conf.voters.len(), 3, "group {g:?}");
    }
}

#[test]
fn a_permanent_learner_replicates_and_never_leads_when_the_voters_go_quiet() {
    let mut c = cluster_with_a_non_voting_node();
    let l = leader_of(&c, G);
    c.propose(l, b"a").unwrap();
    c.ticks(10);
    assert_eq!(c.sm(id(4)).entries, c.sm(l).entries, "the learner applied the log");
    assert!(c.sm(id(4)).entries > 0);
    // Every voter is cut off: node 4 is alone with the log and still never stands.
    for n in 1..=3 {
        c.isolate(id(n));
    }
    let term = c.nodes[&id(4)].core.status(G).unwrap().hard_state.term;
    c.ticks(500);
    for g in [G, GROUP0] {
        let s = c.nodes[&id(4)].core.status(g).unwrap();
        assert_eq!(s.role, Role::Learner, "group {g:?}");
        assert_eq!(s.hard_state.vote, teseladb_types::NodeId(0), "group {g:?}");
    }
    assert_eq!(c.nodes[&id(4)].core.status(G).unwrap().hard_state.term, term);
}

#[test]
fn a_group_created_after_the_catalog_names_the_learner_refuses_its_promotion_too() {
    let mut c = cluster_with_a_non_voting_node();
    let late = GroupId(9);
    for n in 1..=4 {
        let desc =
            GroupDesc { group: late, voters: vec![id(1), id(2), id(3)], learners: vec![id(4)] };
        c.nodes.get_mut(&id(n)).unwrap().core.create_group(desc, Appender::default()).unwrap();
    }
    c.ticks(300);
    let l = leader_of(&c, late);
    let now = c.now;
    let promote = ConfChange { kind: ConfChangeKind::PromoteLearner, node: id(4) };
    let r = c.nodes.get_mut(&l).unwrap().core.propose_conf_change(late, promote, now);
    assert_eq!(r, Err(OpError::InvalidConfChange));
}

#[test]
fn a_learner_the_catalog_no_longer_names_permanent_is_promoted_again() {
    let mut c = cluster_with_a_non_voting_node();
    for n in 1..=4 {
        c.nodes.get_mut(&id(n)).unwrap().core.set_permanent_learners(&[]);
    }
    let l = leader_of(&c, G);
    let now = c.now;
    let promote = ConfChange { kind: ConfChangeKind::PromoteLearner, node: id(4) };
    let op = c.nodes.get_mut(&l).unwrap().core.propose_conf_change(G, promote, now).unwrap();
    c.ticks(20);
    assert!(matches!(&c.results(l, op)[..], [Ok(Done::ConfChanged(_))]));
    assert_eq!(c.nodes[&l].core.conf(G).unwrap().voters.len(), 4);
}
