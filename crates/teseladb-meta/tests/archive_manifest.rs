//! 025 T148: the archive records of the catalog (FR-061, FR-068, FR-079, contract `archive.md`):
//! `SetArchiveRule`, `ArchiveManifestAdd` and `ArchiveManifestRemove`, with the mark each entry
//! was applied at, the rule's field fixed while the manifest has entries, the manifest that goes
//! with a dropped collection until its objects are deleted, the restore that keeps the original
//! cluster's objects, the bytes each tenant's archive takes, the snapshot from its format 23 and
//! the entries held back while a node runs an older format.

use teseladb_bson::Document;
use teseladb_hlc::Hlc;
use teseladb_meta::archive::{ArchiveRule, ManifestEntry};
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_meta::command::{Group0Command, NodeAddrs, RestoredSecurity};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ARCHIVE,
};
use teseladb_meta::node_versions::{FORMAT, all_read, key as node_key};
use teseladb_meta::tenants::TenantLimits;
use teseladb_multiraft::StateMachine;
use teseladb_types::{Decoder, Encoder};

fn ns(db: &str, coll: &str) -> Namespace {
    Namespace { db: db.into(), coll: coll.into() }
}

fn cluster() -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [7; 16],
        first_node: NodeAddrs { name: b"n1".to_vec(), cores: 2, ..NodeAddrs::default() },
        cert_fingerprint: [0; 32],
    };
    sm.apply_command(1, &boot);
    sm
}

fn mark(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

/// Applies `c` at `index` with mark `index * 10`, after checking it reads back as written.
fn apply(sm: &mut Group0Sm, index: u64, c: CatalogCommand) -> Group0Result {
    let cmd = Group0Command::Catalog(c);
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd.clone()));
    sm.apply_command_at(index, Some(mark(index * 10)), &cmd)
}

fn create(sm: &mut Group0Sm, index: u64, n: &Namespace) -> u32 {
    let c = CatalogCommand::Create {
        ns: n.clone(),
        uuid: [index as u8; 16],
        options: vec![5, 0, 0, 0, 0],
        if_absent: false,
    };
    apply(sm, index, c);
    sm.catalog.get(n).expect("collection").id
}

fn rule(field: &str, release: bool) -> ArchiveRule {
    ArchiveRule { field: field.into(), after_seconds: 7_776_000, release }
}

fn set_rule(collection: u32, rule: Option<ArchiveRule>) -> CatalogCommand {
    CatalogCommand::SetArchiveRule { collection, rule, purge: false }
}

#[test]
fn the_archive_is_ready_once_every_node_records_its_url() {
    use teseladb_meta::node_versions::{ARCHIVE, all_archive};
    let mut sm = cluster();
    let node = *sm.nodes.keys().next().expect("a node");
    assert!(!all_archive(&sm), "a node that recorded nothing has no archive");
    let record = |sm: &mut Group0Sm, index, archive: bool| {
        let value = Document::new()
            .with(FORMAT, i64::from(SNAPSHOT_VERSION))
            .with(ARCHIVE, archive)
            .to_bytes()
            .unwrap();
        let cmd = Group0Command::SetSetting { key: node_key(node), value };
        assert_eq!(sm.apply_command(index, &cmd), Group0Result::Ok);
    };
    record(&mut sm, 2, false);
    assert!(!all_archive(&sm));
    record(&mut sm, 3, true);
    assert!(all_archive(&sm));
    assert!(!all_archive(&Group0Sm::default()), "no node, no archive");
}

