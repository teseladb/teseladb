//! 025 T071 (FR-039, FR-037): `EXPLAIN` and `EXPLAIN ANALYZE` of a statement of the `sql` command, as rows of text,
//! in the formats of the original (`FORMAT TREE`, `FORMAT GRAPHVIZ`), and the `explain` command over `sql`, as a
//! document whose `executionStats` are those of `EXPLAIN ANALYZE`: the rows, batches and steps of each operator.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn ok(m: &mut Mem, cmd: Document) -> Document {
    let r = m.run("shop", cmd.clone());
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd:?}: {r:?}");
    r
}

fn sql(text: &str) -> Document {
    doc(&[("sql", Value::from(text))])
}

fn with_orders() -> Mem {
    let mut m = Mem::new();
    ok(
        &mut m,
        json(
            r#"{"insert":"orders","documents":[
            {"_id":1,"n":{"$numberLong":"5"},"country":"ES","total":10.5},
            {"_id":2,"n":{"$numberLong":"3"},"country":"FR","total":7.25},
            {"_id":3,"n":{"$numberLong":"9"},"country":"ES","total":1.0},
            {"_id":4,"n":{"$numberLong":"1"},"country":null,"total":2.0},
            {"_id":5,"n":{"$numberLong":"7"},"country":"PT","total":4.0}]}"#,
        ),
    );
    m
}

fn array<'a>(d: &'a Document, key: &str) -> &'a [Value] {
    match field(d, key) {
        Value::Array(a) => a,
        other => panic!("{key}: no array: {other:?}"),
    }
}

fn document(v: &Value) -> &Document {
    match v {
        Value::Document(d) => d,
        other => panic!("a document expected: {other:?}"),
    }
}

fn text(v: &Value) -> &str {
    match v {
        Value::String(s) => s,
        other => panic!("a string expected: {other:?}"),
    }
}

/// The rows of an `EXPLAIN`, as (plan_type, plan).
fn explained(m: &mut Mem, statement: &str) -> Vec<(String, String)> {
    let r = ok(m, sql(statement));
    array(document(field(&r, "cursor")), "firstBatch")
        .iter()
        .map(|row| {
            let row = document(row);
            (text(field(row, "plan_type")).to_owned(), text(field(row, "plan")).to_owned())
        })
        .collect()
}

#[test]
fn explain_gives_the_logical_plan_and_the_stages_of_the_physical_one() {
    let mut m = with_orders();
    let statement =
        "EXPLAIN SELECT country, count(*) AS n FROM orders WHERE total > 2 GROUP BY country";
    let r = ok(&mut m, sql(statement));
    let columns: Vec<(String, String)> = array(&r, "columns")
        .iter()
        .map(|c| {
            let c = document(c);
            (text(field(c, "name")).to_owned(), text(field(c, "type")).to_owned())
        })
        .collect();
    assert_eq!(
        columns,
        vec![("plan_type".to_owned(), "Utf8".to_owned()), ("plan".to_owned(), "Utf8".to_owned())]
    );
    let rows = explained(&mut m, statement);
    let kinds: Vec<&str> = rows.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["logical_plan", "physical_plan"]);
    assert!(rows[0].1.contains("Aggregate: groupBy=[[orders.country]]"), "{}", rows[0].1);
    let physical = &rows[1].1;
    assert!(physical.starts_with("Stage 0: coordinator"), "{physical}");
    assert!(physical.contains("Aggregate([country]: count"), "{physical}");
    assert!(physical.contains("Scan(orders"), "{physical}");
    assert!(!physical.contains("[rows="), "no counters without ANALYZE: {physical}");
}

#[test]
fn explain_analyze_runs_the_statement_and_counts_the_rows_of_each_operator() {
    let mut m = with_orders();
    let rows = explained(&mut m, "EXPLAIN ANALYZE SELECT n FROM orders WHERE total > 2 ORDER BY n");
    let kinds: Vec<&str> = rows.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["logical_plan", "physical_plan_with_metrics"]);
    let physical = &rows[1].1;
    let operators: Vec<&str> = physical.lines().filter(|l| l.starts_with("  ")).collect();
    assert!(operators.iter().all(|l| l.contains("[rows=")), "{physical}");
    // Three orders have a total over 2: the scan with its filter gives them, the order keeps them.
    let scan = operators.iter().find(|l| l.contains("Scan(orders")).expect("the scan");
    assert!(scan.contains("[rows=3 batches=1 "), "{scan}");
    let sort = operators.last().expect("an operator");
    assert!(sort.contains("rows=3 "), "{sort}");
    let steps: u64 = sort
        .split("steps=")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .expect("its steps");
    assert!(steps >= 1, "{sort}");
}

