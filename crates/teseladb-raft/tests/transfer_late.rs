//! A hand-over whose `TimeoutNow` arrives after the leader gave the hand-over up: the target's
//! election takes votes that do not wait for the leader's silence, so a write the leader took in
//! between would be lost. The leader takes none and steps down instead.

mod common;

use common::*;
use teseladb_raft::{LeaderChangeCause, MessageType, NodeId, ProposeError};

#[test]
fn a_leader_whose_hand_over_was_sent_and_did_not_end_takes_no_write_it_could_lose() {
    let mut net = Net::new(3, 0, 5);
    let l = net.elect(200);
    net.ticks(5);
    let others: Vec<NodeId> = (1..=3).map(id).filter(|&n| n != l).collect();
    let to = others[0];
    let node = net.nodes.get_mut(&l).expect("the leader");
    node.raw.transfer_leader(to, &node.store);
    net.process(l);
    let held: Vec<_> =
        net.queue.iter().filter(|m| m.ty == MessageType::TimeoutNow).cloned().collect();
    assert_eq!(held.len(), 1, "the target is up to date: it is told to stand at once");
    net.queue.retain(|m| m.ty != MessageType::TimeoutNow);
    net.deliver();
    // The hand-over does not end within an election timeout.
    net.ticks(cfg(1).election_ticks_min + 1);
    let changes = net.nodes.get_mut(&l).expect("the leader").raw.take_leader_changes();
    assert!(changes.iter().any(|c| c.cause == LeaderChangeCause::HandOverGivenUp), "{changes:?}");
    for o in &others {
        net.cut.insert((l, *o));
    }
    assert!(
        matches!(net.propose(l, b"x"), Err(ProposeError::NotLeader { .. })),
        "the old leader takes no write"
    );
    // The `TimeoutNow` arrives now: its election loses nothing.
    let node = net.nodes.get_mut(&to).expect("the target");
    node.raw.step(held[0].clone(), &node.store, &mut net.rng).expect("step succeeds");
    net.deliver();
    net.heal();
    net.ticks(40);
    let leader = net.leader().expect("a leader");
    let taken = net.propose(leader, b"y").expect("the new leader takes writes");
    net.ticks(5);
    assert!(taken > 0);
    assert_eq!(net.data(leader), vec![b"y".to_vec()]);
}

#[test]
fn a_hand_over_that_never_told_its_target_to_stand_leaves_the_leader_taking_writes() {
    let mut net = Net::new(3, 0, 6);
    let l = net.elect(200);
    net.ticks(5);
    let to = (1..=3).map(id).find(|&n| n != l).expect("a follower");
    // The target hears nothing from the leader: it never catches up, no `TimeoutNow` goes.
    net.cut.insert((l, to));
    net.propose(l, b"a").expect("the leader takes the write");
    let node = net.nodes.get_mut(&l).expect("the leader");
    node.raw.transfer_leader(to, &node.store);
    net.deliver();
    net.ticks(cfg(1).election_ticks_min + 1);
    assert_eq!(net.leader(), Some(l));
    net.propose(l, b"b").expect("given up, the hand-over leaves it leader");
}
