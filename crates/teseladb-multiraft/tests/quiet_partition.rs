//! A group that went quiet (no request for a while, so its leader stopped its heartbeats) loses
//! its leader to a partition that drops packets without closing the connections (iptables
//! `DROP`, a cable): no connection drops, so nothing reports the leader unreachable. The other
//! two replicas have to notice the silence of the leader's node and elect a new leader (005
//! FR-016, the 002 battery's `rollback-w1` against a real cluster, where none was elected in
//! 90 s).

mod common;

use common::*;
use teseladb_raft::Role;
use teseladb_types::GroupId;

/// Longest a majority may take to elect after the cut: a few election timeouts.
const ELECT_WITHIN_TICKS: u32 = 300;

#[test]
fn a_quiet_group_elects_a_new_leader_when_its_leader_is_cut_off_silently() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    // Idle well past `quiesce_after_ticks`: the group is quiescent on every replica.
    c.ticks(400);
    assert!(c.nodes.values().all(|n| n.core.is_quiesced(G)), "quiescent");
    c.isolate(l);
    let mut elected = None;
    for _ in 0..ELECT_WITHIN_TICKS {
        c.tick();
        elected = c
            .others(l)
            .into_iter()
            .find(|n| c.nodes[n].core.status(G).is_some_and(|s| s.role == Role::Leader));
        if elected.is_some() {
            break;
        }
    }
    let n = elected.expect("the majority elects a leader");
    c.propose(n, b"b").unwrap();
    c.ticks(5);
    assert!(c.sm(n).data.ends_with(b"b"));
    // Healed, the old leader follows the new one.
    c.heal();
    c.ticks(100);
    assert!(c.sm(l).data.ends_with(b"b"));
}

/// A peer whose connections stay open but that answers nothing (a paused process, packets dropped) turns silent for
/// every other node once the pings of their cores no longer hear it, quiescent groups or not; the others stay heard
/// (025 FR-025: the native SQL counts a peer that turns silent as lost).
#[test]
fn a_peer_that_answers_nothing_turns_silent_and_the_others_stay_heard() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(400);
    assert!(c.nodes.values().all(|n| n.core.is_quiesced(G)), "quiescent");
    for n in c.nodes.keys().copied().collect::<Vec<_>>() {
        assert!(c.nodes[&n].core.silent_peers(c.now).is_empty(), "quiet groups still ping");
    }
    let others = c.others(l);
    let (f, g) = (others[0], others[1]);
    c.isolate(g);
    c.ticks(ELECT_WITHIN_TICKS);
    assert_eq!(c.nodes[&f].core.silent_peers(c.now), vec![g]);
    assert_eq!(c.nodes[&l].core.silent_peers(c.now), vec![g]);
    c.heal();
    c.ticks(100);
    assert!(c.nodes[&f].core.silent_peers(c.now).is_empty(), "heard again");
}

/// Each peer a core begins to hold silent is told once, with how long it had not heard it (the
/// node's log says so): not again while it stays silent, again after it is heard and goes silent
/// once more.
#[test]
fn a_peer_held_silent_is_told_once_with_how_long_it_was_not_heard() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(400);
    let f = c.others(l)[0];
    assert!(c.nodes.get_mut(&f).unwrap().core.take_silenced().is_empty(), "all heard");
    let g = c.others(l)[1];
    c.isolate(g);
    c.ticks(ELECT_WITHIN_TICKS);
    let told = c.nodes.get_mut(&f).unwrap().core.take_silenced();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, g);
    // The core's silence bound (`SILENT_AFTER`, 500 ms).
    assert!(told[0].1.as_millis() >= 500, "{:?}", told[0].1);
    c.ticks(50);
    assert!(c.nodes.get_mut(&f).unwrap().core.take_silenced().is_empty(), "still silent");
    c.heal();
    c.ticks(100);
    c.isolate(g);
    c.ticks(ELECT_WITHIN_TICKS);
    let again = c.nodes.get_mut(&f).unwrap().core.take_silenced();
    assert_eq!(again.iter().map(|(n, _)| *n).collect::<Vec<_>>(), vec![g]);
}

