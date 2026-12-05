//! 007 T034: `RestoreCatalog` (kind 50, plan «Copias de seguridad»): a restore puts the catalog
//! and the index definitions of a backup into Group 0 whole, with their collection and index
//! numbers (the keys of the copied data carry them), and only into a catalog without
//! collections or indexes. With the backup's tenants and security state it puts those in place
//! of the cluster's (T066, FR-037).

use std::sync::Arc;

use teseladb_bson::Document;
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_meta::command::{Group0Command, NodeAddrs, RestoredSecurity, kind};
use teseladb_meta::group0::{Group0Error, Group0Result, Group0Sm};
use teseladb_meta::indexes::IndexCommand;
use teseladb_meta::node_versions::{FORMAT, key as node_key};
use teseladb_meta::security::{Expect, Principal, SecurityOp};
use teseladb_meta::tenants::TenantLimits;
use teseladb_types::NodeId;

fn run(sm: &mut Group0Sm, cmd: Group0Command) -> Group0Result {
    let index = sm.applied + 1;
    sm.applied = index;
    sm.apply_command(index, &cmd)
}

fn cluster() -> Group0Sm {
    let mut sm = Group0Sm::default();
    let node = NodeAddrs {
        name: b"n1".to_vec(),
        peer_addr: b"n1:7421".to_vec(),
        cores: 1,
        ..NodeAddrs::default()
    };
    run(
        &mut sm,
        Group0Command::Bootstrap {
            cluster_id: [4; 16],
            first_node: node,
            cert_fingerprint: [1; 32],
        },
    );
    sm
}

fn create(sm: &mut Group0Sm, db: &str, coll: &str) -> u32 {
    let ns = Namespace { db: db.into(), coll: coll.into() };
    let options = Document::new().to_bytes().unwrap();
    let cmd =
        CatalogCommand::Create { ns, uuid: [coll.len() as u8; 16], options, if_absent: false };
    match run(sm, Group0Command::Catalog(cmd)) {
        Group0Result::Collection(c) => c.id,
        other => panic!("{other:?}"),
    }
}

/// A source cluster with two collections, one of them dropped first so the numbers have a gap,
/// and an index.
fn source() -> Group0Sm {
    let mut sm = cluster();
    create(&mut sm, "app", "gone");
    let ns = Namespace { db: "app".into(), coll: "gone".into() };
    run(&mut sm, Group0Command::Catalog(CatalogCommand::Drop { ns }));
    let id = create(&mut sm, "app", "users");
    create(&mut sm, "other", "c");
    let spec = Document::new().with("key", Document::new().with("a", 1)).with("name", "a_1");
    let index = IndexCommand::Create {
        collection: id,
        name: "a_1".into(),
        spec: spec.to_bytes().unwrap(),
        buckets: 1,
    };
    assert!(matches!(run(&mut sm, Group0Command::Indexes(index)), Group0Result::Index(_)));
    sm
}

fn restore_of(sm: &Group0Sm) -> Group0Command {
    Group0Command::RestoreCatalog {
        catalog: Box::new((*sm.catalog).clone()),
        indexes: Box::new(sm.indexes.clone()),
        security: None,
    }
}

#[test]
fn the_command_round_trips_with_its_kind() {
    let cmd = restore_of(&source());
    assert_eq!(cmd.kind(), kind::RESTORE_CATALOG);
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
}

#[test]
fn an_empty_catalog_takes_the_backups_with_its_numbers() {
    let src = source();
    let mut dst = cluster();
    assert_eq!(run(&mut dst, restore_of(&src)), Group0Result::Ok);
    assert_eq!(dst.catalog, src.catalog);
    assert_eq!(dst.indexes, src.indexes);
    // A collection created afterwards takes a number past every restored one.
    let next = create(&mut dst, "app", "later");
    assert!(src.catalog.collections.values().all(|c| c.id < next), "{next}");
    // The restored state travels in the snapshot.
    let mut back = Group0Sm::default();
    teseladb_multiraft::StateMachine::restore(
        &mut back,
        &teseladb_multiraft::StateMachine::snapshot(&dst),
    )
    .unwrap();
    assert_eq!(back.catalog, dst.catalog);
}

