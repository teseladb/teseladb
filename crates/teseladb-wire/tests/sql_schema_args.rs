//! The arguments of `sqlSetSchema`, `sqlGetSchema`, `sqlGenerateSchema` and `create`'s `sqlSchema` (025 FR-019,
//! FR-056), refused with their codes and messages, and the schema a validator gives.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

const DB: &str = "shop";

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn node() -> Mem {
    let mut m = Mem::new();
    let r = m.run(DB, json(r#"{"insert":"c","documents":[{"_id":1,"a":1}]}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m
}

fn refused(m: &mut Mem, db: &str, cmd: &str) -> (i32, String) {
    let r = m.run(db, json(cmd));
    match (r.get("code"), r.get("errmsg")) {
        (Some(Value::Int32(c)), Some(Value::String(e))) => (*c, e.clone()),
        _ => panic!("{cmd} was not refused: {r:?}"),
    }
}

fn ok(m: &mut Mem, db: &str, cmd: &str) -> Document {
    let r = m.run(db, json(cmd));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
    r
}

const JSON_SCHEMA: &str = r#"{"bsonType":"object","properties":{"a":{"bsonType":"int"}}}"#;

#[test]
fn sql_set_schema_refuses_what_is_not_a_schema_of_version_one() {
    let mut m = node();
    let cases = [
        (r#"{"sqlSetSchema":1,"schema":{}}"#, 14, "sqlSetSchema takes the name of a collection"),
        (r#"{"sqlSetSchema":"c","schema":5}"#, 14, "schema must be an object"),
        (r#"{"sqlSetSchema":"c"}"#, 2, "sqlSetSchema takes a schema"),
        (r#"{"sqlSetSchema":"none","schema":{}}"#, 26, "namespace shop.none not found"),
        (
            r#"{"sqlSetSchema":"c","schema":{"version":2,"jsonSchema":{}}}"#,
            2,
            "schema.version must be 1",
        ),
        (
            r#"{"sqlSetSchema":"c","schema":{"version":"1","jsonSchema":{}}}"#,
            2,
            "schema.version must be 1",
        ),
        (
            r#"{"sqlSetSchema":"c","schema":{"version":1}}"#,
            2,
            "schema.jsonSchema must be an object",
        ),
    ];
    for (cmd, code, message) in cases {
        assert_eq!(refused(&mut m, DB, cmd), (code, message.to_owned()), "{cmd}");
    }
    // The version as a long or a double of value 1 is version 1.
    for version in [r#"{"$numberLong":"1"}"#, "1.0"] {
        let cmd = format!(
            r#"{{"sqlSetSchema":"c","schema":{{"version":{version},"jsonSchema":{JSON_SCHEMA}}}}}"#
        );
        ok(&mut m, DB, &cmd);
    }
    let r = ok(&mut m, DB, r#"{"sqlGetSchema":"c"}"#);
    assert_eq!(field(&r, "source"), &Value::from("declared"));
    assert_eq!(field(&r, "metadata.description"), &Value::from("declared with sqlSetSchema"));
}

#[test]
fn create_takes_a_null_or_an_object_as_its_sql_schema() {
    let mut m = node();
    assert_eq!(
        refused(&mut m, DB, r#"{"create":"d","sqlSchema":5}"#),
        (14, "sqlSchema must be an object".to_owned())
    );
    ok(&mut m, DB, r#"{"create":"d","sqlSchema":null}"#);
    let r = ok(&mut m, DB, r#"{"listCollections":1,"filter":{"name":"d"}}"#);
    let Value::Array(batch) = field(&r, "cursor.firstBatch") else { panic!("{r:?}") };
    let Some(Value::Document(d)) = batch.first() else { panic!("{r:?}") };
    assert_eq!(
        d.get("options").and_then(|o| match o {
            Value::Document(o) => o.get("sqlSchema"),
            _ => None,
        }),
        None
    );
}

#[test]
fn sql_get_schema_of_a_validated_collection_is_its_validator_s() {
    let mut m = node();
    let cmd = format!(r#"{{"create":"v","validator":{{"$jsonSchema":{JSON_SCHEMA}}}}}"#);
    ok(&mut m, DB, &cmd);
    let r = ok(&mut m, DB, r#"{"sqlGetSchema":"v"}"#);
    assert_eq!(field(&r, "source"), &Value::from("validator"));
    // Since F015 the validator types only what it declares: `_id` and the fields without a bsonType are sampled.
    assert_eq!(
        field(&r, "metadata.description"),
        &Value::from(
            "taken from the $jsonSchema of the collection's validator, with _id and the fields it gives no bsonType sampled from the collection's documents"
        )
    );
}

#[test]
fn sql_generate_schema_reads_its_namespaces_and_its_sample_size() {
    let mut m = node();
    let cases = [
        (
            r#"{"sqlGenerateSchema":1,"sampleNamespaces":"shop.c"}"#,
            14,
            "sampleNamespaces must be an array of namespaces",
        ),
        (r#"{"sqlGenerateSchema":1,"sampleNamespaces":[1]}"#, 14, "a namespace must be a string"),
        (r#"{"sqlGenerateSchema":1,"sampleNamespaces":["shop"]}"#, 2, "'shop' is not a namespace"),
        (
            r#"{"sqlGenerateSchema":1,"sampleNamespaces":["shop.c"],"sampleSize":0}"#,
            2,
            "sampleSize must be a positive integer",
        ),
    ];
    for (cmd, code, message) in cases {
        assert_eq!(refused(&mut m, "admin", cmd), (code, message.to_owned()), "{cmd}");
    }
    let r = ok(
        &mut m,
        "admin",
        r#"{"sqlGenerateSchema":1,"sampleNamespaces":["shop.*"],"sampleSize":{"$numberLong":"5"}}"#,
    );
    let Value::Array(schemas) = field(&r, "schemas") else { panic!("{r:?}") };
    assert_eq!(schemas.len(), 1, "{r:?}");
    let Value::Document(shop) = &schemas[0] else { panic!("{r:?}") };
    assert_eq!(field(shop, "databaseName"), &Value::from("shop"));
}

#[test]
fn the_schema_commands_do_not_exist_with_sql_off() {
    let mut m = node();
    ok(&mut m, "admin", r#"{"setParameter":1,"sqlEnabled":false}"#);
    assert_eq!(
        refused(&mut m, DB, r#"{"sqlSetSchema":"c","schema":{}}"#),
        (59, "no such command: 'sqlSetSchema'".to_owned())
    );
    let r = m.run(DB, doc(&[("sqlGetSchema", "c".into())]));
    assert_eq!(field(&r, "errmsg"), &Value::from("no such command: 'sqlGetSchema'"));
}
