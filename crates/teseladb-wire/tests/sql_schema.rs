//! 025 T073 (FR-019, FR-024, FR-038, `contracts/sql-command.md`): `sqlSetSchema`, `sqlGetSchema` and
//! `sqlGenerateSchema` with the shape of the commands of the original's SQL interface, their privileges (`collMod` to
//! set, `find` to read), their errors, and each namespace of `sqlGenerateSchema` taking a place of the queue of
//! statements.

mod common;

use common::{Mem, doc, field};
use teseladb_auth::actions::ActionType;
use teseladb_auth::privileges::{Privilege, Resource};
use teseladb_auth::users::UserName;
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn ok(m: &mut Mem, db: &str, cmd: Document) -> Document {
    let r = m.run(db, cmd.clone());
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd:?}: {r:?}");
    r
}

fn code(r: &Document) -> i32 {
    match r.get("code") {
        Some(Value::Int32(c)) => *c,
        _ => panic!("no error: {r:?}"),
    }
}

fn with_orders() -> Mem {
    let mut m = Mem::new();
    let insert = json(
        r#"{"insert":"orders","documents":[
            {"_id":1,"total":{"$numberDecimal":"10.50"},"country":"ES","lines":[{"sku":"a"}]},
            {"_id":2,"total":{"$numberDecimal":"7.25"},"country":"FR","lines":[]}]}"#,
    );
    ok(&mut m, "shop", insert);
    ok(&mut m, "shop", json(r#"{"insert":"items","documents":[{"_id":1,"name":"pen"}]}"#));
    m
}

fn declared() -> Document {
    json(
        r#"{"sqlSetSchema":"orders","schema":{"version":1,"jsonSchema":{"bsonType":"object","properties":{
            "total":{"bsonType":"decimal","scale":2},
            "country":{"bsonType":"string"},
            "lines":{"bsonType":"array","items":{"bsonType":"object","properties":{"sku":{"bsonType":"string"}}}}}}}}"#,
    )
}

fn properties(r: &Document) -> Document {
    match field(r, "schema.jsonSchema.properties") {
        Value::Document(d) => d.clone(),
        other => panic!("no properties: {other:?} in {r:?}"),
    }
}

