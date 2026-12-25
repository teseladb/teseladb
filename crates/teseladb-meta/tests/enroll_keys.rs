//! The use of an enrollment token in Group 0 (013 FR-005): it serves the key of the node that used it until it expires, a
//! snapshot keeps that key, and a cluster with a node of an earlier version refuses the command.

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::enroll_tokens::EnrollToken;
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS,
};
use teseladb_meta::node_versions::{FORMAT, key as node_key};
use teseladb_multiraft::StateMachine;
use teseladb_types::NodeId;

const ID: [u8; 16] = [1; 16];
const SECRET: [u8; 32] = [2; 32];
const KEY: [u8; 32] = [3; 32];

fn run(sm: &mut Group0Sm, cmd: Group0Command) -> Group0Result {
    let next = sm.applied + 1;
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd.clone()));
    sm.apply_command(next, &cmd)
}

/// A cluster of one node of snapshot format `format`, with a token until minute 1.
fn cluster(format: u8) -> Group0Sm {
    let mut sm = Group0Sm::default();
    let first_node = NodeAddrs { name: b"n1".to_vec(), cores: 1, ..NodeAddrs::default() };
    run(
        &mut sm,
        Group0Command::Bootstrap { cluster_id: [9; 16], first_node, cert_fingerprint: [0; 32] },
    );
    let runs = Document::new().with(FORMAT, i64::from(format)).to_bytes().unwrap();
    let recorded = Group0Command::SetSetting { key: node_key(NodeId(1)), value: runs };
    assert_eq!(run(&mut sm, recorded), Group0Result::Ok);
    let token = EnrollToken { id: ID, secret_hash: SECRET, expires_ms: 60_000, used: false };
    assert_eq!(run(&mut sm, Group0Command::CreateEnrollToken(token)), Group0Result::Ok);
    sm
}

fn enroll(key_hash: [u8; 32]) -> Group0Command {
    Group0Command::EnrollNode { id: ID, secret_hash: SECRET, key_hash }
}

#[test]
fn a_token_serves_the_key_that_used_it_until_it_expires() {
    let mut sm = cluster(SNAPSHOT_VERSION);
    assert_eq!(run(&mut sm, enroll(KEY)), Group0Result::Ok);
    // From a snapshot too: the node may ask again another member, which had it from one.
    let mut other = Group0Sm::default();
    other.restore(&sm.snapshot()).unwrap();
    assert_eq!(other.enroll_tokens, sm.enroll_tokens);
    assert_eq!(run(&mut other, enroll(KEY)), Group0Result::Ok);
    let used = Group0Result::Err(Group0Error::EnrollTokenUsed);
    assert_eq!(run(&mut other, enroll([4; 32])), used);
    run(&mut other, Group0Command::ClusterTick { cluster_time_ms: 60_000 });
    let expired = Group0Result::Err(Group0Error::EnrollTokenExpired);
    assert_eq!(run(&mut other, enroll(KEY)), expired);
}

#[test]
fn a_node_of_an_earlier_version_keeps_the_key_out() {
    let mut sm = cluster(SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS);
    let refused = Group0Result::Err(Group0Error::NotEveryNodeRunsIt);
    assert_eq!(run(&mut sm, enroll(KEY)), refused);
    // The token is still there for the command that every node reads.
    let single = Group0Command::ConsumeEnrollToken { id: ID, secret_hash: SECRET };
    assert_eq!(run(&mut sm, single), Group0Result::Ok);
    assert_eq!(sm.snapshot()[0], SNAPSHOT_VERSION_WITHOUT_ENROLL_KEYS);
    let mut back = Group0Sm::default();
    back.restore(&sm.snapshot()).unwrap();
    assert_eq!(back.enroll_tokens, sm.enroll_tokens);
}