#[test]
fn a_catalog_with_a_collection_or_an_index_refuses_it() {
    let src = source();
    let mut dst = cluster();
    create(&mut dst, "app", "mine");
    let before = Arc::clone(&dst.catalog);
    assert_eq!(run(&mut dst, restore_of(&src)), Group0Result::Err(Group0Error::NotEmpty));
    assert_eq!(dst.catalog, before);
    // Applied twice, the second finds the first one's collections.
    let mut dst = cluster();
    assert_eq!(run(&mut dst, restore_of(&src)), Group0Result::Ok);
    assert_eq!(run(&mut dst, restore_of(&src)), Group0Result::Err(Group0Error::NotEmpty));
    // Index definitions without their collections make a catalog that is not empty either.
    let mut dst = cluster();
    dst.indexes = src.indexes.clone();
    assert_eq!(run(&mut dst, restore_of(&src)), Group0Result::Err(Group0Error::NotEmpty));
}

/// A user `name` of `admin`.
fn user(sm: &mut Group0Sm, name: &str) {
    let doc =
        Document::new().with("_id", format!("admin.{name}")).with("user", name).with("db", "admin");
    let op = SecurityOp::put(Principal::User, Expect::Absent, doc.to_bytes().unwrap()).unwrap();
    assert_eq!(run(sm, Group0Command::Security(vec![op])), Group0Result::Ok);
}

fn users(sm: &Group0Sm) -> Vec<Vec<u8>> {
    sm.security.users.docs().map(<[u8]>::to_vec).collect()
}

/// A source with two tenants (the first with limits), a user, and its catalog.
fn secured_source() -> Group0Sm {
    let mut sm = source();
    for name in ["acme", "beta"] {
        let r = run(&mut sm, Group0Command::CreateTenant { name: name.into() });
        assert!(matches!(r, Group0Result::Tenant(_) | Group0Result::Ok), "{r:?}");
    }
    let limits = TenantLimits { ops_per_second: 500, ..TenantLimits::default() };
    let r = run(&mut sm, Group0Command::SetTenantLimits { tenant: 1, limits });
    assert_eq!(r, Group0Result::Ok);
    user(&mut sm, "ann");
    sm
}

fn secured_restore_of(sm: &Group0Sm) -> Group0Command {
    Group0Command::RestoreCatalog {
        catalog: Box::new((*sm.catalog).clone()),
        indexes: Box::new(sm.indexes.clone()),
        security: Some(Box::new(RestoredSecurity {
            tenants: (*sm.tenants).clone(),
            security: sm.security.clone(),
            archive_keys: sm.archive_keys.shared_only(),
            parameters: teseladb_meta::command::restorable_parameters(&sm.settings),
            models: Vec::new(),
            providers: (*sm.embedding_providers).clone(),
        })),
    }
}

#[test]
fn the_command_with_the_security_state_round_trips() {
    let cmd = secured_restore_of(&secured_source());
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd));
}

#[test]
fn the_backups_tenants_and_users_take_the_place_of_the_clusters() {
    let src = secured_source();
    let mut dst = cluster();
    // The new cluster has its own root and had given a tenant number the backup also uses.
    user(&mut dst, "root");
    for name in ["one", "two", "three"] {
        run(&mut dst, Group0Command::CreateTenant { name: name.into() });
    }
    let version = dst.security.version;
    assert_eq!(run(&mut dst, secured_restore_of(&src)), Group0Result::Ok);
    assert_eq!(dst.tenants.list(), src.tenants.list());
    assert_eq!(dst.tenants.state(1).unwrap().limits.ops_per_second, 500);
    assert_eq!(users(&dst), users(&src));
    assert!(dst.security.version > version.max(src.security.version), "the nodes see it changed");
    // A tenant created afterwards takes a number neither cluster gave.
    run(&mut dst, Group0Command::CreateTenant { name: "later".into() });
    let later = dst.tenants.id_of("later").unwrap();
    assert!(later > 3, "{later}");
    // The restored tenants and users travel in the snapshot.
    let mut back = Group0Sm::default();
    teseladb_multiraft::StateMachine::restore(
        &mut back,
        &teseladb_multiraft::StateMachine::snapshot(&dst),
    )
    .unwrap();
    assert_eq!(back.tenants, dst.tenants);
    assert_eq!(users(&back), users(&dst));
}