/// Decision of 30-11-2026: each node records whether it encrypts at rest and whether it has the
/// PKI; the cluster cannot share an archive key when some node encrypts and some node has no PKI.
#[test]
fn the_archive_key_is_unshared_when_a_node_encrypts_without_a_pki() {
    use teseladb_meta::node_versions::{ARCHIVE, ENCRYPTS, PKI, archive_keys_unshared};
    let mut sm = cluster();
    let first = *sm.nodes.keys().next().expect("a node");
    let add = Group0Command::AddNode {
        node: NodeAddrs {
            name: b"n2".to_vec(),
            peer_addr: b"n2:7421".to_vec(),
            cores: 2,
            ..NodeAddrs::default()
        },
        cert_fingerprint: [2; 32],
    };
    let Group0Result::Node(second) = sm.apply_command(2, &add) else { panic!("node 2") };
    let mut index = 3;
    let mut record = |sm: &mut Group0Sm, node, encrypts: bool, pki: bool| {
        let value = Document::new()
            .with(FORMAT, i64::from(SNAPSHOT_VERSION))
            .with(ARCHIVE, true)
            .with(ENCRYPTS, encrypts)
            .with(PKI, pki)
            .to_bytes()
            .unwrap();
        let cmd = Group0Command::SetSetting { key: node_key(node), value };
        assert_eq!(sm.apply_command(index, &cmd), Group0Result::Ok);
        index += 1;
    };
    // Without a PKI, no node encrypting: an archive in clear is fine.
    record(&mut sm, first, false, false);
    record(&mut sm, second, false, false);
    assert!(!archive_keys_unshared(&sm));
    assert!(!teseladb_meta::node_versions::any_encrypts(&sm), "objects in clear");
    // One node encrypts: refused on every node, the one that does not encrypt too; every node
    // would seal (decision (a)).
    record(&mut sm, second, true, false);
    assert!(archive_keys_unshared(&sm));
    assert!(teseladb_meta::node_versions::any_encrypts(&sm));
    // With the PKI on every node, the key is shared.
    record(&mut sm, first, false, true);
    record(&mut sm, second, true, true);
    assert!(!archive_keys_unshared(&sm));
}

#[test]
fn purge_sends_copies_to_deletion_and_refuses_released_entries() {
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    apply(&mut sm, 3, set_rule(id, Some(rule("t", false))));
    apply(&mut sm, 4, add(id, entry("o1", 5)));
    let purge = CatalogCommand::SetArchiveRule { collection: id, rule: None, purge: true };
    assert_eq!(apply(&mut sm, 5, purge.clone()), Group0Result::Ok);
    assert!(sm.catalog.archive_of(id).is_none());
    assert_eq!(sm.catalog.archive_dropped.get(&id).map(|s| s.files()), Some(1));
    // The collection lives on: a new rule starts a new manifest, with new identifiers.
    apply(&mut sm, 6, set_rule(id, Some(rule("other", true))));
    apply(&mut sm, 7, add(id, ManifestEntry { released: true, ..entry("o2", 5) }));
    // Its identifiers go on after the purged entries still to delete (025 T158): removing the
    // purged `o1` once its object is gone leaves the new entry.
    let new_ids = |sm: &Group0Sm| {
        sm.catalog.archive_of(id).map(|s| s.entries.keys().copied().collect::<Vec<_>>())
    };
    assert_eq!(new_ids(&sm), Some(vec![2]));
    assert_eq!(apply(&mut sm, 8, remove(id, 1)), Group0Result::Ok);
    assert_eq!(new_ids(&sm), Some(vec![2]), "the new entry stays");
    assert!(sm.catalog.archive_dropped.is_empty(), "the purged entry went");
    let refused = Group0Result::Err(Group0Error::InvalidOptions);
    let purge = CatalogCommand::SetArchiveRule { collection: id, rule: None, purge: true };
    assert_eq!(apply(&mut sm, 9, purge), refused);
    assert_eq!(sm.catalog.archive_of(id).map(|s| s.files()), Some(1));
}

fn entry(object: &str, bytes: u64) -> ManifestEntry {
    ManifestEntry {
        object: object.into(),
        range: 4,
        span: (b"a".to_vec(), b"m".to_vec()),
        window: (1_000, 2_000),
        mark: mark(77),
        rows: 10,
        bytes,
        checksum: 0xfeed_beef,
        min: Document::new().with("createdAt", 1_000_i64).to_bytes().unwrap(),
        max: Document::new().with("createdAt", 1_999_i64).to_bytes().unwrap(),
        schema_version: 3,
        released: false,
        ..ManifestEntry::default()
    }
}

