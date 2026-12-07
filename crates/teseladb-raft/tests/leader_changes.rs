//! Each change of the leader a node knows is recorded with its cause: who stood and why, and why
//! the old leader stopped leading (what a node's log says of a range's leader change).

mod common;

use common::*;
use teseladb_raft::{ElectionStart, LeaderChange, LeaderChangeCause, NodeId};

fn take(net: &mut Net, n: NodeId) -> Vec<LeaderChange> {
    net.nodes.get_mut(&n).expect("a node").raw.take_leader_changes()
}

#[test]
fn an_election_after_the_leader_went_silent_names_the_timeout_and_the_old_leader() {
    let mut net = Net::new(3, 0, 11);
    let l = net.elect(200);
    for n in (1..=3).map(id) {
        take(&mut net, n);
    }
    net.isolate(l);
    net.ticks(60);
    let l2 = net.leader().filter(|&n| n != l).expect("the other two elect");
    let got = take(&mut net, l2);
    let elected = got.iter().find(|c| c.leader == l2).expect("its election is recorded");
    assert_eq!(elected.previous, l, "the leader before it");
    match elected.cause {
        LeaderChangeCause::Elected(ElectionStart::Timeout { waited }) => {
            assert!(waited >= cfg(1).election_ticks_min, "{waited} ticks");
        }
        other => panic!("elected for {other:?}"),
    }
    assert!(
        got.iter()
            .any(|c| matches!(c.cause, LeaderChangeCause::Campaign(ElectionStart::Timeout { .. }))),
        "{got:?}"
    );
    // The old leader learns it once it hears the new one.
    net.heal();
    net.ticks(20);
    let old = take(&mut net, l);
    assert!(
        old.iter().any(|c| c.previous == l && c.leader == l2),
        "the old leader records the new one: {old:?}"
    );
}

#[test]
fn a_hand_over_is_told_apart_from_an_election() {
    let mut net = Net::new(3, 0, 5);
    let l = net.elect(200);
    net.ticks(5);
    let to = (1..=3).map(id).find(|&n| n != l).expect("a follower");
    for n in (1..=3).map(id) {
        take(&mut net, n);
    }
    let node = net.nodes.get_mut(&l).expect("the leader");
    node.raw.transfer_leader(to, &node.store);
    net.deliver();
    assert_eq!(net.leader(), Some(to));
    let got = take(&mut net, to);
    assert!(
        got.iter()
            .any(|c| c.leader == to
                && c.cause == LeaderChangeCause::Elected(ElectionStart::Transfer)),
        "{got:?}"
    );
    let old = take(&mut net, l);
    let left = old.first().expect("the old leader records why it stopped leading");
    assert_eq!((left.previous, left.leader), (l, NodeId(0)));
    assert!(
        matches!(left.cause, LeaderChangeCause::VoteRequest { from, transfer: true, .. } if from == to),
        "{left:?}"
    );
}
