//! 025 T195: the `SetNodeVoting` record (FR-080, FR-056). A node started with `--non-voting` is
//! recorded as such; its replicas are permanent learners. The record waits until every node reads
//! Group 0's format 25, survives a snapshot, and while a node that is not removed is non-voting no
//! node may record a format below 25 (the downgrade is refused).

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs, NodeState, SettingChange, kind};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_NODE_VOTING,
};
use teseladb_meta::node_versions::{FORMAT, key as node_key};
use teseladb_multiraft::StateMachine;
use teseladb_types::NodeId;

fn addrs(name: &str) -> NodeAddrs {
    NodeAddrs {
        name: name.as_bytes().to_vec(),
        peer_addr: format!("{name}:7421").into_bytes(),
        cores: 2,
        ..NodeAddrs::default()
    }
}

/// Three nodes, each recording the format `format`.
fn cluster(format: u8) -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: addrs("n1"),
        cert_fingerprint: [1; 32],
    };
    sm.apply_command(1, &boot);
    for (i, name) in ["n2", "n3"].iter().enumerate() {
        let add = Group0Command::AddNode { node: addrs(name), cert_fingerprint: [i as u8 + 2; 32] };
        assert!(matches!(sm.apply_command(2 + i as u64, &add), Group0Result::Node(_)));
    }
    assert_eq!(sm.nodes.len(), 3);
    for n in 1..=3 {
        assert_eq!(runs(&mut sm, 10 + n, NodeId(n), format), Group0Result::Ok);
    }
    sm
}

fn runs(sm: &mut Group0Sm, index: u64, node: NodeId, format: u8) -> Group0Result {
    let value = Document::new().with(FORMAT, i64::from(format)).to_bytes().expect("bytes");
    sm.apply_command(index, &Group0Command::SetSetting { key: node_key(node), value })
}

fn voting(node: u64, voting: bool) -> Group0Command {
    Group0Command::SetNodeVoting { node: NodeId(node), voting }
}

#[test]
fn the_record_round_trips_with_its_own_kind() {
    for cmd in [voting(3, false), voting(3, true)] {
        assert_eq!(cmd.kind(), kind::SET_NODE_VOTING);
        assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
    }
}

#[test]
fn a_non_voting_node_is_recorded_and_survives_a_snapshot() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(20, &voting(3, false)), Group0Result::Ok);
    assert!(sm.is_non_voting(NodeId(3)));
    assert!(!sm.is_non_voting(NodeId(2)));
    assert_eq!(sm.permanent_learners(), vec![NodeId(3)]);
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restore");
    assert_eq!(copy.permanent_learners(), vec![NodeId(3)]);
    // Voting again takes it away.
    assert_eq!(sm.apply_command(21, &voting(3, true)), Group0Result::Ok);
    assert!(sm.permanent_learners().is_empty());
}

#[test]
fn the_record_waits_until_every_node_reads_format_25() {
    let mut sm = cluster(SNAPSHOT_VERSION_WITHOUT_NODE_VOTING);
    assert_eq!(
        sm.apply_command(20, &voting(3, false)),
        Group0Result::Err(Group0Error::NotEveryNodeRunsIt)
    );
    assert!(!sm.is_non_voting(NodeId(3)));
    // Making a node a voter again changes nothing an older node cannot hold.
    assert_eq!(sm.apply_command(21, &voting(3, true)), Group0Result::Ok);
    for n in 1..=3 {
        runs(&mut sm, 30 + n, NodeId(n), SNAPSHOT_VERSION);
    }
    assert_eq!(sm.apply_command(40, &voting(3, false)), Group0Result::Ok);
}

#[test]
fn unknown_and_removed_nodes_have_no_vote_to_change() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(20, &voting(9, false)), Group0Result::Err(Group0Error::NoSuchNode));
    let remove = Group0Command::SetNodeState { node: NodeId(2), state: NodeState::Removed };
    sm.apply_command(21, &remove);
    assert_eq!(sm.apply_command(22, &voting(2, false)), Group0Result::Err(Group0Error::NoSuchNode));
}

#[test]
fn a_removed_non_voting_node_is_no_permanent_learner() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    sm.apply_command(20, &voting(3, false));
    let remove = Group0Command::SetNodeState { node: NodeId(3), state: NodeState::Removed };
    sm.apply_command(21, &remove);
    assert!(sm.permanent_learners().is_empty());
    // Nor does it hold back the downgrade.
    assert_eq!(
        runs(&mut sm, 22, NodeId(1), SNAPSHOT_VERSION_WITHOUT_NODE_VOTING),
        Group0Result::Ok
    );
}

#[test]
fn the_downgrade_is_refused_while_a_node_is_non_voting() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    sm.apply_command(20, &voting(3, false));
    let before = sm.settings.get(&node_key(NodeId(1))).cloned();
    assert_eq!(
        runs(&mut sm, 21, NodeId(1), SNAPSHOT_VERSION_WITHOUT_NODE_VOTING),
        Group0Result::Err(Group0Error::NotEveryNodeRunsIt)
    );
    assert_eq!(sm.settings.get(&node_key(NodeId(1))).cloned(), before);
    // The batch of settings is refused whole too.
    let old = Document::new().with(FORMAT, 20_i64).to_bytes().expect("bytes");
    let batch = Group0Command::SetSettings(vec![SettingChange {
        key: node_key(NodeId(2)),
        expect: sm.settings.get(&node_key(NodeId(2))).cloned(),
        value: Some(old),
    }]);
    assert_eq!(sm.apply_command(22, &batch), Group0Result::Err(Group0Error::NotEveryNodeRunsIt));
    // The same format again, or a newer one, is no downgrade.
    assert_eq!(runs(&mut sm, 23, NodeId(1), SNAPSHOT_VERSION), Group0Result::Ok);
    // With every node voting again, the downgrade goes through.
    sm.apply_command(24, &voting(3, true));
    assert_eq!(
        runs(&mut sm, 25, NodeId(1), SNAPSHOT_VERSION_WITHOUT_NODE_VOTING),
        Group0Result::Ok
    );
}