fn add(collection: u32, e: ManifestEntry) -> CatalogCommand {
    CatalogCommand::ArchiveManifestAdd { collection, entry: Box::new(e) }
}

fn remove(collection: u32, id: u64) -> CatalogCommand {
    CatalogCommand::ArchiveManifestRemove { collection, id }
}

#[test]
fn entries_get_an_identifier_and_the_mark_they_were_applied_at() {
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    assert_eq!(apply(&mut sm, 3, set_rule(id, Some(rule("createdAt", false)))), Group0Result::Ok);
    assert_eq!(apply(&mut sm, 4, add(id, entry("p/c/1/4-77-0.parquet", 100))), Group0Result::Ok);
    assert_eq!(apply(&mut sm, 5, add(id, entry("p/c/1/4-77-1.parquet", 50))), Group0Result::Ok);
    let state = sm.catalog.archive_of(id).expect("archive state");
    assert_eq!(state.rule, Some(rule("createdAt", false)));
    let entries: Vec<_> = state.entries.values().collect();
    assert_eq!(entries.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1, 2]);
    assert_eq!(entries[0].applied_at, mark(40));
    assert_eq!(entries[1].applied_at, mark(50));
    assert_eq!(entries[0].object, "p/c/1/4-77-0.parquet");
    assert_eq!((state.files(), state.rows(), state.bytes()), (2, 20, 150));
    assert_eq!(state.entry_by_object("p/c/1/4-77-1.parquet").map(|e| e.id), Some(2));
    // A removed entry goes; removing it again changes nothing.
    assert_eq!(apply(&mut sm, 6, remove(id, 1)), Group0Result::Ok);
    assert_eq!(apply(&mut sm, 7, remove(id, 1)), Group0Result::Ok);
    let state = sm.catalog.archive_of(id).expect("archive state");
    assert_eq!(state.entries.keys().copied().collect::<Vec<_>>(), vec![2]);
    // Identifiers are never given twice.
    apply(&mut sm, 8, add(id, entry("p/c/1/4-77-2.parquet", 1)));
    let state = sm.catalog.archive_of(id).expect("archive state");
    assert_eq!(state.entries.keys().copied().collect::<Vec<_>>(), vec![2, 3]);
}

#[test]
fn the_rule_keeps_its_field_while_the_manifest_has_entries() {
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    apply(&mut sm, 3, set_rule(id, Some(rule("createdAt", false))));
    // Without entries the field may change.
    assert_eq!(apply(&mut sm, 4, set_rule(id, Some(rule("at", false)))), Group0Result::Ok);
    apply(&mut sm, 5, add(id, entry("o1", 1)));
    let other = Group0Result::Err(Group0Error::InvalidOptions);
    assert_eq!(apply(&mut sm, 6, set_rule(id, Some(rule("createdAt", false)))), other);
    // The same field with other settings is a change of the rule.
    let longer = ArchiveRule { after_seconds: 1, ..rule("at", true) };
    assert_eq!(apply(&mut sm, 7, set_rule(id, Some(longer.clone()))), Group0Result::Ok);
    assert_eq!(sm.catalog.archive_of(id).and_then(|s| s.rule.clone()), Some(longer));
    // Taking the rule away keeps the entries, and the field stays fixed by them.
    assert_eq!(apply(&mut sm, 8, set_rule(id, None)), Group0Result::Ok);
    let state = sm.catalog.archive_of(id).expect("archive state");
    assert_eq!((state.rule.clone(), state.files()), (None, 1));
    assert_eq!(apply(&mut sm, 9, set_rule(id, Some(rule("createdAt", false)))), other);
    // Once the manifest is empty, any field.
    apply(&mut sm, 10, remove(id, 1));
    assert_eq!(apply(&mut sm, 11, set_rule(id, Some(rule("createdAt", false)))), Group0Result::Ok);
}

