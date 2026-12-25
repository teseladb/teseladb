//! `POST /v1/sql` (025 T179, T183, FR-073, FR-074, the contract of the HTTP and Flight SQL ports): the `sql` command each body
//! builds, the first batch as `{columns, rows, cursor}`, the cursor followed by `GET /v1/cursors/{id}` here and on the
//! node that opened it, the errors as problems with their SQLSTATE, `TeselaDB-Operation-Time`, the route in the
//! OpenAPI document, 59 while `sqlEnabled` is `false`, and the reply in the Arrow stream.

use std::rc::Rc;

use teseladb_bson::{Document, Value, extjson};
use teseladb_columns::array::{ArrayRef, Int64Array, RecordBatch, StringArray};
use teseladb_columns::ipc::{END_OF_STREAM, StreamItem, StreamReader};
use teseladb_columns::schema::{DataType, Field, Schema, SchemaRef};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::{AFTER_CLUSTER_TIME, Executor, OPERATION_TIME, handle, sql_arrow};
use teseladb_rest::media::ARROW_STREAM;
use teseladb_rest::sql::{DEFAULT_DATABASE, SqlBatches};
use teseladb_session::cursor::cursor_id;
use teseladb_wire::error::{COMMAND_NOT_FOUND, CommandError, FAILED_TO_PARSE, INTERRUPTED};

const NODE: u64 = 3;

/// What the fake answers to an Arrow request: the schema and the batches, a batch being an error halfway.
type Planned = Result<(SchemaRef, Vec<Result<RecordBatch, CommandError>>), CommandError>;

/// Records each command and answers with the replies queued.
#[derive(Default)]
struct Fake {
    ran: Vec<(String, Document)>,
    replies: Vec<Document>,
    cursors: Vec<(i64, String)>,
    forwarded: Vec<u64>,
    arrow: Vec<(String, Document)>,
    planned: Option<Planned>,
    operation_time: Option<Value>,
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
        (node == 4).then(|| Response { status: 299, headers: Vec::new(), body: Vec::new() })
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
    fn sql_batches(&mut self, db: &str, command: Document) -> Result<SqlBatches, CommandError> {
        self.arrow.push((db.to_owned(), command));
        let (schema, batches) =
            self.planned.take().expect("an answer planned for the Arrow request")?;
        Ok(SqlBatches {
            schema,
            batches: Box::new(batches.into_iter()),
            operation_time: self.operation_time.clone(),
        })
    }
}

fn doc(s: &str) -> Document {
    extjson::parse(s).expect("Extended JSON")
}

fn json(r: &Response) -> Document {
    extjson::parse(std::str::from_utf8(&r.body).expect("UTF-8")).expect("a JSON body")
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn post(f: &mut Fake, body: &str) -> Response {
    handle(&Request::new("POST", "/v1/sql").body(body.as_bytes().to_vec()), f)
}

fn post_arrow(f: &mut Fake, body: &str) -> Response {
    let req = Request::new("POST", "/v1/sql")
        .header("Accept", ARROW_STREAM)
        .body(body.as_bytes().to_vec());
    handle(&req, f)
}

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("country", DataType::Utf8, false),
        Field::new("n", DataType::Int64, false),
    ]))
}

fn batch(countries: Vec<&str>, n: Vec<i64>) -> RecordBatch {
    let columns: Vec<ArrayRef> =
        vec![Rc::new(StringArray::from(countries)), Rc::new(Int64Array::from(n))];
    RecordBatch::try_new(schema(), columns).expect("a batch")
}

/// The items of an Arrow body: schema, batches (their rows) and whether it ended with the marker.
fn read_stream(body: &[u8]) -> (bool, Vec<usize>, bool) {
    let mut reader = StreamReader::default();
    reader.push(body);
    let (mut schema, mut rows, mut ended) = (false, Vec::new(), false);
    while let Some(item) = reader.next_item().expect("a valid stream") {
        match item {
            StreamItem::Schema(_) => schema = true,
            StreamItem::Batch(b) => rows.push(b.num_rows()),
            StreamItem::End => {
                ended = true;
                break;
            }
        }
    }
    (schema, rows, ended)
}

