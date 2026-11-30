//! The SQL schema of each collection in the catalog (025 FR-019, FR-056, T058, contracts/schema-catalog.md): the
//! record `SetSqlSchema` keeps a collection's schema with its origin, its version and the mark of its sample; two
//! statements that expect the same version leave one record; a drop takes it, a rename keeps it, a `collMod` that
//! changes the validator makes it be taken again; the snapshot keeps the records from its format 24, and Group 0
//! refuses the record while a node runs an older format.

use teseladb_bson::Document;
use teseladb_meta::catalog::{CatalogCommand, Namespace, SqlSchemaRecord, SqlSchemaSource};
use teseladb_meta::command::{Group0Command, NodeAddrs};
use teseladb_meta::group0::{
    Group0Error, Group0Result, Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS,
};
use teseladb_meta::node_versions::{FORMAT, all_read, key as node_key};
use teseladb_multiraft::StateMachine;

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

fn apply(sm: &mut Group0Sm, index: u64, c: CatalogCommand) -> Group0Result {
    let cmd = Group0Command::Catalog(c);
    assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd.clone()));
    sm.apply_command(index, &cmd)
}

fn options(validator: Option<&str>) -> Vec<u8> {
    let options = match validator {
        Some(field) => Document::new().with(
            "validator",
            Document::new().with(
                "$jsonSchema",
                Document::new().with(
                    "properties",
                    Document::new().with(field, Document::new().with("bsonType", "string")),
                ),
            ),
        ),
        None => Document::new(),
    };
    options.to_bytes().expect("options")
}

fn create(n: Namespace, uuid: u8, validator: Option<&str>) -> CatalogCommand {
    CatalogCommand::Create {
        ns: n,
        uuid: [uuid; 16],
        options: options(validator),
        if_absent: false,
    }
}

fn json_schema(field: &str) -> Vec<u8> {
    Document::new()
        .with("bsonType", "object")
        .with("properties", Document::new().with(field, Document::new().with("bsonType", "long")))
        .to_bytes()
        .expect("schema")
}

fn record(source: SqlSchemaSource, field: &str) -> SqlSchemaRecord {
    let sampled_at = (source == SqlSchemaSource::Sampled).then_some(1_000);
    SqlSchemaRecord { source, json_schema: json_schema(field), sampled_at }
}

fn set(collection: u32, expected_version: u64, schema: Option<SqlSchemaRecord>) -> CatalogCommand {
    CatalogCommand::SetSqlSchema { collection, expected_version, schema }
}

fn id_of(sm: &Group0Sm, n: &Namespace) -> u32 {
    sm.catalog.get(n).expect("collection").id
}

/// The version and the record of collection `id`.
fn schema_of(sm: &Group0Sm, id: u32) -> Option<(u64, Option<SqlSchemaRecord>)> {
    sm.catalog.sql_schema(id).map(|entry| (entry.version, entry.schema.clone()))
}

#[test]
fn a_record_keeps_its_origin_and_its_version_goes_up_with_each_change() {
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, None));
    let id = id_of(&sm, &ns("db", "c"));
    assert_eq!(schema_of(&sm, id), None);
    let sampled = record(SqlSchemaSource::Sampled, "a");
    assert_eq!(apply(&mut sm, 3, set(id, 0, Some(sampled.clone()))), Group0Result::Ok);
    assert_eq!(schema_of(&sm, id), Some((1, Some(sampled.clone()))));
    let declared = record(SqlSchemaSource::Declared, "b");
    assert_eq!(apply(&mut sm, 4, set(id, 1, Some(declared.clone()))), Group0Result::Ok);
    assert_eq!(schema_of(&sm, id), Some((2, Some(declared))));
    // Taking the declared one away leaves no schema, at a new version: the next statement takes another.
    assert_eq!(apply(&mut sm, 5, set(id, 2, None)), Group0Result::Ok);
    assert_eq!(schema_of(&sm, id), Some((3, None)));
}

#[test]
fn two_statements_that_expect_the_same_version_leave_one_record() {
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, None));
    let id = id_of(&sm, &ns("db", "c"));
    let first = record(SqlSchemaSource::Sampled, "a");
    let second = record(SqlSchemaSource::Sampled, "b");
    assert_eq!(apply(&mut sm, 3, set(id, 0, Some(first.clone()))), Group0Result::Ok);
    assert_eq!(apply(&mut sm, 4, set(id, 0, Some(second))), Group0Result::Ok);
    assert_eq!(schema_of(&sm, id), Some((1, Some(first))));
}

