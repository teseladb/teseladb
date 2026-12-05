//! The `sql` tool (025 FR-075): a read-only statement sent with the `sql` command, its rows read across `getMore`s
//! on `$cmd.sql`, the limit of their bytes, its data given as untrusted, and what it refuses before sending.

use std::collections::VecDeque;

use teseladb_bson::{Document, extjson};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_json::{Object, Value, parse};
use teseladb_mcp::calls::{Ctx, Limits, Output, call};
use teseladb_mcp::tools::{TOOLS, listing};
use teseladb_rest::api::Executor;

#[derive(Default)]
struct Fake {
    script: VecDeque<Document>,
    ran: Vec<Document>,
}

fn d(t: &str) -> Document {
    extjson::parse(t).expect("extended JSON")
}

impl Executor for Fake {
    fn run(&mut self, _: &str, command: Document) -> Document {
        self.ran.push(command);
        self.script.pop_front().unwrap_or_else(|| d(r#"{"ok":1.0}"#))
    }
    fn node(&self) -> u64 {
        7
    }
    fn cursor_ns(&mut self, _: i64) -> Option<String> {
        None
    }
    fn object_id(&mut self) -> [u8; 12] {
        [0xab; 12]
    }
    fn forward(&mut self, _: u64, _: &Request) -> Option<Response> {
        None
    }
    fn random(&mut self, out: &mut [u8]) {
        out.fill(1);
    }
    fn now_ms(&self) -> u64 {
        0
    }
    fn principal(&self) -> String {
        String::new()
    }
    fn run_internal(&mut self, db: &str, command: Document) -> Document {
        self.run(db, command)
    }
}

const LIMITS: Limits = Limits { max_documents: 100, max_bytes: 1 << 20, max_time_ms: 500 };

fn args(json: &str) -> Object {
    match parse(json.as_bytes()).expect("JSON") {
        Value::Object(o) => o,
        other => panic!("{other:?}"),
    }
}

fn run(
    script: Vec<Document>,
    limits: Limits,
    json: &str,
) -> (Result<Output, String>, Vec<Document>) {
    let mut f = Fake { script: script.into(), ..Fake::default() };
    let mut c = Ctx { exec: &mut f, limits, connection_id: "7.s", comment: None, on_batch: None };
    let out = call(&mut c, "sql", &args(json));
    drop(c);
    (out, f.ran)
}

fn first_word(cmd: &Document) -> String {
    cmd.iter().next().map(|(k, _)| k.to_owned()).unwrap_or_default()
}

#[test]
fn the_tool_is_listed_as_read_only() {
    let tool = TOOLS.iter().find(|t| t.name == "sql").expect("the sql tool");
    assert!(tool.read_only && !tool.destructive);
    let listed = listing(tool);
    let hints = listed.get("annotations").and_then(Value::as_object).expect("annotations");
    assert_eq!(hints.get("readOnlyHint"), Some(&Value::Bool(true)));
}

#[test]
fn a_statement_runs_and_its_rows_are_read_across_its_cursor() {
    let first = d(
        r#"{"cursor":{"id":{"$numberLong":"5"},"ns":"shop.$cmd.sql","firstBatch":[{"country":"ES","n":2}]},
            "columns":[{"name":"country","type":"Utf8"},{"name":"n","type":"Int64"}],"ok":1.0}"#,
    );
    let next =
        d(r#"{"cursor":{"id":{"$numberLong":"0"},"nextBatch":[{"country":"FR","n":1}]},"ok":1.0}"#);
    let (out, ran) = run(
        vec![first, next],
        LIMITS,
        r#"{"database":"shop","sql":"SELECT country, count(*) AS n FROM orders GROUP BY country"}"#,
    );
    let out = out.expect("the call answers");
    assert_eq!(ran.iter().map(first_word).collect::<Vec<_>>(), ["sql", "getMore"]);
    assert_eq!(ran[1].get("collection"), Some(&teseladb_bson::Value::from("$cmd.sql")));
    assert_eq!(out.structured.get("count").and_then(Value::as_i64), Some(2));
    let columns = out.structured.get("columns").and_then(Value::as_array).expect("the columns");
    let names: Vec<&str> =
        columns.iter().filter_map(|c| c.get("name").and_then(Value::as_str)).collect();
    assert_eq!(names, ["country", "n"]);
    assert!(
        out.data.as_deref().is_some_and(|d| d.contains("FR")),
        "the rows go in the untrusted block"
    );
}

#[test]
fn the_bytes_of_the_rows_are_limited() {
    let rows = d(
        r#"{"cursor":{"id":0,"firstBatch":[{"t":"xxxxxxxxxxxxxxxxxxxxxxxx"},{"t":"y"}]},"ok":1.0}"#,
    );
    let (out, _) = run(
        vec![rows],
        LIMITS,
        r#"{"database":"db","sql":"SELECT t FROM c","responseBytesLimit":10}"#,
    );
    let applied = out.expect("answers").structured.get("appliedLimits").cloned();
    assert_eq!(applied, Some(Value::Array(vec![Value::from("tool.responseBytesLimit")])));
}

#[test]
fn a_statement_that_is_not_a_read_is_refused_before_it_is_sent() {
    for query in
        ["DELETE FROM c", "insert into c values (1)", "  drop table c", "COPY c TO STDOUT", ""]
    {
        let (out, ran) =
            run(Vec::new(), LIMITS, &format!(r#"{{"database":"db","sql":{}}}"#, quote(query)));
        assert!(out.is_err(), "{query}");
        assert!(ran.is_empty(), "{query} was sent");
    }
    for query in [
        "select 1",
        "WITH x AS (SELECT 1) SELECT * FROM x",
        "EXPLAIN SELECT 1",
        "SHOW TABLES",
        "  -- note\nSELECT 1",
    ] {
        let (out, _) = run(
            vec![d(r#"{"cursor":{"id":0,"firstBatch":[]},"ok":1.0}"#)],
            LIMITS,
            &format!(r#"{{"database":"db","sql":{}}}"#, quote(query)),
        );
        assert!(out.is_ok(), "{query}");
    }
}

#[test]
fn comments_nested_or_not_cannot_hide_the_first_word() {
    // The node's tokenizer nests block comments: what follows the first `*/` of a nested one is still comment.
    for query in [
        "/* /* */ SELECT */ DELETE FROM c",
        "/* a /* b /* c */ SELECT */ SELECT */ DROP TABLE c",
        "/* not closed SELECT 1",
        "/* /* */ SELECT 1",
        "-- SELECT\nDELETE FROM c",
        "/* SELECT */ -- SELECT\n /**/ INSERT INTO c VALUES (1)",
        "--",
        "/**/",
    ] {
        let (out, ran) =
            run(Vec::new(), LIMITS, &format!(r#"{{"database":"db","sql":{}}}"#, quote(query)));
        assert!(out.is_err(), "{query}");
        assert!(ran.is_empty(), "{query} was sent");
    }
    for query in [
        "/* DELETE */ SELECT 1",
        "/* /* DELETE */ DROP */ SELECT 1",
        "-- DELETE\n/* x */  SELECT 1",
        "/*a*//*b*/WITH x AS (SELECT 1) SELECT * FROM x",
    ] {
        let (out, _) = run(
            vec![d(r#"{"cursor":{"id":0,"firstBatch":[]},"ok":1.0}"#)],
            LIMITS,
            &format!(r#"{{"database":"db","sql":{}}}"#, quote(query)),
        );
        assert!(out.is_ok(), "{query}");
    }
}

#[test]
fn the_parameters_go_with_the_statement() {
    let (out, ran) = run(
        vec![d(r#"{"cursor":{"id":0,"firstBatch":[]},"columns":[],"ok":1.0}"#)],
        LIMITS,
        r#"{"database":"db","sql":"SELECT a FROM c WHERE a > $1 AND b = $2","parameters":[5,"x"]}"#,
    );
    assert!(out.is_ok());
    assert_eq!(
        ran[0].get("parameters"),
        Some(&teseladb_bson::Value::Array(vec![
            teseladb_bson::Value::Int32(5),
            teseladb_bson::Value::from("x"),
        ]))
    );
    let (out, ran) =
        run(Vec::new(), LIMITS, r#"{"database":"db","sql":"SELECT 1","parameters":5}"#);
    assert!(out.is_err(), "parameters that are not an array");
    assert!(ran.is_empty());
}

/// 026 FR-061, FR-107: the vector functions, the search functions and a vector parameter go to the node in the `sql`
/// command of the connection's credential, so they take the command's privileges; the node's `Unauthorized` for a
/// collection the credential cannot `find` is the call's error.
#[test]
fn a_vector_statement_takes_the_privileges_of_the_command() {
    let refused =
        || d(r#"{"ok":0.0,"errmsg":"not authorized on shop","code":13,"codeName":"Unauthorized"}"#);
    for (sql, parameters) in [
        (
            "SELECT _id FROM docs ORDER BY vec_cosine_distance(emb, $1) LIMIT 3",
            r#","parameters":[[1, 2]]"#,
        ),
        ("SELECT emb, vec_norm(emb) AS n FROM docs", ""),
        ("SELECT _id, score FROM vector_search('docs', 'vi', '[1, 2]', 3)", ""),
    ] {
        let (out, ran) = run(
            vec![refused()],
            LIMITS,
            &format!(r#"{{"database":"shop","sql":{}{parameters}}}"#, quote(sql)),
        );
        assert!(out.expect_err("refused").contains("not authorized"), "{sql}");
        assert_eq!(ran.len(), 1, "{sql}");
        assert_eq!(ran[0].get("sql"), Some(&teseladb_bson::Value::from(sql)));
        if !parameters.is_empty() {
            let vector = teseladb_bson::Value::Array(vec![
                teseladb_bson::Value::Int32(1),
                teseladb_bson::Value::Int32(2),
            ]);
            assert_eq!(
                ran[0].get("parameters"),
                Some(&teseladb_bson::Value::Array(vec![vector])),
                "{sql}"
            );
        }
    }
}

#[test]
fn an_error_of_the_node_is_the_calls_error() {
    let refused = d(
        r#"{"ok":0.0,"errmsg":"syntax error at line 1, column 8","code":9,"codeName":"FailedToParse"}"#,
    );
    let (out, _) = run(vec![refused], LIMITS, r#"{"database":"db","sql":"SELECT FROM"}"#);
    assert!(out.expect_err("refused").contains("syntax error"));
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}
