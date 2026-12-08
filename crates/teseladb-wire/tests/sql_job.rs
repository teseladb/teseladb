//! What a job of the `sql` command answers without rows of its tables (025 FR-024, FR-039, FR-072): `SHOW TABLES`,
//! `SHOW COLUMNS`, `SHOW FUNCTIONS LIKE` with `%` and `_`, and the formats of `EXPLAIN` and `EXPLAIN ANALYZE`.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn with_orders() -> Mem {
    let mut m = Mem::new();
    let r = m.run(
        "shop",
        json(
            r#"{"insert":"orders","documents":[
                {"_id":1,"country":"ES","total":10.5},{"_id":2,"country":"FR","total":7.25}]}"#,
        ),
    );
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m
}

/// The rows of `text`'s first batch.
fn rows(m: &mut Mem, text: &str) -> Vec<Document> {
    let r = m.run("shop", doc(&[("sql", Value::from(text)), ("batchSize", Value::Int32(100_000))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{text}: {r:?}");
    match field(&r, "cursor.firstBatch") {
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

fn names(rows: &[Document], key: &str) -> Vec<String> {
    rows.iter()
        .map(|d| match field(d, key) {
            Value::String(s) => s.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn show_tables_and_show_columns_read_the_information_schema() {
    let mut m = with_orders();
    let tables = rows(&mut m, "SHOW TABLES");
    let orders: Vec<&Document> =
        tables.iter().filter(|d| field(d, "table_name") == &Value::from("orders")).collect();
    assert_eq!(orders.len(), 1, "{tables:?}");
    assert_eq!(field(orders[0], "table_schema"), &Value::from("shop"));
    let columns = rows(&mut m, "SHOW COLUMNS FROM orders");
    assert_eq!(names(&columns, "column_name"), ["_id", "country", "total", "_doc"]);
    let first = &columns[0];
    let keys: Vec<&str> = first.iter().map(|(k, _)| k).collect();
    assert_eq!(
        keys,
        ["table_catalog", "table_schema", "table_name", "column_name", "is_nullable", "data_type"]
    );
    assert_eq!(field(first, "table_name"), &Value::from("orders"));
    // A table may be named with its database; one that does not exist is refused.
    assert_eq!(names(&rows(&mut m, "SHOW COLUMNS FROM shop.orders"), "column_name").len(), 4);
    let r = m.run("shop", doc(&[("sql", Value::from("SHOW COLUMNS FROM nothing"))]));
    assert_eq!(
        (r.get("code"), r.get("errmsg")),
        (
            Some(&Value::Int32(26)),
            Some(&Value::from("Error during planning: table 'shop.nothing' not found"))
        )
    );
}

#[test]
fn show_functions_like_takes_percent_and_underscore() {
    let mut m = with_orders();
    let got = names(&rows(&mut m, "SHOW FUNCTIONS LIKE 'uppe%'"), "function_name");
    assert_eq!(got, ["upper"]);
    // `%` goes back when the rest does not match at the first place it tried.
    let got = names(&rows(&mut m, "SHOW FUNCTIONS LIKE '%_numbe%'"), "function_name");
    assert!(got.contains(&"row_number".to_owned()), "{got:?}");
    assert!(got.iter().all(|n| n.contains("numbe")), "{got:?}");
    assert!(rows(&mut m, "SHOW FUNCTIONS LIKE 'zzz'").is_empty());
    assert!(rows(&mut m, "SHOW FUNCTIONS LIKE 'upper_'").is_empty());
    assert_eq!(names(&rows(&mut m, "SHOW FUNCTIONS LIKE 'upper%%'"), "function_name"), ["upper"]);
}

#[test]
fn each_explain_format_answers_its_plan_rows() {
    let mut m = with_orders();
    let q = "SELECT country FROM orders WHERE total > 5";
    let kinds = |m: &mut Mem, text: &str| names(&rows(m, text), "plan_type");
    assert_eq!(kinds(&mut m, &format!("EXPLAIN {q}")), ["logical_plan", "physical_plan"]);
    assert_eq!(kinds(&mut m, &format!("EXPLAIN FORMAT TREE {q}")), ["physical_plan"]);
    assert_eq!(kinds(&mut m, &format!("EXPLAIN FORMAT GRAPHVIZ {q}")), ["logical_plan"]);
    // `pgjson` is no keyword of the grammar: it goes in the option list.
    let pg = rows(&mut m, &format!("EXPLAIN (FORMAT pgjson) {q}"));
    assert_eq!(names(&pg, "plan_type"), ["logical_plan"]);
    let Value::String(plan) = field(&pg[0], "plan") else { panic!("{pg:?}") };
    assert!(plan.trim_start().starts_with('['), "{plan}");
    let analyzed = rows(&mut m, &format!("EXPLAIN ANALYZE {q}"));
    assert_eq!(names(&analyzed, "plan_type"), ["logical_plan", "physical_plan_with_metrics"]);
    let Value::String(metrics) = field(&analyzed[1], "plan") else { panic!("{analyzed:?}") };
    assert!(metrics.starts_with("Stage 0: coordinator"), "{metrics}");
    assert!(metrics.contains("Filter(total@1 > 5)  [rows=2 batches=1"), "{metrics}");
    assert!(!metrics.contains("Physical plan:"), "{metrics}");
}
