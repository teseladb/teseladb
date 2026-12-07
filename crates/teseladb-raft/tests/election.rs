//! Elections (one node, several, split votes), `PreVote`, `CheckQuorum`, abdication without
//! quorum, start-up and lease guards, and partitions.

mod common;

use common::*;
use teseladb_raft::{MessageType, ProposeError, Role};

#[test]
fn single_node_elects_itself_and_commits() {
    let mut net = Net::new(1, 0, 1);
    let l = net.elect(100);
    assert_eq!(l, id(1));
    assert_eq!(net.term(l), 1);
    net.propose(l, b"a").expect("propose succeeds");
    net.ticks(2);
    assert_eq!(net.data(l), vec![b"a".to_vec()]);
    // Read: immediate with a single voter (after applying the Noop).
    let node = net.nodes.get_mut(&l).expect("get_mut succeeds");
    assert!(node.raw.can_lease_read(net.now));
    node.raw.read_index(7, &node.store).expect("read_index succeeds");
    net.process_all();
    assert_eq!(net.nodes[&l].read_states.last().expect("last succeeds").ctx, 7);
}

#[test]
fn three_nodes_elect_exactly_one_leader_per_term() {
    for seed in 0..50 {
        let mut net = Net::new(3, 0, seed);
        let l = net.elect(200);
        net.ticks(20);
        assert_eq!(net.leader(), Some(l), "seed {seed}: the leader stays");
        let others: Vec<_> = (1..=3).map(id).filter(|&n| n != l).collect();
        for o in others {
            assert_eq!(net.role(o), Role::Follower);
            assert_eq!(net.term(o), net.term(l));
        }
    }
}

#[test]
fn split_votes_are_resolved_by_randomized_timeouts() {
    // Five nodes and vote messages lost at first: a leader eventually emerges.
    for seed in 0..20 {
        let mut net = Net::new(5, 0, 100 + seed);
        net.drop_types.insert(MessageType::VoteResp as u8);
        net.ticks(60);
        assert!(net.leader().is_none());
        net.heal();
        net.elect(400);
    }
}

#[test]
fn followers_do_not_vote_while_hearing_the_leader() {
    let mut net = Net::new(3, 0, 7);
    let l = net.elect(200);
    let f = (1..=3).map(id).find(|&n| n != l).expect("find succeeds");
    // An isolated follower gets no votes (the others hear the leader) and when it comes back it does
    // not take leadership away thanks to PreVote: its term does not rise.
    net.isolate(f);
    net.ticks(100);
    let t = net.term(l);
    assert_eq!(net.term(f), t, "PreVote: the isolated node does not increase its term");
    net.heal();
    net.ticks(30);
    assert_eq!(net.leader(), Some(l));
    assert_eq!(net.term(l), t);
}

#[test]
fn leader_abdicates_without_quorum_and_a_new_one_is_elected() {
    let mut net = Net::new(3, 0, 9);
    let l = net.elect(200);
    net.isolate(l);
    // CheckQuorum: without its quorum it loses its lease at once, and the other two elect.
    net.ticks(40);
    assert!(!net.nodes[&l].raw.can_lease_read(net.now));
    let l2 = (1..=3).map(id).find(|&n| n != l && net.role(n) == Role::Leader);
    let l2 = l2.expect("the other two elect");
    // It steps down after `step_down_ticks` without its quorum (checked every election timeout).
    net.ticks(cfg(1).step_down_ticks + cfg(1).election_ticks_min);
    assert_ne!(net.role(l), Role::Leader);
    let node = net.nodes.get_mut(&l).expect("get_mut succeeds");
    assert!(matches!(
        node.raw.propose(teseladb_types::Bytes::from("x"), &node.store),
        Err(ProposeError::NotLeader { .. })
    ));
    net.heal();
    net.ticks(30);
    assert_eq!(net.role(l), Role::Follower);
    assert_eq!(net.leader(), Some(l2));
}

#[test]
fn restarted_node_does_not_vote_during_boot_guard() {
    let mut net = Net::new(3, 0, 11);
    let l = net.elect(200);
    for n in 1..=3 {
        net.restart(id(n), cfg);
    }
    // Freshly started, nobody grants votes for election_ticks_max: there is no leader right away.
    net.ticks(25);
    assert!(net.leader().is_none(), "nobody votes during start-up");
    let l2 = net.elect(300);
    assert!(net.term(l2) > 0);
    let _ = l;
}

#[test]
fn learners_never_campaign() {
    let mut net = Net::new(1, 1, 13);
    let l = net.elect(100);
    net.propose(l, b"x").expect("propose succeeds");
    net.ticks(5);
    assert_eq!(net.role(id(2)), Role::Learner);
    assert_eq!(net.data(id(2)), vec![b"x".to_vec()], "the learner receives the log");
    // Without a leader, the learner never stands for election.
    net.isolate(l);
    net.ticks(200);
    assert_eq!(net.role(id(2)), Role::Learner);
}

