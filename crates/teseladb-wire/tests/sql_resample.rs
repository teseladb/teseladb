//! 025 T058 (FR-019, contracts/schema-catalog.md): a statement that names a column the sampled schema of its table
//! lacks samples it again, at most once a minute and collection, and runs once more; until then it answers
//! `BadValue` (2) with the SQLSTATE of an unknown column.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn sql(text: &str) -> Document {
    doc(&[("sql", Value::from(text))])
}

fn ok(m: &mut Mem, cmd: Document) -> Document {
    let r = m.run("shop", cmd.clone());
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd:?}: {r:?}");
    r
}

/// Whether the sampled schema of `items` has a column `b`.
fn has_b(m: &mut Mem) -> bool {
    let r = ok(m, json(r#"{"sqlGetSchema":"items"}"#));
    assert_eq!(field(&r, "source"), &Value::from("sampled"));
    match field(&r, "schema.jsonSchema.properties") {
        Value::Document(p) => p.get("b").is_some(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_column_the_sample_lacked_is_found_once_the_sample_is_a_minute_old() {
    let mut m = Mem::new();
    ok(&mut m, json(r#"{"insert":"items","documents":[{"_id":1,"a":1}]}"#));
    // The first statement samples the collection: it has `a` only.
    ok(&mut m, sql("SELECT a FROM items"));
    assert!(!has_b(&mut m));
    ok(&mut m, json(r#"{"insert":"items","documents":[{"_id":2,"a":2,"b":"x"}]}"#));
    // Within the minute of the sample, the column is unknown.
    m.now += 30_000;
    let r = m.run("shop", sql("SELECT b FROM items"));
    assert_eq!(field(&r, "code"), &Value::Int32(2), "{r:?}");
    assert_eq!(field(&r, "sqlState"), &Value::from("42703"), "{r:?}");
    assert!(!has_b(&mut m), "not sampled again");
    // A minute after the sample, the statement samples again and finds it.
    m.now += 30_000;
    let r = ok(&mut m, sql("SELECT b FROM items WHERE b IS NOT NULL"));
    let Value::Array(rows) = field(&r, "cursor.firstBatch") else { panic!("{r:?}") };
    assert_eq!(rows.len(), 1, "{r:?}");
    assert!(has_b(&mut m), "sampled again");
}

#[test]
fn a_column_no_document_has_answers_the_unknown_column_after_one_new_sample() {
    let mut m = Mem::new();
    ok(&mut m, json(r#"{"insert":"items","documents":[{"_id":1,"a":1}]}"#));
    ok(&mut m, sql("SELECT a FROM items"));
    m.now += 60_000;
    let r = m.run("shop", sql("SELECT nowhere FROM items"));
    assert_eq!(field(&r, "code"), &Value::Int32(2), "{r:?}");
    assert_eq!(field(&r, "sqlState"), &Value::from("42703"), "{r:?}");
}
