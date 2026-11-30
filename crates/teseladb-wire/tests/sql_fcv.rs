//! 025 T079 (FR-056): leaving the latest feature compatibility version is refused while a
//! collection has a declared SQL schema, and it takes away the schemas that came from a
//! validator or from a sample, so that no record of the newest catalog format stays behind.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};
use teseladb_meta::catalog::{CatalogCommand, Namespace, SqlSchemaRecord, SqlSchemaSource};
use teseladb_wire::commands::Backend;

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn ok(m: &mut Mem, db: &str, cmd: &str) {
    let r = m.run(db, json(cmd));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
}

fn id_of(m: &Mem, coll: &str) -> u32 {
    let ns = Namespace { db: "db".into(), coll: coll.into() };
    m.catalog.get(&ns).expect("collection").id
}

fn set_schema(m: &mut Mem, coll: &str, source: SqlSchemaSource) {
    let collection = id_of(m, coll);
    let json_schema = doc(&[("bsonType", Value::from("object"))]).to_bytes().expect("bytes");
    let schema = SqlSchemaRecord { source, json_schema, sampled_at: Some(7) };
    let cmd =
        CatalogCommand::SetSqlSchema { collection, expected_version: 0, schema: Some(schema) };
    m.catalog_write(cmd).expect("set the schema");
}

const DOWNGRADE: &str = r#"{"setFeatureCompatibilityVersion":"8.0","confirm":true}"#;

#[test]
fn a_declared_sql_schema_blocks_the_downgrade_of_the_feature_version() {
    let mut m = Mem::new();
    ok(&mut m, "db", r#"{"create":"orders"}"#);
    set_schema(&mut m, "orders", SqlSchemaSource::Declared);
    let ns = Namespace { db: "db".into(), coll: "orders".into() };
    let uuid = teseladb_wire::commands::uuid_text(&m.catalog.get(&ns).unwrap().uuid);
    let r = m.run("admin", json(DOWNGRADE));
    assert_eq!(field(&r, "codeName"), &Value::from("CannotDowngrade"), "{r:?}");
    let msg = format!(
        "Cannot downgrade the cluster when there are collections with a declared SQL schema. Please unset the option or drop the collection(s) before downgrading. First detected collection with a declared SQL schema: db.orders (UUID: {uuid})."
    );
    assert_eq!(field(&r, "errmsg"), &Value::from(msg.as_str()));
    let id = id_of(&m, "orders");
    assert!(m.catalog.sql_schema(id).and_then(|e| e.schema.as_ref()).is_some(), "kept");
}

#[test]
fn a_non_voting_node_blocks_the_downgrade_of_the_feature_version() {
    let mut m = Mem::new();
    m.non_voting = vec!["node3.cluster:27018".to_owned()];
    let r = m.run("admin", json(DOWNGRADE));
    assert_eq!(field(&r, "codeName"), &Value::from("CannotDowngrade"), "{r:?}");
    let msg = "Cannot downgrade the cluster while it has non-voting nodes. Start them without --non-voting, or give them votes with replSetReconfig, before downgrading. Non-voting nodes: node3.cluster:27018.";
    assert_eq!(field(&r, "errmsg"), &Value::from(msg));
    // Nothing changed: the cluster stays on the latest version, and goes down once none is left.
    m.non_voting.clear();
    ok(&mut m, "admin", DOWNGRADE);
}

#[test]
fn the_downgrade_takes_away_the_schemas_of_a_validator_or_a_sample() {
    let mut m = Mem::new();
    ok(&mut m, "db", r#"{"create":"sampled"}"#);
    ok(&mut m, "db", r#"{"create":"validated"}"#);
    ok(&mut m, "db", r#"{"create":"plain"}"#);
    set_schema(&mut m, "sampled", SqlSchemaSource::Sampled);
    set_schema(&mut m, "validated", SqlSchemaSource::Validator);
    ok(&mut m, "admin", DOWNGRADE);
    for coll in ["sampled", "validated"] {
        let entry = m.catalog.sql_schema(id_of(&m, coll)).expect("entry");
        assert_eq!((entry.version, entry.schema.is_none()), (2, true), "{coll}");
    }
    assert!(m.catalog.sql_schema(id_of(&m, "plain")).is_none());
    // Back to the latest version, a statement computes them again.
    ok(&mut m, "admin", r#"{"setFeatureCompatibilityVersion":"9.0","confirm":true}"#);
}
