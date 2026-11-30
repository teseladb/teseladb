//! 025 FR-066 (decision of 30-11-2026): the cluster's archive keys in Group 0, each kept wrapped
//! with the master key of every node that took it and with the key derived from the cluster's
//! PKI. The entry waits until every node reads Group 0's format 26, a key made at the same time as
//! another is refused, a rotation keeps the old keys, and the keys survive a snapshot.

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs, kind};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS,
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

fn runs(sm: &mut Group0Sm, index: u64, node: NodeId, format: u8) -> Group0Result {
    let value = Document::new().with(FORMAT, i64::from(format)).to_bytes().expect("bytes");
    sm.apply_command(index, &Group0Command::SetSetting { key: node_key(node), value })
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
    for n in 1..=3 {
        assert_eq!(runs(&mut sm, 10 + n, NodeId(n), format), Group0Result::Ok);
    }
    sm
}

fn key(key_id: u16, node: u64, byte: u8, shared: Option<u8>) -> Group0Command {
    Group0Command::ArchiveKey {
        key_id,
        node: NodeId(node),
        wrapped: vec![byte; 64],
        shared: shared.map(|b| vec![b; 64]),
    }
}

#[test]
fn the_entry_round_trips_with_its_own_kind() {
    for cmd in [key(1, 2, 3, Some(4)), key(1, 2, 3, None)] {
        assert_eq!(cmd.kind(), kind::ARCHIVE_KEY);
        assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
    }
}

#[test]
fn each_node_records_its_wrapping_and_a_rotation_keeps_the_old_keys_through_a_snapshot() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(20, &key(1, 1, 1, Some(9))), Group0Result::Ok);
    // Node 2 made a key 1 of its own at the same time: refused, it takes node 1's.
    assert_eq!(
        sm.apply_command(21, &key(1, 2, 2, Some(8))),
        Group0Result::Err(Group0Error::SettingConflict)
    );
    assert_eq!(sm.apply_command(22, &key(1, 2, 2, None)), Group0Result::Ok);
    assert_eq!(sm.apply_command(23, &key(1, 3, 3, None)), Group0Result::Ok);
    assert_eq!(sm.apply_command(24, &key(2, 3, 4, Some(5))), Group0Result::Ok);
    assert_eq!(sm.archive_keys.current, 2);
    assert_eq!(sm.archive_keys.keys[&1].nodes.len(), 3);
    assert_eq!(sm.archive_keys.keys[&1].shared, vec![9; 64]);
    // Only a node of the cluster records a wrapping.
    assert_eq!(
        sm.apply_command(25, &key(2, 9, 4, None)),
        Group0Result::Err(Group0Error::NoSuchNode)
    );
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restore");
    assert_eq!(copy.archive_keys, sm.archive_keys);
}

/// Decision of 30-11-2026: a backup carries the archive keys in their shared form only, and a
/// restore puts them in the new cluster's Group 0, where its nodes take them through the PKI.
#[test]
fn a_backup_carries_the_shared_keys_and_a_restore_installs_them() {
    use teseladb_meta::command::{RestoredSecurity, decode_restore, encode_restore};
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(20, &key(1, 1, 1, Some(9))), Group0Result::Ok);
    assert_eq!(sm.apply_command(21, &key(1, 2, 2, None)), Group0Result::Ok);
    let security = RestoredSecurity {
        tenants: (*sm.tenants).clone(),
        security: sm.security.clone(),
        archive_keys: sm.archive_keys.shared_only(),
        ..RestoredSecurity::default()
    };
    let mut e = teseladb_types::Encoder::new();
    encode_restore(&mut e, &sm.catalog, &sm.indexes, Some(&security));
    let bytes = e.finish();
    let (catalog, indexes, restored) =
        decode_restore(&mut teseladb_types::Decoder::new(&bytes)).expect("decode");
    let restored = restored.expect("security");
    assert_eq!(restored.archive_keys.current, 1);
    assert_eq!(restored.archive_keys.keys[&1].shared, vec![9; 64]);
    assert!(restored.archive_keys.keys[&1].nodes.is_empty(), "no node's own wrapping");

    let mut fresh = cluster(SNAPSHOT_VERSION);
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: Some(Box::new(restored)),
    };
    assert_eq!(fresh.apply_command(30, &restore), Group0Result::Ok);
    assert_eq!(fresh.archive_keys, sm.archive_keys.shared_only());
    // A new key of the restored cluster goes on after the original's.
    assert_eq!(fresh.apply_command(31, &key(2, 1, 5, Some(6))), Group0Result::Ok);
}

#[test]
fn the_entry_waits_until_every_node_reads_format_26() {
    let mut sm = cluster(SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS);
    assert_eq!(
        sm.apply_command(20, &key(1, 1, 1, Some(9))),
        Group0Result::Err(Group0Error::NotEveryNodeRunsIt)
    );
    // The snapshot in format 25 leaves the keys out and still reads.
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restore");
    assert!(copy.archive_keys.is_empty());
}