#[test]
fn an_entry_needs_a_collection_with_a_rule() {
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    let missing = Group0Result::Err(Group0Error::NamespaceNotFound);
    assert_eq!(apply(&mut sm, 3, set_rule(id + 9, Some(rule("t", false)))), missing);
    assert_eq!(apply(&mut sm, 4, add(id + 9, entry("o", 1))), missing);
    // The job raced with the removal of the rule: its object stays without entry, as garbage.
    let no_rule = Group0Result::Err(Group0Error::InvalidOptions);
    assert_eq!(apply(&mut sm, 5, add(id, entry("o", 1))), no_rule);
    assert!(sm.catalog.archive_of(id).is_none());
    // Taking away a rule that was never set leaves no state behind.
    assert_eq!(apply(&mut sm, 6, set_rule(id, None)), Group0Result::Ok);
    assert!(sm.catalog.archive_of(id).is_none());
}

#[test]
fn a_dropped_collection_leaves_its_objects_to_delete() {
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    apply(&mut sm, 3, set_rule(id, Some(rule("createdAt", true))));
    apply(&mut sm, 4, add(id, entry("o1", 1)));
    apply(&mut sm, 5, add(id, entry("o2", 1)));
    // A rename keeps the manifest: the identifier does not change.
    let rename = CatalogCommand::Rename {
        from: ns("db", "events"),
        to: ns("db", "old"),
        drop_target: false,
        uuid: [0; 16],
    };
    assert_eq!(apply(&mut sm, 6, rename), Group0Result::Ok);
    assert_eq!(sm.catalog.archive_of(id).map(|s| s.files()), Some(2));
    assert_eq!(apply(&mut sm, 7, CatalogCommand::Drop { ns: ns("db", "old") }), Group0Result::Ok);
    assert!(sm.catalog.archive_of(id).is_none());
    let pending = sm.catalog.archive_dropped.get(&id).expect("objects to delete");
    assert_eq!(
        pending.entries.values().map(|e| e.object.as_str()).collect::<Vec<_>>(),
        ["o1", "o2"]
    );
    // The pass that deletes the objects removes each entry; the last one takes the state.
    assert_eq!(apply(&mut sm, 8, remove(id, 1)), Group0Result::Ok);
    assert_eq!(sm.catalog.archive_dropped.get(&id).map(|s| s.files()), Some(1));
    assert_eq!(apply(&mut sm, 9, remove(id, 2)), Group0Result::Ok);
    assert!(sm.catalog.archive_dropped.is_empty());
    // `dropDatabase` does the same, and a collection with a rule and no entries leaves nothing.
    let a = create(&mut sm, 10, &ns("x", "a"));
    let b = create(&mut sm, 11, &ns("x", "b"));
    apply(&mut sm, 12, set_rule(a, Some(rule("t", false))));
    apply(&mut sm, 13, add(a, entry("oa", 1)));
    apply(&mut sm, 14, set_rule(b, Some(rule("t", false))));
    apply(&mut sm, 15, CatalogCommand::DropDatabase { db: "x".into() });
    assert!(sm.catalog.archive.is_empty());
    assert_eq!(sm.catalog.archive_dropped.keys().copied().collect::<Vec<_>>(), vec![a]);
}

/// Decision of 30-11-2026 (FR-068): a dropped manifest is a tombstone that keeps when it got its
/// objects (the drop's mark), through a snapshot (a restart reads it back); a purge that sends
/// more objects later moves it on. A snapshot of the format before (26) does not have it: the
/// manifest reads as not known (0), which the job counts from when it sees it.
#[test]
fn a_tombstone_keeps_its_time_through_a_snapshot() {
    use teseladb_meta::group0::SNAPSHOT_VERSION_WITHOUT_DROPPED_AT;
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    apply(&mut sm, 3, set_rule(id, Some(rule("createdAt", false))));
    apply(&mut sm, 4, add(id, entry("o1", 1)));
    apply(&mut sm, 5, CatalogCommand::Drop { ns: ns("db", "events") });
    assert_eq!(sm.catalog.archive_dropped[&id].dropped_at_ms, 50);
    // Another entry of the catalog does not move the time.
    create(&mut sm, 6, &ns("db", "other"));
    assert_eq!(sm.catalog.archive_dropped[&id].dropped_at_ms, 50);
    let mut back = Group0Sm::default();
    back.restore(&sm.snapshot()).expect("restore");
    assert_eq!(back.catalog.archive_dropped[&id].dropped_at_ms, 50);
    let mut old = Group0Sm::default();
    old.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_DROPPED_AT)).expect("restore");
    assert_eq!(old.catalog.archive_dropped[&id].dropped_at_ms, 0);
    // A purge of another collection's copies stamps its own tombstone.
    let other = create(&mut sm, 7, &ns("db", "kept"));
    apply(&mut sm, 8, set_rule(other, Some(rule("t", false))));
    apply(&mut sm, 9, add(other, entry("o2", 1)));
    let purge = CatalogCommand::SetArchiveRule { collection: other, rule: None, purge: true };
    assert_eq!(apply(&mut sm, 10, purge), Group0Result::Ok);
    assert_eq!(sm.catalog.archive_dropped[&other].dropped_at_ms, 100);
    assert_eq!(sm.catalog.archive_dropped[&id].dropped_at_ms, 50);
}