/// A core whose own thread did not run for 700 ms (a loaded machine) heard nothing meanwhile,
/// whatever its peers sent: their frames wait in its sockets for its next turns. It does not hold
/// them silent for it, and its range keeps its leader: only the time the core ran counts toward a
/// peer's silence. A peer that then truly stops is still held silent after 500 ms of the core
/// running (e026-iw: 1236 silence marks of live nodes in ten copies of fresh_cluster, half of them
/// a core marking both of its peers in the same millisecond).
#[test]
fn a_core_that_was_held_up_does_not_hold_its_live_peers_silent() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(20);
    let f = c.others(l)[0];
    assert!(c.nodes.get_mut(&f).unwrap().core.take_silenced().is_empty(), "all heard");
    // Core f does not run for 700 ms: the others' frames are not read until it runs again.
    let held = c.now + teseladb_types::Nanos::from_millis(700);
    c.now = held;
    let wall = WALL0 + held.as_millis();
    c.nodes.get_mut(&f).unwrap().core.on_tick(held, wall);
    let told = c.nodes.get_mut(&f).unwrap().core.take_silenced();
    assert!(told.is_empty(), "a held-up core blamed its live peers: {told:?}");
    assert!(c.nodes[&f].core.silent_peers(held).is_empty());
    c.ticks(5);
    assert_eq!(c.nodes[&f].core.status(G).unwrap().leader, l, "the range keeps its leader");
    assert!(c.nodes.get_mut(&f).unwrap().core.take_silenced().is_empty());
    // A peer that truly stops is held silent within the usual bound.
    let g = c.others(l)[1];
    c.isolate(g);
    c.ticks(ELECT_WITHIN_TICKS);
    let gone = c.nodes.get_mut(&f).unwrap().core.take_silenced();
    assert_eq!(gone.iter().map(|(n, _)| *n).collect::<Vec<_>>(), vec![g]);
    assert!(gone[0].1.as_millis() >= 500 && gone[0].1.as_millis() < 700, "{:?}", gone[0].1);
}

/// The last index of a group's log, read on every poll by the views' publication (025 FR-084), is the one its whole
/// status gives, on the leader and on a follower, before and after a write, and none for a group the core lacks.
#[test]
fn the_last_index_of_a_group_is_the_one_its_status_gives_without_building_it() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    let f = c.others(l)[0];
    let same = |c: &Cluster, n| {
        let core = &c.nodes[&n].core;
        core.last_index(G) == core.status(G).map(|s| s.last_index)
    };
    assert!(same(&c, l) && same(&c, f));
    let before = c.nodes[&l].core.last_index(G).expect("the group");
    c.propose(l, b"a").unwrap();
    c.ticks(5);
    assert!(c.nodes[&l].core.last_index(G).expect("the group") > before, "the write is in the log");
    assert!(same(&c, l) && same(&c, f));
    assert_eq!(c.nodes[&l].core.last_index(GroupId(9_999)), None);
}

/// A quiet follower that stops hearing another follower stays quiet: only its leader's silence
/// wakes it.
#[test]
fn a_silent_follower_does_not_wake_the_other_quiet_follower() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(400);
    assert!(c.nodes.values().all(|n| n.core.is_quiesced(G)), "quiescent");
    let others = c.others(l);
    let (f, g) = (others[0], others[1]);
    c.isolate(g);
    c.ticks(ELECT_WITHIN_TICKS);
    assert!(c.nodes[&f].core.is_quiesced(G), "its leader still answers");
    assert_eq!(c.nodes[&f].core.status(G).unwrap().leader, l);
}