#[test]
fn explain_takes_the_formats_tree_and_graphviz() {
    let mut m = with_orders();
    let graph = explained(&mut m, "EXPLAIN FORMAT GRAPHVIZ SELECT n FROM orders WHERE total > 2");
    assert_eq!(graph[0].0, "logical_plan");
    assert!(graph[0].1.contains("digraph"), "{}", graph[0].1);
    let tree =
        explained(&mut m, "EXPLAIN FORMAT TREE SELECT n + 1 AS m FROM orders WHERE total > 2");
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].0, "physical_plan");
    let lines: Vec<&str> = tree[0].1.lines().collect();
    assert!(lines[0].starts_with("Projection("), "{}", tree[0].1);
    // Each operator under the one its rows go to, indented one step more.
    assert!(lines[1].starts_with("  Filter("), "{}", tree[0].1);
    assert!(lines[2].starts_with("    Scan(orders"), "{}", tree[0].1);
}

#[test]
fn the_explain_command_explains_a_statement_and_runs_it_for_its_execution_stats() {
    let mut m = with_orders();
    let statement = "SELECT country, count(*) AS n FROM orders WHERE total > 2 GROUP BY country";
    let planner = doc(&[
        ("explain", Value::Document(sql(statement))),
        ("verbosity", Value::from("queryPlanner")),
    ]);
    let r = ok(&mut m, planner);
    assert!(text(field(&r, "logical")).contains("Aggregate"), "{r:?}");
    let stages = array(&r, "stages");
    assert_eq!(stages.len(), 1);
    let stage = document(&stages[0]);
    assert_eq!(field(stage, "runs"), &Value::from("coordinator"));
    let operators = array(stage, "operators");
    assert!(operators.iter().all(|o| document(o).get("rows").is_none()), "{r:?}");
    let stats = doc(&[
        ("explain", Value::Document(sql(statement))),
        ("verbosity", Value::from("executionStats")),
    ]);
    let r = ok(&mut m, stats);
    let operators = array(document(&array(&r, "stages")[0]), "operators");
    let last = document(operators.last().expect("an operator"));
    // ES, FR and PT have an order over 2.
    assert_eq!(field(last, "rows"), &Value::Int64(3), "{r:?}");
    assert!(matches!(field(last, "steps"), Value::Int64(n) if *n >= 1), "{r:?}");
}

#[test]
fn explain_of_a_statement_without_a_physical_plan_gives_its_logical_plan_and_the_error() {
    let mut m = with_orders();
    // An outer reference in a lateral subquery's projection is left correlated: it has no physical plan.
    let rows = explained(
        &mut m,
        "EXPLAIN SELECT * FROM orders AS o, LATERAL (SELECT o.total + 1) AS t(b)",
    );
    let kinds: Vec<&str> = rows.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["logical_plan", "physical_plan_error"]);
    assert!(rows[0].1.contains("Subquery"), "{}", rows[0].1);
    assert!(rows[1].1.contains("OuterReferenceColumn"), "{}", rows[1].1);
    // Without EXPLAIN the statement fails with the same error.
    let r = m.run("shop", sql("SELECT * FROM orders AS o, LATERAL (SELECT o.total + 1) AS t(b)"));
    assert_eq!(field(&r, "ok"), &Value::Double(0.0), "{r:?}");
}

#[test]
fn explain_of_a_table_that_does_not_exist_answers_26() {
    let mut m = with_orders();
    let r = m.run("shop", sql("EXPLAIN SELECT * FROM missing"));
    assert_eq!(field(&r, "code"), &Value::Int32(26), "{r:?}");
    // The text is the planner's, whichever step finds the table missing.
    let text = "Error during planning: table 'shop.missing' not found";
    assert_eq!(field(&r, "errmsg"), &Value::from(text), "{r:?}");
    let r = m.run("shop", sql("SELECT * FROM missing"));
    assert_eq!(field(&r, "errmsg"), &Value::from(text), "{r:?}");
    let cmd = doc(&[("explain", Value::Document(sql("SELECT * FROM missing")))]);
    let r = m.run("shop", cmd);
    assert_eq!(field(&r, "code"), &Value::Int32(26), "{r:?}");
}