#[test]
fn each_tenant_counts_the_bytes_of_its_archive() {
    use teseladb_meta::tenants::{DEFAULT_TENANT, qualified_db};
    let mut sm = cluster();
    let mine = create(&mut sm, 2, &ns(&qualified_db(1, "app"), "a"));
    let other = create(&mut sm, 3, &ns(&qualified_db(2, "app"), "a"));
    let plain = create(&mut sm, 4, &ns("app", "a"));
    for (i, (id, bytes)) in
        [(mine, 100), (mine, 20), (other, 7), (plain, 3)].into_iter().enumerate()
    {
        let index = 10 + 2 * i as u64;
        apply(&mut sm, index, set_rule(id, Some(rule("t", false))));
        apply(&mut sm, index + 1, add(id, entry(&format!("o{i}"), bytes)));
    }
    assert_eq!(sm.catalog.archive_bytes(1), 120);
    assert_eq!(sm.catalog.archive_bytes(2), 7);
    assert_eq!(sm.catalog.archive_bytes(DEFAULT_TENANT), 3);
    // The objects of a dropped collection count until they are deleted.
    apply(&mut sm, 30, CatalogCommand::Drop { ns: ns(&qualified_db(2, "app"), "a") });
    assert_eq!(sm.catalog.archive_bytes(2), 7);
    let pending: Vec<u64> =
        sm.catalog.archive_dropped.get(&other).unwrap().entries.keys().copied().collect();
    for (i, id) in pending.into_iter().enumerate() {
        apply(&mut sm, 31 + i as u64, remove(other, id));
    }
    assert_eq!(sm.catalog.archive_bytes(2), 0);
}

#[test]
fn the_snapshot_keeps_the_archive_from_format_23() {
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    let gone = create(&mut sm, 3, &ns("db", "gone"));
    apply(&mut sm, 4, set_rule(id, Some(rule("createdAt", true))));
    apply(&mut sm, 5, add(id, entry("o1", 9)));
    apply(&mut sm, 6, set_rule(gone, Some(rule("t", false))));
    apply(&mut sm, 7, add(gone, entry("o2", 9)));
    apply(&mut sm, 8, CatalogCommand::Drop { ns: ns("db", "gone") });
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restore");
    assert_eq!(copy.catalog, sm.catalog);
    // The copy goes on numbering the entries where the original would.
    apply(&mut sm, 9, add(id, entry("o3", 1)));
    apply(&mut copy, 9, add(id, entry("o3", 1)));
    assert_eq!(copy.catalog, sm.catalog);
    // Format 22 has no archive and reads back without it.
    let mut old = Group0Sm::default();
    old.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_ARCHIVE)).expect("restore");
    assert!(old.catalog.archive.is_empty() && old.catalog.archive_dropped.is_empty());
    assert_eq!(old.catalog.collections, sm.catalog.collections);
}

