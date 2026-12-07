//! 025 T079 (FR-056, SC-017): the new pieces of the SQL and of the archive wait until every node
//! that is not removed reads them. A node of the version before records a lower peer protocol or
//! range command format in its versions setting; while it does, the SQL frames are not sent and
//! the range commands of the archive (`Freeze`, `Release`, a merge that carries the cut) are not
//! proposed.
#![cfg(target_os = "linux")]

use teseladb_bson::Document;
use teseladb_meta::command::{NodeAddrs, NodeState};
use teseladb_meta::group0::{Group0Sm, NodeInfo};
use teseladb_range::command::{Command, FORMAT_ARCHIVE, FORMAT_SIZED};
use teseladb_server::node_versions::{key, ours, range_format, reads_range_command, sql_frames};
use teseladb_types::NodeId;

/// A cluster of nodes in `states`, each recording `setting` (none: it recorded nothing yet).
fn cluster(nodes: &[(u64, NodeState, Option<Vec<u8>>)]) -> Group0Sm {
    let mut sm = Group0Sm::default();
    for (id, state, setting) in nodes {
        let id = NodeId(*id);
        let info = NodeInfo {
            id,
            addrs: NodeAddrs::default(),
            state: *state,
            joined_index: 1,
            cert_fingerprint: [0; 32],
            boot_epoch: 1,
            tags: Vec::new(),
        };
        sm.nodes.insert(id, info);
        if let Some(v) = setting {
            sm.settings.insert(key(id), v.clone());
        }
    }
    sm
}

/// The setting a node of an older binary records: the peer protocol up to `protocol` and range
/// commands up to `range` (field names as the versions setting writes them).
fn older(protocol: u16, range: u8) -> Vec<u8> {
    Document::new()
        .with("protocol", i64::from(protocol))
        .with("protocolMin", 4_i64)
        .with("fcv", "9.0")
        .with("range", i64::from(range))
        .to_bytes()
        .expect("bytes")
}

fn freeze() -> Command {
    Command::Freeze { start: vec![1], end: vec![2], field: "at".into(), below: 1_000 }
}

fn release() -> Command {
    Command::Release {
        start: vec![1],
        end: vec![2],
        from: vec![1],
        to: vec![2],
        low: i64::MIN,
        high: 1_000,
        entry: 0,
        no_indexes: false,
    }
}

#[test]
fn freeze_and_release_wait_until_every_node_reads_range_format_6() {
    use NodeState::{Active, Removed};
    let sm = cluster(&[(1, Active, Some(ours())), (2, Active, Some(older(7, FORMAT_SIZED)))]);
    assert_eq!(range_format(&sm), FORMAT_SIZED);
    assert!(!reads_range_command(&sm, &freeze()));
    assert!(!reads_range_command(&sm, &release()));
    assert!(reads_range_command(&sm, &Command::Noop), "the commands of the first format go");
    let sm = cluster(&[(1, Active, Some(ours())), (2, Active, Some(ours()))]);
    assert!(range_format(&sm) >= FORMAT_ARCHIVE);
    assert!(reads_range_command(&sm, &freeze()) && reads_range_command(&sm, &release()));
    let sm = cluster(&[(1, Active, None), (2, Removed, Some(older(7, 0)))]);
    assert!(reads_range_command(&sm, &freeze()), "a removed node does not count");
}

#[test]
fn a_node_that_recorded_no_range_format_reads_only_the_first_one() {
    let setting = Document::new().with("fcv", "9.0").to_bytes().expect("bytes");
    let sm = cluster(&[(1, NodeState::Active, Some(setting))]);
    assert_eq!(range_format(&sm), 0);
    assert!(!reads_range_command(&sm, &freeze()));
}

#[test]
fn the_sql_frames_wait_until_every_node_speaks_protocol_8() {
    use NodeState::{Active, Draining};
    assert_eq!(teseladb_io::peer::SQL_FRAMES_VERSION, 8);
    let sm = cluster(&[
        (1, Active, Some(older(8, FORMAT_ARCHIVE))),
        (2, Draining, Some(older(7, FORMAT_ARCHIVE))),
    ]);
    assert!(!sql_frames(&sm), "a draining node still takes fragments");
    let sm = cluster(&[(1, Active, Some(older(8, FORMAT_ARCHIVE))), (2, Active, None)]);
    assert!(!sql_frames(&sm), "a node that recorded nothing yet may run an older build");
    let sm = cluster(&[
        (1, Active, Some(older(8, FORMAT_ARCHIVE))),
        (2, Active, Some(older(8, FORMAT_ARCHIVE))),
    ]);
    assert!(sql_frames(&sm), "every node recorded protocol 8");
}
