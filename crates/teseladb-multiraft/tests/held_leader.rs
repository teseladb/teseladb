//! A leader whose core goes quiet while its node still talks (its other frames arrive) is not
//! deposed before `leader_alive_ticks`; one whose node goes silent is replaced after the
//! election timeout and the silence that makes a node suspect.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use common::*;
use teseladb_multiraft::PeerFrame;
use teseladb_raft::RaftConfig;
use teseladb_types::NodeId;

/// The node whose group frames are lost.
static QUIET: AtomicU64 = AtomicU64::new(0);

/// Loses the group frames of the quiet node and keeps its pings (heartbeats of no group).
fn group_frames_of_the_quiet_node(from: NodeId, _to: NodeId, f: &PeerFrame) -> bool {
    let pings = matches!(f, PeerFrame::Heartbeats { beats, .. } if beats.is_empty());
    from.0 == QUIET.load(Ordering::Relaxed) && !pings
}

fn term(c: &Cluster, n: NodeId) -> u64 {
    c.nodes[&n].core.status(G).unwrap().hard_state.term
}

#[test]
fn a_leader_whose_node_still_talks_is_not_deposed_by_a_quiet_core() {
    let mut c = Cluster::new(3);
    let l = c.elect();
    c.ticks(5);
    let t = term(&c, l);
    QUIET.store(l.0, Ordering::Relaxed);
    c.drop = Some(group_frames_of_the_quiet_node);
    let alive = RaftConfig::new(l).leader_alive_ticks;
    c.ticks(alive - 20);
    assert!(
        c.others(l).iter().all(|&f| term(&c, f) == t),
        "no follower stood against a leader whose node it hears"
    );
    c.drop = None;
    c.ticks(10);
    assert_eq!(c.leader(), Some(l));
    assert_eq!(term(&c, l), t);
    // Quiet for good, its group elects another leader once the bound passes.
    c.drop = Some(group_frames_of_the_quiet_node);
    c.ticks(alive + 2 * RaftConfig::new(l).election_ticks_max);
    let others = c.others(l);
    assert!(others.iter().any(|&f| term(&c, f) > t), "a follower stood after the bound");
    c.drop = None;
}
