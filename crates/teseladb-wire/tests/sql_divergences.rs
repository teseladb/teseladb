//! 025 T080 and T086 (FR-026, FR-093): what the battery's scenario `sql-extension` checks of DV-110 and DV-111, run
//! here against the command's own path, so the answers the scenario expects of TeselaDB are the node's. The scenario
//! sends the same commands through the four drivers of the battery; the reference has no `sql` command.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

/// The collection of the scenario: a `null`, a missing field, strings in several cases and accents, and a field
/// whose name has capitals.
fn with_items() -> Mem {
    let mut m = Mem::new();
    let r = m.run(
        "sql_extension",
        json(
            r#"{"insert":"items","documents":[
            {"_id":1,"a":{"$numberLong":"1"},"s":"b","Name":"one"},
            {"_id":2,"a":null,"s":"B","Name":"two"},
            {"_id":3,"s":"é","Name":"three"},
            {"_id":4,"a":{"$numberLong":"4"},"s":"Z","Name":"four"}]}"#,
        ),
    );
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m
}

/// The first batch of `sql`, or its error's code and name.
fn answer(m: &mut Mem, sql: &str) -> Value {
    let r = m.run("sql_extension", doc(&[("sql", Value::from(sql))]));
    match r.get("cursor") {
        Some(Value::Document(cursor)) => cursor.get("firstBatch").cloned().unwrap_or(Value::Null),
        _ => Value::Document(
            Document::new()
                .with("code", r.get("code").cloned().unwrap_or(Value::Null))
                .with("codeName", r.get("codeName").cloned().unwrap_or(Value::Null)),
        ),
    }
}