#[test]
fn the_security_state_waits_until_every_node_reads_it() {
    let src = secured_source();
    let mut dst = cluster();
    let old = Document::new().with(FORMAT, 20_i64).to_bytes().unwrap();
    let r = run(&mut dst, Group0Command::SetSetting { key: node_key(NodeId(1)), value: old });
    assert_eq!(r, Group0Result::Ok);
    let refused = run(&mut dst, secured_restore_of(&src));
    assert_eq!(refused, Group0Result::Err(Group0Error::NotEveryNodeRunsIt));
    assert!(dst.catalog.collections.is_empty(), "nothing restored");
    // A backup without them still restores.
    assert_eq!(run(&mut dst, restore_of(&src)), Group0Result::Ok);
}

/// The dictionaries of field names (003 FR-022) go through the backup's bytes and the restore
/// with their identifiers and numbers, so the stored tables of the restored documents name a
/// dictionary the cluster has; only nodes of the format that decodes that section take it.
#[test]
fn the_field_name_dictionaries_go_through_a_backup() {
    use teseladb_meta::command::{decode_restore, encode_restore};
    let mut src = secured_source();
    let id = create(&mut src, "app", "wide");
    let names = vec![b"_id".to_vec(), b"a".to_vec(), b"b".to_vec()];
    let add = CatalogCommand::AddFieldNames { collection: id, dictionary: 77, names };
    assert_eq!(run(&mut src, Group0Command::Catalog(add)), Group0Result::Ok);
    let more =
        CatalogCommand::AddFieldNames { collection: id, dictionary: 9, names: vec![b"c".to_vec()] };
    assert_eq!(run(&mut src, Group0Command::Catalog(more)), Group0Result::Ok);
    let dict = src.catalog.fields_of(id).expect("a dictionary").clone();
    assert_eq!(dict.dictionary(), 77, "a dictionary keeps its first identifier");
    let security = RestoredSecurity {
        tenants: (*src.tenants).clone(),
        security: src.security.clone(),
        archive_keys: src.archive_keys.shared_only(),
        ..RestoredSecurity::default()
    };
    let mut e = teseladb_types::Encoder::new();
    encode_restore(&mut e, &src.catalog, &src.indexes, Some(&security));
    let bytes = e.finish();
    let (catalog, indexes, read) =
        decode_restore(&mut teseladb_types::Decoder::new(&bytes)).expect("decode");
    assert_eq!(catalog.fields, src.catalog.fields);
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: read.map(Box::new),
    };
    assert_eq!(Group0Command::decode(&restore.encode()), Ok(restore.clone()));
    let mut old = cluster();
    let format_26 = Document::new().with(FORMAT, 26_i64).to_bytes().unwrap();
    run(&mut old, Group0Command::SetSetting { key: node_key(NodeId(1)), value: format_26 });
    assert_eq!(run(&mut old, restore.clone()), Group0Result::Err(Group0Error::NotEveryNodeRunsIt));
    let mut dst = cluster();
    assert_eq!(run(&mut dst, restore), Group0Result::Ok);
    assert_eq!(dst.catalog.fields_of(id), Some(&dict));
    // A name the restored cluster adds gets the next number of the same dictionary.
    let next =
        CatalogCommand::AddFieldNames { collection: id, dictionary: 5, names: vec![b"d".to_vec()] };
    assert_eq!(run(&mut dst, Group0Command::Catalog(next)), Group0Result::Ok);
    let grown = dst.catalog.fields_of(id).expect("a dictionary");
    assert_eq!(grown.dictionary(), 77);
    assert_eq!(grown.get(b"a"), dict.get(b"a"));
    assert_eq!(grown.get(b"d"), Some(4));
}