#[test]
fn a_node_that_may_not_lead_votes_but_neither_campaigns_nor_takes_a_transfer() {
    // A node whose clock is out of margin accepts no leadership until it is back.
    let mut net = Net::new(3, 0, 41);
    let l = net.elect(300);
    let aside = (1..=3).map(id).find(|&n| n != l).expect("find succeeds");
    net.nodes.get_mut(&aside).expect("get_mut succeeds").raw.set_may_lead(false);
    // A transfer to it: the TimeoutNow does not make it campaign.
    let node = net.nodes.get_mut(&l).expect("get_mut succeeds");
    node.raw.transfer_leader(aside, &node.store);
    net.deliver();
    net.ticks(5);
    assert_ne!(net.leader(), Some(aside));
    // Alone with the old leader gone, it never campaigns; it still votes for the third node.
    net.isolate(l);
    net.ticks(300);
    let leader = net.leader().expect("the third node leads with its vote");
    assert!(leader != aside && leader != l, "{leader:?}");
    assert_ne!(net.role(aside), Role::Candidate);
    // Back in margin, it may lead again.
    net.nodes.get_mut(&aside).expect("get_mut succeeds").raw.set_may_lead(true);
    let node = net.nodes.get_mut(&leader).expect("get_mut succeeds");
    node.raw.transfer_leader(aside, &node.store);
    net.deliver();
    net.ticks(10);
    assert_eq!(net.leader(), Some(aside));
}

/// 026 (lane HR's open question): a replica that installed a snapshot whose data reaches past the
/// snapshot's index replays the committed entries between them, its applied index behind what its
/// files hold. Elected while it replays, it serves no leader read: the first entry of its term
/// comes after every entry of its log, the files' newest one included, and `leader_ready` waits
/// until that entry is applied. The server's derived-write reads (`RemoteReq::Derived`, the
/// stored vectors and terms behind `$vectorSearch` and `$search`) ask exactly `leader_ready`.
#[test]
fn a_leader_still_replaying_its_log_serves_no_read_until_it_applied_its_term_entry() {
    let mut net = Net::new(3, 0, 43);
    let l = net.elect(300);
    net.process_all();
    let replaying = (1..=3).map(id).find(|&n| n != l).expect("a follower");
    // From here its state machine holds back what it is handed, as a replay over a snapshot's data.
    net.hold_apply(replaying);
    let snapshot_index = net.nodes[&replaying].raw.applied();
    for i in 0..8u8 {
        net.propose(l, &[b'w', i]).expect("propose succeeds");
    }
    net.ticks(2);
    let files_reach = net.nodes[&replaying].raw.last_index(&net.nodes[&replaying].store);
    assert!(files_reach > snapshot_index, "the tail it replays");
    assert_eq!(net.nodes[&replaying].raw.applied(), snapshot_index);
    // Leadership moves to it while it replays.
    let node = net.nodes.get_mut(&l).expect("get_mut succeeds");
    node.raw.transfer_leader(replaying, &node.store);
    net.deliver();
    net.ticks(5);
    assert_eq!(net.leader(), Some(replaying));
    let node = &net.nodes[&replaying];
    let term_entry = node.raw.last_index(&node.store);
    assert!(term_entry > files_reach, "its term's first entry follows every entry it replays");
    assert!(node.raw.applied() < files_reach, "still replaying");
    assert!(!node.raw.leader_ready(), "no read while it replays");
    // The replay ends: the reads open.
    net.release_apply(replaying);
    net.ticks(2);
    let node = &net.nodes[&replaying];
    assert!(node.raw.applied() >= term_entry);
    assert!(node.raw.leader_ready());
}

#[test]
fn role_leader_ready_and_lost_quorum_follow_the_group() {
    let mut net = Net::new(3, 0, 41);
    let l = net.elect(200);
    net.process_all();
    let leader = &net.nodes[&l].raw;
    assert_eq!(leader.role(), Role::Leader);
    assert!(leader.leader_ready());
    assert!(!leader.lost_quorum());
    let follower = net.nodes.keys().copied().find(|&n| n != l).expect("a follower");
    assert_eq!(net.nodes[&follower].raw.role(), Role::Follower);
    assert!(!net.nodes[&follower].raw.leader_ready());
    // Cut off from both followers for longer than an election timeout, it loses its quorum.
    net.isolate(l);
    net.ticks(common::cfg(1).election_ticks_max * 2);
    let leader = &net.nodes[&l].raw;
    // It still leads (step_down_ticks is longer) but can no longer confirm a read.
    assert_eq!(leader.role(), Role::Leader);
    assert!(leader.lost_quorum());
}