#[test]
fn an_origin_later_in_the_order_does_not_replace_an_earlier_one() {
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, Some("v")));
    let id = id_of(&sm, &ns("db", "c"));
    let declared = record(SqlSchemaSource::Declared, "a");
    apply(&mut sm, 3, set(id, 0, Some(declared.clone())));
    apply(&mut sm, 4, set(id, 1, Some(record(SqlSchemaSource::Validator, "v"))));
    apply(&mut sm, 5, set(id, 1, Some(record(SqlSchemaSource::Sampled, "s"))));
    assert_eq!(schema_of(&sm, id), Some((1, Some(declared))));
    // A validator's schema replaces a sampled one.
    apply(&mut sm, 6, create(ns("db", "d"), 2, Some("v")));
    let other = id_of(&sm, &ns("db", "d"));
    apply(&mut sm, 7, set(other, 0, Some(record(SqlSchemaSource::Sampled, "s"))));
    let validator = record(SqlSchemaSource::Validator, "v");
    apply(&mut sm, 8, set(other, 1, Some(validator.clone())));
    assert_eq!(schema_of(&sm, other), Some((2, Some(validator))));
}

#[test]
fn a_collection_that_does_not_exist_gets_no_record() {
    let mut sm = cluster();
    let cmd = set(40, 0, Some(record(SqlSchemaSource::Declared, "a")));
    assert_eq!(apply(&mut sm, 2, cmd), Group0Result::Err(Group0Error::NamespaceNotFound));
    assert!(sm.catalog.sql_schemas.is_empty());
}

#[test]
fn a_rename_keeps_the_record_and_a_drop_takes_it() {
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, None));
    let id = id_of(&sm, &ns("db", "c"));
    let declared = record(SqlSchemaSource::Declared, "a");
    apply(&mut sm, 3, set(id, 0, Some(declared.clone())));
    let rename = CatalogCommand::Rename {
        from: ns("db", "c"),
        to: ns("other", "d"),
        drop_target: false,
        uuid: [2; 16],
    };
    assert_eq!(apply(&mut sm, 4, rename), Group0Result::Ok);
    assert_eq!(schema_of(&sm, id), Some((1, Some(declared))));
    assert_eq!(apply(&mut sm, 5, CatalogCommand::Drop { ns: ns("other", "d") }), Group0Result::Ok);
    assert_eq!(schema_of(&sm, id), None);
    // `dropDatabase` takes the records of its collections too.
    apply(&mut sm, 6, create(ns("x", "e"), 3, None));
    let again = id_of(&sm, &ns("x", "e"));
    apply(&mut sm, 7, set(again, 0, Some(record(SqlSchemaSource::Sampled, "a"))));
    apply(&mut sm, 8, CatalogCommand::DropDatabase { db: "x".into() });
    assert!(sm.catalog.sql_schemas.is_empty());
}

#[test]
fn a_coll_mod_that_changes_the_validator_makes_the_schema_be_taken_again() {
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, Some("v")));
    let id = id_of(&sm, &ns("db", "c"));
    apply(&mut sm, 3, set(id, 0, Some(record(SqlSchemaSource::Validator, "v"))));
    let modify = |validator: Option<&str>| CatalogCommand::Modify {
        ns: ns("db", "c"),
        options: options(validator),
        description: Vec::new(),
    };
    // The same validator again changes nothing.
    apply(&mut sm, 4, modify(Some("v")));
    assert_eq!(schema_of(&sm, id).map(|(v, s)| (v, s.is_some())), Some((1, true)));
    apply(&mut sm, 5, modify(Some("w")));
    assert_eq!(schema_of(&sm, id), Some((2, None)));
    // A declared schema stays whatever the validator says.
    let declared = record(SqlSchemaSource::Declared, "a");
    apply(&mut sm, 6, set(id, 2, Some(declared.clone())));
    apply(&mut sm, 7, modify(None));
    assert_eq!(schema_of(&sm, id), Some((3, Some(declared))));
}

#[test]
fn the_snapshot_keeps_the_records_from_format_24() {
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, None));
    let id = id_of(&sm, &ns("db", "c"));
    apply(&mut sm, 3, set(id, 0, Some(record(SqlSchemaSource::Sampled, "a"))));
    apply(&mut sm, 4, create(ns("db", "d"), 2, None));
    let other = id_of(&sm, &ns("db", "d"));
    apply(&mut sm, 5, set(other, 0, Some(record(SqlSchemaSource::Declared, "b"))));
    apply(&mut sm, 6, set(other, 1, None));
    let mut copy = Group0Sm::default();
    copy.restore(&sm.snapshot()).expect("restore");
    assert_eq!(copy.catalog, sm.catalog);
    // Format 23 has no records and reads back without them.
    let mut old = Group0Sm::default();
    old.restore(&sm.encode_snapshot_as(SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS)).expect("restore");
    assert!(old.catalog.sql_schemas.is_empty());
    assert_eq!(old.catalog.collections, sm.catalog.collections);
}

