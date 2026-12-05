//! The Group 0 that the fuzzing targets of the archive and of the restore start from (025 FR-092): three nodes
//! that read the newest format and have the archive's URL, collections with archive rules and manifests, one
//! dropped (a tombstone with its time) and one purged, and the cluster's archive keys, rotated once, with every
//! node's wrapping.

#![allow(dead_code, reason = "each target uses a part of the seeds")]

use teseladb_bson::Document;
use teseladb_hlc::Hlc;
use teseladb_meta::archive::{ArchiveRule, ManifestEntry};
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_meta::command::{Group0Command, NodeAddrs, RestoredSecurity};
use teseladb_meta::group0::{Group0Result, Group0Sm, SNAPSHOT_VERSION};
use teseladb_meta::node_versions::{ARCHIVE, FORMAT, key as node_key};
use teseladb_types::NodeId;

/// The index after the seed's last entry: the targets apply theirs from here.
pub const NEXT_INDEX: u64 = 100;

pub fn ns(db: &str, coll: &str) -> Namespace {
    Namespace { db: db.into(), coll: coll.into() }
}

pub fn mark(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

pub fn addrs(name: &str) -> NodeAddrs {
    NodeAddrs {
        name: name.as_bytes().to_vec(),
        peer_addr: format!("{name}:7421").into_bytes(),
        cores: 2,
        ..NodeAddrs::default()
    }
}

pub fn rule(field: &str, release: bool) -> ArchiveRule {
    ArchiveRule { field: field.into(), after_seconds: 7_776_000, release }
}

pub fn entry(object: &str, bytes: u64) -> ManifestEntry {
    ManifestEntry {
        object: object.into(),
        range: 4,
        span: (b"a".to_vec(), b"m".to_vec()),
        window: (1_000, 2_000),
        mark: mark(77),
        rows: 10,
        bytes,
        checksum: 0xfeed_beef,
        min: Document::new().with("createdAt", 1_000_i64).to_bytes().expect("bytes"),
        max: Document::new().with("createdAt", 1_999_i64).to_bytes().expect("bytes"),
        schema_version: 3,
        released: false,
        ..ManifestEntry::default()
    }
}

pub fn archive_key(key_id: u16, node: u64, byte: u8, shared: Option<u8>) -> Group0Command {
    Group0Command::ArchiveKey {
        key_id,
        node: NodeId(node),
        wrapped: vec![byte; 64],
        shared: shared.map(|b| vec![b; 64]),
    }
}

/// The catalog's entries of the archive the seed applies, in order, from index 10: rules, manifests, a drop and
/// a purge. Collections 1 to 3 are `app.events`, `app.logs` and `app.old`, created first.
pub fn catalog_entries(ids: [u32; 3]) -> Vec<CatalogCommand> {
    let [events, logs, old] = ids;
    vec![
        CatalogCommand::SetArchiveRule {
            collection: events,
            rule: Some(rule("createdAt", false)),
            purge: false,
        },
        CatalogCommand::SetArchiveRule {
            collection: logs,
            rule: Some(rule("at", false)),
            purge: false,
        },
        CatalogCommand::SetArchiveRule {
            collection: old,
            rule: Some(rule("t", false)),
            purge: false,
        },
        CatalogCommand::ArchiveManifestAdd {
            collection: events,
            entry: Box::new(entry("p/c/1/4-77-0.parquet", 100)),
        },
        CatalogCommand::ArchiveManifestAdd {
            collection: events,
            entry: Box::new(entry("p/c/1/4-77-1.parquet", 50)),
        },
        CatalogCommand::ArchiveManifestAdd {
            collection: logs,
            entry: Box::new(entry("p/c/2/4-77-0.parquet", 7)),
        },
        CatalogCommand::ArchiveManifestAdd {
            collection: old,
            entry: Box::new(entry("p/c/3/4-77-0.parquet", 9)),
        },
        CatalogCommand::ArchiveManifestRemove { collection: events, id: 1 },
        CatalogCommand::Drop { ns: ns("app", "old") },
        CatalogCommand::SetArchiveRule { collection: logs, rule: None, purge: true },
    ]
}

/// The seed's Group 0.
pub fn seed() -> Group0Sm {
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
    let format = Document::new()
        .with(FORMAT, i64::from(SNAPSHOT_VERSION))
        .with(ARCHIVE, true)
        .to_bytes()
        .expect("bytes");
    let nodes: Vec<NodeId> = sm.nodes.keys().copied().collect();
    for node in &nodes {
        let cmd = Group0Command::SetSetting { key: node_key(*node), value: format.clone() };
        assert_eq!(sm.apply_command(5, &cmd), Group0Result::Ok);
    }
    let mut ids = [0u32; 3];
    for (i, coll) in ["events", "logs", "old"].iter().enumerate() {
        let create = CatalogCommand::Create {
            ns: ns("app", coll),
            uuid: [i as u8 + 1; 16],
            options: vec![5, 0, 0, 0, 0],
            if_absent: false,
        };
        let index = 6 + i as u64;
        sm.apply_command_at(index, Some(mark(index * 10)), &Group0Command::Catalog(create));
        ids[i] = sm.catalog.get(&ns("app", coll)).expect("a collection").id;
    }
    for (i, cmd) in catalog_entries(ids).into_iter().enumerate() {
        let index = 10 + i as u64;
        let applied =
            sm.apply_command_at(index, Some(mark(index * 10)), &Group0Command::Catalog(cmd));
        assert_eq!(applied, Group0Result::Ok, "entry {i} of the seed");
    }
    let first = nodes[0].0;
    let keys = [
        archive_key(1, first, 1, Some(9)),
        archive_key(1, nodes[1].0, 2, None),
        archive_key(1, nodes[2].0, 3, None),
        archive_key(2, nodes[2].0, 4, Some(5)),
    ];
    for (i, cmd) in keys.iter().enumerate() {
        assert_eq!(sm.apply_command(30 + i as u64, cmd), Group0Result::Ok, "key entry {i}");
    }
    assert!(!sm.catalog.archive_dropped.is_empty(), "the seed has a tombstone");
    sm
}

/// The security a backup of `sm` carries: its tenants and users, its archive keys in their shared form and a
/// cluster parameter.
pub fn security(sm: &Group0Sm) -> RestoredSecurity {
    RestoredSecurity {
        tenants: (*sm.tenants).clone(),
        security: sm.security.clone(),
        archive_keys: sm.archive_keys.shared_only(),
        parameters: [(b"clusterParameter.x".to_vec(), vec![1, 2, 3])].into_iter().collect(),
        models: Vec::new(),
        providers: (*sm.embedding_providers).clone(),
    }
}
