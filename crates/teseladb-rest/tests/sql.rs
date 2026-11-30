//! `POST /v1/sql` against a recorded executor (025 T179, T180; FR-073): the `sql` command its body builds, its first
//! batch as rows with their columns and its cursor, the cursor followed by `GET /v1/cursors/{id}` as rows (here or on
//! the node that opened it), its errors as problems with `CommandNotFound` while `sqlEnabled` is off, the header
//! `TeselaDB-Operation-Time` and its entry in the OpenAPI document.

use teseladb_bson::{Document, Value, extjson};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::{Executor, OPERATION_TIME, handle};
use teseladb_session::cursor::cursor_id;

const NODE: u64 = 3;

#[derive(Default)]
struct Fake {
    ran: Vec<(String, Document)>,
    replies: Vec<Document>,
    cursors: Vec<(i64, String)>,
    forwarded: Vec<u64>,
}

impl Executor for Fake {
    fn run(&mut self, db: &str, command: Document) -> Document {
        self.ran.push((db.to_owned(), command));
        if self.replies.is_empty() {
            Document::new().with("ok", 1.0)
        } else {
            self.replies.remove(0)
        }
    }
    fn node(&self) -> u64 {
        NODE
    }
    fn cursor_ns(&mut self, id: i64) -> Option<String> {
        self.cursors.iter().find(|(c, _)| *c == id).map(|(_, ns)| ns.clone())
    }
    fn object_id(&mut self) -> [u8; 12] {
        [7; 12]
    }
    fn forward(&mut self, node: u64, _: &Request) -> Option<Response> {
        self.forwarded.push(node);
        Some(Response { status: 299, headers: Vec::new(), body: Vec::new() })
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

fn json(r: &Response) -> Document {
    extjson::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn post(f: &mut Fake, body: &str) -> Response {
    handle(&Request::new("POST", "/v1/sql").body(body.as_bytes().to_vec()), f)
}

fn doc(text: &str) -> Document {
    extjson::parse(text).unwrap()
}

/// The reply of the `sql` command with `rows` and cursor `id`, and an `operationTime`.
fn reply(rows: Vec<Value>, id: i64, field: &str) -> Document {
    let cursor =
        Document::new().with("id", id).with("ns", "shop.$cmd.sql").with(field, Value::Array(rows));
    let columns = Value::Array(vec![
        Value::Document(Document::new().with("name", "country").with("type", "Utf8")),
        Value::Document(Document::new().with("name", "n").with("type", "Int64")),
    ]);
    Document::new()
        .with("cursor", cursor)
        .with("columns", columns)
        .with("ok", 1.0)
        .with("operationTime", Value::Timestamp { time: 5, increment: 1 })
}

fn row(country: &str, n: i64) -> Value {
    Value::Document(Document::new().with("country", country).with("n", n))
}

#[test]
fn the_body_builds_the_sql_command_of_the_statement() {
    let mut f = Fake::default();
    post(
        &mut f,
        r#"{"sql":"SELECT * FROM orders WHERE total > $1","parameters":[{"$numberDecimal":"10.5"}],
            "database":"shop","batchSize":2,"maxTimeMS":500,"readConcern":{"level":"majority"},
            "readPreference":{"mode":"secondary"}}"#,
    );
    let (db, cmd) = f.ran.pop().unwrap();
    assert_eq!(db, "shop");
    let want = doc(
        r#"{"sql":"SELECT * FROM orders WHERE total > $1","parameters":[{"$numberDecimal":"10.5"}],
            "batchSize":2,"maxTimeMS":500,"readConcern":{"level":"majority"},
            "$readPreference":{"mode":"secondary"}}"#,
    );
    assert_eq!(cmd, want);
    // Without a database, `admin`; without a batch size, 101 rows.
    post(&mut f, r#"{"sql":"SELECT 1"}"#);
    let (db, cmd) = f.ran.pop().unwrap();
    assert_eq!((db.as_str(), cmd.get("batchSize")), ("admin", Some(&Value::Int64(101))));
}

#[test]
fn the_answer_has_the_columns_the_rows_as_arrays_and_the_cursor() {
    let id = cursor_id(NODE, 9);
    let mut f =
        Fake { replies: vec![reply(vec![row("ES", 3)], id, "firstBatch")], ..Fake::default() };
    let r = post(
        &mut f,
        r#"{"sql":"SELECT country, count(*) AS n FROM orders GROUP BY 1","database":"shop"}"#,
    );
    assert_eq!(r.status, 200);
    let body = json(&r);
    assert_eq!(
        body.get("columns"),
        Some(&Value::Array(vec![
            Value::Document(Document::new().with("name", "country").with("type", "Utf8")),
            Value::Document(Document::new().with("name", "n").with("type", "Int64")),
        ]))
    );
    assert_eq!(
        body.get("rows"),
        Some(&Value::Array(vec![Value::Array(vec![Value::from("ES"), Value::Int32(3)])]))
    );
    assert_eq!(body.get("cursor"), Some(&Value::from(format!("{NODE}.{id}"))));
    assert!(header(&r, OPERATION_TIME).is_some(), "the statement's mark goes with the answer");
    // An exhausted cursor is `null`.
    let mut f = Fake { replies: vec![reply(Vec::new(), 0, "firstBatch")], ..Fake::default() };
    assert_eq!(json(&post(&mut f, r#"{"sql":"SELECT 1"}"#)).get("cursor"), Some(&Value::Null));
}

#[test]
fn the_cursor_of_a_statement_goes_on_as_rows_here_or_on_its_node() {
    let id = cursor_id(NODE, 9);
    let mut f = Fake {
        replies: vec![reply(vec![row("FR", 2)], 0, "nextBatch")],
        cursors: vec![(id, "shop.$cmd.sql".to_owned())],
        ..Fake::default()
    };
    let r = handle(&Request::new("GET", &format!("/v1/cursors/{NODE}.{id}?batchSize=5")), &mut f);
    assert_eq!(r.status, 200);
    let (db, cmd) = f.ran.pop().unwrap();
    assert_eq!(db, "shop");
    assert_eq!(cmd.get("collection"), Some(&Value::from("$cmd.sql")));
    let body = json(&r);
    assert_eq!(body.get("columns"), None);
    assert_eq!(
        body.get("rows"),
        Some(&Value::Array(vec![Value::Array(vec![Value::from("FR"), Value::Int32(2)])]))
    );
    assert_eq!(body.get("cursor"), Some(&Value::Null));
    // A cursor another node opened is asked of that node.
    let other = cursor_id(4, 1);
    let r = handle(&Request::new("GET", &format!("/v1/cursors/4.{other}")), &mut f);
    assert_eq!((r.status, f.forwarded.as_slice()), (299, &[4][..]));
}

#[test]
fn errors_are_problems_and_sql_off_is_command_not_found() {
    let off = Document::new()
        .with("ok", 0.0)
        .with("errmsg", "no such command: 'sql'")
        .with("code", 59)
        .with("codeName", "CommandNotFound");
    let mut f = Fake { replies: vec![off], ..Fake::default() };
    let r = post(&mut f, r#"{"sql":"SELECT 1"}"#);
    assert!(r.status >= 400, "{}", r.status);
    assert_eq!(json(&r).get("code"), Some(&Value::Int32(59)));
    let mut f = Fake::default();
    assert_eq!(post(&mut f, r#"{"database":"shop"}"#).status, 400, "sql is required");
    assert_eq!(post(&mut f, r#"{"sql":1}"#).status, 400);
    assert!(post(&mut f, r#"{"sql":"SELECT 1","lsid":{"id":1}}"#).status >= 400);
    assert_eq!(post(&mut f, r#"{"sql":"SELECT 1","other":1}"#).status, 400);
    assert!(f.ran.is_empty(), "a body the route refuses runs nothing");
}

#[test]
fn the_openapi_document_has_the_route_with_its_arrow_answer() {
    let text = teseladb_rest::openapi::document();
    let v = teseladb_json::parse(&text).expect("JSON");
    let sql = v.get("paths").and_then(|p| p.get("/sql")).and_then(|p| p.get("post"));
    let sql = sql.expect("POST /sql in the document");
    assert_eq!(sql.get("operationId").and_then(teseladb_json::Value::as_str), Some("postSql"));
    let ok = sql.get("responses").and_then(|r| r.get("200")).and_then(|r| r.get("content"));
    assert!(ok.and_then(|c| c.get(teseladb_rest::media::ARROW_STREAM)).is_some());
}