fn column_type(m: &mut Mem, statement: &str, column: &str) -> String {
    let r = ok(m, "shop", doc(&[("sql", Value::from(statement))]));
    let Value::Array(columns) = field(&r, "columns") else { panic!("{r:?}") };
    columns
        .iter()
        .find_map(|c| match c {
            Value::Document(d) if field(d, "name") == &Value::from(column) => {
                match field(d, "type") {
                    Value::String(t) => Some(t.clone()),
                    _ => None,
                }
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no column {column} in {r:?}"))
}

#[test]
fn a_declared_schema_is_what_the_statements_and_sql_get_schema_read() {
    let mut m = with_orders();
    ok(&mut m, "shop", declared());
    let r = ok(&mut m, "shop", json(r#"{"sqlGetSchema":"orders"}"#));
    assert_eq!(field(&r, "source"), &Value::from("declared"));
    assert_eq!(field(&r, "schema.version"), &Value::Int32(1));
    let props = properties(&r);
    assert_eq!(field(&props, "total.bsonType"), &Value::from("decimal"));
    assert_eq!(field(&props, "total.scale"), &Value::Int32(2));
    assert!(matches!(field(&r, "metadata.description"), Value::String(_)), "{r:?}");
    // With its scale a decimal column is Decimal128.
    assert_eq!(column_type(&mut m, "SELECT total FROM orders", "total"), "Decimal128(38, 2)");
}

#[test]
fn an_empty_schema_takes_the_declared_one_away() {
    let mut m = with_orders();
    ok(&mut m, "shop", declared());
    ok(&mut m, "shop", json(r#"{"sqlSetSchema":"orders","schema":{}}"#));
    let r = ok(&mut m, "shop", json(r#"{"sqlGetSchema":"orders"}"#));
    assert_eq!(field(&r, "source"), &Value::from("sampled"));
    // Sampled, a decimal is text: the schema says so.
    assert_eq!(field(&properties(&r), "total.bsonType"), &Value::from("string"));
    assert_eq!(column_type(&mut m, "SELECT total FROM orders", "total"), "Utf8");
}

#[test]
fn a_bson_type_the_table_does_not_have_answers_bad_value() {
    let mut m = with_orders();
    // `regex` is in the table, without a column (read through `_doc`, contracts/schema-catalog.md): a name
    // that no BSON type has is outside it.
    let bad = json(
        r#"{"sqlSetSchema":"orders","schema":{"version":1,"jsonSchema":{"bsonType":"object","properties":{"x":{"bsonType":"notABsonType"}}}}}"#,
    );
    assert_eq!(code(&m.run("shop", bad)), 2);
    assert_eq!(code(&m.run("shop", json(r#"{"sqlGetSchema":"nowhere"}"#))), 26);
    let missing = json(r#"{"sqlSetSchema":"nowhere","schema":{}}"#);
    assert_eq!(code(&m.run("shop", missing)), 26);
}

#[test]
fn reading_a_schema_asks_for_find_and_setting_it_for_coll_mod() {
    let mut m = with_orders();
    m.user = Some(UserName::new("ana", "admin"));
    let on_orders = |actions: Vec<ActionType>| Privilege {
        resource: Resource::Ns { db: "shop".into(), collection: "orders".into() },
        actions,
    };
    m.user_privileges = Some(vec![on_orders(vec![ActionType::Find])]);
    ok(&mut m, "shop", json(r#"{"sqlGetSchema":"orders"}"#));
    assert_eq!(code(&m.run("shop", declared())), 13);
    assert_eq!(code(&m.run("shop", json(r#"{"sqlGetSchema":"items"}"#))), 13);
    m.user_privileges = Some(vec![on_orders(vec![ActionType::CollMod])]);
    ok(&mut m, "shop", declared());
    assert_eq!(code(&m.run("shop", json(r#"{"sqlGetSchema":"orders"}"#))), 13);
}

#[test]
fn generate_schema_samples_each_namespace_as_a_statement_of_the_queue() {
    let mut m = with_orders();
    let places = m.sql_places;
    let generate = json(
        r#"{"sqlGenerateSchema":1,"sampleNamespaces":["shop.*"],"sampleSize":10,"setSchemas":true}"#,
    );
    let r = ok(&mut m, "admin", generate);
    assert_eq!(m.sql_places - places, 2, "one place for each of orders and items");
    let Value::Array(schemas) = field(&r, "schemas") else { panic!("{r:?}") };
    assert_eq!(schemas.len(), 1);
    let Value::Document(shop) = &schemas[0] else { panic!("{r:?}") };
    assert_eq!(field(shop, "databaseName"), &Value::from("shop"));
    let Value::Array(namespaces) = field(shop, "namespaces") else { panic!("{r:?}") };
    let names: Vec<&Value> = namespaces
        .iter()
        .map(|n| match n {
            Value::Document(d) => field(d, "name"),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(names, [&Value::from("items"), &Value::from("orders")]);
    let r = ok(&mut m, "shop", json(r#"{"sqlGetSchema":"items"}"#));
    assert_eq!(field(&r, "source"), &Value::from("sampled"));
    assert_eq!(field(&properties(&r), "name.bsonType"), &Value::from("string"));
}

#[test]
fn generate_schema_with_set_schemas_keeps_a_declared_schema_and_says_so() {
    let mut m = with_orders();
    ok(&mut m, "shop", declared());
    let generate = json(
        r#"{"sqlGenerateSchema":1,"sampleNamespaces":["shop.*"],"sampleSize":10,"setSchemas":true}"#,
    );
    let r = ok(&mut m, "admin", generate);
    let Value::Array(schemas) = field(&r, "schemas") else { panic!("{r:?}") };
    let Value::Document(shop) = &schemas[0] else { panic!("{r:?}") };
    let Value::Array(namespaces) = field(shop, "namespaces") else { panic!("{r:?}") };
    let kept: Vec<(Value, Option<Value>)> = namespaces
        .iter()
        .map(|n| match n {
            Value::Document(d) => (field(d, "name").clone(), d.get("declaredSchemaKept").cloned()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        kept,
        vec![(Value::from("items"), None), (Value::from("orders"), Some(Value::Boolean(true))),]
    );
    // The declared schema is still the one read: its decimal with scale, not the sample's text.
    let r = ok(&mut m, "shop", json(r#"{"sqlGetSchema":"orders"}"#));
    assert_eq!(field(&r, "source"), &Value::from("declared"));
    assert_eq!(field(&properties(&r), "total.scale"), &Value::Int32(2));
    assert_eq!(column_type(&mut m, "SELECT total FROM orders", "total"), "Decimal128(38, 2)");
    // The collection without one took the sample.
    let r = ok(&mut m, "shop", json(r#"{"sqlGetSchema":"items"}"#));
    assert_eq!(field(&r, "source"), &Value::from("sampled"));
}

#[test]
fn generate_schema_runs_on_admin_and_without_set_schemas_records_nothing() {
    let mut m = with_orders();
    let generate = json(r#"{"sqlGenerateSchema":1,"sampleNamespaces":["shop.items"]}"#);
    assert_ne!(field(&m.run("shop", generate.clone()), "ok"), &Value::Double(1.0));
    ok(&mut m, "admin", generate);
    let r = ok(&mut m, "shop", json(r#"{"sqlGetSchema":"items"}"#));
    // Read now, the schema is computed and recorded by this read, at the first version.
    assert_eq!(field(&r, "source"), &Value::from("sampled"));
    let missing = json(r#"{"sqlGenerateSchema":1,"sampleNamespaces":["shop.nowhere"]}"#);
    assert_eq!(code(&m.run("admin", missing)), 26);
}
