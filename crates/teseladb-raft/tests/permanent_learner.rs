//! Permanent learners (025 FR-080): the replica of a node started with `--non-voting` receives the
//! log but is never promoted, never stands for election, never gives its vote and never counts to
//! commit, even if a configuration listed it as a voter by mistake.

mod common;

use common::*;
use teseladb_raft::{ConfChange, ConfChangeKind, NodeId, ProposeError, Role};

/// Every node of the network learns that `permanent` are permanent learners, as the host does
/// from the catalog.
fn mark(net: &mut Net, permanent: &[u64]) {
    let ids: Vec<NodeId> = permanent.iter().map(|&i| id(i)).collect();
    for node in net.nodes.values_mut() {
        node.raw.set_permanent_learners(&ids);
    }
}

#[test]
fn a_permanent_learner_is_never_promoted_to_voter() {
    let mut net = Net::new(3, 1, 71);
    mark(&mut net, &[4]);
    let l = net.elect(300);
    net.ticks(5);
    let node = net.nodes.get_mut(&l).expect("the leader");
    let promote = ConfChange { kind: ConfChangeKind::PromoteLearner, node: id(4) };
    assert_eq!(
        node.raw.propose_conf_change(promote, &node.store),
        Err(ProposeError::InvalidConfChange)
    );
    net.ticks(10);
    assert_eq!(net.nodes[&l].raw.conf().learners, vec![id(4)]);
    assert!(net.nodes[&l].raw.is_permanent_learner(id(4)));
    assert!(!net.nodes[&l].raw.is_permanent_learner(id(3)));
}

#[test]
fn an_ordinary_learner_is_still_promoted() {
    let mut net = Net::new(3, 2, 72);
    mark(&mut net, &[5]);
    let l = net.elect(300);
    net.ticks(5);
    let node = net.nodes.get_mut(&l).expect("the leader");
    let promote = ConfChange { kind: ConfChangeKind::PromoteLearner, node: id(4) };
    node.raw.propose_conf_change(promote, &node.store).expect("node 4 is not permanent");
    net.deliver();
    net.ticks(10);
    assert_eq!(net.nodes[&l].raw.conf().voters, vec![id(1), id(2), id(3), id(4)]);
    assert_eq!(net.nodes[&l].raw.conf().learners, vec![id(5)]);
}

#[test]
fn a_permanent_learner_receives_and_applies_the_log() {
    let mut net = Net::new(3, 1, 73);
    mark(&mut net, &[4]);
    let l = net.elect(300);
    for i in 0..10u8 {
        net.propose(l, &[i]).expect("propose succeeds");
    }
    net.ticks(10);
    assert_eq!(net.data(id(4)).len(), 10);
    assert_eq!(net.role(id(4)), Role::Learner);
}

#[test]
fn a_node_that_knows_itself_permanent_never_stands_even_listed_as_a_voter() {
    // Four voters by mistake; node 4 knows it is a permanent learner. Alone, it never campaigns.
    let mut net = Net::new(4, 0, 74);
    net.nodes.get_mut(&id(4)).expect("node 4").raw.set_permanent_learners(&[id(4)]);
    net.isolate(id(4));
    let term = net.term(id(4));
    net.ticks(500);
    assert_eq!(net.role(id(4)), Role::Follower);
    assert_eq!(net.term(id(4)), term, "it never started an election");
    let node = net.nodes.get_mut(&id(4)).expect("node 4");
    node.raw.campaign_now(&node.store, &mut net.rng);
    net.process(id(4));
    assert_eq!(net.role(id(4)), Role::Follower, "not even when asked to campaign");
}

#[test]
fn a_node_that_knows_itself_permanent_never_gives_its_vote() {
    // Four voters by mistake: a leader needs three votes, and node 4 refuses every one, so the
    // other three still elect and node 4's vote stays empty in every term.
    let mut net = Net::new(4, 0, 75);
    net.nodes.get_mut(&id(4)).expect("node 4").raw.set_permanent_learners(&[id(4)]);
    for _ in 0..3 {
        let l = net.elect(600);
        assert_ne!(l, id(4));
        assert_eq!(net.nodes[&id(4)].hs.vote, NodeId(0), "node 4 voted in term {}", net.term(l));
        net.isolate(l);
        net.ticks(100);
        net.heal();
    }
}

#[test]
fn a_permanent_learner_does_not_count_to_commit() {
    let mut net = Net::new(3, 1, 76);
    mark(&mut net, &[4]);
    let l = net.elect(300);
    net.ticks(5);
    for v in (1..=3).map(id).filter(|&v| v != l) {
        net.isolate(v);
    }
    // The leader and the learner hold the entry: two of four members, one of three voters.
    let _ = net.propose(l, b"x");
    net.ticks(20);
    assert!(net.data(l).is_empty(), "committed without a majority of the voters");
    assert!(net.data(id(4)).is_empty());
}