/// The value written as extended JSON, as the scenario writes it.
fn expected(text: &str) -> Value {
    json(&format!(r#"{{"v":{text}}}"#)).get("v").cloned().expect("a value")
}

#[test]
fn a_missing_field_and_a_null_are_both_null() {
    let mut m = with_items();
    assert_eq!(
        answer(&mut m, "SELECT _id, a IS NULL AS absent FROM items ORDER BY _id"),
        expected(
            r#"[{"_id":{"$numberLong":"1"},"absent":false},{"_id":{"$numberLong":"2"},"absent":true},{"_id":{"$numberLong":"3"},"absent":true},{"_id":{"$numberLong":"4"},"absent":false}]"#
        )
    );
}

#[test]
fn the_reply_is_the_one_the_battery_s_scenario_expects() {
    let mut m = with_items();
    let reply = m.run(
        "sql_extension",
        Document::new().with("sql", "SELECT _id, a IS NULL AS absent FROM items WHERE _id = 2"),
    );
    assert_eq!(
        reply,
        json(
            r#"{"cursor":{"id":{"$numberLong":"0"},"ns":"sql_extension.$cmd.sql","firstBatch":[{"_id":{"$numberLong":"2"},"absent":true}]},"columns":[{"name":"_id","type":"Int64"},{"name":"absent","type":"Boolean"}],"ok":{"$numberDouble":"1.0"}}"#
        )
    );
}

#[test]
fn the_columns_of_the_scenario_s_statements_have_their_types() {
    let mut m = with_items();
    for (sql, columns) in [
        (
            "SELECT count(*) AS n FROM items WHERE a = 1 OR NOT (a = 1)",
            r#"[{"name":"n","type":"Int64"}]"#,
        ),
        ("SELECT s FROM items ORDER BY s", r#"[{"name":"s","type":"Utf8"}]"#),
        (r#"SELECT "Name" FROM items WHERE _id = 1"#, r#"[{"name":"Name","type":"Utf8"}]"#),
    ] {
        let reply = m.run("sql_extension", Document::new().with("sql", sql));
        assert_eq!(reply.get("columns"), Some(&expected(columns)), "{sql}");
    }
}

#[test]
fn a_comparison_with_null_is_neither_true_nor_false() {
    let mut m = with_items();
    assert_eq!(
        answer(&mut m, "SELECT count(*) AS n FROM items WHERE a = 1 OR NOT (a = 1)"),
        expected(r#"[{"n":{"$numberLong":"2"}}]"#)
    );
}

#[test]
fn comparing_values_of_different_types_is_a_type_error() {
    let mut m = with_items();
    assert_eq!(
        answer(&mut m, "SELECT _id FROM items WHERE s > true"),
        expected(r#"{"code":{"$numberInt":"14"},"codeName":"TypeMismatch"}"#)
    );
}

#[test]
fn strings_are_ordered_by_code_point() {
    let mut m = with_items();
    assert_eq!(
        answer(&mut m, "SELECT s FROM items ORDER BY s"),
        expected(r#"[{"s":"B"},{"s":"Z"},{"s":"b"},{"s":"é"}]"#)
    );
}

#[test]
fn identifiers_keep_their_capitals() {
    let mut m = with_items();
    assert_eq!(
        answer(&mut m, r#"SELECT "Name" FROM items WHERE _id = 1"#),
        expected(r#"[{"Name":"one"}]"#)
    );
    assert_eq!(
        answer(&mut m, "SELECT Name FROM items WHERE _id = 1"),
        expected(r#"[{"Name":"one"}]"#)
    );
}

/// The declared schema of the scenario's collection `typed`: `_id` and `a` as long.
const TYPED_SCHEMA: &str = r#"{"sqlSetSchema":"typed","schema":{"version":1,"jsonSchema":{"bsonType":"object","properties":{"_id":{"bsonType":"long"},"a":{"bsonType":"long"}}}}}"#;

/// The items of the scenario and its collection `typed`, whose second document holds a string where the declared
/// schema says long.
fn with_typed() -> Mem {
    let mut m = with_items();
    let r = m.run(
        "sql_extension",
        json(
            r#"{"insert":"typed","documents":[
            {"_id":{"$numberLong":"1"},"a":{"$numberLong":"1"}},
            {"_id":{"$numberLong":"2"},"a":"two"}]}"#,
        ),
    );
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let r = m.run("sql_extension", json(TYPED_SCHEMA));
    assert_eq!(r, json(r#"{"ok":{"$numberDouble":"1.0"}}"#));
    m
}

/// The code and the name of an error reply.
fn error_of(r: &Document) -> (Value, Value) {
    (
        r.get("code").cloned().unwrap_or(Value::Null),
        r.get("codeName").cloned().unwrap_or(Value::Null),
    )
}

#[test]
fn a_value_that_does_not_fit_its_column_s_type_comes_back_as_null() {
    let mut m = with_typed();
    let reply = m
        .run("sql_extension", Document::new().with("sql", "SELECT _id, a FROM typed ORDER BY _id"));
    assert_eq!(
        reply,
        json(
            r#"{"cursor":{"id":{"$numberLong":"0"},"ns":"sql_extension.$cmd.sql","firstBatch":[{"_id":{"$numberLong":"1"},"a":{"$numberLong":"1"}},{"_id":{"$numberLong":"2"},"a":null}]},"columns":[{"name":"_id","type":"Int64"},{"name":"a","type":"Int64"}],"ok":{"$numberDouble":"1.0"}}"#
        )
    );
}

#[test]
fn sql_get_schema_answers_the_declared_schema_the_scenario_expects() {
    let mut m = with_typed();
    let reply = m.run("sql_extension", json(r#"{"sqlGetSchema":"typed"}"#));
    assert_eq!(
        reply,
        json(
            r#"{"ok":{"$numberDouble":"1.0"},"metadata":{"description":"declared with sqlSetSchema"},"schema":{"version":{"$numberInt":"1"},"jsonSchema":{"bsonType":"object","properties":{"_id":{"bsonType":"long"},"a":{"bsonType":"long"}}}},"source":"declared"}"#
        )
    );
}

#[test]
fn the_schema_commands_answer_the_scenario_s_error_codes() {
    let mut m = with_typed();
    let unknown_type = m.run(
        "sql_extension",
        json(
            r#"{"sqlSetSchema":"typed","schema":{"version":1,"jsonSchema":{"bsonType":"object","properties":{"x":{"bsonType":"notABsonType"}}}}}"#,
        ),
    );
    assert_eq!(error_of(&unknown_type), (Value::Int32(2), Value::from("BadValue")));
    let missing = m.run("sql_extension", json(r#"{"sqlGetSchema":"nowhere"}"#));
    assert_eq!(error_of(&missing), (Value::Int32(26), Value::from("NamespaceNotFound")));
}

#[test]
fn sql_generate_schema_answers_ok_and_its_schemas_on_admin() {
    let mut m = with_typed();
    let reply = m.run(
        "admin",
        json(
            r#"{"sqlGenerateSchema":1,"sampleNamespaces":["sql_extension.items"],"sampleSize":10}"#,
        ),
    );
    let keys: Vec<&str> = reply.iter().map(|(k, _)| k).collect();
    assert_eq!(keys, ["ok", "schemas"], "{reply:?}");
    assert_eq!(field(&reply, "ok"), &Value::Double(1.0));
    assert!(matches!(field(&reply, "schemas"), Value::Array(_)), "{reply:?}");
}
