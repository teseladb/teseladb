//! 025 FR-056, 007 FR-027: a Group 0 entry a node of an earlier version does not decode is never
//! proposed while that node runs. The released 0.2.2 records Group 0's format 22; it stops
//! applying Group 0 at an entry of a kind it does not know (`SetNodeVoting` 34, `ArchiveKey` 35)
//! or whose bytes it refuses (the tenant limits' last byte, a `bool` in 0.2.2). Refusing such an
//! entry when it is applied is too late for that node: whoever proposes asks
//! [`all_read_entry`] first.

use teseladb_bson::Document;
use teseladb_meta::catalog::CatalogCommand;
use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::group0::{
    Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ARCHIVE,
};
use teseladb_meta::node_versions::{FORMAT, all_read_entry, key as node_key};
use teseladb_meta::request::RequestId;
use teseladb_meta::tenants::TenantLimits;
use teseladb_types::{Decoder, NodeId};

/// The Group 0 format the released 0.2.2 records.
const RELEASED: u8 = SNAPSHOT_VERSION_WITHOUT_ARCHIVE;

fn addrs(name: &str) -> NodeAddrs {
    NodeAddrs {
        name: name.as_bytes().to_vec(),
        peer_addr: format!("{name}:7421").into_bytes(),
        cores: 2,
        ..NodeAddrs::default()
    }
}

/// Three nodes: the first two record `new`, the third `old`.
fn cluster(new: u8, old: u8) -> Group0Sm {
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
    for (n, format) in [(1, new), (2, new), (3, old)] {
        let value = Document::new().with(FORMAT, i64::from(format)).to_bytes().expect("bytes");
        let set = Group0Command::SetSetting { key: node_key(NodeId(n)), value };
        assert_eq!(sm.apply_command(10 + n, &set), Group0Result::Ok);
    }
    sm
}

/// Entries that only a node of this binary decodes.
fn new_entries() -> Vec<Group0Command> {
    let limits = |archive_enabled, sql_enabled| Group0Command::SetTenantLimits {
        tenant: 2,
        limits: TenantLimits { archive_enabled, sql_enabled, ..TenantLimits::default() },
    };
    let voting = Group0Command::SetNodeVoting { node: NodeId(3), voting: true };
    vec![
        voting.clone(),
        Group0Command::SetNodeVoting { node: NodeId(3), voting: false },
        Group0Command::ArchiveKey {
            key_id: 1,
            node: NodeId(1),
            wrapped: vec![1; 40],
            shared: Some(vec![2; 40]),
        },
        limits(true, true),
        limits(false, false),
        Group0Command::EnrollNode { id: [1; 16], secret_hash: [2; 32], key_hash: [3; 32] },
        Group0Command::Catalog(CatalogCommand::SetSqlSchema {
            collection: 1,
            expected_version: 0,
            schema: None,
        }),
        Group0Command::Idempotent {
            req: RequestId { origin: NodeId(1), id: 9 },
            cmd: Box::new(voting),
        },
    ]
}

#[test]
fn no_entry_a_released_node_does_not_decode_is_proposed_while_it_runs() {
    let sm = cluster(SNAPSHOT_VERSION, RELEASED);
    for cmd in new_entries() {
        assert!(!all_read_entry(&sm, &cmd), "{cmd:?} would stop the node of 0.2.2");
    }
}

#[test]
fn the_entries_of_the_released_format_go_on_while_a_released_node_runs() {
    let sm = cluster(SNAPSHOT_VERSION, RELEASED);
    let plain = [
        Group0Command::SetTenantLimits { tenant: 2, limits: TenantLimits::default() },
        Group0Command::NodeBoot { node: NodeId(1), boot_epoch: 3 },
        Group0Command::ClusterTick { cluster_time_ms: 0 },
    ];
    for cmd in plain {
        assert!(all_read_entry(&sm, &cmd), "{cmd:?}");
    }
}

#[test]
fn every_entry_goes_once_every_node_runs_this_binary() {
    let sm = cluster(SNAPSHOT_VERSION, SNAPSHOT_VERSION);
    for cmd in new_entries() {
        assert!(all_read_entry(&sm, &cmd), "{cmd:?}");
    }
}

/// Why the switches wait: 0.2.2 reads the limits' last byte as a `bool`, and the switches give it
/// values a `bool` refuses; limits without them keep the byte as 0.2.2 wrote it.
#[test]
fn the_switches_put_a_value_in_the_limits_that_a_released_node_refuses() {
    let bytes =
        |limits: TenantLimits| Group0Command::SetTenantLimits { tenant: 2, limits }.encode();
    let plain = bytes(TenantLimits::default());
    // Limits 0.2.2 wrote (no switch) read here as the switches' defaults: archive off, SQL on.
    let Ok(Group0Command::SetTenantLimits { limits, .. }) = Group0Command::decode(&plain) else {
        panic!("0.2.2's limits read back");
    };
    assert!(!limits.archive_enabled && limits.sql_enabled);
    for switched in [
        TenantLimits { archive_enabled: true, ..TenantLimits::default() },
        TenantLimits { sql_enabled: false, ..TenantLimits::default() },
    ] {
        let new = bytes(switched);
        assert_eq!(new.len(), plain.len(), "the same layout, one byte apart");
        let at = new.iter().zip(&plain).position(|(a, b)| a != b).expect("a byte differs");
        assert!(Decoder::new(&new[at..=at]).bool().is_err(), "0.2.2 reads a bool there");
        assert!(Decoder::new(&plain[at..=at]).bool().is_ok());
    }
}
