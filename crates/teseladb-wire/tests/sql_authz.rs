//! 025 T072 (FR-024, FR-072): the `sql` command asks for `find` on every table of a statement before it reads or
//! even resolves any, `EXPLAIN` and the `explain` command ask for the same, `SHOW TABLES`, `SHOW COLUMNS` and the
//! tables of `information_schema` hold only what the user can list, and a field encrypted by the client comes out as
//! Binary.

mod common;

use common::{Mem, doc, field};
use teseladb_auth::actions::ActionType;
use teseladb_auth::privileges::{Privilege, Resource};
use teseladb_auth::users::UserName;
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn sql(text: &str) -> Document {
    doc(&[("sql", Value::from(text))])
}

fn find_on(collection: &str) -> Privilege {
    Privilege {
        resource: Resource::Ns { db: "shop".into(), collection: collection.into() },
        actions: vec![ActionType::Find],
    }
}

/// `shop.orders`, `shop.secret` and `shop.audit`; the user may read `orders` and `audit`, not `secret`.
fn node() -> Mem {
    let mut m = Mem::new();
    for (coll, docs) in [
        ("orders", r#"[{"_id":1,"total":5},{"_id":2,"total":7}]"#),
        ("secret", r#"[{"_id":1,"code":"x"}]"#),
        ("audit", r#"[{"_id":1,"who":"a"}]"#),
    ] {
        let insert = json(&format!(r#"{{"insert":"{coll}","documents":{docs}}}"#));
        let r = m.run("shop", insert);
        assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    }
    m.user = Some(UserName::new("ana", "admin"));
    m.user_privileges = Some(vec![find_on("orders"), find_on("audit")]);
    m
}

fn code(r: &Document) -> i32 {
    match r.get("code") {
        Some(Value::Int32(c)) => *c,
        _ => panic!("no error: {r:?}"),
    }
}

fn rows(r: &Document) -> Vec<Document> {
    assert_eq!(field(r, "ok"), &Value::Double(1.0), "{r:?}");
    match field(r, "cursor.firstBatch") {
        Value::Array(a) => a
            .iter()
            .map(|v| match v {
                Value::Document(d) => d.clone(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

fn strings(rows: &[Document], key: &str) -> Vec<String> {
    rows.iter()
        .map(|d| match field(d, key) {
            Value::String(s) => s.clone(),
            other => panic!("{key}: {other:?}"),
        })
        .collect()
}

#[test]
fn a_table_the_user_may_not_read_answers_13_whether_it_exists_or_not() {
    let mut m = node();
    assert_eq!(rows(&m.run("shop", sql("SELECT total FROM orders"))).len(), 2);
    let joined = sql("SELECT o.total FROM orders o JOIN secret s ON s._id = o._id");
    assert_eq!(code(&m.run("shop", joined)), 13);
    // A table that does not exist answers the same as one that does: nothing is told of it.
    assert_eq!(code(&m.run("shop", sql("SELECT * FROM nowhere"))), 13);
    assert_eq!(code(&m.run("shop", sql("SELECT * FROM other.orders"))), 13);
}

#[test]
fn a_catalogue_name_tells_nothing_of_a_collection_of_that_name_the_user_may_not_read() {
    let mut m = node();
    let insert = json(r#"{"insert":"pg_secret","documents":[{"_id":1,"code":"x"}]}"#);
    m.user_privileges = None;
    assert_eq!(field(&m.run("shop", insert), "ok"), &Value::Double(1.0));
    m.user_privileges = Some(vec![find_on("orders"), find_on("audit")]);
    // The same answer whether `pg_secret` exists or not: the name is the catalogue's for this user.
    let there = m.run("shop", sql("SELECT * FROM pg_secret"));
    let not_there = m.run("shop", sql("SELECT * FROM pg_nothing"));
    assert_eq!(there.get("ok"), not_there.get("ok"), "{there:?} / {not_there:?}");
    assert_eq!(there.get("code"), not_there.get("code"), "{there:?} / {not_there:?}");
    assert!(!format!("{there:?}").contains("\"x\""), "no row of the collection: {there:?}");
    // A user who may read it reads the collection.
    m.user_privileges = Some(vec![find_on("pg_secret")]);
    let read = rows(&m.run("shop", sql("SELECT code FROM pg_secret")));
    assert_eq!(strings(&read, "code"), ["x"]);
}

#[test]
fn explain_asks_for_find_on_every_table_as_the_statement_does() {
    let mut m = node();
    assert_eq!(code(&m.run("shop", sql("EXPLAIN SELECT * FROM secret"))), 13);
    let cmd = doc(&[("explain", Value::Document(sql("SELECT * FROM secret")))]);
    assert_eq!(code(&m.run("shop", cmd)), 13);
    let cmd = doc(&[("explain", Value::Document(sql("SELECT * FROM orders")))]);
    let r = m.run("shop", cmd);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
}

#[test]
fn show_tables_and_information_schema_hold_only_what_the_user_can_list() {
    let mut m = node();
    let shown = rows(&m.run("shop", sql("SHOW TABLES")));
    let mut names: Vec<String> = strings(&shown, "table_name");
    names.sort();
    assert_eq!(names, ["audit", "orders"]);
    let listed = rows(&m.run(
        "shop",
        sql("SELECT table_name FROM information_schema.tables WHERE table_schema = 'shop' ORDER BY table_name"),
    ));
    assert_eq!(strings(&listed, "table_name"), ["audit", "orders"]);
    let columns = rows(&m.run("shop", sql("SHOW COLUMNS FROM orders")));
    let names = strings(&columns, "column_name");
    assert!(names.contains(&"total".to_owned()), "{columns:?}");
    assert!(columns.iter().all(|c| field(c, "table_name") == &Value::from("orders")));
    // Without authorization every collection is listed.
    m.user_privileges = None;
    let shown = rows(&m.run("shop", sql("SHOW TABLES")));
    assert!(strings(&shown, "table_name").contains(&"secret".to_owned()));
}

#[test]
fn a_field_encrypted_by_the_client_comes_out_as_binary() {
    let mut m = Mem::new();
    let insert = json(
        r#"{"insert":"cards","documents":[{"_id":1,"pan":{"$binary":{"base64":"AQIDBA==","subType":"06"}}}]}"#,
    );
    assert_eq!(field(&m.run("shop", insert), "ok"), &Value::Double(1.0));
    let r = m.run("shop", sql("SELECT pan FROM cards"));
    let row = &rows(&r)[0];
    assert!(matches!(field(row, "pan"), Value::Binary { .. }), "{row:?}");
    let types = match field(&r, "columns") {
        Value::Array(a) => a.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        types,
        vec![Value::Document(Document::new().with("name", "pan").with("type", "Binary"))]
    );
}
