//! 025 T077: the `sqlEnabled` switch of a tenant (FR-079): on unless support turns it off,
//! written as before it existed while it is on, held back until every node reads Group 0's
//! format 23, and lost (back on) in a snapshot of the formats before it.

use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ARCHIVE,
};
use teseladb_meta::node_versions::{FORMAT, key as node_key};
use teseladb_meta::tenants::TenantLimits;
use teseladb_multiraft::StateMachine;
use teseladb_types::{Decoder, Encoder};

fn cluster_with_tenant() -> (Group0Sm, u32) {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 2, ..NodeAddrs::default() },
        cert_fingerprint: [0; 32],
    };
    sm.apply_command(1, &boot);
    sm.apply_command(2, &Group0Command::CreateTenant { name: "t".into() });
    let tenant = sm.tenants.id_of("t").expect("tenant");
    (sm, tenant)
}

fn runs(sm: &mut Group0Sm, index: u64, format: u8) {
    let node = *sm.nodes.keys().next().expect("a node");
    let value = Document::new().with(FORMAT, i64::from(format)).to_bytes().expect("bytes");
    sm.apply_command(index, &Group0Command::SetSetting { key: node_key(node), value });
}

#[test]
fn the_sql_of_a_tenant_is_on_unless_support_turns_it_off() {
    let (sm, tenant) = cluster_with_tenant();
    assert!(TenantLimits::default().sql_enabled);
    assert!(sm.tenants.state(tenant).expect("state").limits.sql_enabled);
}

#[test]
fn limits_with_the_sql_on_are_written_as_before_the_switch_existed() {
    let on = TenantLimits::default();
    let mut e = Encoder::new();
    on.encode(&mut e);
    let bytes = e.finish();
    let mut before = Encoder::new();
    on.encode_as(&mut before, false);
    assert_eq!(bytes, before.finish());
    let off = TenantLimits { sql_enabled: false, ..TenantLimits::default() };
    let mut e = Encoder::new();
    off.encode(&mut e);
    let bytes = e.finish();
    assert_eq!(TenantLimits::decode(&mut Decoder::new(&bytes)), Ok(off));
}

#[test]
fn turning_the_sql_off_waits_until_every_node_reads_format_23() {
    let (mut sm, tenant) = cluster_with_tenant();
    let off = TenantLimits { sql_enabled: false, ..TenantLimits::default() };
    let set = Group0Command::SetTenantLimits { tenant, limits: off };
    assert_eq!(Group0Command::decode(&set.encode()), Ok(set.clone()));
    runs(&mut sm, 3, SNAPSHOT_VERSION_WITHOUT_ARCHIVE);
    assert_eq!(sm.apply_command(4, &set), Group0Result::Err(Group0Error::NotEveryNodeRunsIt));
    assert!(sm.tenants.state(tenant).expect("state").limits.sql_enabled);
    runs(&mut sm, 5, SNAPSHOT_VERSION);
    assert_eq!(sm.apply_command(6, &set), Group0Result::Ok);
    assert!(!sm.tenants.state(tenant).expect("state").limits.sql_enabled);
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restore");
    assert_eq!(copy.tenants, sm.tenants);
    // Format 22 does not know the switch: its snapshot leaves the SQL on.
    let mut old_copy = Group0Sm::default();
    old_copy.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_ARCHIVE)).expect("restore");
    assert!(old_copy.tenants.state(tenant).expect("state").limits.sql_enabled);
}
