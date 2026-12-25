//! The `sql` tool (036 FR-013): what it asks of the node, its rows across batches, the limits of rows, bytes and time, and
//! what it refuses before sending.

mod common;

use common::{Asked, Fake, batch, refusal};
use teseladb_json::{Object, Value, parse};
use teseladb_mcp::calls::{Limits, Output, sql};
use teseladb_mcp::tools::{check_args, input_schema, listing, output_schema};
use teseladb_rest::statement::Ask;

const LIMITS: Limits = Limits { max_rows: 3, max_bytes: 1 << 20, max_time_ms: 500 };

fn args(json: &str) -> Object {
    match parse(json.as_bytes()).expect("JSON") {
        Value::Object(o) => o,
        other => panic!("{other:?}"),
    }
}

/// The answer of a call, and how many rows it said it had after each batch.
fn call(node: &mut Fake, limits: Limits, json: &str) -> (Result<Output, String>, Vec<u64>) {
    let args = args(json);
    check_args(&args).expect("the arguments of the schema");
    let mut told = Vec::new();
    let out = sql(node, limits, &args, &mut |n| told.push(n));
    (out, told)
}

const SELECT: &str = r#"{"database":"shop","sql":"select n, t from kept"}"#;

fn with_text(text: &str) -> String {
    let text = teseladb_json::to_string(&Value::from(text)).unwrap();
    format!(r#"{{"database":"db","sql":{text}}}"#)
}

fn applied(out: &Output) -> Vec<&str> {
    let limits = out.structured.get("appliedLimits").and_then(Value::as_array).unwrap();
    limits.iter().filter_map(Value::as_str).collect()
}

fn count(out: &Output) -> Option<i64> {
    out.structured.get("count").and_then(Value::as_i64)
}

#[test]
fn the_rows_are_read_across_batches() {
    let mut node = Fake::with([Ok(batch(1..=2, 5)), Ok(batch(3..=3, 0))]);
    let (out, told) = call(&mut node, LIMITS, SELECT);
    let out = out.unwrap();
    let ask = Ask {
        text: "select n, t from kept".into(),
        batch: 4,
        limit: Some(500),
        read_only: true,
        ..Ask::default()
    };
    assert_eq!(node.asked, [Asked::Run("shop".into(), ask), Asked::Next(5, 2)]);
    assert_eq!(told, [2, 3]);
    assert_eq!(out.data, r#"[{"n":1,"t":"t1"},{"n":2,"t":null},{"n":3,"t":"t3"}]"#);
    let structured = teseladb_json::to_string(&Value::Object(out.structured)).unwrap();
    let expected = format!(
        r#"{{"columns":[{{"name":"n","type":"integer"}},{{"name":"t","type":"text"}}],"rows":{},"count":3,"appliedLimits":[]}}"#,
        out.data
    );
    assert_eq!(structured, expected);
    assert_eq!(out.summary, "Returning 3 rows.");
}

#[test]
fn a_result_has_at_most_the_rows_of_the_configuration() {
    // The rest are in the same batch.
    let mut node = Fake::with([Ok(batch(1..=4, 0))]);
    let out = call(&mut node, LIMITS, SELECT).0.unwrap();
    assert_eq!((count(&out), applied(&out)), (Some(3), vec!["config.maxRowsPerQuery"]));
    assert_eq!(out.summary, "Returning 3 rows. There are more that do not fit.");
    assert_eq!(node.asked.len(), 1, "a statement without rows left has no cursor to end");
    // They are in its cursor, which ends.
    let mut node = Fake::with([Ok(batch(1..=4, 9))]);
    let out = call(&mut node, LIMITS, SELECT).0.unwrap();
    assert_eq!((count(&out), applied(&out)), (Some(3), vec!["config.maxRowsPerQuery"]));
    assert_eq!(node.asked[1..], [Asked::Kill(9)]);
}

#[test]
fn a_result_has_at_most_the_bytes_of_the_call_or_of_the_configuration() {
    // The brackets are 2, and each row with its comma, 17.
    for (max_bytes, asked, expected, limit) in [
        (36, "", 2, "config.maxBytesPerQuery"),
        (35, "", 1, "config.maxBytesPerQuery"),
        (1 << 20, r#","responseBytesLimit":36"#, 2, "tool.responseBytesLimit"),
        (36, r#","responseBytesLimit":37"#, 2, "config.maxBytesPerQuery"),
        (36, r#","responseBytesLimit":0"#, 0, "tool.responseBytesLimit"),
    ] {
        let mut node = Fake::with([Ok(batch(1..=3, 9))]);
        let json = format!(r#"{{"database":"shop","sql":"select 1"{asked}}}"#);
        let out = call(&mut node, Limits { max_bytes, ..LIMITS }, &json).0.unwrap();
        let what = format!("{max_bytes}{asked}");
        assert_eq!((count(&out), applied(&out)), (Some(expected), vec![limit]), "{what}");
        assert_eq!(node.asked[1..], [Asked::Kill(9)], "{what}");
    }
}

#[test]
fn a_limit_of_time_of_zero_leaves_that_of_the_role() {
    let mut node = Fake::default();
    call(&mut node, Limits { max_time_ms: 0, ..LIMITS }, SELECT).0.unwrap();
    let Asked::Run(_, ask) = &node.asked[0] else { panic!("{:?}", node.asked) };
    assert_eq!(ask.limit, None);
}

#[test]
fn a_statement_that_does_not_read_is_refused_before_it_is_sent() {
    for text in [
        "DELETE FROM c",
        "insert into c values (1)",
        "  drop table c",
        "COPY c TO STDOUT",
        "",
        // The comments nest, so what follows the first end of a nested one is still a comment.
        "/* /* */ SELECT */ DELETE FROM c",
        "/* a /* b /* c */ SELECT */ SELECT */ DROP TABLE c",
        "/* not closed SELECT 1",
        "/* /* */ SELECT 1",
        "-- SELECT\nDELETE FROM c",
        "/* SELECT */ -- SELECT\n /**/ INSERT INTO c VALUES (1)",
        "--",
        "/**/",
    ] {
        let mut node = Fake::default();
        let out = call(&mut node, LIMITS, &with_text(text)).0;
        assert!(out.is_err_and(|e| e.contains("only reads")), "{text}");
        assert!(node.asked.is_empty(), "{text}");
    }
    for text in [
        "select 1",
        "WITH x AS (SELECT 1) SELECT * FROM x",
        "EXPLAIN SELECT 1",
        "show server_version",
        "table kept",
        "values (1)",
        "  -- note\nSELECT 1",
        "/* DELETE */ SELECT 1",
        "/* /* DELETE */ DROP */ SELECT 1",
        "-- DELETE\n/* x */  SELECT 1",
        "/*a*//*b*/WITH x AS (SELECT 1) SELECT * FROM x",
    ] {
        let mut node = Fake::default();
        assert!(call(&mut node, LIMITS, &with_text(text)).0.is_ok(), "{text}");
    }
}

#[test]
fn the_parameters_go_with_the_statement() {
    let mut node = Fake::default();
    let json = r#"{"database":"db","sql":"select $1","parameters":[5,"it's; drop table c",null,true,[1,2],{"$numberLong":"7"}]}"#;
    call(&mut node, LIMITS, json).0.unwrap();
    let Asked::Run(_, ask) = &node.asked[0] else { panic!("{:?}", node.asked) };
    let given: Vec<Option<&str>> = ask.values.iter().map(Option::as_deref).collect();
    let array = Some(r#"{"1","2"}"#);
    assert_eq!(
        given,
        [Some("5"), Some("it's; drop table c"), None, Some("true"), array, Some("7")]
    );
    assert_eq!(ask.text, "select $1");
    // One that no value has.
    let mut node = Fake::default();
    let json = r#"{"database":"db","sql":"select $1","parameters":[{"$numberLong":"x"}]}"#;
    assert!(call(&mut node, LIMITS, json).0.is_err() && node.asked.is_empty());
}

#[test]
fn an_error_of_the_node_is_that_of_the_call() {
    let failed = || Err(refusal("permission denied for table kept"));
    for answers in [vec![failed()], vec![Ok(batch(1..=1, 5)), failed()]] {
        let out = call(&mut Fake::with(answers), LIMITS, SELECT).0;
        assert_eq!(out, Err("permission denied for table kept".to_owned()));
    }
}

#[test]
fn the_tool_says_that_it_only_reads_and_what_it_takes() {
    let listed = listing();
    let hints = listed.get("annotations").unwrap();
    assert_eq!(hints.get("readOnlyHint"), Some(&Value::Bool(true)));
    assert_eq!(hints.get("destructiveHint"), Some(&Value::Bool(false)));
    let required = input_schema().get("required").cloned();
    assert_eq!(required, Some(Value::Array(vec!["database".into(), "sql".into()])));
    assert_eq!(output_schema().get("additionalProperties"), Some(&Value::Bool(false)));
    for (json, fault) in [
        ("{}", "argument database is required"),
        (r#"{"database":"db"}"#, "argument sql is required"),
        (r#"{"database":"db","sql":1}"#, "argument sql has the wrong type"),
        (r#"{"database":"db","sql":"","parameters":5}"#, "argument parameters has the wrong type"),
        (
            r#"{"database":"db","sql":"","responseBytesLimit":-1}"#,
            "argument responseBytesLimit has the wrong type",
        ),
        (r#"{"database":"db","sql":"","readOnly":false}"#, "unknown argument readOnly"),
    ] {
        assert_eq!(check_args(&args(json)), Err(fault.to_owned()), "{json}");
    }
}