#[test]
fn the_body_becomes_the_sql_command_on_its_database() {
    let mut f = Fake::default();
    post(
        &mut f,
        r#"{"sql":"SELECT country, count(*) AS n FROM orders WHERE total > $1 GROUP BY country",
            "parameters":[100],"database":"shop","batchSize":2,"maxTimeMS":30000,
            "readConcern":{"level":"majority"},"readPreference":{"mode":"secondary"}}"#,
    );
    let expected = doc(
        r#"{"sql":"SELECT country, count(*) AS n FROM orders WHERE total > $1 GROUP BY country",
            "parameters":[100],"batchSize":2,"maxTimeMS":30000,
            "readConcern":{"level":"majority"},"$readPreference":{"mode":"secondary"}}"#,
    );
    assert_eq!(f.ran, vec![("shop".to_owned(), expected)]);
}

#[test]
fn a_body_without_a_database_runs_on_the_first_one() {
    let mut f = Fake::default();
    post(&mut f, r#"{"sql":"SELECT 1"}"#);
    assert_eq!(f.ran, vec![(DEFAULT_DATABASE.to_owned(), doc(r#"{"sql":"SELECT 1"}"#))]);
}

#[test]
fn a_wrong_body_is_refused_before_anything_runs() {
    let mut f = Fake::default();
    for (body, status, code) in [
        ("{}", 400, 9),
        (r#"{"sql":1}"#, 400, 14),
        (r#"{"sql":"SELECT 1","parameters":{"a":1}}"#, 400, 14),
        (r#"{"sql":"SELECT 1","database":""}"#, 400, 2),
        (r#"{"sql":"SELECT 1","database":7}"#, 400, 2),
        (r#"{"sql":"SELECT 1","batchSize":-1}"#, 400, 2),
        (r#"{"sql":"SELECT 1","batchSize":1.5}"#, 400, 2),
        (r#"{"sql":"SELECT 1","readConcern":"majority"}"#, 400, 2),
        (r#"{"sql":"SELECT 1","readPreference":1}"#, 400, 2),
        (r#"{"sql":"SELECT 1","limit":3}"#, 400, 2),
        (r#"{"sql":"SELECT 1","lsid":{"id":1}}"#, 400, 115),
    ] {
        let r = post(&mut f, body);
        assert_eq!((r.status, json(&r).get("code")), (status, Some(&Value::Int32(code))), "{body}");
        assert_eq!(header(&r, "Content-Type"), Some("application/problem+json"), "{body}");
    }
    assert!(f.ran.is_empty());
}

#[test]
fn the_first_batch_comes_as_columns_rows_and_the_public_cursor() {
    let id = cursor_id(NODE, 42);
    let mut f = Fake::default();
    f.replies.push(doc(&format!(
        r#"{{"cursor":{{"id":{{"$numberLong":"{id}"}},"ns":"shop.$cmd.sql",
             "firstBatch":[{{"country":"ES","n":{{"$numberLong":"1204"}}}},{{"country":"PT","n":{{"$numberLong":"7"}}}}]}},
            "columns":[{{"name":"country","type":"Utf8"}},{{"name":"n","type":"Int64"}}],"ok":1,
            "operationTime":{{"$timestamp":{{"t":9,"i":2}}}}}}"#
    )));
    let r = post(&mut f, r#"{"sql":"SELECT country, n FROM t","database":"shop","batchSize":2}"#);
    assert_eq!(r.status, 200);
    assert_eq!(header(&r, "Content-Type"), Some("application/json"));
    assert_eq!(header(&r, OPERATION_TIME), Some(r#"{"$timestamp":{"t":9,"i":2}}"#));
    let expected = Document::new()
        .with(
            "columns",
            vec![
                Value::Document(Document::new().with("name", "country").with("type", "Utf8")),
                Value::Document(Document::new().with("name", "n").with("type", "Int64")),
            ],
        )
        .with(
            "rows",
            vec![
                Value::Array(vec![Value::from("ES"), Value::Int64(1204)]),
                Value::Array(vec![Value::from("PT"), Value::Int64(7)]),
            ],
        )
        .with("cursor", format!("{NODE}.{id}"));
    let mut got = json(&r);
    // Relaxed Extended JSON gives small int64 back as int32: compare the rows as numbers.
    normalize(&mut got);
    let mut want = expected;
    normalize(&mut want);
    assert_eq!(got, want);
}

/// Every integer as an int64, so that relaxed Extended JSON's narrowing does not matter.
fn normalize(d: &mut Document) {
    let fixed: Vec<(String, Value)> = d.iter().map(|(k, v)| (k.to_owned(), widen(v))).collect();
    let mut out = Document::new();
    for (k, v) in fixed {
        out.push(k, v);
    }
    *d = out;
}

fn widen(v: &Value) -> Value {
    match v {
        Value::Int32(n) => Value::Int64(i64::from(*n)),
        Value::Array(vs) => Value::Array(vs.iter().map(widen).collect()),
        Value::Document(d) => {
            let mut d = d.clone();
            normalize(&mut d);
            Value::Document(d)
        }
        other => other.clone(),
    }
}

#[test]
fn an_exhausted_result_has_a_null_cursor() {
    let mut f = Fake::default();
    f.replies.push(doc(r#"{"cursor":{"id":0,"ns":"admin.$cmd.sql","firstBatch":[{"x":1}]},
            "columns":[{"name":"x","type":"Int64"}],"ok":1}"#));
    let r = post(&mut f, r#"{"sql":"SELECT 1 AS x"}"#);
    let body = json(&r);
    assert_eq!(body.get("cursor"), Some(&Value::Null));
    assert_eq!(body.get("rows"), Some(&Value::Array(vec![Value::Array(vec![Value::Int32(1)])])));
}

#[test]
fn the_cursor_is_followed_and_closed_by_its_routes() {
    let id = cursor_id(NODE, 42);
    let mut f = Fake { cursors: vec![(id, "shop.$cmd.sql".to_owned())], ..Fake::default() };
    f.replies.push(doc(&format!(
        r#"{{"cursor":{{"id":{{"$numberLong":"{id}"}},"ns":"shop.$cmd.sql","nextBatch":[{{"country":"FR","n":3}}]}},"ok":1}}"#
    )));
    let r = handle(&Request::new("GET", &format!("/v1/cursors/{NODE}.{id}?batchSize=1")), &mut f);
    assert_eq!(r.status, 200);
    assert_eq!(
        f.ran.last(),
        Some(&(
            "shop".to_owned(),
            Document::new()
                .with("getMore", id)
                .with("collection", "$cmd.sql")
                .with("batchSize", 1i64)
        ))
    );
    let body = json(&r);
    assert_eq!(
        body.get("rows"),
        Some(&Value::Array(vec![Value::Array(vec![Value::from("FR"), Value::Int32(3)])]))
    );
    assert_eq!(body.get("cursor"), Some(&Value::from(format!("{NODE}.{id}").as_str())));
    assert_eq!(body.get("columns"), None, "the columns come with the first batch only");

    f.replies.push(doc(r#"{"cursor":{"id":0,"ns":"shop.$cmd.sql","nextBatch":[]},"ok":1}"#));
    let r = handle(&Request::new("GET", &format!("/v1/cursors/{NODE}.{id}")), &mut f);
    assert_eq!(json(&r).get("cursor"), Some(&Value::Null));
    assert_eq!(json(&r).get("rows"), Some(&Value::Array(Vec::new())));

    handle(&Request::new("DELETE", &format!("/v1/cursors/{NODE}.{id}")), &mut f);
    assert_eq!(
        f.ran.last().map(|(_, c)| c.clone()),
        Some(doc(&format!(r#"{{"killCursors":"$cmd.sql","cursors":[{{"$numberLong":"{id}"}}]}}"#)))
    );
}

#[test]
fn a_cursor_opened_by_another_node_is_followed_there() {
    let mut f = Fake::default();
    let theirs = cursor_id(4, 42);
    let r = handle(&Request::new("GET", &format!("/v1/cursors/4.{theirs}")), &mut f);
    assert_eq!(r.status, 299, "the answer of the node that opened it");
    assert_eq!(f.forwarded, vec![4]);
    assert!(f.ran.is_empty());
}

#[test]
fn a_statement_error_is_a_problem_with_its_sqlstate() {
    let mut f = Fake::default();
    f.replies.push(doc(
        r#"{"ok":0,"code":9,"codeName":"FailedToParse","errmsg":"syntax error at line 1, column 8",
            "sqlState":"42601","operationTime":{"$timestamp":{"t":4,"i":1}}}"#,
    ));
    let r = post(&mut f, r#"{"sql":"SELECT FROM"}"#);
    assert_eq!(r.status, 400);
    assert_eq!(header(&r, "Content-Type"), Some("application/problem+json"));
    assert_eq!(header(&r, OPERATION_TIME), Some(r#"{"$timestamp":{"t":4,"i":1}}"#));
    let body = json(&r);
    assert_eq!(body.get("codeName"), Some(&Value::from("FailedToParse")));
    assert_eq!(body.get("sqlState"), Some(&Value::from("42601")));
    f.replies.push(doc(
        r#"{"ok":0,"code":26,"codeName":"NamespaceNotFound","errmsg":"no table","sqlState":"42P01"}"#,
    ));
    assert_eq!(post(&mut f, r#"{"sql":"SELECT * FROM nope"}"#).status, 404);
    f.replies.push(doc(r#"{"ok":0,"code":13,"codeName":"Unauthorized","errmsg":"no"}"#));
    assert_eq!(post(&mut f, r#"{"sql":"SELECT * FROM secret"}"#).status, 403);
    f.replies.push(doc(r#"{"ok":0,"code":50,"codeName":"MaxTimeMSExpired","errmsg":"late"}"#));
    assert_eq!(post(&mut f, r#"{"sql":"SELECT 1","maxTimeMS":1}"#).status, 504);
}

/// 026 FR-061, FR-107: a statement with the vector functions and a vector parameter (an array of numbers or a BSON
/// vector) is the `sql` command as it is, run with the request's credential, so it takes the command's privileges: the
/// node's `Unauthorized` for a collection the credential cannot `find` is the route's 403.
#[test]
fn a_vector_statement_takes_the_privileges_of_the_command() {
    let mut f = Fake::default();
    let statement = "SELECT _id FROM docs ORDER BY vec_l2_distance(emb, $1) LIMIT 3";
    let bson_vector = r#"{"$binary":{"base64":"JwAAAIA/AAAAQA==","subType":"09"}}"#;
    for parameter in ["[1, 2]", bson_vector] {
        f.replies
            .push(doc(r#"{"ok":0,"code":13,"codeName":"Unauthorized","errmsg":"not authorized"}"#));
        let body =
            format!(r#"{{"sql":"{statement}","parameters":[{parameter}],"database":"shop"}}"#);
        let r = post(&mut f, &body);
        assert_eq!(r.status, 403, "{parameter}");
        let expected = doc(&format!(r#"{{"sql":"{statement}","parameters":[{parameter}]}}"#));
        assert_eq!(f.ran.last(), Some(&("shop".to_owned(), expected)), "{parameter}");
    }
    let search = "SELECT _id, score FROM vector_search('docs', 'vi', '[1, 2]', 3)";
    f.replies
        .push(doc(r#"{"ok":0,"code":13,"codeName":"Unauthorized","errmsg":"not authorized"}"#));
    let r = post(&mut f, &format!(r#"{{"sql":"{search}","database":"shop"}}"#));
    assert_eq!(r.status, 403);
}

#[test]
fn with_sql_disabled_the_route_answers_59() {
    let mut f = Fake::default();
    f.replies.push(doc(
        r#"{"ok":0,"code":59,"codeName":"CommandNotFound","errmsg":"no such command: 'sql'"}"#,
    ));
    let r = post(&mut f, r#"{"sql":"SELECT 1"}"#);
    assert_eq!((r.status, json(&r).get("code")), (400, Some(&Value::Int32(59))));
    f.planned = Some(Err(CommandError::new(COMMAND_NOT_FOUND, "no such command: 'sql'")));
    let r = post_arrow(&mut f, r#"{"sql":"SELECT 1"}"#);
    assert_eq!((r.status, json(&r).get("code")), (400, Some(&Value::Int32(59))));
    assert_eq!(header(&r, "Content-Type"), Some("application/problem+json"));
}

#[test]
fn after_cluster_time_applies_to_the_statement() {
    let mut f = Fake::default();
    let req = Request::new("POST", "/v1/sql")
        .header(AFTER_CLUSTER_TIME, r#"{"$timestamp":{"t":5,"i":1}}"#)
        .body(br#"{"sql":"SELECT 1"}"#.to_vec());
    handle(&req, &mut f);
    assert_eq!(
        f.ran.last().map(|(_, c)| c.clone()),
        Some(doc(
            r#"{"sql":"SELECT 1","readConcern":{"afterClusterTime":{"$timestamp":{"t":5,"i":1}}}}"#
        ))
    );
}

#[test]
fn the_route_is_in_the_openapi_document_with_its_body_and_both_replies() {
    let d = teseladb_json::parse(teseladb_rest::openapi::document().as_bytes()).expect("JSON");
    let op = d
        .get("paths")
        .and_then(|p| p.get("/sql"))
        .and_then(|p| p.get("post"))
        .expect("POST /sql in the document");
    assert_eq!(op.get("operationId").and_then(teseladb_json::Value::as_str), Some("postSql"));
    assert_eq!(
        op.get("x-teseladb-specification").and_then(teseladb_json::Value::as_str),
        Some("025")
    );
    let schema = op
        .get("requestBody")
        .and_then(|b| b.get("content"))
        .and_then(|c| c.get("application/json"))
        .and_then(|c| c.get("schema"))
        .expect("the body's schema");
    let required =
        schema.get("required").and_then(teseladb_json::Value::as_array).expect("required");
    assert_eq!(required.len(), 1);
    assert_eq!(required[0].as_str(), Some("sql"));
    let properties =
        schema.get("properties").and_then(teseladb_json::Value::as_object).expect("properties");
    let mut names: Vec<&str> = properties.iter().map(|(k, _)| k).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "batchSize",
            "database",
            "maxTimeMS",
            "parameters",
            "readConcern",
            "readPreference",
            "sql"
        ]
    );
    let ok =
        op.get("responses").and_then(|r| r.get("200")).and_then(|r| r.get("content")).expect("200");
    assert!(ok.get(ARROW_STREAM).is_some(), "the Arrow stream is a reply of the route");
    assert!(ok.get("application/json").is_some());
}

#[test]
fn the_arrow_reply_is_the_stream_of_the_same_command() {
    let mut f = Fake {
        planned: Some(Ok((
            schema(),
            vec![Ok(batch(vec!["ES", "PT"], vec![1204, 7])), Ok(batch(vec!["FR"], vec![3]))],
        ))),
        operation_time: Some(Value::Timestamp { time: 9, increment: 2 }),
        ..Fake::default()
    };
    let r =
        post_arrow(&mut f, r#"{"sql":"SELECT country, n FROM t","database":"shop","batchSize":2}"#);
    assert_eq!(r.status, 200);
    assert_eq!(header(&r, "Content-Type"), Some(ARROW_STREAM));
    assert_eq!(header(&r, OPERATION_TIME), Some(r#"{"$timestamp":{"t":9,"i":2}}"#));
    assert_eq!(read_stream(&r.body), (true, vec![2, 1], true));
    assert!(r.body.ends_with(&END_OF_STREAM));
    assert!(f.ran.is_empty(), "the Arrow reply does not go through the cursor of the command");
    assert_eq!(
        f.arrow,
        vec![("shop".to_owned(), doc(r#"{"sql":"SELECT country, n FROM t","batchSize":2}"#))]
    );
}

#[test]
fn the_arrow_reply_comes_in_pieces_as_the_batches_come() {
    let mut f = Fake {
        planned: Some(Ok((
            schema(),
            vec![Ok(batch(vec!["ES"], vec![1])), Ok(batch(vec!["PT"], vec![2]))],
        ))),
        ..Fake::default()
    };
    let req = Request::new("POST", "/v1/sql")
        .header("Accept", &format!("application/json;q=0.5, {ARROW_STREAM}"))
        .body(br#"{"sql":"SELECT 1"}"#.to_vec());
    let answer = sql_arrow(&req, &mut f).expect("an Arrow request").expect("it starts");
    assert_eq!(answer.status, 200);
    let pieces: Vec<Vec<u8>> = answer.pieces.collect();
    assert_eq!(pieces.len(), 4, "schema, two batches, end marker");
    assert_eq!(pieces.last().map(Vec::as_slice), Some(&END_OF_STREAM[..]));
    let whole: Vec<u8> = pieces.concat();
    assert_eq!(read_stream(&whole), (true, vec![1, 1], true));
}

#[test]
fn an_error_halfway_cuts_the_arrow_stream_without_its_marker() {
    let mut f = Fake {
        planned: Some(Ok((
            schema(),
            vec![
                Ok(batch(vec!["ES"], vec![1])),
                Err(CommandError::new(INTERRUPTED, "killed")),
                Ok(batch(vec!["PT"], vec![2])),
            ],
        ))),
        ..Fake::default()
    };
    let req = Request::new("POST", "/v1/sql")
        .header("Accept", ARROW_STREAM)
        .body(br#"{"sql":"SELECT 1"}"#.to_vec());
    let mut answer = sql_arrow(&req, &mut f).expect("an Arrow request").expect("it starts");
    let mut body = Vec::new();
    for piece in answer.pieces.by_ref() {
        body.extend(piece);
    }
    assert_eq!(answer.pieces.failure().map(|e| e.code.code), Some(INTERRUPTED.code));
    assert!(!body.ends_with(&END_OF_STREAM));
    let mut reader = StreamReader::default();
    reader.push(&body);
    assert!(matches!(reader.next_item(), Ok(Some(StreamItem::Schema(_)))));
    assert!(matches!(reader.next_item(), Ok(Some(StreamItem::Batch(_)))));
    assert!(matches!(reader.next_item(), Ok(None)), "no batch after the error, and no end");
}

#[test]
fn an_error_before_the_first_batch_is_a_problem_not_a_stream() {
    let mut f = Fake {
        planned: Some(Err(CommandError::new(FAILED_TO_PARSE, "syntax error at line 1, column 8"))),
        ..Fake::default()
    };
    let r = post_arrow(&mut f, r#"{"sql":"SELECT FROM"}"#);
    assert_eq!(r.status, 400);
    assert_eq!(header(&r, "Content-Type"), Some("application/problem+json"));
    assert_eq!(json(&r).get("code"), Some(&Value::Int32(9)));
    // A wrong body is refused before the statement is asked for.
    let r = post_arrow(&mut f, r#"{"sql":1}"#);
    assert_eq!(r.status, 400);
    assert_eq!(f.arrow.len(), 1);
}

#[test]
fn json_and_wildcards_keep_the_json_reply_and_other_routes_never_stream() {
    let mut f = Fake::default();
    let req = Request::new("POST", "/v1/sql")
        .header("Accept", "*/*")
        .body(br#"{"sql":"SELECT 1"}"#.to_vec());
    assert!(sql_arrow(&req, &mut f).is_none());
    let req = Request::new("POST", "/v1/databases/a/collections/b/find")
        .header("Accept", ARROW_STREAM)
        .body(b"{}".to_vec());
    assert!(sql_arrow(&req, &mut f).is_none());
    assert_eq!(handle(&req, &mut f).status, 406, "only the SQL route answers in Arrow");
}

#[test]
fn a_whole_double_or_a_64_bit_batch_size_and_zero_are_counts() {
    use teseladb_rest::sql::command;
    for size in [Value::Double(2.0), Value::Int64(3), Value::Int32(0)] {
        let body = Document::new().with("sql", "SELECT 1").with("batchSize", size.clone());
        let (_, built) = command(&body).expect("a count");
        assert_eq!(built.get("batchSize"), Some(&size));
    }
    for size in [Value::Double(-1.0), Value::Double(f64::INFINITY), Value::Double(f64::NAN)] {
        let body = Document::new().with("sql", "SELECT 1").with("batchSize", size);
        let refused = command(&body).expect_err("no count");
        assert_eq!(refused.code, teseladb_wire::error::BAD_VALUE);
    }
    let text = Document::new().with("sql", "SELECT 1").with("batchSize", "2");
    assert_eq!(command(&text).expect_err("a text").code, teseladb_wire::error::BAD_VALUE);
}

#[test]
fn the_command_of_a_body_starts_with_its_statement_and_passes_max_time_as_it_is() {
    use teseladb_rest::sql::command;
    let body = Document::new().with("maxTimeMS", "soon").with("sql", "SELECT 1");
    let (db, built) = command(&body).expect("built");
    assert_eq!(db, DEFAULT_DATABASE);
    assert_eq!(built.iter().next().map(|(k, _)| k), Some("sql"), "sql first");
    // The command, not the route, checks maxTimeMS as it does from a driver.
    assert_eq!(built.get("maxTimeMS"), Some(&Value::from("soon")));
}

#[test]
fn a_reply_without_a_cursor_answers_no_rows_and_a_null_cursor() {
    use teseladb_rest::sql::{first_answer, next_answer};
    let reply = Document::new().with("ok", 1.0);
    let first = first_answer(&reply);
    assert_eq!(first.get("columns"), Some(&Value::Array(Vec::new())));
    assert_eq!(first.get("rows"), Some(&Value::Array(Vec::new())));
    assert_eq!(first.get("cursor"), Some(&Value::Null));
    let next = next_answer(&reply);
    assert_eq!(next.get("rows"), Some(&Value::Array(Vec::new())));
    assert_eq!(next.get("cursor"), Some(&Value::Null));
}

#[test]
fn a_cursor_id_of_32_bits_is_followed_and_a_row_that_is_no_document_is_kept() {
    use teseladb_rest::sql::next_answer;
    let cursor = Document::new()
        .with("id", Value::Int32(5))
        .with("nextBatch", vec![Value::Document(Document::new().with("a", 1)), Value::Int32(9)]);
    let answer = next_answer(&Document::new().with("cursor", cursor));
    assert!(matches!(answer.get("cursor"), Some(Value::String(_))), "{answer:?}");
    assert_eq!(
        answer.get("rows"),
        Some(&Value::Array(vec![Value::Array(vec![Value::Int32(1)]), Value::Int32(9)]))
    );
    let text_id = Document::new().with("id", "5").with("nextBatch", Vec::<Value>::new());
    let answer = next_answer(&Document::new().with("cursor", text_id));
    assert_eq!(answer.get("cursor"), Some(&Value::Null), "an id that is no number is no cursor");
}

#[test]
fn an_arrow_reply_of_no_batches_is_the_schema_and_the_marker() {
    use teseladb_rest::sql::ArrowPieces;
    let mut pieces = ArrowPieces::new(&schema(), Box::new(std::iter::empty())).expect("a schema");
    let body: Vec<u8> = pieces.by_ref().flatten().collect();
    assert_eq!(read_stream(&body), (true, Vec::new(), true));
    assert!(pieces.failure().is_none());
    assert!(pieces.next().is_none(), "nothing after the marker");
}