#[test]
fn archive_records_wait_until_every_node_reads_format_23() {
    let mut sm = cluster();
    let id = create(&mut sm, 2, &ns("db", "events"));
    let node = *sm.nodes.keys().next().expect("a node");
    let runs = |format: u8| Document::new().with(FORMAT, i64::from(format)).to_bytes().unwrap();
    let record = |sm: &mut Group0Sm, index, format| {
        let cmd = Group0Command::SetSetting { key: node_key(node), value: runs(format) };
        assert_eq!(sm.apply_command(index, &cmd), Group0Result::Ok);
    };
    record(&mut sm, 3, SNAPSHOT_VERSION_WITHOUT_ARCHIVE);
    let waits = Group0Result::Err(Group0Error::NotEveryNodeRunsIt);
    for cmd in [set_rule(id, Some(rule("t", false))), add(id, entry("o", 1)), remove(id, 1)] {
        assert!(!all_read(&sm, &cmd), "{cmd:?}");
        assert_eq!(apply(&mut sm, 4, cmd), waits);
    }
    // The entries of format 22 still go through.
    let names = CatalogCommand::AddFieldNames { collection: id, dictionary: 1, names: vec![] };
    assert!(all_read(&sm, &names));
    assert!(sm.catalog.archive.is_empty());
    record(&mut sm, 5, SNAPSHOT_VERSION);
    assert!(all_read(&sm, &set_rule(id, Some(rule("t", false)))));
    assert_eq!(apply(&mut sm, 6, set_rule(id, Some(rule("t", false)))), Group0Result::Ok);
}

/// Records, at `index`, that every node of `sm` runs this binary with `--archive-url`.
fn with_archive_url(sm: &mut Group0Sm, index: u64) {
    use teseladb_meta::node_versions::ARCHIVE;
    let value = Document::new()
        .with(FORMAT, i64::from(SNAPSHOT_VERSION))
        .with(ARCHIVE, true)
        .to_bytes()
        .unwrap();
    let nodes: Vec<_> = sm.nodes.keys().copied().collect();
    for node in nodes {
        let cmd = Group0Command::SetSetting { key: node_key(node), value: value.clone() };
        assert_eq!(sm.apply_command(index, &cmd), Group0Result::Ok);
    }
}

/// The restore of a catalog with an archive rule or manifest of `src`, as the backup writes it.
fn archive_restore(src: &Group0Sm) -> Group0Command {
    let security = RestoredSecurity::default();
    let mut e = Encoder::new();
    teseladb_meta::command::encode_restore(&mut e, &src.catalog, &src.indexes, Some(&security));
    let bytes = e.finish();
    let (catalog, indexes, sec) =
        teseladb_meta::command::decode_restore(&mut Decoder::new(&bytes)).expect("decode");
    Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: sec.map(Box::new),
    }
}

/// A restore brings the rule at once and reads the original's released entries from the store
/// (025 FR-060, FR-068): like the rule itself, it waits until every node has `--archive-url`,
/// and a cluster without it stays empty, ready to take the restore once it has it.
#[test]
fn a_restore_with_an_archive_waits_until_every_node_has_the_archive_url() {
    let mut src = cluster();
    let id = create(&mut src, 2, &ns("app", "events"));
    apply(&mut src, 3, set_rule(id, Some(rule("createdAt", false))));
    let only_rule = archive_restore(&src);
    apply(&mut src, 4, add(id, entry("orig/1.parquet", 5)));
    let with_entry = archive_restore(&src);

    let mut dst = cluster();
    for restore in [&only_rule, &with_entry] {
        assert_eq!(
            dst.apply_command(2, restore),
            Group0Result::Err(Group0Error::InvalidOptions),
            "no node recorded its archive url"
        );
    }
    assert!(dst.catalog.collections.is_empty(), "the refused restore changed nothing");
    with_archive_url(&mut dst, 3);
    assert_eq!(dst.apply_command(4, &with_entry), Group0Result::Ok);
    assert!(dst.catalog.archive_of(id).is_some_and(|s| s.entries.values().all(|e| e.foreign)));

    // A catalog without archive restores as before, with or without the url.
    let mut plain = cluster();
    create(&mut plain, 2, &ns("app", "plain"));
    let mut fresh = cluster();
    assert_eq!(fresh.apply_command(2, &archive_restore(&plain)), Group0Result::Ok);
}

