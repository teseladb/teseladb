//! A follower whose host still hears the leader's node does not depose a leader that goes quiet
//! for a while (its core held up by other work), and stands once that lasts `leader_alive_ticks`.

mod common;

use common::*;
use teseladb_raft::NodeId;

/// Ticks the net once, with every follower told whether its host hears the leader's node.
fn tick_hearing(net: &mut Net, leader: NodeId, heard: bool) {
    for (n, node) in &mut net.nodes {
        if *n != leader {
            node.raw.set_leader_node_heard(heard);
        }
    }
    net.tick();
}

#[test]
fn a_leader_whose_node_is_heard_is_not_deposed_by_a_short_silence() {
    let mut net = Net::new(3, 0, 21);
    let l = net.elect(200);
    net.ticks(10);
    let term = net.term(l);
    // The leader's group sends nothing for longer than any election timeout, while its node
    // goes on talking (another core of it).
    net.isolate(l);
    let alive = cfg(1).leader_alive_ticks;
    for _ in 0..alive - 10 {
        tick_hearing(&mut net, l, true);
    }
    net.heal();
    net.ticks(5);
    assert_eq!(net.leader(), Some(l), "the leader keeps its group");
    assert_eq!(net.term(l), term, "no election was held");
}

#[test]
fn a_leader_whose_node_is_heard_but_whose_group_stays_silent_is_replaced() {
    let mut net = Net::new(3, 0, 22);
    let l = net.elect(200);
    net.ticks(10);
    net.isolate(l);
    let alive = cfg(1).leader_alive_ticks;
    for _ in 0..alive + cfg(1).election_ticks_max {
        tick_hearing(&mut net, l, true);
    }
    let l2 = (1..=3).map(id).find(|&n| n != l && net.role(n) == teseladb_raft::Role::Leader);
    assert!(l2.is_some(), "a group whose leader stays silent elects another");
}

/// A follower cut off from its leader stands; the others still hear the leader and refuse its
/// pre-vote. It goes back to the leader it knew, as one that heard it, instead of knowing none
/// and standing again at its next timeout without being held off by the leader's node.
#[test]
fn a_lost_pre_vote_leaves_the_follower_knowing_its_leader() {
    // Five voters: the three that hear the leader refuse, enough to lose.
    let mut net = Net::new(5, 0, 24);
    let l = net.elect(200);
    net.ticks(10);
    let f = (1..=5).map(id).find(|&n| n != l).expect("a follower");
    net.cut.insert((l, f));
    let mut lost = false;
    for _ in 0..3 * cfg(1).election_ticks_max {
        net.tick();
        let changes = net.nodes.get_mut(&f).expect("the follower").raw.take_leader_changes();
        if changes
            .iter()
            .any(|c| c.cause == teseladb_raft::LeaderChangeCause::PreVoteLost && c.leader == l)
        {
            lost = true;
            break;
        }
    }
    assert!(lost, "it stood, lost and knows its leader again");
    assert_eq!(net.nodes[&f].raw.leader(), l);
    assert_eq!(net.leader(), Some(l));
}

#[test]
fn a_leader_whose_node_is_not_heard_is_replaced_after_the_election_timeout() {
    let mut net = Net::new(3, 0, 23);
    let l = net.elect(200);
    net.ticks(10);
    net.isolate(l);
    for _ in 0..2 * cfg(1).election_ticks_max {
        tick_hearing(&mut net, l, false);
    }
    let l2 = (1..=3).map(id).find(|&n| n != l && net.role(n) == teseladb_raft::Role::Leader);
    assert!(l2.is_some(), "the others elect within the election timeout");
}
