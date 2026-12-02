//! 007 FR-040: a split whose new range is born on another core of every node. `SplitRangeTo`
//! records the split and its target core; `CompleteSplit` creates the new range on the parent's
//! core with its move to the target core recorded in the same entry, so that each node takes it
//! there from the files of the cut. Kind 36 came with Group 0's format 28: while a node records
//! format 27 it is refused (and its proposer asks first). The target cores travel in the snapshot
//! of format 28; one of format 27 restores without them.

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs, kind};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES,
};
use teseladb_meta::node_versions::{FORMAT, all_read_entry, key as node_key};
use teseladb_multiraft::StateMachine;
use teseladb_types::{GroupId, NodeId};

const G: GroupId = GroupId(1);

fn addrs(name: &str, cores: u16) -> NodeAddrs {
    NodeAddrs {
        name: name.as_bytes().to_vec(),
        peer_addr: format!("{name}:7421").into_bytes(),
        cores,
        ..NodeAddrs::default()
    }
}

/// Nodes 1 (four cores) and 2 (three cores) recording format `format`, and range 1 over both.
fn cluster(format: u8) -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: addrs("n1", 4),
        cert_fingerprint: [1; 32],
    };
    sm.apply_command(1, &boot);
    let add = Group0Command::AddNode { node: addrs("n2", 3), cert_fingerprint: [2; 32] };
    assert!(matches!(sm.apply_command(2, &add), Group0Result::Node(_)));
    for n in 1..=2 {
        let value = Document::new().with(FORMAT, i64::from(format)).to_bytes().expect("bytes");
        let set = Group0Command::SetSetting { key: node_key(NodeId(n)), value };
        assert_eq!(sm.apply_command(2 + n, &set), Group0Result::Ok);
    }
    let create = Group0Command::CreateRange {
        start: b"b".to_vec(),
        end: b"y".to_vec(),
        replicas: vec![NodeId(1), NodeId(2)],
    };
    assert_eq!(sm.apply_command(5, &create), Group0Result::Range(G));
    sm
}

fn split_to(core: u16) -> Group0Command {
    Group0Command::SplitRangeTo { group: G, at: b"m".to_vec(), core }
}

#[test]
fn the_split_with_a_target_core_round_trips_with_its_own_kind() {
    let cmd = split_to(2);
    assert_eq!(cmd.kind(), kind::SPLIT_RANGE_TO);
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
}

#[test]
fn the_new_range_is_created_with_its_move_to_the_target_core_in_the_same_entry() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    let own = sm.ranges[&G].core;
    let target = (own + 1) % 3;
    assert_eq!(sm.apply_command(6, &split_to(3)), Group0Result::Err(Group0Error::BadCore));
    assert!(sm.ranges[&G].pending_split.is_none(), "a core node 2 lacks records nothing");
    let Group0Result::Range(new) = sm.apply_command(7, &split_to(target)) else {
        panic!("the split is recorded")
    };
    assert_eq!(sm.split_cores.get(&G), Some(&target));
    // The target core travels in the snapshot of format 28.
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert_eq!(copy.split_cores, sm.split_cores);
    let done = Group0Command::CompleteSplit { group: G, at: b"m".to_vec(), at_index: 4 };
    assert_eq!(sm.apply_command(9, &done), Group0Result::Range(new));
    let half = &sm.ranges[&new];
    assert_eq!(half.core, own, "born on its parent's core in Group 0's descriptor");
    assert_eq!(sm.relocations.get(&new), Some(&(target, 9)), "its move, in the same entry");
    assert!(sm.split_cores.is_empty());
    // Moving, it neither splits nor merges until its move completes.
    let again = Group0Command::SplitRange { group: new, at: b"p".to_vec() };
    assert_eq!(sm.apply_command(10, &again), Group0Result::Err(Group0Error::RangeBusy));
    let moved = Group0Command::CompleteRelocate { group: new, core: target };
    assert_eq!(sm.apply_command(11, &moved), Group0Result::Ok);
    assert_eq!(sm.ranges[&new].core, target);
}

#[test]
fn a_split_to_its_own_core_is_a_plain_split() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    let own = sm.ranges[&G].core;
    let Group0Result::Range(new) = sm.apply_command(6, &split_to(own)) else {
        panic!("the split is recorded")
    };
    assert!(sm.split_cores.is_empty());
    let done = Group0Command::CompleteSplit { group: G, at: b"m".to_vec(), at_index: 4 };
    assert_eq!(sm.apply_command(7, &done), Group0Result::Range(new));
    assert!(sm.relocations.is_empty());
}

#[test]
fn while_a_node_reads_format_27_the_split_with_a_target_core_is_refused() {
    let mut sm = cluster(SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES);
    assert!(!all_read_entry(&sm, &split_to(2)), "its proposer asks first");
    let plain = Group0Command::SplitRange { group: G, at: b"m".to_vec() };
    assert!(all_read_entry(&sm, &plain));
    let refused = Group0Result::Err(Group0Error::NotEveryNodeRunsIt);
    assert_eq!(sm.apply_command(6, &split_to(2)), refused);
    assert!(sm.ranges[&G].pending_split.is_none());
    // The snapshot is written in format 27, which a node of the version before reads.
    assert_eq!(sm.snapshot()[0], SNAPSHOT_VERSION_WITHOUT_SPLIT_CORES);
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restores");
    assert!(copy.split_cores.is_empty());
}