/// The round the authorization fence asks for (013 FR-012, D-073): a quiet leader wakes up to send
/// it and reads back when it left once a majority answered; cut off, it never gets there.
#[test]
fn a_confirm_round_wakes_a_quiet_leader_and_needs_a_majority() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(400);
    assert!(c.nodes[&l].core.is_quiesced(G));
    let f = c.others(l)[0];
    assert_eq!(c.nodes[&f].core.quorum_heard_at(G), None, "a follower");
    assert_eq!(c.nodes[&l].core.quorum_heard_at(GroupId(999)), None, "no such group");
    let asked = c.now;
    let now = c.now;
    c.nodes.get_mut(&l).unwrap().core.send_confirm_round(G, now);
    c.nodes.get_mut(&f).unwrap().core.send_confirm_round(GroupId(999), now);
    assert!(!c.nodes[&l].core.is_quiesced(G));
    c.ticks(3);
    assert!(c.nodes[&l].core.quorum_heard_at(G).is_some_and(|h| h >= asked));
    c.isolate(l);
    c.ticks(1);
    let cut = c.now;
    let now = c.now;
    c.nodes.get_mut(&l).unwrap().core.send_confirm_round(G, now);
    c.ticks(50);
    assert!(c.nodes[&l].core.quorum_heard_at(G).is_some_and(|h| h < cut));
}

/// A quiet leader holds no lease, so the reads served on other threads with it (005 FR-028)
/// would go back to the core: `wake_leader` wakes it and, alone in its group, it reads with its
/// lease again at once; a follower or an awake leader is left as it is.
#[test]
fn a_quiet_single_leader_wakes_and_reads_with_its_lease_again() {
    let mut c = Cluster::new(1);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(400);
    let now = c.now;
    assert!(c.nodes[&l].core.is_quiesced(G));
    assert!(!c.nodes[&l].core.lease_readable(G, now), "no lease while quiet");
    assert!(c.nodes.get_mut(&l).unwrap().core.wake_leader(G));
    assert!(!c.nodes[&l].core.is_quiesced(G));
    assert!(c.nodes[&l].core.lease_readable(G, now), "its lease again");
    assert!(!c.nodes.get_mut(&l).unwrap().core.wake_leader(G), "already awake");
    assert!(!c.nodes.get_mut(&l).unwrap().core.wake_leader(GroupId(999)), "no such group");
}

/// Three replicas: a follower is not woken by it.
#[test]
fn wake_leader_leaves_a_quiet_follower_alone() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(400);
    let f = c.others(l)[0];
    assert!(!c.nodes.get_mut(&f).unwrap().core.wake_leader(G));
    assert!(c.nodes[&f].core.is_quiesced(G));
}

/// The core is at rest once every group of it is (H-037): before, a group still awake keeps it busy.
#[test]
fn a_core_rests_when_all_its_groups_are_quiet() {
    let mut c = Cluster::new(1);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(10);
    assert!(!c.nodes[&l].core.all_quiesced(), "just wrote");
    c.ticks(400);
    assert!(c.nodes[&l].core.all_quiesced());
    assert!(c.nodes.get_mut(&l).unwrap().core.wake_leader(G));
    assert!(!c.nodes[&l].core.all_quiesced(), "woken");
}

/// Alone in its group, the leader is the majority of the round (013 FR-012, H-039): the round is
/// answered as it leaves and the quiet group is not woken; with other voters it still needs them.
#[test]
fn a_sole_voter_answers_its_confirm_round_without_waking() {
    let mut c = Cluster::new(1);
    let l = c.elect();
    c.propose(l, b"a").unwrap();
    c.ticks(400);
    assert!(c.nodes[&l].core.is_quiesced(G));
    let now = c.now;
    c.nodes.get_mut(&l).unwrap().core.send_confirm_round(G, now);
    assert!(c.nodes[&l].core.is_quiesced(G), "still quiet");
    assert_eq!(c.nodes[&l].core.quorum_heard_at(G), Some(now), "heard as it left");
    c.ticks(5);
    let later = c.now;
    c.nodes.get_mut(&l).unwrap().core.send_confirm_round(G, later);
    assert_eq!(c.nodes[&l].core.quorum_heard_at(G), Some(later));
    assert!(c.nodes[&l].core.all_quiesced());
}