/// The switches 025 gave a tenant (FR-079: `sqlEnabled` off, `archiveEnabled` on) go through the
/// backup's bytes and the restore with the other limits, so the restored tenant's users get the
/// same answers; and a node that reads no switch holds the restore back (FR-056).
#[test]
fn a_tenants_sql_and_archive_switches_go_through_a_backup() {
    use teseladb_meta::command::{decode_restore, encode_restore};
    let mut src = secured_source();
    let limits = TenantLimits {
        max_connections: 7,
        http_enabled: false,
        sql_enabled: false,
        archive_enabled: true,
        ..TenantLimits::default()
    };
    assert_eq!(
        run(&mut src, Group0Command::SetTenantLimits { tenant: 2, limits }),
        Group0Result::Ok
    );
    let security = RestoredSecurity {
        tenants: (*src.tenants).clone(),
        security: src.security.clone(),
        archive_keys: src.archive_keys.shared_only(),
        ..RestoredSecurity::default()
    };
    let mut e = teseladb_types::Encoder::new();
    encode_restore(&mut e, &src.catalog, &src.indexes, Some(&security));
    let bytes = e.finish();
    let (catalog, indexes, read) =
        decode_restore(&mut teseladb_types::Decoder::new(&bytes)).expect("decode");
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: read.map(Box::new),
    };
    // A node of format 22 reads no switch.
    let mut old = cluster();
    let format_22 = Document::new().with(FORMAT, 22_i64).to_bytes().unwrap();
    run(&mut old, Group0Command::SetSetting { key: node_key(NodeId(1)), value: format_22 });
    assert_eq!(run(&mut old, restore.clone()), Group0Result::Err(Group0Error::NotEveryNodeRunsIt));
    let mut dst = cluster();
    assert_eq!(run(&mut dst, restore), Group0Result::Ok);
    assert_eq!(dst.tenants.state(2), src.tenants.state(2));
    let restored = &dst.tenants.state(2).expect("tenant").limits;
    assert!(!restored.sql_enabled && restored.archive_enabled && !restored.http_enabled);
    assert_eq!(dst.tenants.state(1), src.tenants.state(1));
}

/// A backup carries the cluster parameters (decision of 30-11-2026), `teselaArchiveBackupRetention`
/// among them, and a restore sets them over the cluster's own; the feature compatibility version
/// and the topology presentation, which describe the cluster itself, and every other setting
/// (the nodes' versions records) stay the target's.
#[test]
fn a_backup_carries_the_cluster_parameters_and_a_restore_sets_them() {
    use teseladb_meta::command::{
        CLUSTER_PARAMETER_PREFIX, decode_restore, encode_restore, restorable_parameters,
    };
    let param = |name: &str| [CLUSTER_PARAMETER_PREFIX, name.as_bytes()].concat();
    let value = |n: i64| Document::new().with("seconds", n).to_bytes().unwrap();
    let set = |sm: &mut Group0Sm, key: Vec<u8>, v: Vec<u8>| {
        assert_eq!(run(sm, Group0Command::SetSetting { key, value: v }), Group0Result::Ok);
    };
    let mut src = secured_source();
    set(&mut src, param("teselaArchiveBackupRetention"), value(86_400));
    set(&mut src, param("teselaHistoryRetention"), value(600));
    set(&mut src, param("featureCompatibilityVersion"), value(1));
    set(&mut src, param("topologyPresentation"), value(2));
    set(&mut src, param("topologyHold.n2:27017"), value(3));
    set(&mut src, param("fsyncLock"), value(1));
    set(&mut src, param("userWriteBlockMode"), value(1));
    let src_version = Document::new().with(FORMAT, 27_i64).to_bytes().unwrap();
    set(&mut src, node_key(NodeId(1)), src_version);
    let carried = restorable_parameters(&src.settings);
    let names: Vec<&[u8]> = carried.keys().map(Vec::as_slice).collect();
    let want = [param("teselaArchiveBackupRetention"), param("teselaHistoryRetention")];
    assert_eq!(names, want.iter().map(Vec::as_slice).collect::<Vec<_>>());

    let security = RestoredSecurity {
        tenants: (*src.tenants).clone(),
        security: src.security.clone(),
        archive_keys: src.archive_keys.shared_only(),
        parameters: carried.clone(),
        models: Vec::new(),
        providers: (*src.embedding_providers).clone(),
    };
    let mut e = teseladb_types::Encoder::new();
    encode_restore(&mut e, &src.catalog, &src.indexes, Some(&security));
    let bytes = e.finish();
    let (catalog, indexes, read) =
        decode_restore(&mut teseladb_types::Decoder::new(&bytes)).expect("decode");
    assert_eq!(read.as_ref().map(|s| &s.parameters), Some(&carried));
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: read.map(Box::new),
    };
    assert_eq!(Group0Command::decode(&restore.encode()), Ok(restore.clone()));

    let mut dst = cluster();
    set(&mut dst, param("teselaArchiveBackupRetention"), value(5));
    set(&mut dst, param("defaultMaxTimeMS"), value(7));
    set(&mut dst, param("featureCompatibilityVersion"), value(3));
    assert_eq!(run(&mut dst, restore), Group0Result::Ok);
    let got = |sm: &Group0Sm, name: &str| sm.settings.get(&param(name)).cloned();
    assert_eq!(got(&dst, "teselaArchiveBackupRetention"), Some(value(86_400)));
    assert_eq!(got(&dst, "teselaHistoryRetention"), Some(value(600)));
    assert_eq!(got(&dst, "defaultMaxTimeMS"), Some(value(7)), "the cluster's own stays");
    assert_eq!(got(&dst, "featureCompatibilityVersion"), Some(value(3)));
    assert_eq!(got(&dst, "topologyPresentation"), None);
    assert_eq!(dst.settings.get(&node_key(NodeId(1))), None, "no node's versions record");

    // A restore entry that names a setting outside the restorable parameters sets nothing of it.
    let mut forged = RestoredSecurity::default();
    forged.parameters.insert(node_key(NodeId(1)), value(1));
    forged.parameters.insert(param("featureCompatibilityVersion"), value(9));
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::default(),
        indexes: Box::default(),
        security: Some(Box::new(forged)),
    };
    let mut other = cluster();
    assert_eq!(run(&mut other, restore), Group0Result::Ok);
    assert_eq!(other.settings.get(&node_key(NodeId(1))), None);
    assert_eq!(got(&other, "featureCompatibilityVersion"), None);
}