#[test]
fn a_restored_catalog_keeps_its_records() {
    use teseladb_meta::command::{RestoredSecurity, decode_restore, encode_restore};
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, None));
    let id = id_of(&sm, &ns("db", "c"));
    apply(&mut sm, 3, set(id, 0, Some(record(SqlSchemaSource::Declared, "a"))));
    let security = RestoredSecurity {
        tenants: (*sm.tenants).clone(),
        security: sm.security.clone(),
        archive_keys: sm.archive_keys.shared_only(),
        ..RestoredSecurity::default()
    };
    let mut e = teseladb_types::Encoder::new();
    encode_restore(&mut e, &sm.catalog, &sm.indexes, Some(&security));
    let bytes = e.finish();
    let (catalog, _, _) =
        decode_restore(&mut teseladb_types::Decoder::new(&bytes)).expect("decode");
    assert_eq!(catalog.sql_schemas, sm.catalog.sql_schemas);
}

/// A restore installs the declared schemas with their versions (025 FR-019, FR-068): the next
/// `sqlSetSchema` of the restored cluster expects the original's version, as it would have there.
#[test]
fn a_restored_cluster_goes_on_from_the_versions_of_the_original() {
    use teseladb_meta::command::{RestoredSecurity, decode_restore, encode_restore};
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, None));
    let id = id_of(&sm, &ns("db", "c"));
    apply(&mut sm, 3, set(id, 0, Some(record(SqlSchemaSource::Declared, "a"))));
    apply(&mut sm, 4, set(id, 1, Some(record(SqlSchemaSource::Declared, "b"))));
    let version = sm.catalog.sql_schemas[&id].version;
    let mut e = teseladb_types::Encoder::new();
    encode_restore(&mut e, &sm.catalog, &sm.indexes, Some(&RestoredSecurity::default()));
    let bytes = e.finish();
    let (catalog, indexes, security) =
        decode_restore(&mut teseladb_types::Decoder::new(&bytes)).expect("decode");
    let mut restored = cluster();
    let restore = Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: security.map(Box::new),
    };
    assert_eq!(restored.apply_command(2, &restore), Group0Result::Ok);
    assert_eq!(restored.catalog.sql_schemas, sm.catalog.sql_schemas);
    // A change that expects an older version changes nothing; the original's version goes on.
    apply(&mut restored, 3, set(id, version - 1, Some(record(SqlSchemaSource::Declared, "x"))));
    assert_eq!(restored.catalog.sql_schemas, sm.catalog.sql_schemas);
    apply(&mut restored, 4, set(id, version, Some(record(SqlSchemaSource::Declared, "c"))));
    assert_eq!(restored.catalog.sql_schemas[&id].version, version + 1);
}

#[test]
fn the_record_waits_until_every_node_reads_format_24() {
    let mut sm = cluster();
    apply(&mut sm, 2, create(ns("db", "c"), 1, None));
    let id = id_of(&sm, &ns("db", "c"));
    let node = *sm.nodes.keys().next().expect("a node");
    let runs = |format: u8| Document::new().with(FORMAT, i64::from(format)).to_bytes().unwrap();
    let note = |sm: &mut Group0Sm, index, format| {
        let cmd = Group0Command::SetSetting { key: node_key(node), value: runs(format) };
        assert_eq!(sm.apply_command(index, &cmd), Group0Result::Ok);
    };
    note(&mut sm, 3, SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS);
    let cmd = set(id, 0, Some(record(SqlSchemaSource::Declared, "a")));
    assert!(!all_read(&sm, &cmd));
    assert_eq!(apply(&mut sm, 4, cmd.clone()), Group0Result::Err(Group0Error::NotEveryNodeRunsIt));
    assert!(sm.catalog.sql_schemas.is_empty());
    note(&mut sm, 5, SNAPSHOT_VERSION);
    assert!(all_read(&sm, &cmd));
    assert_eq!(apply(&mut sm, 6, cmd), Group0Result::Ok);
    assert!(sm.catalog.sql_schema(id).is_some());
}

#[test]
fn a_record_of_bad_bytes_does_not_decode() {
    let cmd = Group0Command::Catalog(set(3, 0, Some(record(SqlSchemaSource::Sampled, "a"))));
    let bytes = cmd.encode();
    // Cutting the entry anywhere after its kind leaves bytes that do not read as a record.
    for end in 3..bytes.len() {
        assert!(Group0Command::decode(&bytes[..end]).is_err(), "cut at {end}");
    }
}