#[test]
fn a_restore_keeps_the_manifest_and_never_deletes_the_original_objects() {
    let mut src = cluster();
    let id = create(&mut src, 2, &ns("app", "events"));
    apply(&mut src, 3, set_rule(id, Some(rule("createdAt", true))));
    apply(&mut src, 4, add(id, entry("orig/1.parquet", 5)));
    let security = RestoredSecurity::default();
    let mut e = Encoder::new();
    teseladb_meta::command::encode_restore(&mut e, &src.catalog, &src.indexes, Some(&security));
    let bytes = e.finish();
    let (catalog, indexes, sec) =
        teseladb_meta::command::decode_restore(&mut Decoder::new(&bytes)).expect("decode");
    assert_eq!(catalog.archive, src.catalog.archive);
    let mut dst = cluster();
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: sec.map(Box::new),
    };
    assert_eq!(Group0Command::decode(&restore.encode()), Ok(restore.clone()));
    with_archive_url(&mut dst, 2);
    assert_eq!(dst.apply_command(2, &restore), Group0Result::Ok);
    let state = dst.catalog.archive_of(id).expect("restored manifest");
    assert!(state.entries.values().all(|e| e.foreign), "objects of the original cluster");
    // Dropping the restored collection deletes none of them.
    apply(&mut dst, 3, CatalogCommand::Drop { ns: ns("app", "events") });
    assert!(dst.catalog.archive_dropped.is_empty());
    // A catalog without archive writes the same bytes as before the archive.
    let empty = cluster();
    let mut with = Encoder::new();
    teseladb_meta::command::encode_restore(&mut with, &empty.catalog, &empty.indexes, None);
    let mut plain = Encoder::new();
    empty.catalog.encode(&mut plain);
    empty.indexes.encode(&mut plain);
    assert_eq!(with.finish(), plain.finish());
}

#[test]
fn the_archive_switch_of_a_tenant_waits_for_format_23_and_reads_back() {
    let mut sm = cluster();
    let created = sm.apply_command(2, &Group0Command::CreateTenant { name: "t".into() });
    assert!(matches!(created, Group0Result::Tenant(_) | Group0Result::Ok), "{created:?}");
    let tenant = sm.tenants.id_of("t").expect("tenant");
    let on = TenantLimits { archive_enabled: true, ..TenantLimits::default() };
    assert!(!TenantLimits::default().archive_enabled, "off unless support turns it on");
    let set = Group0Command::SetTenantLimits { tenant, limits: on.clone() };
    assert_eq!(Group0Command::decode(&set.encode()), Ok(set.clone()));
    // Without the switch the entry is written as before it existed.
    let off = Group0Command::SetTenantLimits { tenant, limits: TenantLimits::default() };
    let mut before = Encoder::new();
    TenantLimits::default().encode(&mut before);
    assert!(off.encode().ends_with(&before.finish()));
    let node = *sm.nodes.keys().next().expect("a node");
    let runs = |f: u8| Document::new().with(FORMAT, i64::from(f)).to_bytes().unwrap();
    let old = Group0Command::SetSetting {
        key: node_key(node),
        value: runs(SNAPSHOT_VERSION_WITHOUT_ARCHIVE),
    };
    sm.apply_command(3, &old);
    assert_eq!(sm.apply_command(4, &set), Group0Result::Err(Group0Error::NotEveryNodeRunsIt));
    assert_eq!(sm.apply_command(5, &off), Group0Result::Ok);
    let new = Group0Command::SetSetting { key: node_key(node), value: runs(SNAPSHOT_VERSION) };
    sm.apply_command(6, &new);
    assert_eq!(sm.apply_command(7, &set), Group0Result::Ok);
    assert!(sm.tenants.state(tenant).expect("state").limits.archive_enabled);
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restore");
    assert_eq!(copy.tenants, sm.tenants);
    // Format 22 does not know the switch: its snapshot leaves it off.
    let mut old_copy = Group0Sm::default();
    old_copy.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_ARCHIVE)).expect("restore");
    assert!(!old_copy.tenants.state(tenant).expect("state").limits.archive_enabled);
}