/// 025 lane R47: a changed backup file names cluster parameters of its own choosing; a restore
/// sets only those of the allow list, never a name no command reads, a replica set hold, a write
/// gate or the presentation, which a list of what is left out would have let through.
#[test]
fn a_restore_sets_only_the_cluster_parameters_of_the_allow_list() {
    use teseladb_meta::command::{
        CLUSTER_PARAMETER_PREFIX, RESTORED_PARAMETERS, SECURITY_PARAMETERS, restorable_parameter,
    };
    let param = |name: &str| [CLUSTER_PARAMETER_PREFIX, name.as_bytes()].concat();
    let value = |n: i64| Document::new().with("seconds", n).to_bytes().unwrap();
    for name in RESTORED_PARAMETERS {
        assert!(restorable_parameter(&param(name)), "{name}");
    }
    for name in SECURITY_PARAMETERS {
        assert!(RESTORED_PARAMETERS.contains(&name), "{name} is one a backup carries");
    }
    let refused = [
        "someFutureParameter",
        "topologyHold.n9:27017",
        "fsyncLock",
        "userWriteBlockMode",
        "topologyPresentation",
        "featureCompatibilityVersion",
        "teselaHistoryRetention.extra",
        "",
    ];
    for name in refused {
        assert!(!restorable_parameter(&param(name)), "{name}");
    }
    assert!(!restorable_parameter(b"teselaHistoryRetention"), "a setting without the prefix");

    let mut forged = RestoredSecurity::default();
    for name in refused {
        forged.parameters.insert(param(name), value(1));
    }
    forged.parameters.insert(param("teselaHistoryRetention"), value(600));
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::default(),
        indexes: Box::default(),
        security: Some(Box::new(forged)),
    };
    let mut dst = cluster();
    let before = dst.settings.clone();
    assert_eq!(run(&mut dst, restore), Group0Result::Ok);
    for name in refused {
        assert_eq!(dst.settings.get(&param(name)), before.get(&param(name)), "{name}");
    }
    assert_eq!(dst.settings.get(&param("teselaHistoryRetention")), Some(&value(600)));
}
